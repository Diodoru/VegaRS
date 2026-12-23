//! Video decoding: frames of any file FFmpeg can read, in a layout the GPU
//! converts itself (planar YUV 4:2:0 or NV12), or RGBA for still images.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::scaling;
use ffmpeg_next::util::color;
use ffmpeg_next::{codec, frame, Rational};
use vegars_core::{FrameRate, Time};

use crate::color::{yuv_to_rgb, ColorMatrix};
use crate::error::MediaError;
use crate::hwaccel::{self, HwDevice};
use crate::packets::next_packet;
use crate::probe;

/// File extensions imported as still images.
pub const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "bmp"];

/// Whether `path` names a still image.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
}

/// How the planes of a frame are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelLayout {
    /// Three planes: Y at full size, U and V at half size.
    Yuv420p,
    /// Two planes: Y at full size, interleaved UV at half size.
    Nv12,
    /// One plane of 8-bit RGBA with straight alpha (still images).
    Rgba,
}

/// A decoded picture. Rows are tightly packed (no padding).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub matrix: ColorMatrix,
    /// Code values span 0..=255 rather than the video range.
    pub full_range: bool,
    pub planes: Vec<Vec<u8>>,
    /// Index of the frame in its stream, from zero.
    pub index: i64,
}

impl VideoFrame {
    /// `(width, height, bytes per pixel)` of a plane.
    pub fn plane_size(&self, plane: usize) -> (u32, u32, u32) {
        let half = (self.width.div_ceil(2), self.height.div_ceil(2));
        match (self.layout, plane) {
            (PixelLayout::Rgba, _) => (self.width, self.height, 4),
            (_, 0) => (self.width, self.height, 1),
            (PixelLayout::Nv12, _) => (half.0, half.1, 2),
            (PixelLayout::Yuv420p, _) => (half.0, half.1, 1),
        }
    }

    /// Memory used by the pixels.
    pub fn byte_size(&self) -> usize {
        self.planes.iter().map(Vec::len).sum()
    }

    /// The pixel at `(x, y)` as RGBA in `0..=1`, converted on the CPU.
    pub fn rgba_at(&self, x: u32, y: u32) -> [f32; 4] {
        let (x, y) = (x.min(self.width - 1) as usize, y.min(self.height - 1) as usize);
        let width = self.width as usize;
        let chroma_width = self.width.div_ceil(2) as usize;
        let chroma = (y / 2) * chroma_width + x / 2;
        let (luma, u, v) = match self.layout {
            PixelLayout::Rgba => {
                let pixel = &self.planes[0][(y * width + x) * 4..][..4];
                return [pixel[0], pixel[1], pixel[2], pixel[3]].map(|channel| f32::from(channel) / 255.0);
            }
            PixelLayout::Yuv420p => (self.planes[0][y * width + x], self.planes[1][chroma], self.planes[2][chroma]),
            PixelLayout::Nv12 => {
                (self.planes[0][y * width + x], self.planes[1][chroma * 2], self.planes[1][chroma * 2 + 1])
            }
        };
        let [r, g, b] = yuv_to_rgb(luma, u, v, self.matrix, self.full_range);
        [r, g, b, 1.0]
    }

    /// The frame as 8-bit RGBA, scaled down to fit `max_width` (nearest neighbour).
    pub fn to_rgba(&self, max_width: u32) -> RgbaImage {
        let width = self.width.min(max_width.max(1));
        let height = (u64::from(self.height) * u64::from(width) / u64::from(self.width.max(1))).max(1) as u32;
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let source = (x * self.width / width, y * self.height / height);
                pixels.extend(self.rgba_at(source.0, source.1).map(|channel| (channel * 255.0).round() as u8));
            }
        }
        RgbaImage { width, height, pixels }
    }
}

/// An 8-bit RGBA picture with straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Copy a plane without its row padding.
fn packed_plane(data: &[u8], stride: usize, row_bytes: usize, rows: usize) -> Vec<u8> {
    let mut packed = Vec::with_capacity(row_bytes * rows);
    for row in 0..rows {
        let start = row * stride;
        packed.extend_from_slice(data.get(start..start + row_bytes).unwrap_or(&[]));
    }
    packed
}

/// Frames further ahead than this are reached by seeking rather than by decoding.
const SEEK_AHEAD: i64 = 64;

/// Sequential and random access to the frames of the main video stream of a file.
pub struct VideoReader {
    path: PathBuf,
    input: ffmpeg::format::context::Input,
    stream: usize,
    decoder: ffmpeg::decoder::Video,
    /// Seconds per timestamp unit of the stream.
    time_base: f64,
    /// Timestamp of the first frame.
    start: i64,
    frame_rate: f64,
    still: bool,
    /// Converter for the pixel formats the GPU does not handle directly.
    scaler: Option<(Pixel, scaling::Context)>,
    raw: frame::Video,
    /// The demuxer reached the end: the decoder is being drained.
    draining: bool,
    /// Most recently decoded frame.
    last: Option<Arc<VideoFrame>>,
    /// To open a decoder again, in software, if the hardware one fails.
    parameters: codec::Parameters,
    /// GPU decoding device, when the decoder uses one.
    hardware: Option<HwDevice>,
    /// A frame downloaded from the GPU.
    downloaded: frame::Video,
    /// The frame to convert is `downloaded` rather than `raw`.
    use_downloaded: bool,
}

// The FFmpeg contexts are only ever used through `&mut self`.
unsafe impl Send for VideoReader {}

/// Open a video decoder, on `hardware` if given.
fn open_decoder(
    parameters: &codec::Parameters,
    hardware: Option<&HwDevice>,
) -> Result<ffmpeg::decoder::Video, ffmpeg::Error> {
    let mut context = codec::context::Context::from_parameters(parameters.clone())?;
    if let Some(device) = hardware {
        device.attach(&mut context);
    }
    context.decoder().video()
}

fn as_f64(rational: Rational) -> f64 {
    if rational.denominator() == 0 {
        0.0
    } else {
        f64::from(rational.numerator()) / f64::from(rational.denominator())
    }
}

impl VideoReader {
    /// Open `path` for software decoding.
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, false)
    }

    /// Open `path`, decoding on the GPU when the codec and the machine allow
    /// it (and `VEGARS_HWACCEL` does not forbid it), in software otherwise.
    pub fn open_accelerated(path: &Path) -> Result<Self, MediaError> {
        let allowed = hwaccel::is_enabled(std::env::var(hwaccel::HWACCEL_VARIABLE).ok().as_deref());
        Self::open_with(path, allowed)
    }

    fn open_with(path: &Path, accelerated: bool) -> Result<Self, MediaError> {
        probe::init();
        let on_error = MediaError::ffmpeg(path);
        let input = ffmpeg::format::input(path).map_err(&on_error)?;
        let (stream, parameters, time_base, start, frame_rate) = {
            let stream = input.streams().best(Type::Video).ok_or_else(|| MediaError::NoVideo(path.to_owned()))?;
            let rate = [stream.avg_frame_rate(), stream.rate()].map(as_f64).into_iter().find(|rate| *rate > 0.0);
            // `i64::MIN` is FFmpeg's "no timestamp".
            let start = if stream.start_time() == i64::MIN { 0 } else { stream.start_time() };
            (stream.index(), stream.parameters(), as_f64(stream.time_base()), start, rate.unwrap_or(25.0))
        };
        let still = is_image_path(path);
        // A device that opens but whose decoder does not is dropped: software then.
        let hardware = (accelerated && !still).then(|| HwDevice::open_for(parameters.id())).flatten();
        let (decoder, hardware) = match hardware.as_ref().map(|device| open_decoder(&parameters, Some(device))) {
            Some(Ok(decoder)) => (decoder, hardware),
            _ => (open_decoder(&parameters, None).map_err(&on_error)?, None),
        };
        Ok(Self {
            path: path.to_owned(),
            input,
            stream,
            decoder,
            time_base,
            start,
            frame_rate,
            still,
            scaler: None,
            raw: frame::Video::empty(),
            draining: false,
            last: None,
            parameters,
            hardware,
            downloaded: frame::Video::empty(),
            use_downloaded: false,
        })
    }

    /// Name of the GPU back-end decoding this file, if any. Settled once a
    /// first frame has been decoded: until then it is the back-end about to
    /// be tried.
    pub fn hardware(&self) -> Option<&'static str> {
        self.hardware.as_ref().map(HwDevice::name)
    }

    /// Give up on the GPU: decode in software from where the reader was.
    fn fall_back_to_software(&mut self) -> bool {
        let Ok(decoder) = open_decoder(&self.parameters, None) else { return false };
        self.decoder = decoder;
        self.hardware = None;
        let resume = self.last.as_ref().map_or(0, |frame| frame.index + 1);
        self.seek(resume);
        true
    }

    /// Frames per second as the exact fraction found in the file.
    pub fn exact_frame_rate(&self) -> FrameRate {
        let stream = self.input.stream(self.stream);
        let rates = stream.map(|stream| [stream.avg_frame_rate(), stream.rate()]).into_iter().flatten();
        let known = rates
            .into_iter()
            .find(|rate| as_f64(*rate) > 0.0)
            .map(|rate| FrameRate::new(rate.numerator().unsigned_abs(), rate.denominator().unsigned_abs()));
        known.unwrap_or(FrameRate::FPS_25)
    }

    pub fn frame_rate(&self) -> f64 {
        self.frame_rate
    }

    /// Index of the last frame read, if any.
    pub fn position(&self) -> Option<i64> {
        self.last.as_ref().map(|frame| frame.index)
    }

    /// Whether the file is a still image: it has a single frame.
    pub fn is_still(&self) -> bool {
        self.still
    }

    /// Index of the frame shown at `time` from the start of the media.
    pub fn frame_index_at(&self, time: Time) -> i64 {
        if self.still {
            return 0;
        }
        (time.as_secs_f64().max(0.0) * self.frame_rate + 1e-6).floor() as i64
    }

    /// The frame at `target`, or the last one before it at the end of the
    /// stream. Every frame decoded on the way, from the preceding key frame
    /// when a seek was needed, is passed to `decoded`: a cache can keep them
    /// all, which is what makes reverse playback cheap.
    ///
    /// Once the file could not be read, it is an error for good: only opening
    /// it again tells whether it can be.
    pub fn read_to(
        &mut self,
        target: i64,
        decoded: &mut dyn FnMut(&Arc<VideoFrame>),
    ) -> Result<Option<Arc<VideoFrame>>, MediaError> {
        let target = if self.still { 0 } else { target.max(0) };
        let position = self.last.as_ref().map_or(-1, |frame| frame.index);
        if position == target || (self.still && self.last.is_some()) {
            return Ok(self.last.clone());
        }
        if !self.still && (target < position || target > position + SEEK_AHEAD) {
            self.seek(target);
        }
        while let Some(frame) = self.decode_next()? {
            let frame = Arc::new(frame);
            decoded(&frame);
            let reached = frame.index >= target;
            self.last = Some(frame);
            if reached {
                break;
            }
        }
        Ok(self.last.clone())
    }

    /// The frame at `target` (see [`VideoReader::read_to`]).
    pub fn frame_at(&mut self, target: i64) -> Result<Option<Arc<VideoFrame>>, MediaError> {
        self.read_to(target, &mut |_| {})
    }

    /// Jump to the key frame at or before `target`.
    fn seek(&mut self, target: i64) {
        let seconds = target as f64 / self.frame_rate + self.start as f64 * self.time_base;
        let timestamp = (seconds * f64::from(ffmpeg::ffi::AV_TIME_BASE)) as i64;
        // A failed seek (unseekable stream) leaves the reader where it was:
        // decoding simply continues from there.
        if self.input.seek(timestamp, ..timestamp + 1).is_ok() {
            self.decoder.flush();
            self.draining = false;
            self.last = None;
        }
    }

    /// Decode the next frame in presentation order. `None` at the end.
    fn decode_next(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        loop {
            if self.decoder.receive_frame(&mut self.raw).is_ok() {
                self.use_downloaded = hwaccel::is_hardware_frame(&self.raw);
                if !self.use_downloaded {
                    // FFmpeg turns to software by itself when the GPU cannot
                    // decode this very stream (its profile, its size...).
                    self.hardware = None;
                }
                if self.use_downloaded && !hwaccel::download(&self.raw, &mut self.downloaded) {
                    // The GPU let us down mid-stream: carry on in software.
                    if self.fall_back_to_software() {
                        continue;
                    }
                    return Ok(None);
                }
                return Ok(self.convert());
            }
            if self.draining {
                return Ok(None);
            }
            match next_packet(&mut self.input).map_err(|source| MediaError::Cut { path: self.path.clone(), source })? {
                Some(packet) => {
                    if packet.stream() == self.stream {
                        // A damaged packet is skipped.
                        let _ = self.decoder.send_packet(&packet);
                    }
                }
                None => {
                    let _ = self.decoder.send_eof();
                    self.draining = true;
                }
            }
        }
    }

    /// Turn the raw decoded frame into a [`VideoFrame`].
    fn convert(&mut self) -> Option<VideoFrame> {
        let raw = if self.use_downloaded { &self.downloaded } else { &self.raw };
        let timestamp = raw.timestamp().or(raw.pts()).unwrap_or(self.start);
        let seconds = (timestamp - self.start) as f64 * self.time_base;
        let index = if self.still { 0 } else { (seconds * self.frame_rate).round() as i64 };
        let (width, height) = (raw.width(), raw.height());
        if width == 0 || height == 0 {
            return None;
        }
        let matrix = match raw.color_space() {
            color::Space::BT709 => ColorMatrix::Bt709,
            color::Space::BT470BG | color::Space::SMPTE170M => ColorMatrix::Bt601,
            _ => ColorMatrix::for_height(height),
        };
        let format = raw.format();
        let full_range = raw.color_range() == color::Range::JPEG || format == Pixel::YUVJ420P;

        // What the GPU takes as is; everything else is converted: still
        // images to RGBA (keeping their alpha), video to planar 4:2:0.
        let direct = match format {
            Pixel::YUV420P | Pixel::YUVJ420P if !self.still => Some(PixelLayout::Yuv420p),
            Pixel::NV12 if !self.still => Some(PixelLayout::Nv12),
            Pixel::RGBA => Some(PixelLayout::Rgba),
            _ => None,
        };
        let (layout, converted);
        let source = match direct {
            Some(direct) => {
                layout = direct;
                raw
            }
            None => {
                let (target, target_layout) =
                    if self.still { (Pixel::RGBA, PixelLayout::Rgba) } else { (Pixel::YUV420P, PixelLayout::Yuv420p) };
                if self.scaler.as_ref().is_none_or(|(from, _)| *from != format) {
                    let flags = scaling::Flags::BILINEAR;
                    let scaler = scaling::Context::get(format, width, height, target, width, height, flags).ok()?;
                    self.scaler = Some((format, scaler));
                }
                let mut output = frame::Video::empty();
                self.scaler.as_mut()?.1.run(raw, &mut output).ok()?;
                layout = target_layout;
                converted = output;
                &converted
            }
        };

        let mut frame = VideoFrame { width, height, layout, matrix, full_range, planes: Vec::new(), index };
        let plane_count = match layout {
            PixelLayout::Yuv420p => 3,
            PixelLayout::Nv12 => 2,
            PixelLayout::Rgba => 1,
        };
        for plane in 0..plane_count {
            let (plane_width, plane_height, bytes) = frame.plane_size(plane);
            let row_bytes = (plane_width * bytes) as usize;
            frame.planes.push(packed_plane(source.data(plane), source.stride(plane), row_bytes, plane_height as usize));
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn image_paths_are_recognised_by_extension() {
        assert!(is_image_path(Path::new("C:/photos/Chat.JPG")));
        assert!(is_image_path(Path::new("logo.webp")));
        assert!(!is_image_path(Path::new("clip.mp4")));
        assert!(!is_image_path(Path::new("png")));
    }

    #[test]
    fn plane_sizes_follow_the_layout() {
        let frame = |layout| VideoFrame {
            width: 5,
            height: 3,
            layout,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            planes: vec![],
            index: 0,
        };
        assert_eq!(frame(PixelLayout::Yuv420p).plane_size(0), (5, 3, 1));
        assert_eq!(frame(PixelLayout::Yuv420p).plane_size(2), (3, 2, 1));
        assert_eq!(frame(PixelLayout::Nv12).plane_size(1), (3, 2, 2));
        assert_eq!(frame(PixelLayout::Rgba).plane_size(0), (5, 3, 4));
    }

    #[test]
    fn frames_are_decoded_in_order_and_by_random_access() {
        let Some(path) = testutil::make_test_video("reader.mp4", 3.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open(&path).unwrap();
        assert_eq!(reader.frame_rate(), 25.0);
        assert_eq!(reader.frame_index_at(Time::from_millis(1000)), 25);

        let first = reader.frame_at(0).unwrap().unwrap();
        assert_eq!((first.width, first.height, first.index), (320, 180, 0));
        assert_eq!(first.layout, PixelLayout::Yuv420p);
        assert_eq!(first.planes[0].len(), 320 * 180);
        assert_eq!(first.planes[1].len(), 160 * 90);

        // Forward, then far ahead (seek), then backwards (seek again).
        let mut seen = Vec::new();
        let tenth = reader.read_to(10, &mut |frame| seen.push(frame.index)).unwrap().unwrap();
        assert_eq!(tenth.index, 10);
        assert_eq!(seen, (1..=10).collect::<Vec<i64>>());
        let late = reader.frame_at(70).unwrap().unwrap();
        assert_eq!(late.index, 70);
        let early = reader.frame_at(5).unwrap().unwrap();
        assert_eq!(early.index, 5);
        // The test pattern has a moving part: frames differ over time.
        assert_ne!(early.planes[0], late.planes[0]);
        // Asking again for the same frame does not decode anything.
        assert!(Arc::ptr_eq(&early, &reader.frame_at(5).unwrap().unwrap()));

        // Past the end, the last frame is held.
        let last = reader.frame_at(10_000).unwrap().unwrap();
        assert_eq!(last.index, 74);
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn accelerated_decoding_gives_the_same_frames_as_software() {
        let Some(path) = testutil::make_test_video("hw.mp4", 2.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut software = VideoReader::open(&path).unwrap();
        let mut accelerated = VideoReader::open_accelerated(&path).unwrap();
        assert_eq!(software.hardware(), None);
        eprintln!("hardware decoding: {:?}", accelerated.hardware());

        // In order, then far ahead and back: seeking works on both paths.
        for index in [0, 1, 2, 30, 5, 49] {
            let expected = software.frame_at(index).unwrap().unwrap();
            let actual = accelerated.frame_at(index).unwrap().unwrap();
            assert_eq!((actual.index, actual.width, actual.height), (expected.index, 320, 180), "frame {index}");
            // GPU frames come down as NV12; without a GPU both are planar.
            let layout = if accelerated.hardware().is_some() { PixelLayout::Nv12 } else { PixelLayout::Yuv420p };
            assert_eq!(actual.layout, layout);
            for (x, y) in [(20, 20), (160, 90), (300, 170), (77, 131)] {
                let (a, e) = (actual.rgba_at(x, y), expected.rgba_at(x, y));
                assert!((0..3).all(|c| (a[c] - e[c]).abs() < 0.03), "frame {index} at ({x}, {y}): {a:?} vs {e:?}");
            }
        }
        drop((software, accelerated));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_stream_the_gpu_cannot_decode_is_reported_as_software() {
        // GPUs decode H.264, but not with full resolution chroma: a device
        // opens for the codec, then FFmpeg finds out it cannot be used.
        let Some(path) = testutil::make_full_chroma_video("hw444.mp4") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open_accelerated(&path).unwrap();
        let frame = reader.frame_at(3).unwrap().unwrap();
        assert_eq!((frame.index, frame.layout), (3, PixelLayout::Yuv420p));
        assert_eq!(reader.hardware(), None);
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn still_images_are_never_decoded_on_the_gpu() {
        let Some(path) = testutil::make_test_image("hw.png", "red") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open_accelerated(&path).unwrap();
        assert_eq!(reader.hardware(), None);
        assert_eq!(reader.frame_at(0).unwrap().unwrap().layout, PixelLayout::Rgba);
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn decoded_colours_are_right() {
        let Some(path) = testutil::make_color_video("red.mp4", "red") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open(&path).unwrap();
        let frame = reader.frame_at(3).unwrap().unwrap();
        drop(reader);
        std::fs::remove_file(&path).unwrap();

        let [r, g, b, a] = frame.rgba_at(40, 20);
        assert!(r > 0.93 && g < 0.07 && b < 0.07 && a == 1.0, "decoded ({r}, {g}, {b})");
        let small = frame.to_rgba(16);
        assert_eq!((small.width, small.height, small.pixels.len()), (16, 9, 16 * 9 * 4));
        assert!(small.pixels[0] > 235 && small.pixels[1] < 20 && small.pixels[3] == 255);
    }

    #[test]
    fn still_images_are_one_rgba_frame() {
        let Some(path) = testutil::make_test_image("still.png", "0x2060C0") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open(&path).unwrap();
        assert!(reader.is_still());
        let frame = reader.frame_at(500).unwrap().unwrap();
        let again = reader.frame_at(0).unwrap().unwrap();
        drop(reader);
        std::fs::remove_file(&path).unwrap();

        assert_eq!((frame.width, frame.height, frame.layout, frame.index), (64, 48, PixelLayout::Rgba, 0));
        assert!(Arc::ptr_eq(&frame, &again));
        let [r, g, b, a] = frame.rgba_at(10, 10);
        let expected = [0x20, 0x60, 0xC0].map(|channel| f32::from(channel as u8) / 255.0);
        assert!((r - expected[0]).abs() < 0.02 && (g - expected[1]).abs() < 0.02 && (b - expected[2]).abs() < 0.02);
        assert_eq!(a, 1.0);
    }

    #[test]
    fn audio_only_files_have_no_video() {
        let path = testutil::temp_path("novideo.wav");
        testutil::write_wav(&path, 48_000, 2, &testutil::sine(48_000, 2, 0.1, 440.0));
        let result = VideoReader::open(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(result, Err(MediaError::NoVideo(_))));
    }
}
