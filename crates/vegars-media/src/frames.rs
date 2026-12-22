//! Decoded video frames around the playhead.
//!
//! [`FrameCache::frame`] never blocks. It tells the decoding thread of the
//! media where the playhead is and which way it is going, and returns what
//! is already decoded. Each media has its own thread, which keeps a window
//! of frames ready around the requested position: ahead of it when playing
//! forward, behind it when playing in reverse. All frames share one
//! least-recently-used cache bounded in bytes, so scrubbing back to a place
//! just visited is instant.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use vegars_core::Time;

use crate::video::{VideoFrame, VideoReader};

/// Frames kept ready past the playhead in the direction of playback.
const AHEAD: i64 = 12;
/// In reverse, how far back a refill decodes: going back means decoding a
/// whole run of frames forward from a key frame, so it is done in batches.
const REVERSE_BATCH: i64 = 48;
/// How far from the requested frame a substitute may be, in frames.
const NEAREST: i64 = 6;
/// Default memory budget of the cache.
pub const DEFAULT_BUDGET: usize = 512 * 1024 * 1024;

type Waker = Arc<dyn Fn() + Send + Sync>;
type Key = (Arc<Path>, i64);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The protected state stays consistent even if a holder panicked.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Frames of every media, least recently used first.
struct Store {
    frames: HashMap<Key, Arc<VideoFrame>>,
    recency: VecDeque<Key>,
    bytes: usize,
    budget: usize,
}

impl Store {
    fn touch(&mut self, key: &Key) {
        if let Some(position) = self.recency.iter().rposition(|recent| recent == key) {
            self.recency.remove(position);
        }
        self.recency.push_back(key.clone());
    }

    fn get(&mut self, key: &Key) -> Option<Arc<VideoFrame>> {
        let frame = self.frames.get(key).cloned()?;
        self.touch(key);
        Some(frame)
    }

    fn insert(&mut self, key: Key, frame: Arc<VideoFrame>) {
        self.bytes += frame.byte_size();
        if let Some(replaced) = self.frames.insert(key.clone(), frame) {
            self.bytes -= replaced.byte_size();
        }
        self.touch(&key);
        // Always keep the frame just inserted, even if it alone exceeds the budget.
        while self.bytes > self.budget && self.recency.len() > 1 {
            if let Some(oldest) = self.recency.pop_front() {
                if let Some(evicted) = self.frames.remove(&oldest) {
                    self.bytes -= evicted.byte_size();
                }
            }
        }
    }
}

/// What a media stream looks like, known once its decoding thread opened it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamInfo {
    pub frame_rate: f64,
    pub still: bool,
    /// Name of the GPU back-end decoding the stream, if any.
    pub hardware: Option<&'static str>,
}

/// Where the playhead is in a media, as seen by its decoding thread.
#[derive(Default)]
struct Request {
    target: i64,
    reverse: bool,
    /// Incremented by every new request.
    generation: u64,
    shutdown: bool,
}

struct Shared {
    store: Mutex<Store>,
    waker: Mutex<Option<Waker>>,
}

struct Worker {
    request: Arc<(Mutex<Request>, Condvar)>,
    /// `Some` once the file is opened; `Err` if it has no readable video.
    info: Arc<Mutex<Option<Result<StreamInfo, ()>>>>,
    thread: Option<thread::JoinHandle<()>>,
}

pub struct FrameCache {
    shared: Arc<Shared>,
    workers: Mutex<HashMap<PathBuf, Worker>>,
}

impl Default for FrameCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }
}

impl FrameCache {
    /// A cache holding at most `budget` bytes of decoded frames.
    pub fn with_budget(budget: usize) -> Self {
        let store = Store { frames: HashMap::new(), recency: VecDeque::new(), bytes: 0, budget };
        Self {
            shared: Arc::new(Shared { store: Mutex::new(store), waker: Mutex::new(None) }),
            workers: Mutex::new(HashMap::new()),
        }
    }

    /// Function called from the decoding threads when new frames are ready.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.waker) = Some(Arc::new(waker));
    }

    /// Stream properties of `path`, once its decoding thread has opened it.
    pub fn info(&self, path: &Path) -> Option<StreamInfo> {
        lock(&self.workers).get(path).and_then(|worker| (*lock(&worker.info))?.ok())
    }

    /// Name of the GPU back-end decoding `path`, once known. `None` while it
    /// is decoded in software.
    pub fn hardware(&self, path: &Path) -> Option<&'static str> {
        self.info(path)?.hardware
    }

    /// Whether `path` turned out to have no readable video.
    pub fn has_failed(&self, path: &Path) -> bool {
        lock(&self.workers).get(path).is_some_and(|worker| matches!(*lock(&worker.info), Some(Err(()))))
    }

    /// Try the files that could not be opened again the next time they are
    /// asked for: they may have come back, with an external drive for example.
    pub fn retry_failed(&self) {
        lock(&self.workers).retain(|_, worker| !matches!(*lock(&worker.info), Some(Err(()))));
    }

    /// Bytes of decoded frames currently held.
    pub fn bytes(&self) -> usize {
        lock(&self.shared.store).bytes
    }

    /// The frame of `path` shown at `source` (a position in the media), or
    /// the closest one already decoded. `reverse` tells which side of the
    /// position should be decoded next. Returns `None` while nothing close
    /// enough is ready: ask again when woken.
    pub fn frame(&self, path: &Path, source: Time, reverse: bool) -> Option<Arc<VideoFrame>> {
        let mut workers = lock(&self.workers);
        let worker = workers.entry(path.to_owned()).or_insert_with(|| self.spawn(path));
        let info = (*lock(&worker.info))?.ok()?;
        let target =
            if info.still { 0 } else { (source.as_secs_f64().max(0.0) * info.frame_rate + 1e-6).floor() as i64 };
        {
            let (request, wake) = &*worker.request;
            let mut request = lock(request);
            if request.target != target || request.reverse != reverse || request.generation == 0 {
                request.target = target;
                request.reverse = reverse;
                request.generation += 1;
                wake.notify_one();
            }
        }
        drop(workers);

        let path: Arc<Path> = Arc::from(path);
        let mut store = lock(&self.shared.store);
        // Exact frame first, then the nearest ones, earlier before later.
        let candidates = std::iter::once(0).chain((1..=NEAREST).flat_map(|distance| [-distance, distance]));
        candidates.map(|offset| (Arc::clone(&path), target + offset)).find_map(|key| store.get(&key))
    }

    fn spawn(&self, path: &Path) -> Worker {
        let request = Arc::new((Mutex::new(Request::default()), Condvar::new()));
        let info = Arc::new(Mutex::new(None));
        let (shared, worker_request, worker_info) = (Arc::clone(&self.shared), Arc::clone(&request), Arc::clone(&info));
        let path = path.to_owned();
        let thread = thread::Builder::new()
            .name("vegars-video".to_owned())
            .spawn(move || decode_loop(&path, &shared, &worker_request, &worker_info))
            .ok();
        Worker { request, info, thread }
    }
}

impl Drop for FrameCache {
    fn drop(&mut self) {
        let mut workers = lock(&self.workers);
        for worker in workers.values() {
            lock(&worker.request.0).shutdown = true;
            worker.request.1.notify_all();
        }
        for worker in workers.values_mut() {
            if let Some(thread) = worker.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Frames to have ready for a request: `(first, last, where to start decoding)`.
fn window(target: i64, reverse: bool) -> (i64, i64, i64) {
    if reverse {
        ((target - AHEAD).max(0), target + 1, (target - REVERSE_BATCH).max(0))
    } else {
        (target, target + AHEAD, target)
    }
}

/// Body of the decoding thread of one media.
fn decode_loop(
    path: &Path,
    shared: &Shared,
    request: &(Mutex<Request>, Condvar),
    info: &Mutex<Option<Result<StreamInfo, ()>>>,
) {
    let wake_ui = || {
        let waker = lock(&shared.waker).clone();
        if let Some(waker) = waker {
            waker();
        }
    };
    let mut reader = match VideoReader::open_accelerated(path) {
        Ok(reader) => reader,
        Err(_) => {
            *lock(info) = Some(Err(()));
            wake_ui();
            return;
        }
    };
    let mut stream =
        StreamInfo { frame_rate: reader.frame_rate(), still: reader.is_still(), hardware: reader.hardware() };
    *lock(info) = Some(Ok(stream));
    wake_ui();

    let key_path: Arc<Path> = Arc::from(path);
    let cached = |index: i64| lock(&shared.store).frames.contains_key(&(Arc::clone(&key_path), index));
    // Index of the last frame of the stream, once the end has been reached.
    let mut last_frame: Option<i64> = None;
    let mut seen = 0;

    loop {
        let (target, reverse) = {
            let (state, wake) = request;
            let mut state = lock(state);
            while state.generation == seen && !state.shutdown {
                state = wake.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.shutdown {
                return;
            }
            seen = state.generation;
            (state.target, state.reverse)
        };

        let (first, last, refill_from) = window(target, reverse);
        let last = last_frame.map_or(last, |end| last.min(end));
        let Some(first_missing) = (first..=last).find(|index| !cached(*index)) else { continue };
        let mut index = if reverse { refill_from.min(first_missing) } else { first_missing };
        while index <= last {
            let mut store_frame = |frame: &Arc<VideoFrame>| {
                lock(&shared.store).insert((Arc::clone(&key_path), frame.index), Arc::clone(frame));
            };
            let reached = match reader.read_to(index, &mut store_frame) {
                Ok(Some(frame)) => frame.index,
                _ => break,
            };
            if stream.hardware != reader.hardware() {
                // Decoding turned out to be done in software after all.
                stream.hardware = reader.hardware();
                *lock(info) = Some(Ok(stream));
            }
            if reached >= target.min(last) {
                // The frame on screen is ready: show it before decoding further.
                wake_ui();
            }
            if reached < index {
                // The stream ends before `index`.
                last_frame = Some(reached);
                break;
            }
            let (state, _) = request;
            let state = lock(state);
            if state.shutdown {
                return;
            }
            // The playhead jumped elsewhere: drop this window for the new one.
            if state.generation != seen && (state.target - target).abs() > AHEAD {
                break;
            }
            drop(state);
            index = reached + 1;
        }
        wake_ui();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::color::ColorMatrix;
    use crate::testutil;
    use crate::video::PixelLayout;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// Ask like a renderer would, frame after frame, until the exact frame is there.
    fn wait_for(cache: &FrameCache, path: &Path, source: Time, reverse: bool, index: i64) -> Arc<VideoFrame> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(frame) = cache.frame(path, source, reverse).filter(|frame| frame.index == index) {
                return frame;
            }
            assert!(!cache.has_failed(path), "the media could not be opened");
            assert!(Instant::now() < deadline, "frame {index} never arrived");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_until(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(Instant::now() < deadline, "condition never met");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn blank(index: i64, bytes: usize) -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            width: 2,
            height: 2,
            layout: PixelLayout::Rgba,
            matrix: ColorMatrix::Bt709,
            full_range: true,
            planes: vec![vec![0; bytes]],
            index,
        })
    }

    #[test]
    fn the_store_evicts_the_least_recently_used_frames_by_size() {
        let path: Arc<Path> = Arc::from(Path::new("clip.mp4"));
        let key = |index: i64| (Arc::clone(&path), index);
        let mut store = Store { frames: HashMap::new(), recency: VecDeque::new(), bytes: 0, budget: 300 };
        for index in 0..3 {
            store.insert(key(index), blank(index, 100));
        }
        assert_eq!(store.bytes, 300);

        // Frame 0 is used, so frame 1 is the oldest when room is needed.
        assert!(store.get(&key(0)).is_some());
        store.insert(key(3), blank(3, 100));
        assert!(store.get(&key(1)).is_none());
        assert!(store.get(&key(0)).is_some() && store.get(&key(2)).is_some() && store.get(&key(3)).is_some());
        assert_eq!(store.bytes, 300);

        // A frame larger than the whole budget still gets in, alone.
        store.insert(key(9), blank(9, 1000));
        assert_eq!((store.frames.len(), store.bytes), (1, 1000));
    }

    #[test]
    fn windows_lead_the_playhead_in_its_direction() {
        assert_eq!(window(100, false), (100, 112, 100));
        assert_eq!(window(100, true), (88, 101, 52));
        assert_eq!(window(5, true), (0, 6, 0));
    }

    #[test]
    fn frames_arrive_without_blocking_and_are_prefetched() {
        let Some(path) = testutil::make_test_video("frames.mp4", 3.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        // The first call returns at once, with nothing yet.
        assert!(cache.frame(&path, secs(1.0), false).is_none());

        let frame = wait_for(&cache, &path, secs(1.0), false, 25);
        assert_eq!((frame.width, frame.height), (320, 180));
        let info = cache.info(&path).unwrap();
        assert_eq!((info.frame_rate, info.still), (25.0, false));
        // On the GPU the frames come down as NV12. Which of the two decodes is
        // settled just after the first frame is out.
        wait_until(|| cache.hardware(&path).is_some() == (frame.layout == PixelLayout::Nv12));
        // The frames that follow are decoded ahead of the playhead.
        let key_path: Arc<Path> = Arc::from(path.as_path());
        let has = |index: i64| lock(&cache.shared.store).frames.contains_key(&(Arc::clone(&key_path), index));
        wait_until(|| has(25 + AHEAD));
        assert!(cache.bytes() >= 13 * frame.byte_size());

        // Scrubbing backwards decodes behind the playhead.
        wait_for(&cache, &path, secs(2.4), true, 60);
        wait_until(|| (60 - AHEAD..=60).all(has));

        // Past the end, the last frame stands in.
        let deadline = Instant::now() + Duration::from_secs(20);
        let last = loop {
            if let Some(frame) = cache.frame(&path, secs(3.2), false) {
                break frame;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(last.index, 74);
        drop(cache);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_still_image_is_its_single_frame_at_any_position() {
        let Some(path) = testutil::make_test_image("frames.png", "blue") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        let frame = wait_for(&cache, &path, secs(42.0), false, 0);
        assert_eq!(frame.layout, PixelLayout::Rgba);
        assert_eq!(cache.info(&path).map(|info| info.still), Some(true));
        drop(cache);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn files_without_video_fail_quietly() {
        let cache = FrameCache::default();
        let path = Path::new("Z:/vegars/missing.mp4");
        assert!(cache.frame(path, Time::ZERO, false).is_none());
        wait_until(|| cache.has_failed(path));
        assert!(cache.frame(path, Time::ZERO, false).is_none());
        assert_eq!(cache.info(path), None);

        cache.retry_failed();
        assert!(!cache.has_failed(path));
        assert!(cache.frame(path, Time::ZERO, false).is_none());
        wait_until(|| cache.has_failed(path));
    }
}
