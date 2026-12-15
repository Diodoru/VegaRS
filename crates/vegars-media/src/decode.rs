//! Audio decoding: any file FFmpeg can read, converted to interleaved
//! 16-bit stereo at [`PCM_RATE`].

use std::path::Path;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::sample::{Sample, Type as SampleType};
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{frame, ChannelLayout};

use crate::error::MediaError;
use crate::pcm::PCM_RATE;
use crate::probe;

/// Extra output room, in samples, for what the resampler buffers internally.
const RESAMPLER_SLACK: usize = 4096;

/// An output frame in the store format with room for `capacity` samples.
fn output_frame(capacity: usize) -> frame::Audio {
    frame::Audio::new(Sample::I16(SampleType::Packed), capacity, ChannelLayout::STEREO)
}

/// Converts decoded frames to the store format and hands them to a sink.
struct Converter<'a> {
    resampler: Option<resampling::Context>,
    samples: Vec<i16>,
    sink: &'a mut dyn FnMut(&[i16]) -> bool,
    /// Set when the sink asked to stop.
    stopped: bool,
}

impl Converter<'_> {
    fn convert(&mut self, decoded: &mut frame::Audio) -> Result<(), ffmpeg::Error> {
        // Some formats (WAV among them) leave the layout unspecified.
        if decoded.channel_layout().is_empty() {
            decoded.set_channel_layout(ChannelLayout::default(i32::from(decoded.channels())));
        }
        if self.resampler.is_none() {
            self.resampler = Some(resampling::Context::get(
                decoded.format(),
                decoded.channel_layout(),
                decoded.rate(),
                Sample::I16(SampleType::Packed),
                ChannelLayout::STEREO,
                PCM_RATE,
            )?);
        }
        let Some(resampler) = self.resampler.as_mut() else { return Ok(()) };
        // Room for every sample this frame can produce at the output rate,
        // plus what the resampler was still holding back.
        let ratio = f64::from(PCM_RATE) / f64::from(decoded.rate().max(1));
        let capacity = (decoded.samples() as f64 * ratio).ceil() as usize + RESAMPLER_SLACK;
        let mut converted = output_frame(capacity);
        resampler.run(decoded, &mut converted)?;
        self.emit(&converted);
        Ok(())
    }

    /// Drain what the resampler still buffers.
    fn flush(&mut self) {
        // A resampler holds at most a few frames: the bound only guards
        // against a misbehaving build looping forever.
        for _ in 0..64 {
            let Some(resampler) = self.resampler.as_mut() else { return };
            let mut converted = output_frame(RESAMPLER_SLACK);
            if resampler.flush(&mut converted).is_err() || converted.samples() == 0 {
                return;
            }
            self.emit(&converted);
        }
    }

    fn emit(&mut self, converted: &frame::Audio) {
        let bytes = converted.samples() * 4;
        let Some(data) = converted.data(0).get(..bytes) else { return };
        self.samples.clear();
        self.samples.extend(data.as_chunks::<2>().0.iter().map(|pair| i16::from_ne_bytes([pair[0], pair[1]])));
        if !self.samples.is_empty() && !(self.sink)(&self.samples) {
            self.stopped = true;
        }
    }
}

/// Largest start offset between streams that is compensated. Anything
/// beyond is taken for broken timestamps and ignored.
const MAX_STREAM_OFFSET: f64 = 600.0;

/// Start of a stream in seconds, when the container tells.
fn stream_start(stream: &ffmpeg::format::stream::Stream) -> Option<f64> {
    let base = stream.time_base();
    // `i64::MIN` is FFmpeg's "no timestamp".
    (stream.start_time() != i64::MIN && base.denominator() != 0)
        .then(|| stream.start_time() as f64 * f64::from(base.numerator()) / f64::from(base.denominator()))
}

/// How many frames the audio starts after the picture (negative: before).
/// Captured files often start their sound a little late or early; without
/// compensation it would play that much out of sync with the frames.
pub fn audio_lead(audio_start: Option<f64>, video_start: Option<f64>) -> i64 {
    let (Some(audio), Some(video)) = (audio_start, video_start) else { return 0 };
    let offset = audio - video;
    if offset.abs() > MAX_STREAM_OFFSET {
        return 0;
    }
    (offset * f64::from(PCM_RATE)).round() as i64
}

/// Decode the main audio stream of `path` from start to end.
///
/// The audio is aligned on the picture: sample zero is the instant of the
/// first video frame. Sound that starts later is preceded by silence, and
/// sound that starts earlier loses its beginning. `sink` receives
/// consecutive blocks of interleaved stereo samples at [`PCM_RATE`] and
/// returns `false` to stop early.
pub fn decode_audio(path: &Path, mut sink: impl FnMut(&[i16]) -> bool) -> Result<(), MediaError> {
    probe::init();
    let on_error = MediaError::ffmpeg(path);
    let mut input = ffmpeg::format::input(path).map_err(&on_error)?;
    let (index, parameters, audio_start) = {
        let stream = input.streams().best(Type::Audio).ok_or_else(|| MediaError::NoAudio(path.to_owned()))?;
        (stream.index(), stream.parameters(), stream_start(&stream))
    };
    let video_start = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Video)
        .find(|stream| !stream.disposition().contains(Disposition::ATTACHED_PIC))
        .and_then(|stream| stream_start(&stream));
    let lead = audio_lead(audio_start, video_start);
    let mut silence = lead.max(0) as usize;
    let mut to_skip = (-lead).max(0) as usize * 2;
    let mut sink = |samples: &[i16]| {
        while silence > 0 {
            let frames = silence.min(4096);
            silence -= frames;
            if !sink(&[0; 8192][..frames * 2]) {
                return false;
            }
        }
        let skipped = to_skip.min(samples.len());
        to_skip -= skipped;
        skipped == samples.len() || sink(&samples[skipped..])
    };
    let context = ffmpeg::codec::context::Context::from_parameters(parameters).map_err(&on_error)?;
    let mut decoder = context.decoder().audio().map_err(&on_error)?;

    let mut converter = Converter { resampler: None, samples: Vec::new(), sink: &mut sink, stopped: false };
    let mut decoded = frame::Audio::empty();
    for (stream, packet) in input.packets() {
        if stream.index() != index {
            continue;
        }
        // A damaged packet is skipped: the rest of the file is still usable.
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut decoded).is_ok() {
            converter.convert(&mut decoded).map_err(&on_error)?;
        }
        if converter.stopped {
            return Ok(());
        }
    }
    if decoder.send_eof().is_ok() {
        while decoder.receive_frame(&mut decoded).is_ok() {
            converter.convert(&mut decoded).map_err(&on_error)?;
        }
    }
    converter.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn decode_all(path: &Path) -> Vec<i16> {
        let mut all = Vec::new();
        decode_audio(path, |samples| {
            all.extend_from_slice(samples);
            true
        })
        .unwrap();
        all
    }

    /// Largest absolute sample, as a fraction of full scale.
    fn peak(samples: &[i16]) -> f32 {
        samples.iter().map(|s| f32::from(*s).abs() / 32_768.0).fold(0.0, f32::max)
    }

    #[test]
    fn a_wav_at_the_store_rate_is_decoded_sample_exact() {
        let path = testutil::temp_path("exact.wav");
        let original = testutil::sine(PCM_RATE, 2, 0.5, 440.0);
        testutil::write_wav(&path, PCM_RATE, 2, &original);

        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        assert_eq!(decoded, original);
    }

    #[test]
    fn mono_44k_is_converted_to_stereo_48k() {
        let path = testutil::temp_path("mono.wav");
        testutil::write_wav(&path, 44_100, 1, &testutil::sine(44_100, 1, 1.0, 440.0));

        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        let frames = decoded.len() / 2;
        assert!((frames as i64 - 48_000).abs() < 64, "decoded {frames} frames");
        // Both channels carry the mono signal, at about its original level.
        assert!(decoded.as_chunks::<2>().0.iter().all(|frame| (i32::from(frame[0]) - i32::from(frame[1])).abs() <= 1));
        let level = peak(&decoded);
        assert!((0.3..0.55).contains(&level), "peak was {level}");
    }

    #[test]
    fn the_sink_can_stop_decoding_early() {
        let path = testutil::temp_path("stop.wav");
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 2.0, 440.0));

        let mut received = 0;
        decode_audio(&path, |samples| {
            received += samples.len() / 2;
            false
        })
        .unwrap();
        std::fs::remove_file(&path).unwrap();

        assert!(received > 0 && received < PCM_RATE as usize);
    }

    #[test]
    fn compressed_audio_from_a_video_file_is_decoded() {
        let Some(path) = testutil::make_test_video("decode.mp4", 1.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };

        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        let seconds = decoded.len() as f64 / 2.0 / f64::from(PCM_RATE);
        assert!((seconds - 1.0).abs() < 0.1, "decoded {seconds} s");
        assert!(peak(&decoded) > 0.05);
    }

    #[test]
    fn the_lead_is_the_difference_of_the_stream_starts() {
        assert_eq!(audio_lead(Some(0.5), Some(0.0)), 24_000);
        assert_eq!(audio_lead(Some(0.0), Some(0.25)), -12_000);
        assert_eq!(audio_lead(Some(1.0), Some(1.0)), 0);
        // Audio only, or unknown starts: nothing to align on.
        assert_eq!(audio_lead(Some(0.5), None), 0);
        assert_eq!(audio_lead(None, Some(0.5)), 0);
        // Absurd timestamps are not trusted.
        assert_eq!(audio_lead(Some(90_000.0), Some(0.0)), 0);
    }

    /// Loudest sample between two instants, as a fraction of full scale.
    fn level(samples: &[i16], from: f64, to: f64) -> f32 {
        let at = |seconds: f64| ((seconds * f64::from(PCM_RATE)) as usize * 2).min(samples.len());
        peak(&samples[at(from)..at(to)])
    }

    #[test]
    fn sound_that_starts_late_is_preceded_by_silence() {
        let Some(path) = testutil::make_offset_video("late.mkv", 0.5) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        assert!(level(&decoded, 0.0, 0.45) < 0.01, "start level {}", level(&decoded, 0.0, 0.45));
        assert!(level(&decoded, 0.6, 1.5) > 0.05, "tone level {}", level(&decoded, 0.6, 1.5));
    }

    #[test]
    fn sound_that_starts_early_loses_its_beginning() {
        // The picture starts half a second after the sound, which is a tone
        // for its first second only: half a second of it must remain.
        let Some(path) = testutil::make_offset_video("early.mkv", -0.5) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        assert!(level(&decoded, 0.05, 0.4) > 0.05, "tone level {}", level(&decoded, 0.05, 0.4));
        assert!(level(&decoded, 0.65, 1.4) < 0.01, "tail level {}", level(&decoded, 0.65, 1.4));
    }

    #[test]
    fn a_file_without_audio_is_an_error() {
        let path = testutil::temp_path("garbage.bin");
        std::fs::write(&path, b"definitely not audio").unwrap();
        let result = decode_audio(&path, |_| true);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
    }
}
