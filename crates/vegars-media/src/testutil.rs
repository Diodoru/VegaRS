//! Helpers for the tests of this crate: synthetic media files.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// A unique path in the temporary directory.
pub fn temp_path(name: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("vegars-media-{}-{unique}-{name}", std::process::id()))
}

/// Interleaved 16-bit sine wave at half scale.
pub fn sine(sample_rate: u32, channels: u16, seconds: f64, frequency: f64) -> Vec<i16> {
    let frames = (f64::from(sample_rate) * seconds).round() as usize;
    let mut samples = Vec::with_capacity(frames * usize::from(channels));
    for frame in 0..frames {
        let phase = frame as f64 * frequency * std::f64::consts::TAU / f64::from(sample_rate);
        let value = (phase.sin() * 16_384.0).round() as i16;
        samples.extend(std::iter::repeat_n(value, usize::from(channels)));
    }
    samples
}

/// Write interleaved 16-bit PCM samples as a WAV file.
pub fn write_wav(path: &Path, sample_rate: u32, channels: u16, samples: &[i16]) {
    let data_len = (samples.len() * 2) as u32;
    let block_align = channels * 2;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).expect("temporary directory is writable");
}

/// Path of the `ffmpeg` executable, if one can be found.
fn ffmpeg_executable() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let from_dir = std::env::var_os("FFMPEG_DIR").map(|dir| PathBuf::from(dir).join("bin").join(name));
    let from_path = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).map(|dir| dir.join(name)).collect::<Vec<_>>())
        .unwrap_or_default();
    from_dir.into_iter().chain(from_path).find(|candidate| candidate.is_file())
}

/// Run the `ffmpeg` executable to produce `name` in the temporary directory.
fn run_ffmpeg(name: &str, arguments: &[&str]) -> Option<PathBuf> {
    let path = temp_path(name);
    let status = Command::new(ffmpeg_executable()?)
        .args(["-loglevel", "error", "-y"])
        .args(arguments)
        .arg(&path)
        .status()
        .ok()?;
    status.success().then_some(path)
}

/// Ten seconds of video whose sound, a tone, only starts after `delay`.
pub fn make_late_sound(name: &str, delay: f64) -> Option<PathBuf> {
    let (picture, tone) = ("testsrc=size=160x90:rate=25:duration=10", "sine=frequency=440:sample_rate=48000");
    let (delay, length) = (format!("{delay}"), format!("{}", 10.0 - delay));
    let sound = ["-itsoffset", &delay, "-f", "lavfi", "-t", &length, "-i", tone, "-af", "volume=4", "-ac", "2"];
    let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-c:a", "mp2"];
    run_ffmpeg(name, &[&["-f", "lavfi", "-i", picture], sound.as_slice(), &coding].concat())
}

/// Two seconds of tone in 5.1, then two in stereo, one after the other as
/// television sends them.
pub fn make_changing_sound(name: &str) -> Option<PathBuf> {
    let part = |name: String, layout: &str| {
        let tone = "sine=frequency=440:sample_rate=48000:duration=2";
        let mix = format!("volume=8,aformat=channel_layouts={layout}");
        run_ffmpeg(&name, &["-f", "lavfi", "-i", tone, "-af", &mix, "-c:a", "ac3", "-f", "mpegts"])
    };
    let parts = [part(format!("a-{name}"), "5.1")?, part(format!("b-{name}"), "stereo")?];
    let path = temp_path(name);
    let bytes: Vec<u8> = parts.iter().flat_map(|part| std::fs::read(part).unwrap_or_default()).collect();
    parts.iter().for_each(|part| drop(std::fs::remove_file(part)));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// Integrated loudness of a file according to the `ffmpeg` executable, in LUFS.
pub fn loudness_of(path: &Path) -> Option<f32> {
    let output = Command::new(ffmpeg_executable()?)
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(path)
        .args(["-af", "ebur128", "-f", "null", "-"])
        .output()
        .ok()?;
    // The summary comes last: "I:         -23.0 LUFS".
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    log.rsplit_once("I:")?.1.split_whitespace().next()?.parse().ok()
}

/// A 64x48 still image filled with `color` (an FFmpeg colour name or `0xRRGGBB`).
pub fn make_test_image(name: &str, color: &str) -> Option<PathBuf> {
    let source = format!("color=c={color}:size=64x48");
    run_ffmpeg(name, &["-f", "lavfi", "-i", &source, "-frames:v", "1"])
}

/// Two seconds of video with three sounds, as OBS records them: 440 Hz
/// titled "Jeu", 880 Hz mono at 44.1 kHz titled "Micro" and 220 Hz untitled.
pub fn make_multitrack_video(name: &str) -> Option<PathBuf> {
    let tone = |frequency: u32, rate: u32| format!("sine=frequency={frequency}:sample_rate={rate}:duration=2");
    let (game, voice, music) = (tone(440, 48_000), tone(880, 44_100), tone(220, 48_000));
    let inputs = ["testsrc=size=160x90:rate=25:duration=2", &game, &voice, &music];
    let mut arguments: Vec<&str> = inputs.iter().flat_map(|input| ["-f", "lavfi", "-i", input]).collect();
    arguments.extend(["-map", "0", "-map", "1", "-map", "2", "-map", "3"]);
    arguments.extend(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-c:a", "aac"]);
    arguments.extend(["-ac:a:0", "2", "-ac:a:1", "1", "-ac:a:2", "2"]);
    // MP4 and MOV keep the name of a stream in its handler.
    arguments.extend(["-metadata:s:a:0", "title=Jeu", "-metadata:s:a:0", "handler_name=Jeu"]);
    arguments.extend(["-metadata:s:a:1", "title=Micro", "-metadata:s:a:1", "handler_name=Micro"]);
    run_ffmpeg(name, &arguments)
}

/// One second of 160x90 H.264 video filled with `color`, tagged BT.709.
pub fn make_color_video(name: &str, color: &str) -> Option<PathBuf> {
    let source = format!("color=c={color}:size=160x90:rate=25");
    run_ffmpeg(
        name,
        &[
            "-f",
            "lavfi",
            "-i",
            &source,
            "-t",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-vf",
            "scale=out_color_matrix=bt709:out_range=tv",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ],
    )
}

/// Four seconds of moving 1280x720 video at 30000/1001 frames per second, with
/// a few frames missing in the middle and a first timestamp that is not zero.
pub fn make_uneven_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc2=size=1280x720:rate=30000/1001:duration=4";
    let holes = "select='not(between(n,50,54))',setpts=PTS+0.7/TB";
    let arguments = ["-f", "lavfi", "-i", source, "-vf", holes, "-fps_mode", "passthrough"];
    let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16"];
    run_ffmpeg(name, &[arguments.as_slice(), &coding].concat())
}

/// A second of video, or a photo, whose four corners differ, to be shown turned
/// by `degrees` anticlockwise; and what the `ffmpeg` executable shows of it.
pub fn make_turned_video(degrees: i32) -> Option<(PathBuf, PathBuf)> {
    let corners = "color=red:size=160x90:rate=25:duration=1[a];color=lime:size=80x45:rate=25[b];\
                   color=blue:size=80x45:rate=25[c];[a][b]overlay=80:0:shortest=1[d];[d][c]overlay=0:45:shortest=1";
    let flat = run_ffmpeg("flat.mp4", &["-filter_complex", corners, "-pix_fmt", "yuv420p", "-c:v", "libx264"])?;
    let input = flat.to_str()?;
    let turned = run_ffmpeg("turned.mp4", &["-display_rotation", &degrees.to_string(), "-i", input, "-c", "copy"]);
    let _ = std::fs::remove_file(&flat);
    let turned = turned?;
    let shown = run_ffmpeg("shown.png", &["-i", turned.to_str()?, "-frames:v", "1"])?;
    Some((turned, shown))
}

/// Give a JPEG file the EXIF orientation `value`, from 1 to 8.
pub fn set_exif_orientation(path: &Path, value: u8) {
    let mut bytes = std::fs::read(path).expect("the image was just made");
    let mut segment = vec![0xFF, 0xE1, 0, 34];
    segment.extend(b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0");
    segment.extend([value, 0, 0, 0, 0, 0, 0]);
    bytes.splice(2..2, segment);
    std::fs::write(path, bytes).expect("temporary directory is writable");
}

/// Two seconds of red, a hole of three seconds, two seconds of blue. With
/// `uneven`, frames also come at irregular times.
pub fn make_held_video(name: &str, uneven: bool) -> Option<PathBuf> {
    let source =
        "color=red:size=160x90:rate=30:duration=2[r];color=blue:size=160x90:rate=30:duration=2[b];[r][b]concat";
    let shake = if uneven { "+0.011*mod(N\\,3)" } else { "" };
    let times = format!("{source},settb=1/90000,setpts='(N/30+gte(N\\,60)*3{shake})/TB'");
    let arguments = ["-filter_complex", &times, "-fps_mode", "passthrough", "-enc_time_base", "1:90000"];
    run_ffmpeg(name, &[arguments.as_slice(), &["-pix_fmt", "yuv420p", "-c:v", "libx264"]].concat())
}

/// A second of red video in 600x420, cut out without encoding it again of one
/// whose 40 columns on the left and 60 lines at the top are green.
pub fn make_cropped_video(name: &str) -> Option<PathBuf> {
    let source = "color=0x00FF00:size=640x480:rate=25:duration=1,drawbox=x=40:y=60:w=600:h=420:color=red:t=fill";
    let crop = "h264_metadata=crop_left=40:crop_top=60";
    let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-crf", "5", "-bsf:v", crop];
    run_ffmpeg(name, &[&["-f", "lavfi", "-i", source], coding.as_slice()].concat())
}

/// Two frames of a video whose pixels have the given shape.
pub fn make_shaped_video(size: &str, shape: &str) -> Option<PathBuf> {
    let source = format!("testsrc=size={size}:rate=25:duration=0.08,setsar={shape}");
    let name = format!("shaped-{size}.mp4");
    run_ffmpeg(&name, &["-f", "lavfi", "-i", &source, "-pix_fmt", "yuv420p", "-c:v", "libx264"])
}

/// Eight seconds of video with a single key frame, as recorders can write it.
pub fn make_long_group_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc=size=320x180:rate=25:duration=8";
    let coding = ["-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "1000", "-keyint_min", "1000", "-sc_threshold", "0"];
    run_ffmpeg(name, &[&["-f", "lavfi", "-i", source], coding.as_slice()].concat())
}

/// Four seconds of video with a key frame every second.
pub fn make_keyed_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc=size=320x180:rate=25:duration=4";
    run_ffmpeg(name, &["-f", "lavfi", "-i", source, "-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "25"])
}

/// Four seconds of noise, whose frames are too heavy for many of them to be
/// read at once.
pub fn make_heavy_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc=size=640x360:rate=25:duration=4,noise=alls=80:allf=t";
    run_ffmpeg(name, &["-f", "lavfi", "-i", source, "-pix_fmt", "yuv420p", "-c:v", "libx264", "-crf", "10"])
}

/// Four seconds of H.264 video in 4:4:4 with a key frame every second.
pub fn make_long_full_chroma_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc=size=320x180:rate=25:duration=4";
    run_ffmpeg(name, &["-f", "lavfi", "-i", source, "-pix_fmt", "yuv444p", "-c:v", "libx264", "-g", "25"])
}

/// One second of H.264 video in 4:4:4, which GPUs do not decode.
pub fn make_full_chroma_video(name: &str) -> Option<PathBuf> {
    let source = "testsrc=size=320x180:rate=25:duration=1";
    run_ffmpeg(name, &["-f", "lavfi", "-i", source, "-pix_fmt", "yuv444p", "-c:v", "libx264"])
}

/// A two-second Matroska file whose sound starts `audio_delay` seconds after
/// its picture (before it when negative). The sound is one second of tone
/// followed by silence, in PCM so that its timing is exact.
pub fn make_offset_video(name: &str, audio_delay: f64) -> Option<PathBuf> {
    let (video_offset, audio_offset) = if audio_delay >= 0.0 { (0.0, audio_delay) } else { (-audio_delay, 0.0) };
    let (video_offset, audio_offset) = (format!("{video_offset}"), format!("{audio_offset}"));
    run_ffmpeg(
        name,
        &[
            "-itsoffset",
            &video_offset,
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x90:rate=25:duration=2",
            "-itsoffset",
            &audio_offset,
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1,apad=whole_dur=2",
            "-ac",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
    )
}

/// Five seconds of a 440 Hz tone in PCM, without the parts that `hole`, an
/// FFmpeg expression of the time `t`, selects. The rest keeps its timing.
pub fn make_gapped_audio(name: &str, hole: &str) -> Option<PathBuf> {
    let tone = "sine=frequency=440:sample_rate=48000:samples_per_frame=480:duration=5";
    let filter = format!("volume=4,aselect='not({hole})'");
    let codec = if name.ends_with("ts") { "mp2" } else { "pcm_s16le" };
    run_ffmpeg(name, &["-f", "lavfi", "-i", tone, "-af", &filter, "-ac", "2", "-c:a", codec, "-copyts"])
}

/// Encode a small H.264 + AAC test file (320x180, 25 fps, 48 kHz stereo
/// 440 Hz tone) with the `ffmpeg` executable. `None` if it is not installed.
pub fn make_test_video(name: &str, seconds: f64) -> Option<PathBuf> {
    let path = temp_path(name);
    let duration = format!("{seconds}");
    let status = Command::new(ffmpeg_executable()?)
        .args(["-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc=size=320x180:rate=25"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args(["-t", &duration, "-ac", "2", "-pix_fmt", "yuv420p"])
        .args(["-c:v", "libx264", "-c:a", "aac"])
        .arg(&path)
        .status()
        .ok()?;
    status.success().then_some(path)
}

/// A picture of the `source` filter, in the pixel format `format`.
pub fn make_picture(name: &str, source: &str, format: &str) -> Option<PathBuf> {
    run_ffmpeg(name, &["-f", "lavfi", "-i", source, "-frames:v", "1", "-pix_fmt", format])
}

/// A video of the `source` filter, encoded with the arguments `coding`.
pub fn make_coded_video(name: &str, source: &str, coding: &[&str]) -> Option<PathBuf> {
    run_ffmpeg(name, &[&["-f", "lavfi", "-i", source], coding].concat())
}
