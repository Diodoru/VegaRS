//! Decoded video frames around the playhead.
//!
//! [`FrameCache::frame`] never blocks. It tells the decoding thread of the
//! media where the playhead is and which way it is going, and returns what
//! is already decoded. Each media has its own thread, which keeps a window
//! of frames ready around the requested position: ahead of it when playing
//! forward, behind it when playing in reverse. All frames share one
//! least-recently-used cache bounded in bytes, so scrubbing back to a place
//! just visited is instant.
//!
//! A picture can need several frames of one media at once: both sides of a
//! crossfade between two parts of a recording, for example. Each then has its
//! own decoder, that follows it from picture to picture ([`choose_lane`]).
//!
//! [`FramePool`] is the counterpart for exports, which wait for each frame.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use vegars_core::Time;

use crate::ahead::AheadReader;
use crate::error::MediaError;
use crate::video::{index_at, VideoFrame, VideoReader};

/// Frames kept ready past the playhead in the direction of playback.
const AHEAD: i64 = 12;
/// In reverse, how far back a refill decodes: going back means decoding a
/// whole run of frames forward from a key frame, so it is done in batches.
const REVERSE_BATCH: i64 = 48;
/// Videos that can be on screen together with their frames all kept ready.
const SHARE: usize = 2;
/// How far from the requested frame a substitute may be, in frames.
const NEAREST: i64 = 6;
/// Pictures per second to expect at least. The recording of a screen can hardly
/// move, then be busy: what its average leads to would not fit in memory.
const SLOWEST: f64 = 24.0;
/// Default memory budget of the cache.
pub const DEFAULT_BUDGET: usize = 512 * 1024 * 1024;

/// Pictures drawn between two times a same frame is put back.
const PUT_BACK_EVERY: u64 = 30;
/// Decoders a single media can have: each moment of a recording that is on
/// screen at once needs its own, up to a split screen of three by three.
const LANES: usize = 9;
/// Decoders a [`FrameCache`] keeps open besides those of the picture on screen.
/// On a graphics card, each holds up to 300 MB of its memory for a 4K video.
const OPEN_DECODERS: usize = 6;
/// Files [`FramePool`] keeps open besides those of the picture being drawn.
const OPEN_READERS: usize = 8;

/// Where a decoder of a media is, to choose which one reads a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lane {
    /// Frame last asked from it.
    target: i64,
    /// Picture it was last used for.
    picture: u64,
}

/// Which decoder should read the frame `target` for `picture`: the closest
/// one that is not busy with another frame of the same picture. `None` when a
/// new one should be opened.
fn choose_lane(lanes: &[Lane], picture: u64, target: i64) -> Option<usize> {
    let closest = |free: &dyn Fn(&Lane) -> bool| {
        let candidates = lanes.iter().enumerate().filter(|(_, lane)| free(lane));
        candidates.min_by_key(|(_, lane)| lane.target.abs_diff(target)).map(|(index, _)| index)
    };
    lanes
        .iter()
        .position(|lane| lane.target == target)
        .or_else(|| closest(&|lane| lane.picture != picture))
        .or_else(|| if lanes.len() < LANES { None } else { closest(&|_| true) })
}

type Waker = Arc<dyn Fn() + Send + Sync>;
/// A file, and the index of a frame.
type Key = (Arc<Path>, i64);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The protected state stays consistent even if a holder panicked.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Frames of every media, least recently used first.
struct Store {
    /// By index, for each file: a frame stays on screen until the next one.
    frames: HashMap<Arc<Path>, BTreeMap<i64, Arc<VideoFrame>>>,
    recency: VecDeque<Key>,
    bytes: usize,
    budget: usize,
}

impl Store {
    fn new(budget: usize) -> Self {
        Self { frames: HashMap::new(), recency: VecDeque::new(), bytes: 0, budget }
    }

    fn touch(&mut self, key: &Key) {
        if let Some(position) = self.recency.iter().rposition(|recent| recent == key) {
            self.recency.remove(position);
        }
        self.recency.push_back(key.clone());
    }

    /// The frame of `path` on screen at `index`, if it is there.
    fn peek(&self, path: &Path, index: i64) -> Option<&Arc<VideoFrame>> {
        let (_, frame) = self.frames.get(path)?.range(..=index).next_back()?;
        frame.covers(index).then_some(frame)
    }

    fn get(&mut self, path: &Arc<Path>, index: i64) -> Option<Arc<VideoFrame>> {
        let frame = self.peek(path, index).cloned()?;
        self.touch(&(Arc::clone(path), frame.index));
        Some(frame)
    }

    /// The frame on screen at `index`, or else the closest one, no further than
    /// `reach`; the one before when both sides are as close.
    fn nearest(&mut self, path: &Arc<Path>, index: i64, reach: i64) -> Option<Arc<VideoFrame>> {
        let frames = self.frames.get(path)?;
        let before = frames.range(..=index).next_back().map(|(start, frame)| ((index - frame.end + 1).max(0), *start));
        let after = frames.range(index + 1..).next().map(|(start, _)| (start - index, *start));
        let closest = before.into_iter().chain(after).min_by_key(|(distance, _)| *distance);
        let (_, start) = closest.filter(|(distance, _)| *distance <= reach)?;
        self.get(path, start)
    }

    /// The first index from `first` to `last` whose frame is not there. Those that
    /// are will soon be needed: they are the last to leave, the closest one last
    /// of all.
    fn first_missing(&mut self, path: &Arc<Path>, first: i64, last: i64) -> Option<i64> {
        let mut found = Vec::new();
        let mut index = first;
        while let Some(frame) = self.peek(path, index).filter(|_| index <= last) {
            found.push(frame.index);
            index = frame.end;
        }
        for start in found.into_iter().rev() {
            self.touch(&(Arc::clone(path), start));
        }
        (index <= last).then_some(index)
    }

    fn remove(&mut self, (path, index): &Key) {
        let Some(frames) = self.frames.get_mut(path) else { return };
        if let Some(evicted) = frames.remove(index) {
            self.bytes -= evicted.byte_size();
        }
        if frames.is_empty() {
            self.frames.remove(path);
        }
    }

    /// Put back a frame its reader still holds, but the store does not.
    fn restore(&mut self, path: &Arc<Path>, frame: &Arc<VideoFrame>) {
        if self.peek(path, frame.index).is_none() {
            self.insert(path, frame);
        }
    }

    fn insert(&mut self, path: &Arc<Path>, frame: &Arc<VideoFrame>) {
        let key = (Arc::clone(path), frame.index);
        self.bytes += frame.byte_size();
        let replaced = self.frames.entry(Arc::clone(path)).or_default().insert(frame.index, Arc::clone(frame));
        if let Some(replaced) = replaced {
            self.bytes -= replaced.byte_size();
        }
        self.touch(&key);
        // Always keep the frame just inserted, even if it alone exceeds the budget.
        while self.bytes > self.budget && self.recency.len() > 1 {
            if let Some(oldest) = self.recency.pop_front() {
                self.remove(&oldest);
            }
        }
    }
}

/// What a media stream looks like, known once its decoding thread opened it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamInfo {
    /// Units of the frame indices, per second.
    pub frame_rate: f64,
    /// Indices from one frame to the next, usually; at most those of a video at
    /// [`SLOWEST`] frames per second.
    pub step: i64,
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
    lane: Lane,
    /// Picture for which it was last put back.
    put_back: Option<u64>,
    /// Last picture this media was asked for.
    used: u64,
    request: Arc<(Mutex<Request>, Condvar)>,
    /// `Some` once the file is opened; `Err` if it has no readable video.
    info: Arc<Mutex<Option<Result<StreamInfo, ()>>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    /// Ask the decoding thread to end.
    fn stop(&self) {
        lock(&self.request.0).shutdown = true;
        self.request.1.notify_all();
    }
}

pub struct FrameCache {
    shared: Arc<Shared>,
    /// The decoders of each media; there is always at least one in a list.
    workers: Mutex<HashMap<PathBuf, Vec<Worker>>>,
    /// Number of the picture being composited.
    picture: AtomicU64,
}

impl Default for FrameCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }
}

impl FrameCache {
    /// A cache holding at most `budget` bytes of decoded frames.
    pub fn with_budget(budget: usize) -> Self {
        Self {
            shared: Arc::new(Shared { store: Mutex::new(Store::new(budget)), waker: Mutex::new(None) }),
            workers: Mutex::new(HashMap::new()),
            picture: AtomicU64::new(0),
        }
    }

    /// Function called from the decoding threads when new frames are ready.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.waker) = Some(Arc::new(waker));
    }

    /// Stream properties of `path`, once its decoding thread has opened it.
    pub fn info(&self, path: &Path) -> Option<StreamInfo> {
        lock(&self.workers).get(path).and_then(|workers| (*lock(&workers.first()?.info))?.ok())
    }

    /// Name of the GPU back-end decoding `path`, once known. `None` while it
    /// is decoded in software.
    pub fn hardware(&self, path: &Path) -> Option<&'static str> {
        self.info(path)?.hardware
    }

    /// Whether `path` turned out to have no readable video.
    pub fn has_failed(&self, path: &Path) -> bool {
        lock(&self.workers).get(path).is_some_and(|workers| Self::cannot_open(workers))
    }

    /// Try the files that could not be opened again the next time they are
    /// asked for: they may have come back, with an external drive for example.
    pub fn retry_failed(&self) {
        lock(&self.workers).retain(|_, workers| !Self::cannot_open(workers));
    }

    fn cannot_open(workers: &[Worker]) -> bool {
        workers.first().is_some_and(|worker| matches!(*lock(&worker.info), Some(Err(()))))
    }

    /// Start asking for the frames of another picture. Those asked for until
    /// the next call are needed together. Decoders that have not been used for
    /// a while are closed.
    pub fn next_picture(&self) {
        let picture = self.picture.fetch_add(1, Ordering::Relaxed) + 1;
        let mut workers = lock(&self.workers);
        // Files that cannot be opened have no decoder: they only remember it.
        let is_open = |worker: &Worker| !matches!(*lock(&worker.info), Some(Err(())));
        let open = |workers: &HashMap<PathBuf, Vec<Worker>>| {
            workers.values().flatten().filter(|worker| is_open(worker)).count()
        };
        while open(&workers) > OPEN_DECODERS {
            let candidates = workers.iter().flat_map(|(path, all)| all.iter().map(move |worker| (path, worker)));
            // Never one of the picture just drawn: it will be needed again.
            let idle = candidates.filter(|(_, worker)| is_open(worker) && worker.used + 1 < picture);
            let Some((path, used)) =
                idle.map(|(path, worker)| (path.clone(), worker.used)).min_by_key(|(_, used)| *used)
            else {
                break;
            };
            let Some(all) = workers.get_mut(&path) else { break };
            if let Some(index) = all.iter().position(|worker| worker.used == used && is_open(worker)) {
                // It stops by itself: waiting for it would hold up the interface.
                all.remove(index).stop();
            }
            if all.is_empty() {
                workers.remove(&path);
            }
        }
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
        let picture = self.picture.load(Ordering::Relaxed);
        let workers = workers.entry(path.to_owned()).or_insert_with(|| vec![self.spawn(path)]);
        workers.first_mut()?.used = picture;
        let info = (*lock(&workers.first()?.info))?.ok()?;
        let target = index_at(source, info.frame_rate, info.still);
        {
            let lanes: Vec<Lane> = workers.iter().map(|worker| worker.lane).collect();
            let index = choose_lane(&lanes, picture, target).unwrap_or_else(|| {
                workers.push(self.spawn(path));
                workers.len() - 1
            });
            let worker = &mut workers[index];
            let is_there = lock(&self.shared.store).peek(path, target).is_some();
            // Other videos can push it out of the store while nothing moves, or
            // for a photo, whose target never changes, before one comes back to it:
            // it is to be put back. It is not insisted on: it may be unreadable, or
            // one of several photos that do not all fit, which would push each other
            // out.
            let comes_back = worker.lane.picture.saturating_add(1) < picture;
            let rested = worker.put_back.is_none_or(|last| picture > last + PUT_BACK_EVERY);
            let lost = worker.lane.target == target && !is_there && (comes_back || rested);
            if lost {
                worker.put_back = Some(picture);
            }
            worker.lane = Lane { target, picture };
            worker.used = picture;
            let (request, wake) = &*worker.request;
            let mut request = lock(request);
            if request.target != target || request.reverse != reverse || request.generation == 0 || lost {
                request.target = target;
                request.reverse = reverse;
                request.generation += 1;
                wake.notify_one();
            }
        }

        lock(&self.shared.store).nearest(&Arc::from(path), target, NEAREST * info.step)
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
        // Not used for any picture yet.
        let used = self.picture.load(Ordering::Relaxed);
        Worker { lane: Lane { target: 0, picture: u64::MAX }, put_back: None, used, request, info, thread }
    }
}

impl Drop for FrameCache {
    fn drop(&mut self) {
        let mut workers = lock(&self.workers);
        workers.values().flatten().for_each(Worker::stop);
        for worker in workers.values_mut().flatten() {
            if let Some(thread) = worker.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Frames to have ready for a request: `(first, last, where to start decoding)`.
/// `step` is the usual distance between two frames.
fn window(target: i64, reverse: bool, step: i64) -> (i64, i64, i64) {
    if reverse {
        ((target - AHEAD * step).max(0), target + step, (target - REVERSE_BATCH * step).max(0))
    } else {
        (target, target + AHEAD * step, target)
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
    let mut reader = match VideoReader::open_fast(path) {
        Ok(reader) => reader,
        Err(_) => {
            *lock(info) = Some(Err(()));
            wake_ui();
            return;
        }
    };
    let mut stream = StreamInfo {
        frame_rate: reader.frame_rate(),
        step: reader.step().min((reader.frame_rate() / SLOWEST).ceil() as i64),
        still: reader.is_still(),
        hardware: reader.hardware(),
    };
    *lock(info) = Some(Ok(stream));
    wake_ui();

    let key_path: Arc<Path> = Arc::from(path);
    // The last frame decoded, for its size.
    let mut frame_bytes = 0;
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

        let (first, last, refill_from) = window(target, reverse, stream.step);
        // No more than what the store can hold along with other videos.
        let room = lock(&shared.store).budget.checked_div(frame_bytes * SHARE).map_or(AHEAD, |frames| frames as i64);
        let ahead = room.clamp(2, AHEAD) * stream.step;
        let (first, last) = if reverse { (first.max(target - ahead), last) } else { (first, last.min(target + ahead)) };
        let Some(first_missing) = lock(&shared.store).first_missing(&key_path, first, last) else { continue };
        let mut index = if reverse { refill_from.min(first_missing) } else { first_missing };
        while index <= last {
            let mut store_frame = |frame: &Arc<VideoFrame>| {
                lock(&shared.store).insert(&key_path, frame);
            };
            let reached = match reader.read_to(index, &mut store_frame) {
                Ok(Some(frame)) => {
                    frame_bytes = frame.byte_size();
                    lock(&shared.store).restore(&key_path, &frame);
                    frame.end
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "video not read");
                    // The drive may be back: the next request will tell.
                    if let Ok(again) = VideoReader::open_fast(path) {
                        reader = again;
                    }
                    break;
                }
            };
            if stream.hardware != reader.hardware() {
                // Decoding turned out to be done in software after all.
                stream.hardware = reader.hardware();
                *lock(info) = Some(Ok(stream));
            }
            if reached > target {
                // The frame on screen is ready: show it before decoding further.
                wake_ui();
            }
            let (state, _) = request;
            let state = lock(state);
            if state.shutdown {
                return;
            }
            // The playhead jumped elsewhere: drop this window for the new one.
            if state.generation != seen && (state.target - target).abs() > AHEAD * stream.step {
                break;
            }
            drop(state);
            index = reached;
        }
        wake_ui();
    }
}

/// A file opened by a [`FramePool`].
struct OpenReader {
    path: Arc<Path>,
    lane: Lane,
    reader: AheadReader,
}

/// Frames read on demand and waited for: what an export needs.
///
/// The frames decoded on the way to the one asked for are kept for a while,
/// so that playing a video backwards does not decode it from the previous key
/// frame again for each frame. Those that follow are decoded in the meantime.
pub struct FramePool {
    store: Store,
    /// Open files, least recently used first.
    readers: Vec<OpenReader>,
    /// Files that cannot be read.
    failed: HashSet<PathBuf>,
    /// The first file that could not be read, or no longer.
    cut: Option<MediaError>,
    picture: u64,
}

impl Default for FramePool {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }
}

impl FramePool {
    /// A pool keeping at most `budget` bytes of decoded frames.
    pub fn with_budget(budget: usize) -> Self {
        Self { store: Store::new(budget), readers: Vec::new(), failed: HashSet::new(), cut: None, picture: 0 }
    }

    /// See [`FrameCache::next_picture`].
    pub fn next_picture(&mut self) {
        self.picture += 1;
        // Never one of the picture just drawn: it will be needed again.
        while self.readers.len() > OPEN_READERS && self.readers[0].lane.picture + 1 < self.picture {
            self.readers.remove(0);
        }
    }

    /// The frame of `path` shown at `source`, a position in the media. `None`
    /// for a file without readable picture.
    pub fn frame(&mut self, path: &Path, source: Time) -> Option<Arc<VideoFrame>> {
        let index = self.reader_for(path, source)?;
        // The most recently used goes last.
        let mut open = self.readers.remove(index);
        let target = open.reader.frame_index_at(source);
        open.lane = Lane { target, picture: self.picture };
        let cached = self.store.get(&open.path, target);
        let frame = cached.or_else(|| {
            let (store, path) = (&mut self.store, &open.path);
            let mut keep = |frame: &Arc<VideoFrame>| store.insert(path, frame);
            open.reader.read_to(target, &mut keep).unwrap_or_else(|error| {
                self.cut.get_or_insert(error);
                None
            })
        });
        self.readers.push(open);
        frame
    }

    /// Do without the pictures of `path`: it is known to be missing.
    pub fn do_without(&mut self, path: &Path) {
        self.failed.insert(path.to_owned());
    }

    /// Why pictures are missing, when a file stopped being readable or is gone.
    pub fn take_failure(&mut self) -> Option<MediaError> {
        self.cut.take()
    }

    /// Index of the reader of `path` to use for `source`, opened if needed.
    fn reader_for(&mut self, path: &Path, source: Time) -> Option<usize> {
        let (indices, lanes): (Vec<usize>, Vec<Lane>) = self
            .readers
            .iter()
            .enumerate()
            .filter(|(_, open)| *open.path == *path)
            .map(|(index, open)| (index, open.lane))
            .unzip();
        if let Some(first) = indices.first() {
            let target = self.readers[*first].reader.frame_index_at(source);
            if let Some(chosen) = choose_lane(&lanes, self.picture, target) {
                return Some(indices[chosen]);
            }
        }
        if self.failed.contains(path) {
            return None;
        }
        let reader = match AheadReader::open(path) {
            Ok(reader) => reader,
            Err(error) => {
                self.failed.insert(path.to_owned());
                if !path.is_file() {
                    self.cut.get_or_insert(error);
                }
                return None;
            }
        };
        self.readers.push(OpenReader { path: Arc::from(path), lane: Lane { target: 0, picture: u64::MAX }, reader });
        Some(self.readers.len() - 1)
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
            end: index + 1,
        })
    }

    #[test]
    fn the_store_evicts_the_least_recently_used_frames_by_size() {
        let path: Arc<Path> = Arc::from(Path::new("clip.mp4"));
        let mut store = Store::new(300);
        for index in 0..3 {
            store.insert(&path, &blank(index, 100));
        }
        assert_eq!(store.bytes, 300);

        // Frame 0 is used, so frame 1 is the oldest when room is needed.
        assert!(store.get(&path, 0).is_some());
        store.insert(&path, &blank(3, 100));
        assert!(store.get(&path, 1).is_none());
        assert!(store.get(&path, 0).is_some() && store.get(&path, 2).is_some() && store.get(&path, 3).is_some());
        assert_eq!(store.bytes, 300);

        // A frame larger than the whole budget still gets in, alone.
        store.insert(&path, &blank(9, 1000));
        assert_eq!((store.frames[&path].len(), store.bytes), (1, 1000));
    }

    #[test]
    fn frames_decoded_ahead_are_still_there_when_they_are_shown() {
        // Two videos in 4K: 43 of their frames fit.
        let paths = ["a.mp4", "b.mp4"].map(|name| Arc::<Path>::from(Path::new(name)));
        let (mut store, mut decoded) = (Store::new(4300), 0);
        for target in 0..300 {
            for path in &paths {
                assert!(target == 0 || store.get(path, target).is_some(), "frame {target}");
                while let Some(missing) = store.first_missing(path, target, target + AHEAD) {
                    store.insert(path, &blank(missing, 100));
                    decoded += 1;
                }
            }
        }
        assert_eq!(decoded, 2 * (300 + AHEAD), "each is decoded once");
    }

    #[test]
    fn each_part_of_a_picture_keeps_its_own_decoder() {
        let lane = |target, picture| Lane { target, picture };
        // The first use, then the frames that follow, forwards or backwards.
        assert_eq!(choose_lane(&[], 1, 40), None);
        assert_eq!(choose_lane(&[lane(40, 1)], 2, 41), Some(0));
        assert_eq!(choose_lane(&[lane(40, 1)], 2, 39), Some(0));
        // A cut to somewhere else in the same media does not need another one.
        assert_eq!(choose_lane(&[lane(40, 1)], 2, 9000), Some(0));
        // A crossfade does, and each side then finds its own.
        assert_eq!(choose_lane(&[lane(41, 2)], 2, 9000), None);
        assert_eq!(choose_lane(&[lane(41, 2), lane(9000, 2)], 3, 42), Some(0));
        assert_eq!(choose_lane(&[lane(42, 3), lane(9000, 2)], 3, 9001), Some(1));
        // The very same frame twice in a picture is read once.
        assert_eq!(choose_lane(&[lane(42, 3)], 3, 42), Some(0));
        // The parts of a split screen have one each, up to a limit: past it they
        // are shared.
        let busy: Vec<Lane> = (0..9).map(|part| lane(part * 100, 5)).collect();
        assert_eq!(choose_lane(&busy[..8], 5, 190), None);
        assert_eq!(choose_lane(&busy, 5, 190), Some(2));
    }

    #[test]
    fn a_pool_reads_two_places_of_a_file_and_reads_backwards_from_memory() {
        let Some(path) = testutil::make_test_video("pool.mp4", 4.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut pool = FramePool::default();
        let at = |frame: i64| secs((frame as f64 + 0.5) / 25.0);
        for step in 0..10 {
            pool.next_picture();
            assert_eq!(pool.frame(&path, at(5 + step)).unwrap().index, 5 + step);
            assert_eq!(pool.frame(&path, at(80 + step)).unwrap().index, 80 + step);
        }
        assert_eq!(pool.readers.len(), 2);

        // Backwards: read once, then everything is in memory.
        let mut pool = FramePool::default();
        assert_eq!(pool.frame(&path, at(59)).unwrap().index, 59);
        let known = pool.store.frames.values().map(BTreeMap::len).sum::<usize>();
        for target in (20..60).rev() {
            pool.next_picture();
            assert_eq!(pool.frame(&path, at(target)).unwrap().index, target);
        }
        assert_eq!(pool.readers.len(), 1);
        assert_eq!(pool.store.frames.values().map(BTreeMap::len).sum::<usize>(), known, "it never had to go back");
        drop(pool);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_pool_keeps_all_the_files_of_a_picture_open() {
        let Some(original) = testutil::make_color_video("wall.mp4", "red") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let copies: Vec<PathBuf> =
            (0..OPEN_READERS + 2).map(|index| testutil::temp_path(&format!("wall-{index}.mp4"))).collect();
        for copy in &copies {
            std::fs::copy(&original, copy).unwrap();
        }
        let mut pool = FramePool::default();
        let mut draw = |paths: &[PathBuf], index: i64| -> Vec<Arc<Path>> {
            pool.next_picture();
            for path in paths {
                assert_eq!(pool.frame(path, secs((index as f64 + 0.5) / 25.0)).unwrap().index, index);
            }
            pool.readers.iter().map(|open| Arc::clone(&open.path)).collect()
        };
        // Each opening makes its own copy of the path.
        let first = draw(&copies, 0);
        assert_eq!(first.len(), copies.len());
        for index in 1..4 {
            let open = draw(&copies, index);
            assert!(open.iter().zip(&first).all(|(open, first)| Arc::ptr_eq(open, first)), "picture {index}");
        }
        // Those that are no longer drawn are closed.
        draw(&copies[..1], 4);
        assert_eq!(draw(&copies[..1], 5).len(), OPEN_READERS);
        drop(pool);
        copies.iter().chain([&original]).for_each(|path| std::fs::remove_file(path).unwrap());
    }

    #[test]
    fn a_pool_does_not_insist_on_files_it_cannot_read() {
        let mut pool = FramePool::default();
        let path = Path::new("Z:/vegars/missing.mp4");
        assert!(pool.frame(path, Time::ZERO).is_none() && pool.frame(path, Time::ZERO).is_none());
        assert!(pool.failed.contains(path));
    }

    #[test]
    fn decoders_left_unused_are_closed_and_open_again_on_demand() {
        let Some(original) = testutil::make_color_video("many.mp4", "red") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let copies: Vec<PathBuf> = (0..OPEN_DECODERS + 4)
            .map(|index| {
                let copy = testutil::temp_path(&format!("many-{index}.mp4"));
                std::fs::copy(&original, &copy).unwrap();
                copy
            })
            .collect();
        let missing = Path::new("Z:/vegars/missing.mp4");
        let cache = FrameCache::default();
        let show = |path: &Path| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                cache.next_picture();
                if let Some(frame) = cache.frame(path, secs(0.1), false) {
                    return frame.index;
                }
                assert!(Instant::now() < deadline, "no frame of {}", path.display());
                thread::sleep(Duration::from_millis(1));
            }
        };
        cache.frame(missing, Time::ZERO, false);
        wait_until(|| cache.has_failed(missing));
        for path in &copies {
            show(path);
        }
        cache.next_picture();
        let open = || lock(&cache.workers).len() - 1;
        assert!(open() <= OPEN_DECODERS, "{} decoders", open());
        assert!(lock(&cache.workers).contains_key(copies.last().unwrap()));
        assert!(!lock(&cache.workers).contains_key(&copies[0]));
        // What is known of the files that cannot be read is not lost.
        assert!(cache.has_failed(missing));
        // The first one comes back.
        assert_eq!(show(&copies[0]), 2);

        // All of them on screen at once: none is closed.
        cache.next_picture();
        copies.iter().for_each(|path| drop(cache.frame(path, secs(0.1), false)));
        cache.next_picture();
        assert_eq!(open(), copies.len());
        drop(cache);
        for path in copies.iter().chain([&original]) {
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn two_places_of_a_media_are_both_prefetched() {
        let Some(path) = testutil::make_test_video("lanes.mp4", 4.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cache.next_picture();
            let both = [0.4, 3.0].map(|at| cache.frame(&path, secs(at), false).map(|frame| frame.index));
            if both == [Some(10), Some(75)] {
                break;
            }
            assert!(Instant::now() < deadline, "{both:?}");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(lock(&cache.workers)[&path].len(), 2);
        drop(cache);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn windows_lead_the_playhead_in_its_direction() {
        assert_eq!(window(100, false, 1), (100, 112, 100));
        assert_eq!(window(100, true, 1), (88, 101, 52));
        assert_eq!(window(5, true, 1), (0, 6, 0));
        assert_eq!(window(1000, true, 8), (904, 1008, 616));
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
        let has = |index: i64| lock(&cache.shared.store).peek(&key_path, index).is_some();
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
    fn a_recording_that_gets_busy_keeps_the_frame_on_screen() {
        // Pictures of a screen at 5 frames per second for 20 seconds, then at 60.
        let source = "testsrc2=size=160x90:rate=60,trim=end_frame=220,settb=1/90000,\
                      setpts='90000*if(lt(N,100),N/5,20+(N-100)/60)'";
        let coding =
            ["-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-pix_fmt", "yuv420p", "-c:v", "libx264"];
        let Some(path) = testutil::make_coded_video("busy.mp4", source, &coding) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        // As many of them fit as there would be in 4K.
        let cache = FrameCache::with_budget(41 * 160 * 90 * 3 / 2);
        let (wake, woken) = crossbeam_channel::unbounded();
        cache.set_waker(move || wake.send(()).unwrap_or_default());
        let is_shown = || {
            let frame = cache.frame(&path, secs(20.5), false);
            frame.is_some_and(|frame| frame.covers(index_at(secs(20.5), cache.info(&path).unwrap().frame_rate, false)))
        };
        wait_until(is_shown);
        // Until everything ahead is decoded.
        while woken.recv_timeout(Duration::from_millis(200)).is_ok() {}
        assert!(is_shown());
        drop(cache);
        std::fs::remove_file(&path).unwrap();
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
    fn a_photo_that_was_evicted_comes_back() {
        let Some(path) = testutil::make_test_image("evicted.png", "blue") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        wait_for(&cache, &path, secs(1.0), false, 0);
        // Another picture takes all the room, twice.
        for _ in 0..2 {
            lock(&cache.shared.store).insert(&Arc::from(Path::new("other.png")), &blank(0, DEFAULT_BUDGET));
            assert!(lock(&cache.shared.store).peek(&path, 0).is_none());
            (0..=PUT_BACK_EVERY).for_each(|_| cache.next_picture());
            wait_for(&cache, &path, secs(1.0), false, 0);
        }
        drop(cache);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_photo_gone_past_before_it_was_decoded_is_shown_when_one_comes_back() {
        let make = |name, color| testutil::make_test_image(name, color);
        let (Some(first), Some(second)) = (make("past-1.png", "red"), make("past-2.png", "blue")) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        // Room for one of them.
        let cache = FrameCache::with_budget(64 * 48 * 4);
        let (wake, woken) = crossbeam_channel::unbounded();
        cache.set_waker(move || wake.send(()).unwrap_or_default());
        let see = |path: &Path| {
            cache.next_picture();
            cache.frame(path, Time::ZERO, false).is_some()
        };
        // Asked for once it is open, then decoded while it is not looked at.
        see(&first);
        wait_until(|| cache.info(&first).is_some());
        see(&first);
        wait_until(|| cache.bytes() > 0);
        wait_until(|| see(&second));

        // Nothing moves any more: it is only drawn again when something is ready.
        woken.try_iter().for_each(drop);
        while !see(&first) {
            woken.recv_timeout(Duration::from_secs(20)).expect("it never comes");
        }
        drop(cache);
        [first, second].iter().for_each(|path| std::fs::remove_file(path).unwrap());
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

    #[test]
    fn a_frame_that_stays_is_found_all_the_time_it_is_on_screen() {
        let path: Arc<Path> = Arc::from(Path::new("held.mp4"));
        let mut store = Store::new(10_000);
        let long = VideoFrame { end: 90, ..(*blank(10, 100)).clone() };
        for frame in [Arc::new(long), blank(100, 100)] {
            store.insert(&path, &frame);
        }
        let mut found = |index, reach| store.nearest(&path, index, reach).map(|frame| frame.index);
        assert_eq!([10, 50, 89].map(|index| found(index, 0)), [Some(10); 3]);
        assert_eq!([9, 90, 94, 96].map(|index| found(index, 0)), [None; 4]);
        assert_eq!(
            [9, 90, 94, 96, 104].map(|index| found(index, 5)),
            [Some(10), Some(10), Some(10), Some(100), Some(100)]
        );
        assert_eq!(found(200, 5), None);
    }

    #[test]
    fn a_long_frame_that_was_evicted_comes_back() {
        let Some(path) = testutil::make_held_video("evicted.mp4", false) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        let key: Arc<Path> = Arc::from(path.as_path());
        let shown = |at: f64| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while cache.frame(&path, secs(at), false).is_none_or(|frame| !frame.covers((at * 30.0) as i64)) {
                assert!(Instant::now() < deadline, "nothing at {at} s");
                thread::sleep(Duration::from_millis(2));
            }
        };
        shown(3.0);
        // Another video took all the room, then the playhead moves in the hole.
        lock(&cache.shared.store).insert(&Arc::from(Path::new("other.mp4")), &blank(0, DEFAULT_BUDGET));
        assert!(lock(&cache.shared.store).peek(&key, 90).is_none());
        shown(3.5);
        drop(cache);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_hole_is_read_once_forward_and_backward() {
        let Some(path) = testutil::make_held_video("held-cache.mp4", true) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = FrameCache::default();
        for (at, reverse) in [(3.0, false), (4.5, true), (5.2, true)] {
            let deadline = Instant::now() + Duration::from_secs(20);
            let frame = loop {
                if let Some(frame) = cache
                    .frame(&path, secs(at), reverse)
                    .filter(|frame| frame.covers((at * cache.info(&path).unwrap().frame_rate) as i64))
                {
                    break frame;
                }
                assert!(Instant::now() < deadline, "nothing at {at} s");
                thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(frame.rgba_at(5, 5)[0] > 0.5, at < 5.0, "at {at} s");
        }
        drop(cache);
        std::fs::remove_file(&path).unwrap();
    }
}
