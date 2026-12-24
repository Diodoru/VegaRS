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

/// Longest side of a frame, in pixels: what every graphics card can hold.
pub const LARGEST_SIDE: u32 = 8192;

/// A size that a frame can have, of the same shape as `size`.
fn within_limits((width, height): (u32, u32)) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= LARGEST_SIDE {
        return (width, height);
    }
    let scaled = |side: u32| (u64::from(side) * u64::from(LARGEST_SIDE) / u64::from(longest)).max(1) as u32;
    (scaled(width), scaled(height))
}

/// What FFmpeg makes of the colours of a video whose frames are in `format` when
/// it converts them: `None` for no change.
fn converted_colors(format: Pixel) -> Option<Option<ColorMatrix>> {
    let (flags, components) = format.descriptor().map_or((0, 3), |format| {
        // SAFETY: descriptors are static data of the library.
        unsafe { ((*format.as_ptr()).flags, (*format.as_ptr()).nb_components) }
    });
    let has = |flag: i32| flags & u64::from(flag as u32) != 0;
    let full =
        matches!(format, Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P | Pixel::YUVJ440P | Pixel::YUVJ411P);
    if has(ffmpeg::ffi::AV_PIX_FMT_FLAG_RGB) || has(ffmpeg::ffi::AV_PIX_FMT_FLAG_PAL) {
        Some(Some(ColorMatrix::Bt601))
    } else {
        // Grey, with or without alpha, is taken for full range.
        (full || components <= 2).then_some(None)
    }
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
    /// When it is shown, from the start of the stream and in units of the index
    /// rate of its reader (see [`VideoReader::frame_rate`]). For a usual and
    /// constant frame rate, its number.
    pub index: i64,
    /// When the next frame takes its place; `i64::MAX` for the last one.
    pub end: i64,
}

impl VideoFrame {
    /// Whether it is the one on screen at `index`.
    pub fn covers(&self, index: i64) -> bool {
        self.index <= index && index < self.end
    }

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
    /// That of a very tall one is narrower still.
    pub fn to_rgba(&self, max_width: u32) -> RgbaImage {
        const TALLEST: u64 = 2048;
        let width = self.width.min(max_width.max(1));
        let narrowest = u64::from(self.width) * TALLEST / u64::from(self.height.max(1));
        let width = u64::from(width).min(narrowest).max(1) as u32;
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

impl RgbaImage {
    /// The picture after `turns` quarter turns clockwise.
    pub fn turned(self, turns: u8) -> Self {
        if turns.is_multiple_of(4) {
            return self;
        }
        let (width, height) = if turns % 2 == 1 { (self.height, self.width) } else { (self.width, self.height) };
        let mut pixels = Vec::with_capacity(self.pixels.len());
        for (y, x) in (0..height).flat_map(|y| (0..width).map(move |x| (y, x))) {
            let (from_x, from_y) = match turns % 4 {
                1 => (y, self.height - 1 - x),
                2 => (self.width - 1 - x, self.height - 1 - y),
                _ => (self.width - 1 - y, x),
            };
            let at = ((from_y * self.width + from_x) * 4) as usize;
            pixels.extend_from_slice(&self.pixels[at..at + 4]);
        }
        Self { width, height, pixels }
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

/// Quarter turns clockwise a display matrix asks for. Mirrors are not
/// supported, only the turn that goes with them; for other angles, the closest
/// turn is given.
fn turns_of(matrix: &[u8]) -> u8 {
    let (values, _) = matrix.as_chunks::<4>();
    let Some([a, b, _, c, d]) =
        values.first_chunk().map(|values| values.map(|value| f64::from(i32::from_ne_bytes(value))))
    else {
        return 0;
    };
    let scales = [a.hypot(c), b.hypot(d)];
    if scales.contains(&0.0) {
        return 0;
    }
    let (a, b) = if a * d < b * c { (-a, -b) } else { (a, b) };
    let angle = (b / scales[1]).atan2(a / scales[0]).to_degrees();
    (angle / 90.0).round().rem_euclid(4.0) as u8
}

/// Quarter turns clockwise a stream asks for.
fn stream_turns(stream: &ffmpeg::format::stream::Stream) -> u8 {
    // SAFETY: the parameters live as long as the stream; the side data found
    // among theirs holds `size` bytes.
    unsafe {
        let parameters = (*stream.as_ptr()).codecpar;
        let (all, count) = ((*parameters).coded_side_data, (*parameters).nb_coded_side_data);
        let kind = ffmpeg::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX;
        ffmpeg::ffi::av_packet_side_data_get(all, count, kind)
            .as_ref()
            .filter(|found| !found.data.is_null())
            .map_or(0, |found| turns_of(std::slice::from_raw_parts(found.data, found.size)))
    }
}

/// Frames further ahead than this are reached by seeking rather than by decoding.
const SEEK_AHEAD: i64 = 64;
/// Index rate for the files whose frames come at irregular times, per second.
/// Some give their clock, a thousand or more, as their frame rate.
const FINEST_RATE: i32 = 240;

/// Sequential and random access to the frames of the main video stream of a file.
pub struct VideoReader {
    path: PathBuf,
    turns: u8,
    input: ffmpeg::format::context::Input,
    stream: usize,
    decoder: ffmpeg::decoder::Video,
    /// Seconds per timestamp unit of the stream.
    time_base: f64,
    /// Timestamp of the first frame.
    start: i64,
    /// Units of the frame indices, per second.
    frame_rate: Rational,
    /// Indices from one frame to the next, usually.
    step: i64,
    still: bool,
    /// Converter for the pixel formats and the sizes the GPU does not handle
    /// directly, with those it was made for.
    scaler: Option<((Pixel, u32, u32), scaling::Context)>,
    raw: frame::Video,
    /// The demuxer reached the end: the decoder is being drained.
    draining: bool,
    /// Most recently read frame.
    last: Option<Arc<VideoFrame>>,
    /// The one after it, already decoded: it tells how long `last` stays.
    next: Option<VideoFrame>,
    /// Where the last seek went.
    sought: i64,
    /// Where the next frame is if it does not tell: after the last one decoded.
    /// `None` after a seek.
    follows: Option<i64>,
    /// The decoder was changed, and what it was reading is read again.
    reopened: bool,
    /// To open a decoder again, in software, if the hardware one fails.
    parameters: codec::Parameters,
    /// Threads of the decoder, when it is in software.
    threads: usize,
    /// GPU decoding device, when the decoder uses one.
    hardware: Option<HwDevice>,
    /// A frame downloaded from the GPU.
    downloaded: frame::Video,
    /// The frame to convert is `downloaded` rather than `raw`.
    use_downloaded: bool,
}

// The FFmpeg contexts are only ever used through `&mut self`.
unsafe impl Send for VideoReader {}

/// Most threads a software decoder uses: each holds a few frames of its own.
const MOST_THREADS: usize = 8;

/// Threads for a software decoder that someone waits for. The rest of the
/// processor is left to the interface and to the encoder.
fn decoding_threads() -> usize {
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    (available * 2 / 3).clamp(1, MOST_THREADS)
}

/// Open a video decoder, on `hardware` if given, or else on `threads` threads.
fn open_decoder(
    parameters: &codec::Parameters,
    hardware: Option<&HwDevice>,
    threads: usize,
) -> Result<ffmpeg::decoder::Video, ffmpeg::Error> {
    let mut context = codec::context::Context::from_parameters(parameters.clone())?;
    // What a file cuts out on the left would else be left in, for the pixels to
    // be aligned in memory.
    // SAFETY: the context is valid and not opened.
    unsafe { (*context.as_mut_ptr()).flags |= ffmpeg::ffi::AV_CODEC_FLAG_UNALIGNED as i32 };
    match hardware {
        // More threads there would only take more of the memory of the card.
        Some(device) => device.attach(&mut context),
        None => {
            let kind = codec::threading::Type::Frame;
            context.set_threading(codec::threading::Config { kind, count: threads });
        }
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

/// The rate frames are numbered at. Average rates are useless for that when
/// frames come at irregular times, as phones and screen recorders write them:
/// `finest` is one that tells their times apart. It does not when it is a clock,
/// when it is that of the first frames and others come faster later, or when it
/// is an average too, which gives rates that no camera has. [`FINEST_RATE`] is
/// used then, but for constant rates that are rare, such as 47.952: their frames
/// would fall between its indices.
fn index_rate(average: Rational, finest: Rational) -> Rational {
    let [slow, fast] = [average, finest].map(as_f64);
    let fine = Rational::new(FINEST_RATE, 1);
    let is_usual = |rate: f64| {
        let slow_motion = rate >= 100.0;
        slow_motion || FrameRate::STANDARD.iter().any(|usual| (usual.as_f64() / rate - 1.0).abs() < 0.001)
    };
    let is_whole = |number: f64| (number - number.round()).abs() < 0.001;
    let is_constant = (slow / fast - 1.0).abs() < 0.001 && (is_whole(fast) || is_whole(fast * 1.001));
    let is_rare = is_constant && !is_whole(as_f64(fine) / fast);
    match (slow > 0.0, fast > 0.0) {
        (true, true) if fast < slow * 0.99 || fast > slow.max(as_f64(fine)) * 1.01 => {
            if slow > as_f64(fine) {
                average
            } else {
                fine
            }
        }
        (true, true) if is_usual(fast) || is_rare => finest,
        (true, false) if is_usual(slow) => average,
        (false, false) => Rational::new(25, 1),
        _ => fine,
    }
}

/// The usual rate that `rate` stands for. Matroska gives 19001/317 for 59.94: too
/// fast by a hair, which adds up along a recording.
fn exact_rate(rate: Rational) -> Rational {
    let is_exact = |usual: &&FrameRate| (usual.as_f64() / as_f64(rate) - 1.0).abs() < 1e-7;
    let exact = FrameRate::STANDARD.iter().find(is_exact);
    exact.map_or(rate, |usual| Rational::new(usual.num as i32, usual.den as i32))
}

/// Index of the frame shown at `time`, for frames numbered at `frame_rate`.
pub(crate) fn index_at(time: Time, frame_rate: f64, still: bool) -> i64 {
    if still {
        return 0;
    }
    (time.as_secs_f64().max(0.0) * frame_rate + 1e-6).floor() as i64
}

impl VideoReader {
    /// Open `path` for software decoding.
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, false, 1)
    }

    /// Open `path` for software decoding on several threads.
    pub fn open_threaded(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, false, decoding_threads())
    }

    /// Open `path`, decoding on the GPU when the codec and the machine allow
    /// it (and `VEGARS_HWACCEL` does not forbid it), in software otherwise.
    pub fn open_accelerated(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, true, 1)
    }

    /// Like [`VideoReader::open_accelerated`], on several threads in software:
    /// for what someone waits for.
    pub fn open_fast(path: &Path) -> Result<Self, MediaError> {
        Self::open_with(path, true, decoding_threads())
    }

    fn open_with(path: &Path, accelerated: bool, threads: usize) -> Result<Self, MediaError> {
        let accelerated = accelerated && hwaccel::is_enabled(std::env::var(hwaccel::HWACCEL_VARIABLE).ok().as_deref());
        probe::init();
        let input = probe::open(path)?;
        let (stream, parameters, time_base, start, frame_rate, step, turns) = {
            let stream = input.streams().best(Type::Video).ok_or_else(|| MediaError::NoVideo(path.to_owned()))?;
            let average = stream.avg_frame_rate();
            let rate = exact_rate(index_rate(average, stream.rate()));
            // Without an average, as browsers record, that of most videos.
            let usual = if as_f64(average) > 0.0 { as_f64(average) } else { as_f64(rate).min(30.0) };
            let step = (as_f64(rate) / usual).round().clamp(1.0, f64::from(FINEST_RATE)) as i64;
            // `i64::MIN` is FFmpeg's "no timestamp".
            let start = if stream.start_time() == i64::MIN { 0 } else { stream.start_time() };
            (stream.index(), stream.parameters(), as_f64(stream.time_base()), start, rate, step, stream_turns(&stream))
        };
        let still = is_image_path(path);
        let threads = if still { 1 } else { threads };
        // A device that opens but whose decoder does not is dropped: software then.
        let hardware = (accelerated && !still).then(|| HwDevice::open_for(parameters.id())).flatten();
        let (decoder, hardware) = match hardware.as_ref().map(|device| open_decoder(&parameters, Some(device), threads))
        {
            Some(Ok(decoder)) => (decoder, hardware),
            _ => (open_decoder(&parameters, None, threads).map_err(MediaError::ffmpeg(path))?, None),
        };
        Ok(Self {
            path: path.to_owned(),
            turns,
            input,
            stream,
            decoder,
            time_base,
            start,
            frame_rate,
            step,
            still,
            scaler: None,
            raw: frame::Video::empty(),
            draining: false,
            last: None,
            next: None,
            sought: 0,
            follows: Some(0),
            reopened: false,
            parameters,
            threads,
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
        let Ok(decoder) = open_decoder(&self.parameters, None, self.threads) else { return false };
        if !self.seek(self.resume_at()) && self.start_over().is_err() {
            return false;
        }
        self.decoder = decoder;
        self.hardware = None;
        self.reopened = true;
        true
    }

    /// The index to go on from: after the last frame read, or where the last
    /// seek was going.
    fn resume_at(&self) -> i64 {
        self.last.as_ref().map_or(self.sought, |frame| frame.end)
    }

    /// The index rate as an exact fraction.
    pub fn exact_frame_rate(&self) -> FrameRate {
        let (numerator, denominator) = (self.frame_rate.numerator(), self.frame_rate.denominator());
        FrameRate::new(numerator.unsigned_abs(), denominator.unsigned_abs())
    }

    /// Units of the frame indices, per second: the frame rate, when it is a
    /// usual and constant one.
    pub fn frame_rate(&self) -> f64 {
        as_f64(self.frame_rate)
    }

    /// Indices from one frame to the next, usually: 1 for a usual and constant
    /// frame rate.
    pub fn step(&self) -> i64 {
        self.step
    }

    /// Index of the last frame read, if any.
    pub fn position(&self) -> Option<i64> {
        self.last.as_ref().map(|frame| frame.index)
    }

    /// Quarter turns clockwise the file asks for: its frames are given as they
    /// are. That of a photo is only known once it was read.
    pub fn turns(&self) -> u8 {
        self.turns
    }

    /// Whether the file is a still image: it has a single frame.
    pub fn is_still(&self) -> bool {
        self.still
    }

    /// Index of the frame shown at `time` from the start of the media.
    pub fn frame_index_at(&self, time: Time) -> i64 {
        index_at(time, self.frame_rate(), self.still)
    }

    /// The frame on screen at `target`: each stays until the next one, and the
    /// last one for ever. Every frame decoded on the way, from the preceding key
    /// frame when a seek was needed, is passed to `decoded`: a cache can keep
    /// them all, which is what makes reverse playback cheap.
    ///
    /// Once the file could not be read, it is an error for good: only opening
    /// it again tells whether it can be.
    pub fn read_to(
        &mut self,
        target: i64,
        decoded: &mut dyn FnMut(&Arc<VideoFrame>),
    ) -> Result<Option<Arc<VideoFrame>>, MediaError> {
        let target = if self.still { 0 } else { target.max(0) };
        if self.last.as_ref().is_some_and(|last| last.covers(target)) {
            return Ok(self.last.clone());
        }
        // Where the last seek went, if there was one, and how much earlier the
        // next one goes.
        let (mut sought, mut earlier) = (None, SEEK_AHEAD * self.step);
        let lost = self.last.is_none() && self.draining;
        if !self.still && (lost || !self.goes_on_to(target)) {
            if self.seek(target) {
                sought = Some(target);
            } else {
                // Trying can have lost the place, in a raw video for example.
                self.start_over()?;
            }
        }
        loop {
            let frame = self.advance()?;
            if std::mem::take(&mut self.reopened) {
                // That was a seek too.
                sought = sought.or(Some(self.sought));
            }
            let too_late = self.last.is_none() && frame.as_ref().is_none_or(|frame| frame.index > target);
            if let Some(place) = sought.filter(|_| too_late) {
                // Files are searched by the time of decoding: after a hole, the
                // picture that ends it comes too soon. And some lead between two
                // key frames, where nothing can be decoded until the next one.
                let place = (place - earlier).max(0);
                earlier *= 4;
                sought = (place > 0).then_some(place);
                if let Some(place) = sought {
                    self.seek(place);
                } else {
                    // Not all of them can go back to their very first frame.
                    self.start_over()?;
                }
                continue;
            }
            let Some(mut frame) = frame else { break };
            if too_late {
                // Nothing comes before the first frame.
                frame.index = target;
            }
            let frame = Arc::new(frame);
            decoded(&frame);
            let reached = target < frame.end;
            self.last = Some(frame);
            if reached {
                break;
            }
        }
        Ok(self.last.clone())
    }

    /// Whether the frame at `target` is close enough after the last one to be
    /// reached by decoding those between them, rather than by a seek.
    pub(crate) fn goes_on_to(&self, target: i64) -> bool {
        let position = self.last.as_ref().map_or(0, |last| last.end);
        (0..=SEEK_AHEAD * self.step).contains(&(target - position))
    }

    /// The next frame, with its end: when the one after it starts.
    fn advance(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        let next = self.next.take();
        let Some(mut frame) = (if next.is_some() { next } else { self.decode_next()? }) else { return Ok(None) };
        frame.end = i64::MAX;
        if self.still {
            return Ok(Some(frame));
        }
        while let Some(following) = self.decode_next()? {
            if following.index > frame.index {
                frame.end = following.index;
                self.next = Some(following);
                break;
            }
            // Too close to be told apart: the later one is shown.
            frame = VideoFrame { index: frame.index, end: i64::MAX, ..following };
        }
        Ok(Some(frame))
    }

    /// The frame at `target` (see [`VideoReader::read_to`]).
    pub fn frame_at(&mut self, target: i64) -> Result<Option<Arc<VideoFrame>>, MediaError> {
        self.read_to(target, &mut |_| {})
    }

    /// The frame after the last one read, if there is one.
    pub fn next_frame(&mut self) -> Result<Option<Arc<VideoFrame>>, MediaError> {
        match self.last.as_ref().map_or(0, |last| last.end) {
            i64::MAX => Ok(None),
            next => self.frame_at(next),
        }
    }

    /// Read the file again from its beginning.
    fn start_over(&mut self) -> Result<(), MediaError> {
        self.input = probe::open(&self.path)?;
        self.decoder.flush();
        self.draining = false;
        (self.last, self.next, self.sought, self.follows) = (None, None, 0, Some(0));
        Ok(())
    }

    /// Jump to the key frame at or before `target`. Tells whether it could.
    fn seek(&mut self, target: i64) -> bool {
        let seconds = target as f64 / self.frame_rate() + self.start as f64 * self.time_base;
        let timestamp = (seconds * f64::from(ffmpeg::ffi::AV_TIME_BASE)) as i64;
        let moved = self.input.seek(timestamp, ..timestamp + 1).is_ok();
        if moved {
            self.decoder.flush();
            self.draining = false;
            (self.last, self.next, self.sought, self.follows) = (None, None, target, None);
        }
        moved
    }

    /// Decode the next frame in presentation order. `None` at the end.
    fn decode_next(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        loop {
            if self.decoder.receive_frame(&mut self.raw).is_ok() {
                self.use_downloaded = hwaccel::is_hardware_frame(&self.raw);
                if !self.use_downloaded && self.hardware.take().is_some() {
                    // FFmpeg turns to software by itself when the GPU cannot
                    // decode this very stream (its profile, its size...), but
                    // on a single thread.
                    if self.threads > 1 && self.fall_back_to_software() {
                        continue;
                    }
                }
                if self.use_downloaded && !hwaccel::download(&self.raw, &mut self.downloaded) {
                    // The GPU let us down mid-stream: carry on in software.
                    if self.fall_back_to_software() {
                        continue;
                    }
                    return Ok(None);
                }
                match self.place() {
                    Some(index) => return Ok(self.convert(index)),
                    // The seek led too far to know: it will go back further.
                    None => continue,
                }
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

    /// Index of the frame just decoded. A few do not tell their time, in MPEG
    /// files: they come after the one before, if there is one.
    fn place(&mut self) -> Option<i64> {
        if self.still {
            return Some(0);
        }
        let index = match self.raw.timestamp().or(self.raw.pts()) {
            Some(timestamp) => {
                let at = (timestamp - self.start) as f64 * self.time_base * self.frame_rate();
                if self.step > 1 && self.frame_rate == Rational::new(FINEST_RATE, 1) {
                    // Its start can fall between two indices. That is where a
                    // project looks for it, or was cut: it takes the first one,
                    // give or take the rounding of its clock. Not more than a bit:
                    // the slowest ones count the frames, and round nothing.
                    let rounding = 0.5 * self.time_base * self.frame_rate();
                    (at + rounding.min(0.1)).floor() as i64
                } else {
                    at.round() as i64
                }
            }
            None => self.follows?,
        };
        self.follows = Some(index + self.step);
        Some(index)
    }

    /// Turn the raw decoded frame into a [`VideoFrame`].
    fn convert(&mut self, index: i64) -> Option<VideoFrame> {
        let raw = if self.use_downloaded { &self.downloaded } else { &self.raw };
        if self.still {
            let matrix = raw.side_data(frame::side_data::Type::DisplayMatrix);
            self.turns = matrix.map_or(self.turns, |matrix| turns_of(matrix.data()));
        }
        let (width, height) = (raw.width(), raw.height());
        if width == 0 || height == 0 {
            return None;
        }
        let mut matrix = match raw.color_space() {
            color::Space::BT709 => ColorMatrix::Bt709,
            color::Space::BT470BG | color::Space::SMPTE170M => ColorMatrix::Bt601,
            _ => ColorMatrix::for_height(height),
        };
        let format = raw.format();
        let mut full_range = raw.color_range() == color::Range::JPEG || format == Pixel::YUVJ420P;
        let size = within_limits((width, height));

        // What the GPU takes as is; everything else is converted: still
        // images to RGBA (keeping their alpha), video to planar 4:2:0.
        let direct = match format {
            Pixel::YUV420P | Pixel::YUVJ420P if !self.still => Some(PixelLayout::Yuv420p),
            Pixel::NV12 if !self.still => Some(PixelLayout::Nv12),
            Pixel::RGBA => Some(PixelLayout::Rgba),
            _ => None,
        };
        let direct = direct.filter(|_| size == (width, height));
        let (layout, converted);
        let source = match direct {
            Some(direct) => {
                layout = direct;
                raw
            }
            None => {
                let (target, target_layout) =
                    if self.still { (Pixel::RGBA, PixelLayout::Rgba) } else { (Pixel::YUV420P, PixelLayout::Yuv420p) };
                let from = (format, width, height);
                if self.scaler.as_ref().is_none_or(|(known, _)| *known != from) {
                    let flags = scaling::Flags::BILINEAR;
                    let scaler = scaling::Context::get(format, width, height, target, size.0, size.1, flags).ok()?;
                    self.scaler = Some((from, scaler));
                }
                if let Some(changed) = converted_colors(format) {
                    // It writes the range of video, and the matrix of old
                    // television unless there was already one.
                    full_range = false;
                    matrix = changed.unwrap_or(matrix);
                }
                let mut output = frame::Video::empty();
                self.scaler.as_mut()?.1.run(raw, &mut output).ok()?;
                layout = target_layout;
                converted = output;
                &converted
            }
        };

        let (width, height) = size;
        let mut frame =
            VideoFrame { width, height, layout, matrix, full_range, planes: Vec::new(), index, end: i64::MAX };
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
            end: 1,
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
    fn what_a_file_cuts_out_is_not_shown() {
        // Red, with 40 pixels of green on the left and 60 lines of it at the top.
        let Some(path) = testutil::make_cropped_video("cropped.mp4") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        for open in [VideoReader::open, VideoReader::open_accelerated] {
            let frame = open(&path).unwrap().frame_at(5).unwrap().unwrap();
            assert_eq!((frame.width, frame.height), (600, 420));
            for (x, y) in [(0, 0), (599, 0), (0, 419), (599, 419)] {
                let [red, green, ..] = frame.rgba_at(x, y);
                assert!(red > 0.8 && green < 0.2, "({x}, {y}) of {:?}: {red}, {green}", frame.layout);
            }
        }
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
        for open in [VideoReader::open_accelerated, VideoReader::open_fast] {
            let mut reader = open(&path).unwrap();
            let seen: Vec<i64> = (0..4).map(|index| reader.frame_at(index).unwrap().unwrap().index).collect();
            assert_eq!(seen, [0, 1, 2, 3]);
            // Straight to a frame too.
            let mut reader = open(&path).unwrap();
            let frame = reader.frame_at(20).unwrap().unwrap();
            assert_eq!((frame.index, frame.layout), (20, PixelLayout::Yuv420p));
            assert_eq!(reader.hardware(), None);
        }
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

    #[test]
    fn frames_are_numbered_at_a_rate_that_tells_them_apart() {
        let rate = |average: (i32, i32), finest: (i32, i32)| {
            let rate = index_rate(Rational::new(average.0, average.1), Rational::new(finest.0, finest.1));
            (rate.numerator(), rate.denominator())
        };
        assert_eq!(rate((30_000, 1001), (30_000, 1001)), (30_000, 1001));
        // Holes lower the average, and some files only tell their clock.
        assert_eq!(rate((120, 7), (30, 1)), (30, 1));
        assert_eq!(rate((29, 1), (90_000, 1)), (240, 1));
        assert_eq!(rate((960, 1), (960, 1)), (960, 1));
        assert_eq!(rate((960, 1), (90_000, 1)), (960, 1));
        assert_eq!((rate((25, 1), (0, 1)), rate((0, 0), (0, 0))), ((25, 1), (25, 1)));
        // Slow motion, fields, and the clock of a phone.
        assert_eq!([rate((11_997, 100), (120, 1)), rate((25, 1), (50, 1))], [(120, 1), (50, 1)]);
        assert_eq!(rate((2953, 100), (120, 1)), (120, 1));
        // The first frames came slower than the others; then an average that a
        // copy to another format took for the rate; then nothing sure.
        assert_eq!(rate((4500, 169), (24, 1)), (240, 1));
        assert_eq!(rate((4500, 169), (4500, 169)), (240, 1));
        assert_eq!([rate((15, 1), (15, 1)), rate((0, 0), (30, 1))], [(240, 1); 2]);
        // Constant ones that few videos have, also as copied to MKV.
        for rare in [(48_000, 1001), (7001, 146), (90_000, 1001), (55, 1)] {
            assert_eq!(rate(rare, rare), rare);
        }
    }

    #[test]
    fn a_rate_rounded_by_its_container_is_the_usual_one() {
        let exact = |num, den| exact_rate(Rational::new(num, den));
        assert_eq!(exact(19_001, 317), Rational::new(60_000, 1001));
        for (num, den) in [(60_000, 1001), (30_000, 1001), (25, 1), (240, 1), (7001, 146), (2997, 100)] {
            assert_eq!(exact(num, den), Rational::new(num, den));
        }
    }

    #[test]
    fn every_frame_is_shown_at_its_time() {
        // Four seconds at a rate, then two at another, as phones do when the light
        // changes; then rare rates. Each picture is a grey that tells its number,
        // modulo 8.
        for (name, first, second, per) in [
            ("faster.mp4", 24, 30, 1),
            ("faster.mp4", 30, 60, 1),
            ("faster.mp4", 25, 50, 1),
            ("faster.mp4", 30_000, 60_000, 1001),
            ("rare.mp4", 48_000, 48_000, 1001),
            ("rare.mkv", 48_000, 48_000, 1001),
            ("rare.avi", 15, 15, 1),
        ] {
            let slow = 4 * first / per;
            let mut source = format!(
                "color=black:size=160x120:rate={second}/{per}:duration=8,format=yuv420p,\
                 geq=lum='40+20*mod(N,8)':cb=128:cr=128,trim=end_frame={}",
                slow + 2 * second / per
            );
            let mut coding = vec!["-c:v", "libx264", "-bf", "0"];
            if first != second {
                let seconds = format!("if(lt(N,{slow}),N/{first},{slow}/{first}+(N-{slow})/{second})");
                source += &format!(",settb=1/240000,setpts='240000*{per}*{seconds}+0.5'");
                coding.extend(["-fps_mode", "passthrough", "-enc_time_base", "1:240000"]);
            }
            let Some(path) = testutil::make_coded_video(name, &source, &coding) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let mut reader = VideoReader::open(&path).unwrap();
            // At each picture of a project that has the second rate.
            let faster = slow * second / first;
            let number = |picture: i32| {
                if picture < faster {
                    picture * first / second
                } else {
                    picture - faster + slow
                }
            };
            let project = FrameRate::new(second as u32, per as u32);
            let mut is_wrong = |picture: &i32| {
                let index = reader.frame_index_at(Time::from_frames(i64::from(*picture), project));
                let grey = reader.frame_at(index).unwrap().unwrap().planes[0][60 * 160 + 80];
                (i32::from(grey) - 40 - 20 * (number(*picture) % 8)).abs() > 8
            };
            let wrong: Vec<i32> = (0..faster + 2 * second / per).filter(|picture| is_wrong(picture)).collect();
            drop(reader);
            std::fs::remove_file(&path).unwrap();
            assert!(wrong.is_empty(), "{name}, from {first} to {second} per {per} seconds: {wrong:?}");
        }
    }

    #[test]
    fn each_frame_stays_until_the_next_one() {
        // Two seconds of red, nothing until 5 s, then blue: 30 frames per
        // second, or at uneven times.
        for uneven in [false, true] {
            let Some(path) = testutil::make_held_video("held.mp4", uneven) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let mut reader = VideoReader::open(&path).unwrap();
            let mut color = |seconds: f64| {
                let index = reader.frame_index_at(Time::from_secs_f64(seconds));
                let frame = reader.frame_at(index).unwrap().unwrap();
                assert!(frame.covers(index));
                let [red, _, blue, _] = frame.rgba_at(10, 10);
                if red > blue {
                    'r'
                } else {
                    'b'
                }
            };
            // Forward, then at random.
            let seen: String = [0.0, 1.0, 1.95, 2.5, 3.5, 4.9, 5.05, 6.0, 60.0].map(&mut color).iter().collect();
            assert_eq!(seen, "rrrrrrbbb", "uneven: {uneven}");
            let seen: String = [4.9, 5.1, 2.5, 0.2, 6.5, 3.0].map(&mut color).iter().collect();
            assert_eq!(seen, "rbrrbr", "uneven: {uneven}");
            drop(reader);
            std::fs::remove_file(&path).unwrap();
        }
    }

    /// The colours near the four corners of a picture, from the top left.
    fn corners(image: &RgbaImage) -> String {
        let at = |x: u32, y: u32| {
            let pixel = &image.pixels[((y * image.width + x) * 4) as usize..][..3];
            ["r", "g", "b"][(0..3).max_by_key(|channel| pixel[*channel]).unwrap()]
        };
        let (right, bottom) = (image.width - 4, image.height - 4);
        [at(3, 3), at(right, 3), at(3, bottom), at(right, bottom)].concat()
    }

    #[test]
    fn turned_videos_are_shown_as_ffmpeg_shows_them() {
        for (degrees, turns) in [(0, 0), (-90, 1), (180, 2), (90, 3)] {
            let Some((video, shown)) = testutil::make_turned_video(degrees) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let first = |path: &Path| {
                let mut reader = VideoReader::open(path).unwrap();
                let image = reader.frame_at(0).unwrap().unwrap().to_rgba(1000);
                image.turned(reader.turns())
            };
            let (ours, expected) = (first(&video), first(&shown));
            let info = probe::probe(&video).unwrap().video.unwrap();
            std::fs::remove_file(&video).unwrap();
            std::fs::remove_file(&shown).unwrap();
            assert_eq!(info.turns, turns, "{degrees} degrees");
            assert_eq!((info.width, info.height), (expected.width, expected.height));
            assert_eq!((ours.width, ours.height), (expected.width, expected.height));
            assert_eq!(corners(&ours), corners(&expected), "{degrees} degrees");
        }
    }

    #[test]
    fn photos_are_turned_as_their_camera_says() {
        // The even ones up to 4, then the odd ones, are mirrored too.
        for (orientation, turns) in [(1, 0), (6, 1), (3, 2), (8, 3), (2, 0), (7, 1), (4, 2), (5, 3)] {
            let Some(path) = testutil::make_test_image("photo.jpg", "red") else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            testutil::set_exif_orientation(&path, orientation);
            let info = probe::probe(&path).unwrap().video.unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(info.turns, turns, "orientation {orientation}");
            assert_eq!((info.width, info.height), if turns % 2 == 1 { (48, 64) } else { (64, 48) });
        }
    }

    #[test]
    fn the_end_of_a_transport_stream_is_reached_from_its_last_key_frame() {
        let Some(path) = testutil::make_long_group_video("group.ts") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        // Straight there, then near the start, each with a new reader.
        for seconds in [7.5, 1.0, 100.0] {
            let mut reader = VideoReader::open(&path).unwrap();
            let index = reader.frame_index_at(Time::from_secs_f64(seconds));
            for index in [index, 10, index] {
                let frame = reader.frame_at(index).unwrap();
                assert!(frame.is_some_and(|frame| frame.covers(index)), "frame {index}");
            }
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_frame_that_does_not_tell_its_time_is_not_the_first_one() {
        // A seek near the end of this file leads to such a frame.
        let source = "testsrc2=size=320x240:rate=30000/1001:duration=10.01";
        let coding = ["-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-b:v", "2M", "-f", "vob"];
        let Some(path) = testutil::make_coded_video("untimed.mpg", source, &coding) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open(&path).unwrap();
        let step = reader.step();
        for number in [297, 100, 20] {
            assert_eq!(reader.frame_at(number * step).unwrap().unwrap().index, number * step);
        }
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_raw_video_is_read_again_to_go_elsewhere() {
        // FFmpeg cannot seek in it. The graphics card refuses the second one.
        for format in ["yuv420p", "yuv444p"] {
            let source = "testsrc2=size=320x180:rate=25:duration=12";
            let coding = ["-pix_fmt", format, "-c:v", "libx264", "-g", "25"];
            let Some(path) = testutil::make_coded_video("raw.h264", source, &coding) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            for open in [VideoReader::open, VideoReader::open_fast] {
                let mut reader = open(&path).unwrap();
                for seconds in [0, 6, 0, 11, 2] {
                    let index = reader.frame_index_at(Time::from_secs(seconds));
                    assert_eq!(reader.frame_at(index).unwrap().unwrap().index, index, "{format}");
                }
            }
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn threads_do_not_change_the_frames() {
        let Some(path) = testutil::make_test_video("threads.mp4", 3.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let (mut single, mut several) =
            (VideoReader::open(&path).unwrap(), VideoReader::open_with(&path, false, 4).unwrap());
        for target in [0, 1, 2, 30, 5, 6, 70, 74, 200, 0] {
            assert!(single.frame_at(target).unwrap() == several.frame_at(target).unwrap(), "frame {target}");
        }
        drop((single, several));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_graphics_card_that_gives_up_is_replaced_where_it_was() {
        let Some(path) = testutil::make_keyed_video("gives-up.mp4") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = VideoReader::open(&path).unwrap();
        // While it was on its way to a frame.
        reader.seek(90);
        let first = reader.decode_next().unwrap().unwrap().index;
        assert!(first > 0 && first <= 90, "{first}");
        assert!(reader.fall_back_to_software());
        assert_eq!(reader.decode_next().unwrap().unwrap().index, first);
        // Between two frames.
        reader.frame_at(40).unwrap();
        assert!(reader.fall_back_to_software());
        assert_eq!(reader.frame_at(41).unwrap().unwrap().index, 41);
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn nothing_is_lost_of_a_stream_the_gpu_refuses() {
        // Transport streams have no index: a seek can lead past the key frame.
        for name in ["refused.ts", "refused.mp4"] {
            let Some(path) = testutil::make_long_full_chroma_video(name) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            for first in [0, 1, 30, 60] {
                let (mut software, mut fast) =
                    (VideoReader::open(&path).unwrap(), VideoReader::open_fast(&path).unwrap());
                for target in first..first + 35 {
                    let [expected, frame] = [&mut software, &mut fast].map(|reader| reader.frame_at(target).unwrap());
                    assert!(frame == expected, "{name}: frame {target} from {first}");
                }
            }
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn enormous_pictures_are_scaled_down() {
        assert_eq!(within_limits((8192, 8192)), (8192, 8192));
        assert_eq!(within_limits((12_000, 9000)), (8192, 6144));
        assert_eq!(within_limits((2, 90_000)), (1, 8192));
        let source = "color=red:size=9000x20";
        for (name, format) in [("wide.png", "rgba"), ("wide.png", "rgb24")] {
            let Some(path) = testutil::make_picture(name, source, format) else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let frame = VideoReader::open(&path).unwrap().frame_at(0).unwrap().unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!((frame.width, frame.height), (8192, 18), "{format}");
            assert_eq!(frame.planes[0].len(), 8192 * 18 * 4);
            assert!(frame.rgba_at(8000, 10)[0] > 0.95);
        }
        let tall = VideoFrame {
            width: 100,
            height: 8000,
            layout: PixelLayout::Rgba,
            matrix: ColorMatrix::Bt709,
            full_range: true,
            planes: vec![vec![9; 100 * 8000 * 4]],
            index: 0,
            end: 1,
        };
        let small = tall.to_rgba(192);
        assert!(small.height <= 2048 && small.width == 25, "{}x{}", small.width, small.height);
    }

    #[test]
    fn colours_survive_the_formats_that_have_to_be_converted() {
        // Full range in 4:2:2, as old cameras write, then RGB.
        for (name, coding) in [
            ("range.mkv", ["-c:v", "mjpeg", "-pix_fmt", "yuvj422p"]),
            ("rgb.mkv", ["-c:v", "ffv1", "-pix_fmt", "bgr0"]),
            ("grey.mkv", ["-c:v", "ffv1", "-pix_fmt", "gray"]),
        ] {
            for (color, expected) in
                [("white", [1.0; 3]), ("black", [0.0; 3]), ("red", [1.0, 0.0, 0.0]), ("0x00FF00", [0.0, 1.0, 0.0])]
            {
                let source = format!("color={color}:size=1280x720:rate=25:duration=0.2,format=gbrp");
                let Some(path) = testutil::make_coded_video(name, &source, &coding) else {
                    eprintln!("ffmpeg executable not found: skipped");
                    return;
                };
                let frame = VideoReader::open(&path).unwrap().frame_at(1).unwrap().unwrap();
                std::fs::remove_file(&path).unwrap();
                let actual = frame.rgba_at(600, 300);
                if name == "rgb.mkv" || color == "white" || color == "black" {
                    let close = (0..3).all(|channel| (actual[channel] - expected[channel]).abs() < 0.03);
                    assert!(close, "{name}, {color}: {actual:?}");
                }
            }
        }
    }
}
