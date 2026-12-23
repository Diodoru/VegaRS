//! MP4 export: video (see [`crate::encoders`]) and AAC audio muxed with FFmpeg.

use std::path::{Path, PathBuf};

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::sample::{Sample, Type as SampleType};
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{codec, encoder, frame, ChannelLayout, Packet, Rational};
use vegars_core::FrameRate;

use crate::encoders::{open_or_fall_back, RateControl, VideoCodec, VideoEncoder, VideoFormat};
use crate::error::MediaError;
use crate::probe;

/// Sample rate of the audio given to [`Mp4Encoder::write_audio`]: the rate of
/// the mixer. The encoder converts it to the rate of the file.
pub const EXPORT_AUDIO_RATE: u32 = crate::pcm::PCM_RATE;

/// Extra output room, in samples, for what the resampler buffers internally.
const RESAMPLER_SLACK: usize = 4096;

/// A frame of interleaved stereo floats with room for `capacity` samples.
fn resampled_frame(capacity: usize) -> frame::Audio {
    frame::Audio::new(Sample::F32(SampleType::Packed), capacity, ChannelLayout::STEREO)
}

/// Append the samples of an interleaved stereo frame to `queue`.
fn push_frames(queue: &mut Vec<f32>, frame: &frame::Audio) {
    queue.extend(frame.plane::<(f32, f32)>(0).iter().flat_map(|(left, right)| [*left, *right]));
}

/// What to encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportSettings {
    /// Frame size in pixels; both must be even.
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    /// Encoder to use; another takes over if it does not work.
    pub encoder: VideoEncoder,
    pub rate: RateControl,
    /// Audio bit rate, in bits per second.
    pub audio_bitrate: usize,
    /// Sample rate of the sound in the file.
    pub audio_rate: u32,
}

/// A picture to encode, as graphics cards produce it and encoders take it:
/// BT.709 in video range, 4:2:0, with both chroma channels in one plane.
#[derive(Clone, Copy)]
pub struct Nv12Picture<'a> {
    pub width: u32,
    pub height: u32,
    pub luma: &'a [u8],
    /// Cb and Cr, interleaved, at half size.
    pub chroma: &'a [u8],
    /// Bytes from a row to the next, in both planes.
    pub stride: usize,
}

impl Nv12Picture<'_> {
    /// Whether the planes hold a whole picture.
    fn is_complete(&self) -> bool {
        let (width, height) = (self.width as usize, self.height as usize);
        let needed = |rows: usize| rows.saturating_sub(1) * self.stride + width;
        self.stride >= width && self.luma.len() >= needed(height) && self.chroma.len() >= needed(height / 2)
    }
}

/// Fill a plane of `picture` from `source`, row by row: `copy` is given the
/// row to fill and the bytes it comes from.
fn copy_rows(
    source: &[u8],
    source_stride: usize,
    picture: &mut frame::Video,
    plane: usize,
    copy: impl Fn(&mut [u8], &[u8]),
) {
    let (width, stride) = (picture.width() as usize, picture.stride(plane));
    let rows = picture.height() as usize / if plane == 0 { 1 } else { 2 };
    // Planes that hold a single chroma channel are half as wide.
    let bytes = if plane > 0 && picture.format() != Pixel::NV12 { width / 2 } else { width };
    for (target, row) in picture.data_mut(plane).chunks_mut(stride).zip(source.chunks(source_stride)).take(rows) {
        copy(&mut target[..bytes], &row[..width]);
    }
}

/// Writes the packets an encoder has ready to the output file.
macro_rules! drain {
    ($encoder:expr, $output:expr, $stream:expr, $from:expr, $to:expr, $duration:expr) => {{
        let mut packet = Packet::empty();
        let mut result = Ok(());
        while $encoder.receive_packet(&mut packet).is_ok() {
            packet.set_stream($stream);
            // Encoders do not all say how long a packet lasts; players need
            // it to know the frame rate and the length of the last frame.
            if let Some(duration) = $duration {
                packet.set_duration(duration);
            }
            packet.rescale_ts($from, $to);
            if let Err(error) = packet.write_interleaved(&mut $output) {
                result = Err(error);
                break;
            }
        }
        result
    }};
}

pub(crate) use drain;

pub struct Mp4Encoder {
    path: PathBuf,
    settings: ExportSettings,
    output: ffmpeg::format::context::Output,
    video: encoder::video::Encoder,
    /// The encoder in use.
    encoder: VideoEncoder,
    audio: encoder::audio::Encoder,
    /// Time bases of the encoders and of their streams in the file.
    video_bases: (Rational, Rational),
    audio_bases: (Rational, Rational),
    video_frames: i64,
    audio_samples: i64,
    /// Converts the mix to the rate of the file, when they differ.
    resampler: Option<resampling::Context>,
    /// Audio waiting for a full encoder frame, interleaved stereo at the
    /// rate of the file.
    pending_audio: Vec<f32>,
    /// Frames per audio packet, imposed by the AAC encoder.
    audio_frame_size: usize,
}

// The FFmpeg contexts are only ever used through `&mut self`.
unsafe impl Send for Mp4Encoder {}

impl Mp4Encoder {
    /// Create `path`, whatever its extension, and write the file header.
    pub fn create(path: &Path, settings: &ExportSettings) -> Result<Self, MediaError> {
        probe::init();
        let on_error = MediaError::ffmpeg(path);
        if settings.width == 0
            || settings.height == 0
            || !settings.width.is_multiple_of(2)
            || !settings.height.is_multiple_of(2)
        {
            return Err(MediaError::Encoder(format!("frame size {}x{} must be even", settings.width, settings.height)));
        }
        let mut output = ffmpeg::format::output_as(path, "mp4").map_err(&on_error)?;
        let global_header = output.format().flags().contains(ffmpeg::format::Flags::GLOBAL_HEADER);

        // Video, tagged BT.709 like the pictures it is given.
        let rate = Rational::new(settings.frame_rate.num as i32, settings.frame_rate.den as i32);
        let format = VideoFormat::export(settings.width, settings.height, settings.frame_rate, settings.rate);
        let (used, video) = open_or_fall_back(settings.encoder, &format, global_header)?;
        let video_stream = {
            let mut stream = output.add_stream(video.codec()).map_err(&on_error)?;
            stream.set_parameters(&video);
            stream.set_time_base(rate.invert());
            if used.codec == VideoCodec::Hevc {
                // Apple's players only know HEVC in MP4 under this name.
                // SAFETY: the stream and its parameters belong to `output`, which is alive.
                unsafe { (*(*stream.as_mut_ptr()).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1") };
            }
            stream.index()
        };

        // Audio: AAC, stereo.
        let aac = encoder::find(codec::Id::AAC)
            .ok_or_else(|| MediaError::Encoder("no AAC encoder in this FFmpeg build".to_owned()))?;
        let audio_base = Rational::new(1, settings.audio_rate as i32);
        let mut audio = codec::context::Context::new_with_codec(aac).encoder().audio().map_err(&on_error)?;
        audio.set_rate(settings.audio_rate as i32);
        audio.set_channel_layout(ChannelLayout::STEREO);
        audio.set_format(Sample::F32(SampleType::Planar));
        audio.set_bit_rate(settings.audio_bitrate);
        audio.set_time_base(audio_base);
        if global_header {
            audio.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let audio = audio.open_as(aac).map_err(&on_error)?;
        let audio_stream = {
            let mut stream = output.add_stream(aac).map_err(&on_error)?;
            stream.set_parameters(&audio);
            stream.set_time_base(audio_base);
            stream.index()
        };
        debug_assert_eq!((video_stream, audio_stream), (0, 1));
        let packed = Sample::F32(SampleType::Packed);
        let stereo = ChannelLayout::STEREO;
        let resampler = (settings.audio_rate != EXPORT_AUDIO_RATE)
            .then(|| resampling::Context::get(packed, stereo, EXPORT_AUDIO_RATE, packed, stereo, settings.audio_rate))
            .transpose()
            .map_err(&on_error)?;

        output.write_header().map_err(&on_error)?;
        // The muxer may have changed the stream time bases while writing the header.
        let stream_base =
            |index: usize, fallback: Rational| output.stream(index).map_or(fallback, |stream| stream.time_base());
        let video_bases = (rate.invert(), stream_base(0, rate.invert()));
        let audio_bases = (audio_base, stream_base(1, audio_base));
        let audio_frame_size = (audio.frame_size() as usize).max(1);
        Ok(Self {
            path: path.to_owned(),
            settings: *settings,
            output,
            video,
            encoder: used,
            audio,
            video_bases,
            audio_bases,
            video_frames: 0,
            audio_samples: 0,
            resampler,
            pending_audio: Vec::new(),
            audio_frame_size,
        })
    }

    /// The video encoder in use, which may not be the one asked for.
    pub fn video_encoder(&self) -> VideoEncoder {
        self.encoder
    }

    fn error(&self) -> impl Fn(ffmpeg::Error) -> MediaError + '_ {
        MediaError::ffmpeg(&self.path)
    }

    /// Encode the next video frame.
    pub fn write_video(&mut self, source: &Nv12Picture<'_>) -> Result<(), MediaError> {
        let (width, height) = (self.settings.width, self.settings.height);
        if (source.width, source.height) != (width, height) || !source.is_complete() {
            return Err(MediaError::Encoder(format!("a {width}x{height} picture was expected")));
        }
        let format = self.encoder.pixel_format();
        let mut picture = frame::Video::new(format, width, height);
        copy_rows(source.luma, source.stride, &mut picture, 0, |target, row| target.copy_from_slice(row));
        if format == Pixel::NV12 {
            copy_rows(source.chroma, source.stride, &mut picture, 1, |target, row| target.copy_from_slice(row));
        } else {
            // One channel per plane.
            for channel in 0..2 {
                copy_rows(source.chroma, source.stride, &mut picture, 1 + channel, |target, row| {
                    for (value, pair) in target.iter_mut().zip(row.as_chunks::<2>().0) {
                        *value = pair[channel];
                    }
                });
            }
        }
        picture.set_pts(Some(self.video_frames));
        self.video_frames += 1;
        self.video.send_frame(&picture).map_err(self.error())?;
        drain!(self.video, self.output, 0, self.video_bases.0, self.video_bases.1, Some(1)).map_err(self.error())
    }

    /// Encode audio that follows what was already written: interleaved
    /// stereo floats at [`EXPORT_AUDIO_RATE`].
    pub fn write_audio(&mut self, interleaved: &[f32]) -> Result<(), MediaError> {
        self.convert_audio(interleaved)?;
        self.encode_full_blocks()
    }

    /// Queue audio for the encoder, at the rate of the file.
    fn convert_audio(&mut self, interleaved: &[f32]) -> Result<(), MediaError> {
        let Some(resampler) = &mut self.resampler else {
            self.pending_audio.extend_from_slice(interleaved);
            return Ok(());
        };
        let (frames, _) = interleaved.as_chunks::<2>();
        if frames.is_empty() {
            return Ok(());
        }
        let mut input = frame::Audio::new(Sample::F32(SampleType::Packed), frames.len(), ChannelLayout::STEREO);
        input.set_rate(EXPORT_AUDIO_RATE);
        for (target, [left, right]) in input.plane_mut::<(f32, f32)>(0).iter_mut().zip(frames) {
            *target = (*left, *right);
        }
        let ratio = f64::from(self.settings.audio_rate) / f64::from(EXPORT_AUDIO_RATE);
        let mut output = resampled_frame((frames.len() as f64 * ratio).ceil() as usize + RESAMPLER_SLACK);
        resampler.run(&input, &mut output).map_err(MediaError::ffmpeg(&self.path))?;
        push_frames(&mut self.pending_audio, &output);
        Ok(())
    }

    fn encode_full_blocks(&mut self) -> Result<(), MediaError> {
        while self.pending_audio.len() >= self.audio_frame_size * 2 {
            let rest = self.pending_audio.split_off(self.audio_frame_size * 2);
            let block = std::mem::replace(&mut self.pending_audio, rest);
            self.encode_audio_block(&block)?;
        }
        Ok(())
    }

    /// Encode exactly one encoder frame of interleaved stereo samples.
    fn encode_audio_block(&mut self, block: &[f32]) -> Result<(), MediaError> {
        let frames = block.len() / 2;
        let mut samples = frame::Audio::new(Sample::F32(SampleType::Planar), frames, ChannelLayout::STEREO);
        samples.set_rate(self.settings.audio_rate);
        for channel in 0..2 {
            let plane = samples.plane_mut::<f32>(channel);
            for (target, source) in plane.iter_mut().zip(block.iter().skip(channel).step_by(2)) {
                *target = *source;
            }
        }
        samples.set_pts(Some(self.audio_samples));
        self.audio_samples += frames as i64;
        self.audio.send_frame(&samples).map_err(self.error())?;
        drain!(self.audio, self.output, 1, self.audio_bases.0, self.audio_bases.1, None::<i64>).map_err(self.error())
    }

    /// Flush both encoders and finish the file.
    pub fn finish(mut self) -> Result<(), MediaError> {
        // What the resampler still holds; the bound only guards against a
        // misbehaving build looping forever.
        for _ in 0..64 {
            let Some(resampler) = &mut self.resampler else { break };
            let mut rest = resampled_frame(RESAMPLER_SLACK);
            if resampler.flush(&mut rest).is_err() || rest.samples() == 0 {
                break;
            }
            push_frames(&mut self.pending_audio, &rest);
        }
        self.encode_full_blocks()?;
        if !self.pending_audio.is_empty() {
            // The encoder takes whole frames: complete the last one with silence.
            let mut block = std::mem::take(&mut self.pending_audio);
            block.resize(self.audio_frame_size * 2, 0.0);
            self.encode_audio_block(&block)?;
        }
        self.video.send_eof().map_err(self.error())?;
        drain!(self.video, self.output, 0, self.video_bases.0, self.video_bases.1, Some(1)).map_err(self.error())?;
        self.audio.send_eof().map_err(self.error())?;
        drain!(self.audio, self.output, 1, self.audio_bases.0, self.audio_bases.1, None::<i64>)
            .map_err(self.error())?;
        self.output.write_trailer().map_err(self.error())
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{AudioStreamInfo, Time};

    use super::*;
    use crate::color::{rgba_to_yuv420, ColorMatrix};
    use crate::decode::decode_audio;
    use crate::encoders::{available_encoders, FALLBACK};
    use crate::testutil;
    use crate::video::VideoReader;

    /// The two planes of a picture filled with one colour.
    fn flat([red, green, blue]: [u8; 3]) -> [Vec<u8>; 2] {
        let rgba = [red, green, blue, 255].repeat(320 * 180);
        let [luma, cb, cr] = rgba_to_yuv420(&rgba, 320, 180, ColorMatrix::Bt709).unwrap();
        [luma, cb.into_iter().zip(cr).flat_map(|(cb, cr)| [cb, cr]).collect()]
    }

    fn picture([luma, chroma]: &[Vec<u8>; 2]) -> Nv12Picture<'_> {
        Nv12Picture { width: 320, height: 180, luma, chroma, stride: 320 }
    }

    fn settings() -> ExportSettings {
        ExportSettings {
            width: 320,
            height: 180,
            frame_rate: FrameRate::FPS_25,
            encoder: FALLBACK,
            rate: RateControl::Bitrate(2_000_000),
            audio_bitrate: 128_000,
            audio_rate: 48_000,
        }
    }

    #[test]
    fn an_encoded_file_reads_back_with_the_same_picture_and_sound() {
        let path = testutil::temp_path("encoded.mp4");
        let mut encoder = Mp4Encoder::create(&path, &settings()).unwrap();
        // Two seconds: orange picture, 440 Hz tone at half scale.
        let frame = flat([230, 120, 20]);
        let samples_per_frame = (EXPORT_AUDIO_RATE / 25) as usize;
        for index in 0..50 {
            encoder.write_video(&picture(&frame)).unwrap();
            let audio: Vec<f32> = (0..samples_per_frame)
                .flat_map(|sample| {
                    let time = (index * samples_per_frame + sample) as f32 / EXPORT_AUDIO_RATE as f32;
                    [(time * 440.0 * std::f32::consts::TAU).sin() * 0.5; 2]
                })
                .collect();
            encoder.write_audio(&audio).unwrap();
        }
        encoder.finish().unwrap();

        let info = probe::probe(&path).unwrap();
        let video = info.video.unwrap();
        assert_eq!((video.width, video.height, video.frame_rate), (320, 180, FrameRate::FPS_25));
        assert_eq!(info.audio, vec![AudioStreamInfo { sample_rate: 48_000, channels: 2, index: 1, title: None }]);
        assert!((info.duration.as_secs_f64() - 2.0).abs() < 0.1, "duration {:?}", info.duration);

        let mut reader = VideoReader::open(&path).unwrap();
        let decoded = reader.frame_at(reader.frame_index_at(Time::from_secs(1))).unwrap().unwrap();
        let [r, g, b, _] = decoded.rgba_at(160, 90);
        let expected = [230.0 / 255.0, 120.0 / 255.0, 20.0 / 255.0];
        assert!(
            (r - expected[0]).abs() < 0.04 && (g - expected[1]).abs() < 0.04 && (b - expected[2]).abs() < 0.04,
            "({r}, {g}, {b})"
        );
        // The last frame is there too.
        assert_eq!(reader.frame_at(10_000).unwrap().unwrap().index, 49);
        drop(reader);

        let mut peak = 0.0_f32;
        let mut frames = 0;
        decode_audio(&path, |samples| {
            frames += samples.len() / 2;
            peak = samples.iter().fold(peak, |peak, sample| peak.max(f32::from(*sample).abs() / 32_768.0));
            true
        })
        .unwrap();
        std::fs::remove_file(&path).ok();
        assert!((frames as f64 / 48_000.0 - 2.0).abs() < 0.1, "{frames} audio frames");
        assert!((0.4..0.6).contains(&peak), "peak {peak}");
    }

    #[test]
    fn every_encoder_of_the_machine_writes_a_readable_file() {
        let colours = [[230, 120, 20], [20, 90, 200]];
        for encoder in available_encoders() {
            for rate in [RateControl::Bitrate(2_000_000), RateControl::Quality(encoder.codec.default_quality())] {
                let path = testutil::temp_path(&format!("{}.mp4", encoder.id));
                let settings = ExportSettings { encoder: *encoder, rate, ..settings() };
                let mut writer = Mp4Encoder::create(&path, &settings).unwrap();
                assert_eq!(writer.video_encoder(), *encoder);
                for index in 0..50 {
                    writer.write_video(&picture(&flat(colours[index / 25]))).unwrap();
                    writer.write_audio(&[0.0; 1920 * 2]).unwrap();
                }
                writer.finish().unwrap();

                let info = probe::probe(&path).unwrap();
                assert_eq!(info.video.map(|video| video.frame_rate), Some(FrameRate::FPS_25), "{}", encoder.id);
                assert!((info.duration.as_secs_f64() - 2.0).abs() < 0.1, "{}: {:?}", encoder.id, info.duration);
                let mut reader = VideoReader::open(&path).unwrap();
                for (index, colour) in [(5, colours[0]), (24, colours[0]), (25, colours[1]), (49, colours[1])] {
                    let frame = reader.frame_at(index).unwrap().unwrap();
                    assert_eq!(frame.index, index, "{}", encoder.id);
                    let actual = frame.rgba_at(160, 90);
                    let near = (0..3).all(|i| (actual[i] - f32::from(colour[i]) / 255.0).abs() < 0.05);
                    assert!(near, "{} {rate:?}, frame {index}: {actual:?}", encoder.id);
                }
                drop(reader);
                let bytes = std::fs::read(&path).unwrap();
                std::fs::remove_file(&path).ok();
                let tagged = bytes.windows(4).any(|tag| tag == b"hvc1");
                assert_eq!(tagged, encoder.codec == VideoCodec::Hevc, "{}", encoder.id);
            }
        }
    }

    #[test]
    fn the_sound_is_converted_to_the_sample_rate_of_the_file() {
        let path = testutil::temp_path("cd-rate.mp4");
        let settings = ExportSettings { audio_rate: 44_100, ..settings() };
        let mut encoder = Mp4Encoder::create(&path, &settings).unwrap();
        let frame = flat([0; 3]);
        // Two seconds of 440 Hz, left channel only, in blocks of one frame.
        let tone = |n: usize| (n as f32 / EXPORT_AUDIO_RATE as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.5;
        for index in 0..50 {
            encoder.write_video(&picture(&frame)).unwrap();
            let block: Vec<f32> = (index * 1920..(index + 1) * 1920).flat_map(|n| [tone(n), 0.0]).collect();
            encoder.write_audio(&block).unwrap();
        }
        encoder.finish().unwrap();

        let audio = probe::probe(&path).unwrap().audio;
        let mut decoded = Vec::new();
        decode_audio(&path, |samples| {
            decoded.extend_from_slice(samples);
            true
        })
        .unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(audio[0].sample_rate, 44_100);
        // Same length and same pitch: converted, not merely relabelled.
        let seconds = decoded.len() as f64 / 2.0 / 48_000.0;
        assert!((seconds - 2.0).abs() < 0.1, "{seconds} s");
        let middle = &decoded.as_chunks::<2>().0[24_000..72_000];
        let crossings = middle.windows(2).filter(|pair| pair[0][0] < 0 && pair[1][0] >= 0).count();
        assert!((438..=442).contains(&crossings), "{crossings} Hz");
        let peak = |channel: usize| middle.iter().map(|frame| i32::from(frame[channel]).abs()).max().unwrap();
        assert!(peak(0) > 14_000 && peak(1) < 500, "left {}, right {}", peak(0), peak(1));
    }

    #[test]
    fn odd_sizes_and_wrong_frames_are_rejected() {
        let path = testutil::temp_path("odd.mp4");
        let odd = ExportSettings { width: 321, ..settings() };
        assert!(matches!(Mp4Encoder::create(&path, &odd), Err(MediaError::Encoder(_))));

        let mut encoder = Mp4Encoder::create(&path, &settings()).unwrap();
        let short = [vec![0; 16], vec![0; 16]];
        assert!(matches!(encoder.write_video(&picture(&short)), Err(MediaError::Encoder(_))));
        let black = flat([0; 3]);
        let other_size = Nv12Picture { width: 160, ..picture(&black) };
        assert!(matches!(encoder.write_video(&other_size), Err(MediaError::Encoder(_))));
        drop(encoder);
        std::fs::remove_file(&path).ok();
    }

    /// Windows refuses what is written to a locked file, as it does on a full disk.
    #[cfg(windows)]
    #[test]
    fn a_file_that_cannot_be_written_to_the_end_is_an_error() {
        let path = testutil::temp_path("locked.mp4");
        let mut encoder = Mp4Encoder::create(&path, &settings()).unwrap();
        let lock = std::fs::File::open(&path).unwrap();
        lock.lock().unwrap();
        let frame = flat([90, 20, 200]);
        let written = (0..50).try_for_each(|_| {
            encoder.write_video(&picture(&frame))?;
            encoder.write_audio(&[0.1; 1920 * 2])
        });
        assert!(written.and_then(|()| encoder.finish()).is_err());
        drop(lock);
        std::fs::remove_file(&path).ok();
    }
}
