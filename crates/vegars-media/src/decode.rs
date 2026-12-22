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

/// Where decoded blocks go; returns `false` to stop decoding.
type Sink<'a> = &'a mut dyn FnMut(&[i16]) -> bool;

/// Decodes one audio stream and converts it to the store format, aligned on
/// the picture of the file.
struct StreamDecoder {
    /// Index of the stream in the file.
    index: usize,
    decoder: ffmpeg::decoder::Audio,
    resampler: Option<resampling::Context>,
    samples: Vec<i16>,
    /// Frames of silence to emit before the sound.
    silence: usize,
    /// Samples to drop from the start of the sound.
    to_skip: usize,
    /// Why the stream was given up, if it was.
    error: Option<ffmpeg::Error>,
}

impl StreamDecoder {
    fn open(stream: &ffmpeg::format::stream::Stream, video_start: Option<f64>) -> Result<Self, ffmpeg::Error> {
        let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
        let lead = audio_lead(stream_start(stream), video_start);
        Ok(Self {
            index: stream.index(),
            decoder: context.decoder().audio()?,
            resampler: None,
            samples: Vec::new(),
            silence: lead.max(0) as usize,
            to_skip: (-lead).max(0) as usize * 2,
            error: None,
        })
    }

    /// Decode a packet of the stream. Returns `false` when `sink` asked to stop.
    fn decode(&mut self, packet: &ffmpeg::Packet, sink: Sink) -> bool {
        // A damaged packet is skipped: the rest of the stream is still usable.
        self.error.is_some() || self.decoder.send_packet(packet).is_err() || self.drain(sink)
    }

    /// Emit what the decoder and the resampler still hold at the end of the file.
    fn finish(&mut self, sink: Sink) -> bool {
        if self.error.is_some() {
            return true;
        }
        if self.decoder.send_eof().is_ok() && !self.drain(sink) {
            return false;
        }
        // A resampler holds at most a few frames: the bound only guards
        // against a misbehaving build looping forever.
        for _ in 0..64 {
            let Some(resampler) = self.resampler.as_mut() else { return true };
            let mut converted = output_frame(RESAMPLER_SLACK);
            if resampler.flush(&mut converted).is_err() || converted.samples() == 0 {
                return true;
            }
            if !self.emit(&converted, sink) {
                return false;
            }
        }
        true
    }

    /// Convert and emit every frame the decoder has ready.
    fn drain(&mut self, sink: Sink) -> bool {
        let mut decoded = frame::Audio::empty();
        while self.decoder.receive_frame(&mut decoded).is_ok() {
            match self.convert(&mut decoded) {
                Ok(converted) => {
                    if !self.emit(&converted, sink) {
                        return false;
                    }
                }
                Err(error) => {
                    self.error = Some(error);
                    break;
                }
            }
        }
        true
    }

    fn convert(&mut self, decoded: &mut frame::Audio) -> Result<frame::Audio, ffmpeg::Error> {
        // Some formats (WAV among them) leave the layout unspecified.
        if decoded.channel_layout().is_empty() {
            decoded.set_channel_layout(ChannelLayout::default(i32::from(decoded.channels())));
        }
        let resampler = match &mut self.resampler {
            Some(resampler) => resampler,
            none => none.insert(resampling::Context::get(
                decoded.format(),
                decoded.channel_layout(),
                decoded.rate(),
                Sample::I16(SampleType::Packed),
                ChannelLayout::STEREO,
                PCM_RATE,
            )?),
        };
        // Room for every sample this frame can produce at the output rate,
        // plus what the resampler was still holding back.
        let ratio = f64::from(PCM_RATE) / f64::from(decoded.rate().max(1));
        let capacity = (decoded.samples() as f64 * ratio).ceil() as usize + RESAMPLER_SLACK;
        let mut converted = output_frame(capacity);
        resampler.run(decoded, &mut converted)?;
        Ok(converted)
    }

    fn emit(&mut self, converted: &frame::Audio, sink: Sink) -> bool {
        let bytes = converted.samples() * 4;
        let Some(data) = converted.data(0).get(..bytes) else { return true };
        self.samples.clear();
        self.samples.extend(data.as_chunks::<2>().0.iter().map(|pair| i16::from_ne_bytes([pair[0], pair[1]])));
        if self.samples.is_empty() {
            return true;
        }
        while self.silence > 0 {
            let frames = self.silence.min(4096);
            self.silence -= frames;
            if !sink(&[0; 8192][..frames * 2]) {
                return false;
            }
        }
        let skipped = self.to_skip.min(self.samples.len());
        self.to_skip -= skipped;
        skipped == self.samples.len() || sink(&self.samples[skipped..])
    }
}

/// Decode the main audio stream of `path` from start to end (see
/// [`decode_audio_streams`]).
pub fn decode_audio(path: &Path, mut sink: impl FnMut(&[i16]) -> bool) -> Result<(), MediaError> {
    probe::init();
    let main = {
        let input = ffmpeg::format::input(path).map_err(MediaError::ffmpeg(path))?;
        let stream = input.streams().best(Type::Audio).ok_or_else(|| MediaError::NoAudio(path.to_owned()))?;
        stream.index()
    };
    decode_audio_streams(path, &[main], |_, samples| sink(samples))
}

/// Decode several audio streams of `path`, given by their index in the file,
/// in a single pass over it.
///
/// `sink` receives the position in `streams` of the stream a block belongs
/// to, and the block: interleaved stereo samples at [`PCM_RATE`], in order
/// for each stream. It returns `false` to stop early.
///
/// Every stream is aligned on the picture: sample zero is the instant of the
/// first video frame. Sound that starts later is preceded by silence, and
/// sound that starts earlier loses its beginning.
///
/// A stream that cannot be decoded does not prevent the others from being
/// decoded to the end; the first such failure is then returned.
pub fn decode_audio_streams(
    path: &Path,
    streams: &[usize],
    mut sink: impl FnMut(usize, &[i16]) -> bool,
) -> Result<(), MediaError> {
    probe::init();
    let on_error = MediaError::ffmpeg(path);
    let mut input = ffmpeg::format::input(path).map_err(&on_error)?;
    let video_start = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Video)
        .find(|stream| !stream.disposition().contains(Disposition::ATTACHED_PIC))
        .and_then(|stream| stream_start(&stream));

    let mut failure = None;
    let mut decoders = Vec::new();
    for (position, index) in streams.iter().enumerate() {
        let stream = input.stream(*index).ok_or_else(|| MediaError::NoAudio(path.to_owned()))?;
        match StreamDecoder::open(&stream, video_start) {
            Ok(decoder) => decoders.push((position, decoder)),
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    for (stream, packet) in input.packets() {
        let decoder = decoders.iter_mut().find(|(_, decoder)| decoder.index == stream.index());
        let Some((position, decoder)) = decoder else { continue };
        if !decoder.decode(&packet, &mut |samples| sink(*position, samples)) {
            return Ok(());
        }
    }
    for (position, decoder) in &mut decoders {
        if !decoder.finish(&mut |samples| sink(*position, samples)) {
            return Ok(());
        }
    }
    let failed = decoders.into_iter().find_map(|(_, decoder)| decoder.error);
    failure.or(failed).map_or(Ok(()), |error| Err(on_error(error)))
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

    /// Frequency of the left channel, from its upward zero crossings.
    fn frequency(samples: &[i16]) -> f64 {
        let left: Vec<i16> = samples.as_chunks::<2>().0.iter().map(|frame| frame[0]).collect();
        let crossings = left.windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
        crossings as f64 / (left.len() as f64 / f64::from(PCM_RATE))
    }

    #[test]
    fn several_streams_are_decoded_in_one_pass_without_mixing_them_up() {
        let Some(path) = testutil::make_multitrack_video("streams.mkv") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        // In any order: the position in the list tells which is which.
        let mut decoded = [Vec::new(), Vec::new(), Vec::new()];
        decode_audio_streams(&path, &[3, 1, 2], |position, samples| {
            decoded[position].extend_from_slice(samples);
            true
        })
        .unwrap();
        // Alone, a stream decodes to the very same samples.
        let mut alone = Vec::new();
        decode_audio_streams(&path, &[2], |_, samples| {
            alone.extend_from_slice(samples);
            true
        })
        .unwrap();
        let wrong_index = decode_audio_streams(&path, &[9], |_, _| true);
        std::fs::remove_file(&path).unwrap();

        for (samples, expected) in decoded.iter().zip([220.0, 440.0, 880.0]) {
            let seconds = samples.len() as f64 / 2.0 / f64::from(PCM_RATE);
            assert!((seconds - 2.0).abs() < 0.1, "{expected} Hz: {seconds} s");
            let middle = &samples[samples.len() / 4 / 2 * 2..samples.len() * 3 / 4 / 2 * 2];
            assert!((frequency(middle) - expected).abs() < 4.0, "{} Hz instead of {expected}", frequency(middle));
        }
        assert_eq!(alone, decoded[2]);
        assert!(matches!(wrong_index, Err(MediaError::NoAudio(_))));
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
