//! Media inspection: duration and stream properties of a file.

use std::path::Path;
use std::ptr;
use std::sync::Once;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::context::Input;
use ffmpeg_next::format::stream::Disposition;
use ffmpeg_next::media::Type;
use ffmpeg_next::Rational;
use vegars_core::{AudioStreamInfo, FrameRate, Time, VideoStreamInfo, TICKS_PER_SECOND};

use crate::error::MediaError;
use crate::packets::next_packet;
use crate::video::{is_image_path, VideoReader};

/// What a media file contains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaInfo {
    pub duration: Time,
    pub video: Option<VideoStreamInfo>,
    /// Every audio stream that can be decoded, in file order.
    pub audio: Vec<AudioStreamInfo>,
    /// Index of the main audio stream: the one a player would pick.
    pub main_audio: Option<usize>,
}

/// The name of an audio stream worth showing, from its metadata. MP4 files
/// name streams in their "handler", which most software fills with its own
/// name rather than the stream's.
fn stream_title(title: Option<&str>, handler: Option<&str>) -> Option<String> {
    let meaningful = |name: &&str| {
        let lower = name.to_lowercase();
        !name.is_empty() && !lower.contains("handler") && !lower.contains("core media")
    };
    let title = title.map(str::trim).filter(|title| !title.is_empty());
    title.or(handler.map(str::trim).filter(meaningful)).map(str::to_owned)
}

/// Initialise FFmpeg once per process.
pub fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Registration cannot fail in practice; a failure would surface as an
        // error on the first file opened.
        let _ = ffmpeg::init();
        ffmpeg::log::set_level(ffmpeg::log::Level::Error);
    });
}

/// Open a file with FFmpeg, which only takes a name in Unicode. Windows allows
/// others, such as one cut in the middle of an emoji.
pub(crate) fn open(path: &Path) -> Result<Input, MediaError> {
    let name = path.to_str().ok_or_else(|| MediaError::Name(path.to_owned()))?;
    ffmpeg::format::input(name).map_err(MediaError::ffmpeg(path))
}

/// Convert a duration expressed in `1 / time_base_den` seconds to exact ticks.
fn to_ticks(value: i64, time_base_num: i64, time_base_den: i64) -> Time {
    let ticks = i128::from(value) * i128::from(time_base_num) * i128::from(TICKS_PER_SECOND);
    Time::from_ticks((ticks / i128::from(time_base_den.max(1))) as i64)
}

/// How far above its average the rate of a video that lacks frames can be.
const MOST_MISSING: f64 = 1.9;

/// The rate a video was shot at. Frames that are missing lower its average, but
/// what else a file tells can be its clock, or twice the rate for its fields.
fn usual_rate(average: Rational, finest: Rational) -> Option<Rational> {
    let known = |rate: &Rational| rate.numerator() > 0 && rate.denominator() > 0;
    let (Some(average), Some(finest)) = (Some(average).filter(known), Some(finest).filter(known)) else {
        return [average, finest].into_iter().find(known);
    };
    // A video that lacks half of its frames is less likely than a clock.
    let ratio = f64::from(finest) / f64::from(average);
    let plausible = (1.0..MOST_MISSING).contains(&ratio) && f64::from(finest) <= 120.0;
    Some(if plausible { finest } else { average })
}

/// How wide then how high the pixels of a stream are shown.
fn pixel_shape(path: &Path, stream: &ffmpeg::format::stream::Stream) -> [u32; 2] {
    // SAFETY: the stream is valid, and the function takes null for the rest.
    let ratio = unsafe {
        ffmpeg::ffi::av_guess_sample_aspect_ratio(ptr::null_mut(), stream.as_ptr().cast_mut(), ptr::null_mut())
    };
    let aspect = f64::from(ratio.num) / f64::from(ratio.den);
    // Resizing often leaves a trace of its rounding, such as 1216 by 1215.
    let square = (aspect - 1.0).abs() < 0.01;
    // Photos give their resolution there, which programs that show them ignore.
    if square || !(0.25..=4.0).contains(&aspect) || is_image_path(path) {
        return [1, 1];
    }
    [ratio.num.unsigned_abs(), ratio.den.unsigned_abs()]
}

/// Quarter turns clockwise the pictures of `path` ask for.
fn turns(path: &Path) -> u8 {
    let Ok(mut reader) = VideoReader::open(path) else { return 0 };
    if reader.is_still() {
        // Photos tell with their picture. One that cannot be read will be told later.
        let _ = reader.frame_at(0);
    }
    reader.turns()
}

/// How long a file says it lasts, if it does.
fn told_length(input: &Input) -> Option<Time> {
    // SAFETY: the context is valid as long as `input` is.
    let method = unsafe { (*input.as_ptr()).duration_estimation_method };
    // A guess from the size of the file and the pace of its beginning, which is
    // only right for DV tapes: all their pictures have the same size.
    let guessed = method == ffmpeg::ffi::AVDurationEstimationMethod::AVFMT_DURATION_FROM_BITRATE;
    if guessed && input.format().name() != "dv" {
        return None;
    }
    // The container duration is in microseconds; fall back to the longest stream.
    let container = input.duration();
    if container > 0 {
        return Some(to_ticks(container, 1, i64::from(ffmpeg::ffi::AV_TIME_BASE)));
    }
    let lengths = input.streams().filter(|stream| stream.duration() > 0).map(|stream| {
        let base = stream.time_base();
        to_ticks(stream.duration(), i64::from(base.numerator()), i64::from(base.denominator()))
    });
    lengths.max()
}

/// Whether a file, just opened, holds a single picture: one packet at most in
/// each stream. Some photos have several, such as one for their opacity.
fn is_single_picture(input: &mut Input) -> bool {
    let mut seen = Vec::new();
    while let Ok(packet) = next_packet(input) {
        match packet.map(|packet| packet.stream()) {
            Some(stream) if !seen.contains(&stream) => seen.push(stream),
            Some(_) => return false,
            None => return !seen.is_empty(),
        }
    }
    false
}

/// How much of each end of a Matroska file is read to know its length. The
/// clusters it is made of take a few megabytes at most.
const ENDS: u64 = 32 << 20;

/// How long a file that does not tell it lasts, from its packets. It is a
/// recording left by a crash or made by a browser, or a raw sound.
fn read_length(path: &Path) -> Result<Time, MediaError> {
    let mut input = open(path)?;
    if input.format().name().contains("matroska") {
        if let Some(length) = read_ends(path, ENDS) {
            return Ok(length);
        }
    }
    let span = time_span(&mut input).map_err(|source| MediaError::Cut { path: path.to_owned(), source });
    span.map(|(length, _)| length)
}

/// The length of a Matroska file from `part` bytes at each of its ends. The
/// recording of an evening is tens of gigabytes, which would be read again each
/// time its project is opened. `None` when the last part tells nothing.
fn read_ends(path: &Path, part: u64) -> Option<Time> {
    let size = std::fs::metadata(path).ok()?.len();
    let last = size.checked_sub(part).filter(|last| *last > part)?;
    // FFmpeg finds its way again after the hole, as in a damaged file.
    let piece = |from: u64, to: u64| format!("subfile,,start,{from},end,{to},,:{}", path.display());
    let mut input = ffmpeg::format::input(&format!("concat:{}|{}", piece(0, part), piece(last, size))).ok()?;
    let (length, furthest) = time_span(&mut input).ok()?;
    (furthest >= part as isize).then_some(length)
}

/// The time from the first packet of a file to the end of the last one, and
/// where the furthest one is in the file.
fn time_span(input: &mut Input) -> Result<(Time, isize), ffmpeg::Error> {
    let bases: Vec<Rational> = input.streams().map(|stream| stream.time_base()).collect();
    let (mut first, mut last, mut furthest) = (None, Time::ZERO, 0);
    while let Some(packet) = next_packet(input)? {
        let Some(base) = bases.get(packet.stream()) else { continue };
        let time = |value: i64| to_ticks(value, i64::from(base.numerator()), i64::from(base.denominator()));
        // Those of a raw video have no time: they follow each other.
        let start = packet.pts().or(packet.dts()).map_or(last, time);
        first = Some(first.map_or(start, |first: Time| first.min(start)));
        last = last.max(start + time(packet.duration()));
        furthest = furthest.max(packet.position());
    }
    Ok((last - first.unwrap_or(last), furthest))
}

/// Read the duration and the properties of the main video stream and of
/// every audio stream.
pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    init();
    let mut input = open(path)?;

    // An embedded cover picture is reported as a video stream: ignore it.
    let video = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Video)
        .filter(|stream| !stream.disposition().contains(Disposition::ATTACHED_PIC))
        .find_map(|stream| {
            let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters()).ok()?;
            let video = decoder.decoder().video().ok()?;
            let rate = usual_rate(stream.avg_frame_rate(), stream.rate())?;
            let rate = FrameRate::new(rate.numerator() as u32, rate.denominator() as u32);
            Some(VideoStreamInfo::new(video.width(), video.height(), rate).with_pixel_shape(pixel_shape(path, &stream)))
        });
    let video = video.map(|video| video.turned(turns(path)));

    let audio: Vec<AudioStreamInfo> = input
        .streams()
        .filter(|stream| stream.parameters().medium() == Type::Audio)
        .filter_map(|stream| {
            let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters()).ok()?;
            let audio = decoder.decoder().audio().ok()?;
            let metadata = stream.metadata();
            // Old recorders write names in the encoding of their system.
            let name = |key: &str| metadata.get(key).map(|name| String::from_utf8_lossy(name.as_bytes()).into_owned());
            (audio.rate() > 0).then(|| AudioStreamInfo {
                sample_rate: audio.rate(),
                channels: audio.channels(),
                index: stream.index(),
                title: stream_title(name("title").as_deref(), name("handler_name").as_deref()),
            })
        })
        .collect();
    let best = input.streams().best(Type::Audio).map(|stream| stream.index());
    let main_audio = best
        .filter(|best| audio.iter().any(|stream| stream.index == *best))
        .or(audio.first().map(|stream| stream.index));

    if video.is_none() && audio.is_empty() {
        return Err(MediaError::NoStreams(path.to_owned()));
    }

    let told = told_length(&input);
    // A picture without sound is a photo in any format, such as GIF, unless
    // the file wants it to stay.
    let brief = told.is_none_or(|length| length < Time::from_secs(1));
    if is_image_path(path) || audio.is_empty() && brief && is_single_picture(&mut input) {
        // A still image is a one-frame video to FFmpeg: it lasts as long as
        // the event showing it.
        return Ok(MediaInfo { duration: Time::ZERO, video, audio: Vec::new(), main_audio: None });
    }
    let duration = told.map_or_else(|| read_length(path), Ok)?;
    Ok(MediaInfo { duration, video, audio, main_audio })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn durations_convert_exactly() {
        assert_eq!(to_ticks(2_500_000, 1, 1_000_000), Time::from_millis(2500));
        assert_eq!(to_ticks(48_000, 1, 48_000), Time::from_secs(1));
        assert_eq!(to_ticks(1001, 1, 30_000), Time::from_frames(1, FrameRate::NTSC_29_97));
    }

    #[test]
    fn probes_a_wav_file() {
        let path = testutil::temp_path("probe.wav");
        testutil::write_wav(&path, 44_100, 2, &testutil::sine(44_100, 2, 1.5, 440.0));

        let info = probe(&path);
        std::fs::remove_file(&path).unwrap();

        let info = info.unwrap();
        assert_eq!(info.audio, vec![AudioStreamInfo { sample_rate: 44_100, channels: 2, index: 0, title: None }]);
        assert_eq!((info.video, info.main_audio), (None, Some(0)));
        assert_eq!(info.duration, Time::from_millis(1500));
    }

    #[test]
    fn the_size_of_a_video_is_the_one_it_is_shown_at() {
        for (shape, size, expected) in [
            ("4/3", "1440x1080", (1920, 1080, [4, 3])),
            ("16/15", "720x576", (768, 576, [16, 15])),
            ("1/1", "64x36", (64, 36, [1, 1])),
            ("1216/1215", "1920x1080", (1920, 1080, [1, 1])),
        ] {
            let Some(path) = testutil::make_shaped_video(size, shape) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let video = probe(&path).unwrap().video.unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!((video.width, video.height, video.pixel_shape), expected);
        }
    }

    #[test]
    fn probes_a_video_file_made_by_ffmpeg() {
        let Some(path) = testutil::make_test_video("probe.mp4", 2.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };

        let info = probe(&path);
        std::fs::remove_file(&path).unwrap();

        let info = info.unwrap();
        let video = info.video.unwrap();
        assert_eq!((video.width, video.height, video.frame_rate), (320, 180, FrameRate::FPS_25));
        // "SoundHandler", what FFmpeg calls every MP4 sound, is not a title.
        assert_eq!(info.audio, vec![AudioStreamInfo { sample_rate: 48_000, channels: 2, index: 1, title: None }]);
        assert_eq!(info.main_audio, Some(1));
        let seconds = info.duration.as_secs_f64();
        assert!((seconds - 2.0).abs() < 0.1, "duration was {seconds}");
    }

    #[test]
    fn every_audio_stream_is_listed_with_its_name() {
        for name in ["obs.mkv", "obs.mp4", "obs.mov"] {
            let Some(path) = testutil::make_multitrack_video(name) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let info = probe(&path);
            std::fs::remove_file(&path).unwrap();

            let streams: Vec<(usize, u32, u16, Option<String>)> =
                info.unwrap().audio.into_iter().map(|s| (s.index, s.sample_rate, s.channels, s.title)).collect();
            let expected = [
                (1, 48_000, 2, Some("Jeu".to_owned())),
                (2, 44_100, 1, Some("Micro".to_owned())),
                (3, 48_000, 2, None),
            ];
            assert_eq!(streams, expected, "{name}");
        }
    }

    #[test]
    fn names_that_are_not_unicode_can_still_be_saved() {
        // As QuickTime wrote them on a French Mac: "é" is the byte 8E.
        let Some(path) = testutil::make_multitrack_video("old.mov") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut bytes = std::fs::read(&path).unwrap();
        for at in 0..bytes.len() - 3 {
            if bytes[at..].starts_with(b"Jeu") {
                bytes[at + 1] = 0x8E;
            }
        }
        std::fs::write(&path, bytes).unwrap();
        let info = probe(&path);
        std::fs::remove_file(&path).unwrap();
        let title = info.unwrap().audio[0].title.clone().unwrap();
        assert_eq!(title, "J\u{FFFD}u");
    }

    #[test]
    fn software_names_are_not_stream_titles() {
        let title = |title, handler| stream_title(title, handler);
        assert_eq!(title(Some("Micro"), Some("SoundHandler")), Some("Micro".to_owned()));
        assert_eq!(title(None, Some(" Discord ")), Some("Discord".to_owned()));
        for generic in ["SoundHandler", "OBS Audio Handler", "Core Media Audio", "GPAC ISO Audio Handler", "", "  "] {
            assert_eq!(title(None, Some(generic)), None, "{generic}");
        }
        assert_eq!(title(Some("  "), None), None);
    }

    #[test]
    fn still_images_have_a_picture_and_no_duration() {
        let Some(path) = testutil::make_test_image("probe.png", "green") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };

        let info = probe(&path);
        std::fs::remove_file(&path).unwrap();

        let info = info.unwrap();
        let video = info.video.unwrap();
        assert_eq!((video.width, video.height), (64, 48));
        assert_eq!((info.duration, info.audio, info.main_audio), (Time::ZERO, vec![], None));
    }

    #[test]
    fn a_file_that_does_not_tell_its_length_is_read() {
        // A recording left by a crash, or made by a browser; then a sound whose
        // first half, silent, is lighter than the other.
        let picture = "testsrc=size=160x90:rate=25:duration=12";
        let sound = "aevalsrc='if(lt(t,6),0.0001,0.5)*sin(2764*t)':s=48000:d=12";
        let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-live", "1"];
        let files = [
            testutil::make_coded_video("crashed.mkv", picture, &coding),
            testutil::make_coded_video("raw.mp3", sound, &["-c:a", "libmp3lame", "-q:a", "4", "-write_xing", "0"]),
        ];
        for path in files {
            let Some(path) = path else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let info = probe(&path);
            std::fs::remove_file(&path).unwrap();
            let seconds = info.unwrap().duration.as_secs_f64();
            assert!((seconds - 12.0).abs() < 0.1, "{}: {seconds} s", path.display());
        }
    }

    #[test]
    fn the_ends_of_a_long_recording_tell_its_length() {
        init();
        let source = "testsrc=size=320x180:rate=25:duration=12,noise=alls=80:allf=t";
        let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-g", "25", "-live", "1"];
        let Some(path) = testutil::make_coded_video("long.mkv", source, &coding) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        let part = bytes.len() as u64 / 5;
        let whole = read_ends(&path, part).unwrap().as_secs_f64();
        // What is written after a power cut can be blank: only a full reading tells.
        std::fs::write(&path, [bytes.as_slice(), &vec![0; bytes.len()]].concat()).unwrap();
        let (blank, read) = (read_ends(&path, part), probe(&path).unwrap().duration.as_secs_f64());
        std::fs::remove_file(&path).unwrap();
        assert!((whole - 12.0).abs() < 0.1 && (read - 12.0).abs() < 0.1, "{whole} s, {read} s");
        assert_eq!(blank, None);
    }

    #[test]
    fn a_single_picture_is_a_photo_in_any_format() {
        for name in ["logo.gif", "scan.tif"] {
            let Some(path) = testutil::make_test_image(name, "green") else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let info = probe(&path);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(info.unwrap().duration, Time::ZERO, "{name}");
        }
        // With its opacity, in a stream of its own. Not every FFmpeg makes them.
        let source =
            "color=red@0.5:size=64x48,format=yuva420p,split[a][b];[a]format=yuv420p[out0];[b]alphaextract[out1]";
        let coding = ["-map", "0", "-frames:v", "1", "-c:v", "libaom-av1", "-cpu-used", "8"];
        if let Some(path) = testutil::make_coded_video("logo.avif", source, &coding) {
            let info = probe(&path);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(info.unwrap().duration, Time::ZERO, "with opacity");
        }
        // Moving, or held as long as the file says.
        for (source, seconds) in [("testsrc=rate=10:duration=0.5", 0.5), ("testsrc=rate=1/4:duration=4", 4.0)] {
            let path = testutil::make_coded_video("moving.gif", source, &[]).unwrap();
            let info = probe(&path);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(info.unwrap().duration.as_secs_f64(), seconds);
        }
    }

    #[test]
    fn missing_and_invalid_files_are_errors() {
        assert!(matches!(probe(Path::new("Z:/does/not/exist.mp4")), Err(MediaError::Ffmpeg { .. })));

        let path = testutil::temp_path("not-media.wav");
        std::fs::write(&path, b"this is not a media file at all").unwrap();
        let result = probe(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
    }

    #[cfg(windows)]
    #[test]
    fn names_that_ffmpeg_cannot_take_are_errors() {
        use std::os::windows::ffi::OsStringExt;
        // Half of an emoji, as programs that cut long names leave.
        let name = std::ffi::OsString::from_wide(&[0x76, 0x6C, 0x6F, 0x67, 0xD83C]);
        let path = Path::new(&name).with_extension("mp4");
        assert!(matches!(probe(&path), Err(MediaError::Name(_))));
        assert!(matches!(VideoReader::open(&path), Err(MediaError::Name(_))));
    }

    #[test]
    fn the_rate_is_the_one_the_video_was_shot_at() {
        let rate = |average: (i32, i32), finest: (i32, i32)| {
            usual_rate(Rational::new(average.0, average.1), Rational::new(finest.0, finest.1))
                .map(|rate| (rate.numerator(), rate.denominator()))
        };
        // Holes, a phone whose clock is all it tells, fields, and usual files.
        assert_eq!(rate((120, 7), (30, 1)), Some((30, 1)));
        assert_eq!(rate((2953, 100), (90_000, 1)), Some((2953, 100)));
        assert_eq!(rate((25, 1), (50, 1)), Some((25, 1)));
        // The clock of a phone, and fields with a few frames missing.
        assert_eq!(rate((2953, 100), (120, 1)), Some((2953, 100)));
        assert_eq!(rate((2470, 100), (50, 1)), Some((2470, 100)));
        assert_eq!(rate((30_000, 1001), (30_000, 1001)), Some((30_000, 1001)));
        assert_eq!([rate((0, 1), (24, 1)), rate((0, 1), (0, 1))], [Some((24, 1)), None]);
    }
}
