//! Audio decoding: any file FFmpeg can read, converted to interleaved
//! 16-bit stereo at [`PCM_RATE`].

use std::path::Path;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::sample::{Sample, Type as SampleType};
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{frame, ChannelLayout, Dictionary};

use crate::error::MediaError;
use crate::packets::next_packet;
use crate::pcm::PCM_RATE;
use crate::probe;

/// Extra output room, in samples, for what the resampler buffers internally.
const RESAMPLER_SLACK: usize = 4096;

/// An output frame in the store format with room for `capacity` samples.
fn output_frame(capacity: usize) -> frame::Audio {
    frame::Audio::new(Sample::I16(SampleType::Packed), capacity, ChannelLayout::STEREO)
}

/// How to bring a sound of the given `layout` to stereo. By itself, the
/// resampler plays a single channel 3 dB lower than it is on both sides.
fn mix_options(layout: ChannelLayout) -> Dictionary<'static> {
    let mut options = Dictionary::new();
    if layout.channels() == 1 {
        options.set("rmvol", "1.4142135623730951");
    }
    options
}

/// Largest start offset between streams that is compensated when the picture is
/// not known to last longer. Anything beyond is taken for broken timestamps and
/// ignored.
const MAX_STREAM_OFFSET: f64 = 600.0;

/// How far the timestamps of a file that does not tell its length can be
/// believed, in seconds: the longest recording one can expect.
const LONGEST_FILE: f64 = 24.0 * 3600.0;

/// Start of a stream in seconds, when the container tells.
fn stream_start(stream: &ffmpeg::format::stream::Stream) -> Option<f64> {
    let base = stream.time_base();
    // `i64::MIN` is FFmpeg's "no timestamp".
    (stream.start_time() != i64::MIN && base.denominator() != 0)
        .then(|| stream.start_time() as f64 * f64::from(base.numerator()) / f64::from(base.denominator()))
}

/// Length of a stream in seconds, when the container tells.
fn stream_length(stream: &ffmpeg::format::stream::Stream) -> Option<f64> {
    (stream.duration() > 0).then(|| stream.duration() as f64 * f64::from(stream.time_base()))
}

/// How many frames the audio starts after the picture (negative: before).
/// Captured files often start their sound a little late or early; without
/// compensation it would play that much out of sync with the frames. `picture`
/// is how long the video lasts, in seconds, when the container tells.
pub fn audio_lead(audio_start: Option<f64>, video_start: Option<f64>, picture: Option<f64>) -> i64 {
    let (Some(audio), Some(video)) = (audio_start, video_start) else { return 0 };
    let offset = audio - video;
    if offset.abs() > picture.unwrap_or(0.0).max(MAX_STREAM_OFFSET) {
        return 0;
    }
    (offset * f64::from(PCM_RATE)).round() as i64
}

/// Sound missing for longer than this, in seconds, leaves a silence of the same
/// length. Below, it goes unnoticed next to the picture, and the timestamps of
/// some formats are no more precise.
const MIN_GAP: f64 = 0.04;

/// Seconds of sound that must follow a gap for it to be believed. A damaged
/// timestamp goes wrong for one block of the file, and is then contradicted.
const CONFIRMED_AFTER: f64 = 1.0;

/// Where decoded blocks go; returns `false` to stop decoding.
type Sink<'a> = &'a mut dyn FnMut(&[i16]) -> bool;

/// Sound that seems to come after a gap.
struct Held {
    /// Where it starts and how long it is, in seconds.
    at: f64,
    length: f64,
    frames: Vec<frame::Audio>,
}

/// Seconds of sound in a frame.
fn length_of(frame: &frame::Audio) -> f64 {
    frame.samples() as f64 / f64::from(frame.rate().max(1))
}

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
    time_base: f64,
    /// Timestamp the sound should start at, in seconds.
    origin: Option<f64>,
    /// Seconds of sound decoded since, with the silences that fill the gaps.
    decoded: f64,
    /// How far the timestamps can be believed, in seconds after `origin`.
    longest: f64,
    /// The sound after a gap that is not certain yet.
    held: Option<Held>,
    /// Why the stream was given up, if it was.
    error: Option<ffmpeg::Error>,
}

impl StreamDecoder {
    fn open(
        stream: &ffmpeg::format::stream::Stream,
        (video_start, picture): (Option<f64>, Option<f64>),
        longest: f64,
    ) -> Result<Self, ffmpeg::Error> {
        let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?.decoder();
        // Some codecs drop their first samples: their timestamps follow.
        decoder.set_packet_time_base(stream.time_base());
        let start = stream_start(stream);
        let lead = audio_lead(start, video_start, picture);
        Ok(Self {
            index: stream.index(),
            decoder: decoder.audio()?,
            time_base: f64::from(stream.time_base()),
            // The first sound may come later than the container tells, and it may
            // not tell: it looks for it in the first seconds only.
            origin: start.or(video_start),
            decoded: 0.0,
            longest,
            held: None,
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
        if self.decoder.send_eof().is_ok() && !self.drain(sink) || !self.release(true, sink) {
            return false;
        }
        self.flush_resampler(sink)
    }

    /// Emit what the resampler still holds.
    fn flush_resampler(&mut self, sink: Sink) -> bool {
        // It is at most a few frames: the bound only guards against a
        // misbehaving build looping forever.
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

    /// Emit every frame the decoder has ready.
    fn drain(&mut self, sink: Sink) -> bool {
        let mut decoded = frame::Audio::empty();
        while self.error.is_none() && self.decoder.receive_frame(&mut decoded).is_ok() {
            if !self.place(std::mem::replace(&mut decoded, frame::Audio::empty()), sink) {
                return false;
            }
        }
        true
    }

    /// Emit `next` where it belongs. Silence stands for the sound missing before
    /// it, if any: a packet lost while recording, or damaged. What follows stays
    /// on the picture.
    fn place(&mut self, next: frame::Audio, sink: Sink) -> bool {
        let seconds = next.timestamp().or(next.pts()).map(|timestamp| timestamp as f64 * self.time_base);
        let at = seconds.map(|seconds| seconds - *self.origin.get_or_insert(seconds)).filter(|at| *at < self.longest);
        if let Some(held) = &mut self.held {
            let late = at.map_or(0.0, |at| at - held.at - held.length);
            if late.abs() <= MIN_GAP && held.length < CONFIRMED_AFTER {
                held.length += length_of(&next);
                held.frames.push(next);
                return true;
            }
            // Timestamps that go back tell that there was no gap.
            if !self.release(late >= -MIN_GAP, sink) {
                return false;
            }
        }
        match at.filter(|at| at - self.decoded > MIN_GAP) {
            Some(at) => {
                self.held = Some(Held { at, length: length_of(&next), frames: vec![next] });
                true
            }
            None => self.play(next, sink),
        }
    }

    /// Emit the sound held back, after the silence of the gap if there is one.
    fn release(&mut self, gap: bool, sink: Sink) -> bool {
        let Some(held) = self.held.take() else { return true };
        if gap {
            let missing = ((held.at - self.decoded) * f64::from(PCM_RATE)).round() as usize;
            let skipped = missing.min(self.to_skip / 2);
            self.to_skip -= skipped * 2;
            self.silence += missing - skipped;
            self.decoded = held.at;
        }
        held.frames.into_iter().all(|frame| self.play(frame, sink))
    }

    /// Convert and emit a frame.
    fn play(&mut self, mut decoded: frame::Audio, sink: Sink) -> bool {
        if self.error.is_some() {
            return true;
        }
        self.decoded += length_of(&decoded);
        // Some formats (WAV among them) leave the layout unspecified.
        if decoded.channel_layout().is_empty() {
            decoded.set_channel_layout(ChannelLayout::default(i32::from(decoded.channels())));
        }
        let mut converted = self.convert(&mut decoded);
        if converted.as_ref().is_err_and(|error| *error == ffmpeg::Error::InputChanged) {
            // Television goes from a film in 5.1 to an advert in stereo. The
            // resampler tells: it alone can compare custom channel layouts.
            if !self.flush_resampler(sink) {
                return false;
            }
            self.resampler = None;
            converted = self.convert(&mut decoded);
        }
        match converted {
            Ok(converted) => self.emit(&converted, sink),
            Err(error) => {
                self.error = Some(error);
                true
            }
        }
    }

    fn convert(&mut self, decoded: &mut frame::Audio) -> Result<frame::Audio, ffmpeg::Error> {
        let resampler = match &mut self.resampler {
            Some(resampler) => resampler,
            none => none.insert(resampling::Context::get_with(
                decoded.format(),
                decoded.channel_layout(),
                decoded.rate(),
                Sample::I16(SampleType::Packed),
                ChannelLayout::STEREO,
                PCM_RATE,
                mix_options(decoded.channel_layout()),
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
/// So does sound that is missing further on: silence takes its place.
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
    let video = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Video)
        .find(|stream| !stream.disposition().contains(Disposition::ATTACHED_PIC))
        .map_or((None, None), |stream| (stream_start(&stream), stream_length(&stream)));

    // Broken timestamps are far beyond the end of the file.
    let duration = input.duration() as f64 / f64::from(ffmpeg::ffi::AV_TIME_BASE);
    let longest = if duration > 0.0 { duration + 1.0 } else { LONGEST_FILE };

    let mut failure = None;
    let mut decoders = Vec::new();
    for (position, index) in streams.iter().enumerate() {
        let stream = input.stream(*index).ok_or_else(|| MediaError::NoAudio(path.to_owned()))?;
        match StreamDecoder::open(&stream, video, longest) {
            Ok(decoder) => decoders.push((position, decoder)),
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    let end = loop {
        let packet = match next_packet(&mut input) {
            Ok(Some(packet)) => packet,
            Ok(None) => break None,
            Err(error) => break Some(error),
        };
        let decoder = decoders.iter_mut().find(|(_, decoder)| decoder.index == packet.stream());
        let Some((position, decoder)) = decoder else { continue };
        if !decoder.decode(&packet, &mut |samples| sink(*position, samples)) {
            return Ok(());
        }
    };
    for (position, decoder) in &mut decoders {
        if !decoder.finish(&mut |samples| sink(*position, samples)) {
            return Ok(());
        }
    }
    if let Some(source) = end {
        return Err(MediaError::Cut { path: path.to_owned(), source });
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
        // Both channels carry the mono signal, at its original level.
        assert!(decoded.as_chunks::<2>().0.iter().all(|frame| (i32::from(frame[0]) - i32::from(frame[1])).abs() <= 1));
        let level = peak(&decoded);
        assert!((level - 0.5).abs() < 0.01, "peak was {level}");
    }

    #[test]
    fn a_single_channel_is_as_loud_as_it_is_whatever_its_name() {
        // Some programs mark a mono sound as the left one of a pair.
        let tone = "aevalsrc='0.5*sin(2764*t)':sample_rate=48000:duration=1:channel_layout=FL";
        let Some(path) = testutil::make_coded_video("left.wav", tone, &[]) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();
        let [left, right] = [0, 1].map(|side| peak(&decoded.iter().copied().skip(side).step_by(2).collect::<Vec<_>>()));
        assert!((left - 0.5).abs() < 0.01 && (right - 0.5).abs() < 0.01, "{left} on the left, {right} on the right");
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
        assert_eq!(audio_lead(Some(0.5), Some(0.0), None), 24_000);
        assert_eq!(audio_lead(Some(0.0), Some(0.25), Some(2.0)), -12_000);
        assert_eq!(audio_lead(Some(1.0), Some(1.0), None), 0);
        // Audio only, or unknown starts: nothing to align on.
        assert_eq!(audio_lead(Some(0.5), None, None), 0);
        assert_eq!(audio_lead(None, Some(0.5), None), 0);
        // Absurd timestamps are not trusted.
        assert_eq!(audio_lead(Some(90_000.0), Some(0.0), Some(60.0)), 0);
    }

    #[test]
    fn sound_far_into_a_file_is_in_its_place() {
        // More than ten minutes after the picture; then after a hole, in a file
        // that does not tell its length, such as one left by a crash.
        let picture = "color=black:size=64x64:rate=1:duration=700";
        let late = ["-itsoffset", "650", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=2", "-c:a", "aac"];
        let sound = "sine=sample_rate=48000:samples_per_frame=480:duration=652,aselect='not(between(t,1,649.99))'";
        let files = [
            testutil::make_coded_video("late.mp4", picture, &[&late[..], &["-c:v", "libx264"]].concat()),
            testutil::make_coded_video("hole.mkv", sound, &["-c:a", "aac", "-copyts", "-live", "1"]),
        ];
        for path in files {
            let Some(path) = path else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let (mut frames, mut heard) = (0, None);
            decode_audio(&path, |samples| {
                let loud = samples.iter().position(|sample| sample.unsigned_abs() > 1000).map(|at| frames + at / 2);
                heard = heard.or(loud.filter(|frame| *frame > PCM_RATE as usize * 2));
                frames += samples.len() / 2;
                true
            })
            .unwrap();
            std::fs::remove_file(&path).unwrap();
            let heard = heard.unwrap_or(0) as f64 / f64::from(PCM_RATE);
            assert!((heard - 650.0).abs() < 0.05, "{}: heard at {heard} s", path.display());
        }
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
    fn sound_that_starts_after_what_the_container_looks_at_is_in_its_place() {
        let Some(path) = testutil::make_late_sound("very-late.mkv", 8.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(level(&decoded, 0.0, 7.9) < 0.01, "start level {}", level(&decoded, 0.0, 7.9));
        assert!(level(&decoded, 8.1, 9.5) > 0.05, "tone level {}", level(&decoded, 8.1, 9.5));
    }

    #[test]
    fn a_stream_that_changes_layout_goes_on() {
        let Some(path) = testutil::make_changing_sound("changing.ts") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(decoded.len() / 2 > PCM_RATE as usize * 38 / 10, "{} frames", decoded.len() / 2);
        assert!(level(&decoded, 0.5, 1.5) > 0.05 && level(&decoded, 2.5, 3.5) > 0.05);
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

    #[test]
    fn missing_sound_leaves_a_silence_of_the_same_length() {
        // From 1 to 2.5 s, then again for 200 ms, and for less than anyone hears.
        let holes = "between(t,1,2.499)+between(t,3,3.199)+between(t,4,4.019)";
        let Some(path) = testutil::make_gapped_audio("gaps.mkv", holes) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let decoded = decode_all(&path);
        std::fs::remove_file(&path).unwrap();

        let seconds = decoded.len() as f64 / 2.0 / f64::from(PCM_RATE);
        assert!((seconds - 5.0).abs() < 0.03, "{seconds} s");
        for (from, to) in [(0.0, 0.95), (2.55, 2.95), (3.25, 3.95), (4.05, 4.95)] {
            assert!(level(&decoded, from, to) > 0.2, "sound from {from} to {to}");
        }
        for (from, to) in [(1.05, 2.45), (3.03, 3.17)] {
            assert_eq!(level(&decoded, from, to), 0.0, "silence from {from} to {to}");
        }
    }

    #[test]
    fn compressed_sound_without_gaps_is_left_alone() {
        // Frames are dropped at the start of an AAC stream: that is no gap.
        for name in ["whole.mp4", "whole.mkv", "whole.ts"] {
            let Some(path) = testutil::make_test_video(name, 4.0) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let decoded = decode_all(&path);
            std::fs::remove_file(&path).unwrap();
            // The tone never stops, but where it starts and ends.
            let blocks = (1..38).map(|tenth| f64::from(tenth) / 10.0);
            assert!(blocks.into_iter().all(|from| level(&decoded, from, from + 0.01) > 0.05), "{name}");
        }
    }

    #[test]
    fn a_damaged_timestamp_is_not_a_gap() {
        let Some(path) = testutil::make_gapped_audio("damaged.ts", "between(t,9,9)") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let whole = decode_all(&path);
        let mut bytes = std::fs::read(&path).unwrap();
        // The header of a block of sound, and its timestamp in 1/90000 s.
        let timestamp = |header: &[u8]| {
            let part = |at: usize, shift: u32| u64::from(header[at] >> 1) << shift;
            (part(9, 30) & (7 << 30))
                | u64::from(header[10]) << 22
                | part(11, 15)
                | u64::from(header[12]) << 7
                | part(13, 0)
        };
        let block = (0..bytes.len() - 14)
            .find(|at| bytes[*at..*at + 4] == [0, 0, 1, 0xC0] && (270_000..390_000).contains(&timestamp(&bytes[*at..])))
            .unwrap();
        // A single bit, a second and a half later.
        assert_eq!(bytes[block + 11] & 8, 0);
        bytes[block + 11] |= 8;
        std::fs::write(&path, bytes).unwrap();
        let damaged = decode_all(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(whole.len() > 4 * PCM_RATE as usize * 2);
        assert!(damaged == whole, "{} samples instead of {}", damaged.len(), whole.len());
    }
}
