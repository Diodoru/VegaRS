//! Proxies: small copies of heavy videos, for a smooth preview.
//!
//! A proxy has the timing of its original, frame for frame, so that one can
//! stand for the other at any moment. It has a key frame every few frames:
//! playing it backwards or jumping around costs next to nothing. Exports never
//! see proxies, which are only known to the preview.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling;
use ffmpeg_next::{encoder, frame, Packet, Rational};
use vegars_core::FrameRate;

use crate::encode::drain;
use crate::encoders::{available_encoders, open_or_fall_back, RateControl, VideoCodec, VideoFormat, FALLBACK};
use crate::error::MediaError;
use crate::media_cache::MediaCache;
use crate::video::{PixelLayout, VideoFrame, VideoReader};

/// Smallest side of the proxies, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProxySize {
    #[default]
    P540,
    P720,
}

impl ProxySize {
    pub const ALL: [Self; 2] = [Self::P540, Self::P720];

    pub fn pixels(self) -> u32 {
        match self {
            Self::P540 => 540,
            Self::P720 => 720,
        }
    }

    /// Whether a video of this size is worth a proxy.
    pub fn is_useful_for(self, width: u32, height: u32) -> bool {
        width.min(height) > self.pixels()
    }

    /// Size of the proxy of a video: same shape, even sides.
    fn fit(self, width: u32, height: u32) -> (u32, u32) {
        let scale = f64::from(self.pixels()) / f64::from(width.min(height).max(1));
        let side = |pixels: u32| ((f64::from(pixels) * scale / 2.0).round() as u32 * 2).max(2);
        (side(width), side(height))
    }
}

/// Frames between two key frames.
const KEY_INTERVAL: u32 = 12;
/// Compression of the proxies: visible on a still picture, not in motion.
const QUALITY: u8 = 26;

/// Frames decoded ahead of the one being encoded.
const DECODED_AHEAD: usize = 4;

/// A decoded frame as FFmpeg takes it.
fn to_av_frame(source: &VideoFrame) -> Option<frame::Video> {
    let format = match source.layout {
        PixelLayout::Yuv420p => Pixel::YUV420P,
        PixelLayout::Nv12 => Pixel::NV12,
        PixelLayout::Rgba => return None,
    };
    let mut target = frame::Video::new(format, source.width, source.height);
    for (plane, data) in source.planes.iter().enumerate() {
        let (width, _, bytes) = source.plane_size(plane);
        let (row, stride) = ((width * bytes) as usize, target.stride(plane));
        for (to, from) in target.data_mut(plane).chunks_mut(stride).zip(data.chunks(row)) {
            to[..from.len()].copy_from_slice(from);
        }
    }
    Some(target)
}

/// The encoder at work, with what depends on the first frame.
struct Writer {
    output: ffmpeg::format::context::Output,
    video: encoder::video::Encoder,
    scaler: scaling::Context,
    source: (Pixel, u32, u32),
    target: (Pixel, u32, u32),
    /// Time bases of the encoder and of the stream in the file.
    bases: (Rational, Rational),
    written: i64,
}

impl Writer {
    fn create(path: &Path, first: &VideoFrame, frame_rate: FrameRate, size: ProxySize) -> Result<Self, MediaError> {
        let on_error = MediaError::ffmpeg(path);
        let (width, height) = size.fit(first.width, first.height);
        let format = VideoFormat {
            matrix: first.matrix,
            full_range: first.full_range,
            key_interval: Some(KEY_INTERVAL),
            ..VideoFormat::export(width, height, frame_rate, RateControl::Quality(QUALITY))
        };
        // The graphics card if it can: the processor is needed elsewhere.
        let mut h264 = available_encoders().iter().filter(|encoder| encoder.codec == VideoCodec::H264);
        let wanted = h264.find(|encoder| encoder.is_hardware()).copied().unwrap_or(FALLBACK);
        // The extension of an unfinished file says nothing of its format.
        let mut output = ffmpeg::format::output_as(path, "mp4").map_err(&on_error)?;
        let global_header = output.format().flags().contains(ffmpeg::format::Flags::GLOBAL_HEADER);
        let (used, video) = open_or_fall_back(wanted, &format, global_header)?;
        let base = Rational::new(frame_rate.den as i32, frame_rate.num as i32);
        {
            let mut stream = output.add_stream(video.codec()).map_err(&on_error)?;
            stream.set_parameters(&video);
            stream.set_time_base(base);
            stream.set_avg_frame_rate(base.invert());
        }
        output.write_header().map_err(&on_error)?;
        let stream_base = output.stream(0).map_or(base, |stream| stream.time_base());
        let source = match first.layout {
            PixelLayout::Nv12 => Pixel::NV12,
            _ => Pixel::YUV420P,
        };
        let target = (used.pixel_format(), width, height);
        let scaler = scaling::Context::get(
            source,
            first.width,
            first.height,
            target.0,
            width,
            height,
            scaling::Flags::FAST_BILINEAR,
        )
        .map_err(&on_error)?;
        let source = (source, first.width, first.height);
        Ok(Self { output, video, scaler, source, target, bases: (base, stream_base), written: 0 })
    }

    /// Write `picture` as the frames up to `index`, included: the original may
    /// have skipped some.
    fn write_up_to(&mut self, index: i64, picture: &VideoFrame) -> Result<(), ffmpeg::Error> {
        let source = to_av_frame(picture).ok_or(ffmpeg::Error::InvalidData)?;
        if (source.format(), source.width(), source.height()) != self.source {
            // The decoder went from the graphics card to the processor.
            self.source = (source.format(), source.width(), source.height());
            let (from, to) = (self.source, self.target);
            self.scaler =
                scaling::Context::get(from.0, from.1, from.2, to.0, to.1, to.2, scaling::Flags::FAST_BILINEAR)?;
        }
        let mut small = frame::Video::empty();
        self.scaler.run(&source, &mut small)?;
        while self.written <= index {
            small.set_pts(Some(self.written));
            self.written += 1;
            self.video.send_frame(&small)?;
            self.drain()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), ffmpeg::Error> {
        drain!(self.video, self.output, 0, self.bases.0, self.bases.1, Some(1))
    }

    fn finish(mut self) -> Result<(), ffmpeg::Error> {
        self.video.send_eof()?;
        self.drain()?;
        self.output.write_trailer()
    }
}

/// How the making of a proxy ended.
#[derive(Debug, PartialEq)]
enum Made {
    Whole,
    Stopped,
}

/// Write the proxy of `original` to `path`. `go_on` is told the number of the
/// frame just done, and returns `false` to stop.
fn make_proxy(
    original: &Path,
    path: &Path,
    size: ProxySize,
    go_on: &mut dyn FnMut(i64) -> bool,
) -> Result<Made, MediaError> {
    let mut reader = VideoReader::open_accelerated(original)?;
    let first = reader.frame_at(0)?.ok_or_else(|| MediaError::NoVideo(original.to_owned()))?;
    let mut writer = Writer::create(path, &first, reader.exact_frame_rate(), size)?;
    let on_error = MediaError::ffmpeg(path);
    // Decoding and encoding both take time: they go on together, a few
    // frames apart.
    let whole = thread::scope(|scope| {
        let (sender, decoded) = crossbeam_channel::bounded::<Arc<VideoFrame>>(DECODED_AHEAD);
        let mut position = first.index;
        let decoding = scope.spawn(move || -> Result<(), MediaError> {
            while let Some(frame) = reader.frame_at(position + 1)? {
                // The end gives the last frame again. The other side may
                // have been stopped.
                if frame.index <= position || sender.send(Arc::clone(&frame)).is_err() {
                    break;
                }
                position = frame.index;
            }
            Ok(())
        });
        let mut current = first;
        loop {
            // Each frame lasts until the next one.
            let next = decoded.recv().ok();
            let last = next.as_ref().map_or(current.index, |next| next.index - 1);
            writer.write_up_to(last, &current).map_err(&on_error)?;
            if !go_on(last) {
                return Ok(false);
            }
            match next {
                Some(next) => current = next,
                // A read that failed is not the end of the video.
                None => return decoding.join().unwrap_or(Ok(())).map(|()| true),
            }
        }
    });
    if !whole? {
        return Ok(Made::Stopped);
    }
    writer.finish().map_err(&on_error)?;
    Ok(Made::Whole)
}

/// Where the proxy of a media is at.
#[derive(Clone, Debug, PartialEq)]
pub enum ProxyState {
    Waiting,
    /// Fraction done, `0.0..=1.0`.
    Working(f32),
    Ready(PathBuf),
    /// It could not be made: the original is used.
    Failed,
}

struct State {
    size: ProxySize,
    /// Changes when everything asked before becomes pointless.
    round: u64,
    media: HashMap<PathBuf, ProxyState>,
    /// Media waiting, with their duration in frames.
    queue: VecDeque<(PathBuf, i64)>,
}

struct Shared {
    cache: Arc<MediaCache>,
    state: Mutex<State>,
    changed: Condvar,
    paused: AtomicBool,
    shutdown: AtomicBool,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent even if a holder panicked.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Note where `media` is at, unless that was asked for in an earlier round.
    fn set(&self, round: u64, media: &Path, state: ProxyState) {
        let mut all = self.lock();
        if all.round == round {
            all.media.insert(media.to_owned(), state);
        }
        drop(all);
        let waker = self.waker.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    /// The proxy of `media`, made if it is not in the cache. `None` when
    /// it was interrupted.
    fn proxy_of(&self, media: &Path, frames: i64, size: ProxySize, round: u64) -> Result<Option<PathBuf>, MediaError> {
        let unreadable = || MediaError::NoVideo(media.to_owned());
        let key = self.cache.key(media).ok_or_else(unreadable)?;
        if let Some(found) = self.cache.open_proxy(&key, size.pixels()) {
            return Ok(Some(found));
        }
        let unfinished = self.cache.unfinished_proxy(&key, size.pixels());
        let mut told = 0.0;
        let made = make_proxy(media, &unfinished, size, &mut |frame| {
            let done = ((frame + 1) as f32 / frames.max(1) as f32).min(0.99);
            if done - told >= 0.01 {
                told = done;
                self.set(round, media, ProxyState::Working(done));
            }
            let stopped = || self.shutdown.load(Ordering::Relaxed) || self.lock().round != round;
            while self.paused.load(Ordering::Relaxed) && !stopped() {
                thread::sleep(Duration::from_millis(20));
            }
            !stopped()
        });
        let kept = match made {
            Ok(Made::Whole) => {
                self.cache.keep_proxy(&unfinished, &key, size.pixels()).map(Some).map_err(|_| unreadable())
            }
            Ok(Made::Stopped) => Ok(None),
            Err(error) => Err(error),
        };
        if !matches!(kept, Ok(Some(_))) {
            let _ = std::fs::remove_file(&unfinished);
        }
        kept
    }
}

fn run(shared: &Shared) {
    loop {
        let (media, frames, size, round) = {
            let mut state = shared.lock();
            loop {
                if shared.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                if let Some((media, frames)) = state.queue.pop_front() {
                    break (media, frames, state.size, state.round);
                }
                state = shared.changed.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        match shared.proxy_of(&media, frames, size, round) {
            Ok(Some(path)) => shared.set(round, &media, ProxyState::Ready(path)),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(media = %media.display(), %error, "no proxy");
                shared.set(round, &media, ProxyState::Failed);
            }
        }
    }
}

/// Makes proxies one after the other in the background, and knows those that
/// are ready.
pub struct ProxyLibrary {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ProxyLibrary {
    pub fn new(cache: Arc<MediaCache>, size: ProxySize) -> Self {
        let state = State { size, round: 0, media: HashMap::new(), queue: VecDeque::new() };
        let shared = Arc::new(Shared {
            cache,
            state: Mutex::new(state),
            changed: Condvar::new(),
            paused: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            waker: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new().name("vegars-proxies".to_owned()).spawn(move || run(&worker_shared)).ok();
        Self { shared, worker }
    }

    /// Function called from the background when something changed.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *self.shared.waker.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(waker));
    }

    pub fn size(&self) -> ProxySize {
        self.shared.lock().size
    }

    /// Make proxies of another size from now on.
    pub fn set_size(&self, size: ProxySize) {
        if self.size() != size {
            self.stop();
            self.shared.lock().size = size;
        }
    }

    /// Ask for the proxy of `media`, a video of `frames` frames. Does nothing
    /// when it was already asked for.
    pub fn request(&self, media: &Path, frames: i64) {
        let mut state = self.shared.lock();
        if !state.media.contains_key(media) {
            state.media.insert(media.to_owned(), ProxyState::Waiting);
            state.queue.push_back((media.to_owned(), frames));
            self.shared.changed.notify_one();
        }
    }

    /// Forget what was asked for, and interrupt the proxy being made.
    pub fn stop(&self) {
        let mut state = self.shared.lock();
        state.round += 1;
        state.media.clear();
        state.queue.clear();
    }

    /// Leave the disk and the graphics card alone for a while.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    pub fn state(&self, media: &Path) -> Option<ProxyState> {
        self.shared.lock().media.get(media).cloned()
    }

    /// The proxy of `media`, once it is ready.
    pub fn ready(&self, media: &Path) -> Option<PathBuf> {
        match self.state(media)? {
            ProxyState::Ready(path) => Some(path),
            _ => None,
        }
    }
}

impl Drop for ProxyLibrary {
    fn drop(&mut self) {
        {
            // Under the lock, for the worker not to miss it before it waits.
            let _state = self.shared.lock();
            self.shared.shutdown.store(true, Ordering::Relaxed);
            self.shared.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::probe::probe;
    use crate::testutil;

    fn library(name: &str) -> (ProxyLibrary, PathBuf) {
        let folder = testutil::temp_path(name);
        (ProxyLibrary::new(Arc::new(MediaCache::new(&folder, u64::MAX)), ProxySize::P540), folder)
    }

    fn wait(library: &ProxyLibrary, media: &Path) -> ProxyState {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match library.state(media) {
                Some(state @ (ProxyState::Ready(_) | ProxyState::Failed)) => return state,
                _ => assert!(Instant::now() < deadline, "the proxy never came"),
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn proxies_keep_the_shape_and_are_only_made_of_larger_videos() {
        let size = ProxySize::P540;
        assert_eq!(size.fit(3840, 2160), (960, 540));
        assert_eq!(size.fit(1080, 1920), (540, 960));
        assert_eq!(size.fit(2560, 1080), (1280, 540));
        assert_eq!(ProxySize::P720.fit(1366, 768), (1280, 720));
        assert!(size.is_useful_for(1920, 1080) && !size.is_useful_for(960, 540) && !size.is_useful_for(1920, 480));
    }

    /// Differences between two pictures of any sizes, at a few places.
    fn difference(a: &VideoFrame, b: &VideoFrame) -> f32 {
        let places = (1..8).flat_map(|x| (1..8).map(move |y| (x, y)));
        let total: f32 = places
            .map(|(x, y)| {
                let at = |frame: &VideoFrame| frame.rgba_at(frame.width * x / 8, frame.height * y / 8);
                at(a).iter().zip(at(b)).map(|(a, b)| (a - b).abs()).sum::<f32>()
            })
            .sum();
        total / (49.0 * 3.0)
    }

    #[test]
    fn each_frame_of_a_proxy_stands_for_the_same_one_of_its_original() {
        // An odd rate, a start that is not zero, and a hole in the middle.
        let Some(original) = testutil::make_uneven_video("original.mkv") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let (library, folder) = library("proxies");
        library.request(&original, 120);
        let ProxyState::Ready(proxy) = wait(&library, &original) else { panic!("no proxy") };
        assert_eq!(library.ready(&original), Some(proxy.clone()));

        let (mut whole, mut small) = (VideoReader::open(&original).unwrap(), VideoReader::open(&proxy).unwrap());
        let info = probe(&proxy).unwrap().video.unwrap();
        assert_eq!((info.width, info.height), (960, 540));
        for millis in (0..30).rev().map(|step| step * 130) {
            let time = vegars_core::Time::from_millis(millis);
            let (index, other) = (whole.frame_index_at(time), small.frame_index_at(time));
            let expected = whole.frame_at(index).unwrap().unwrap();
            // In the hole, the reader goes to the frame after it.
            if expected.index != index {
                continue;
            }
            let actual = small.frame_at(other).unwrap().unwrap();
            assert_eq!(actual.index, other);
            let difference = difference(&expected, &actual);
            assert!(difference < 0.04, "at {millis} ms: {difference}");
        }
        drop((whole, small, library));

        // Another session finds it at once.
        let again = ProxyLibrary::new(Arc::new(MediaCache::new(&folder, u64::MAX)), ProxySize::P540);
        again.request(&original, 120);
        assert_eq!(wait(&again, &original), ProxyState::Ready(proxy));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        drop(again);
        std::fs::remove_file(&original).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn stopping_or_failing_leaves_nothing_behind() {
        let (library, folder) = library("stopped");
        let missing = Path::new("Z:/vegars/missing.mp4");
        library.request(missing, 10);
        assert_eq!(wait(&library, missing), ProxyState::Failed);
        assert_eq!(library.ready(missing), None);

        if let Some(original) = testutil::make_uneven_video("stopped.mkv") {
            library.set_paused(true);
            library.request(&original, 120);
            thread::sleep(Duration::from_millis(300));
            assert!(library.ready(&original).is_none(), "it is paused");
            library.stop();
            assert_eq!(library.state(&original), None);
            // Dropping waits for the worker.
            drop(library);
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
            std::fs::remove_file(&original).unwrap();
        }
        std::fs::remove_dir_all(&folder).ok();
    }

    /// Windows refuses to read a locked file, as it does one on a lost drive.
    #[cfg(windows)]
    #[test]
    fn a_proxy_of_a_video_read_in_part_is_not_kept() {
        let Some(original) = testutil::make_uneven_video("cut.mkv") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let small = testutil::temp_path("cut.part");
        let mut lock = None;
        let made = make_proxy(&original, &small, ProxySize::P540, &mut |_| {
            lock.get_or_insert_with(|| {
                let file = std::fs::File::open(&original).unwrap();
                file.lock().unwrap();
                file
            });
            true
        });
        assert!(made.is_err(), "{made:?}");
        drop(lock);
        std::fs::remove_file(&original).unwrap();
        let _ = std::fs::remove_file(&small);
    }
}
