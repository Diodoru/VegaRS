//! Audio decoding: any file FFmpeg can read, converted to interleaved
//! 16-bit stereo at [`PCM_RATE`].

use std::path::Path;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::sample::{Sample, Type as SampleType};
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

/// Decode the main audio stream of `path` from start to end. `sink` receives
/// consecutive blocks of interleaved stereo samples at [`PCM_RATE`] and
/// returns `false` to stop early.
pub fn decode_audio(path: &Path, mut sink: impl FnMut(&[i16]) -> bool) -> Result<(), MediaError> {
    probe::init();
    let on_error = MediaError::ffmpeg(path);
    let mut input = ffmpeg::format::input(path).map_err(&on_error)?;
    let (index, parameters) = {
        let stream = input.streams().best(Type::Audio).ok_or_else(|| MediaError::NoAudio(path.to_owned()))?;
        (stream.index(), stream.parameters())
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
    fn a_file_without_audio_is_an_error() {
        let path = testutil::temp_path("garbage.bin");
        std::fs::write(&path, b"definitely not audio").unwrap();
        let result = decode_audio(&path, |_| true);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
    }
}
