//! Asynchronous thumbnails of videos and images.
//!
//! [`ThumbnailCache::get`] never blocks: it returns the thumbnail if it is
//! ready and otherwise queues its extraction on a worker thread, which wakes
//! the UI when it is done. The most recent requests are served first, so
//! what is on screen now wins over what was scrolled past.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use vegars_core::Time;

use crate::video::{RgbaImage, VideoReader};

/// Width thumbnails are scaled down to, in pixels.
pub const THUMBNAIL_WIDTH: u32 = 192;
/// Thumbnails kept in memory before the least recently used are dropped.
const CAPACITY: usize = 800;
/// Requests kept waiting. What is on screen is asked for again at each frame:
/// the oldest ones were scrolled past.
const LONGEST_QUEUE: usize = 200;
/// Files kept open by the worker, to extract several frames of the same media quickly.
const OPEN_READERS: usize = 3;
/// How long they stay open once there is nothing more to extract: a render
/// cannot take the place of a file that is open.
const IDLE: Duration = Duration::from_millis(500);

/// A thumbnail is identified by its file and its position, to the millisecond.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    pub path: PathBuf,
    pub millis: i64,
    /// Quarter turns clockwise to give it; `None` for those the file asks for.
    pub turns: Option<u8>,
}

impl ThumbnailKey {
    pub fn new(path: &Path, time: Time, turns: Option<u8>) -> Self {
        Self { path: path.to_owned(), millis: (time.as_secs_f64() * 1000.0).round() as i64, turns }
    }
}

/// Position of the representative thumbnail of a media: one tenth of the
/// way in, but never further than one second.
pub fn poster_time(duration: Time) -> Time {
    Time::from_ticks(duration.ticks() / 10).min(Time::from_secs(1))
}

type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    /// Finished extractions; `None` for a file no picture can be read from.
    ready: HashMap<ThumbnailKey, Option<Arc<RgbaImage>>>,
    /// Keys of `ready` from least to most recently used.
    recency: VecDeque<ThumbnailKey>,
    /// Pending requests; the last one is served first.
    queue: Vec<ThumbnailKey>,
    /// Request being extracted right now.
    working: Option<ThumbnailKey>,
    waker: Option<Waker>,
    shutdown: bool,
}

impl State {
    fn touch(&mut self, key: &ThumbnailKey) {
        if let Some(position) = self.recency.iter().rposition(|recent| recent == key) {
            self.recency.remove(position);
        }
        self.recency.push_back(key.clone());
        while self.recency.len() > CAPACITY {
            if let Some(oldest) = self.recency.pop_front() {
                self.ready.remove(&oldest);
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake_worker: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent even if a holder panicked.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub struct ThumbnailCache {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let worker =
            thread::Builder::new().name("vegars-thumbnails".to_owned()).spawn(move || run(&worker_shared)).ok();
        Self { shared, worker }
    }
}

impl ThumbnailCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Function called from the worker thread when a thumbnail becomes ready.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.shared.lock().waker = Some(Arc::new(waker));
    }

    /// A thumbnail, if it is ready. Otherwise its extraction is queued and
    /// `None` is returned; ask again later.
    pub fn get(&self, key: ThumbnailKey) -> Option<Arc<RgbaImage>> {
        let mut state = self.shared.lock();
        if let Some(found) = state.ready.get(&key).cloned() {
            state.touch(&key);
            return found;
        }
        if state.working.as_ref() != Some(&key) {
            // Asked again: move it to the front of the line.
            state.queue.retain(|queued| *queued != key);
            state.queue.push(key);
            if state.queue.len() > LONGEST_QUEUE {
                state.queue.remove(0);
            }
            self.shared.wake_worker.notify_one();
        }
        None
    }

    /// Whether the extraction of `path` at `time` was tried and failed.
    pub fn has_failed(&self, path: &Path, time: Time) -> bool {
        matches!(self.shared.lock().ready.get(&ThumbnailKey::new(path, time, None)), Some(None))
    }

    /// Try the failed extractions again the next time they are asked for.
    pub fn retry_failed(&self) {
        let mut state = self.shared.lock();
        let State { ready, recency, .. } = &mut *state;
        ready.retain(|_, image| image.is_some());
        recency.retain(|key| ready.contains_key(key));
    }

    /// Number of requests waiting, including the one in progress.
    pub fn pending(&self) -> usize {
        let state = self.shared.lock();
        state.queue.len() + usize::from(state.working.is_some())
    }
}

impl Drop for ThumbnailCache {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.wake_worker.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Worker thread: extract queued thumbnails, most recent request first.
fn run(shared: &Shared) {
    // Readers of the last few files, most recently used last.
    let mut readers: Vec<(PathBuf, VideoReader)> = Vec::new();
    loop {
        let key = {
            let mut state = shared.lock();
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(key) = state.queue.pop() {
                    state.working = Some(key.clone());
                    break key;
                }
                if readers.is_empty() {
                    state = shared.wake_worker.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                let woken = shared.wake_worker.wait_timeout(state, IDLE);
                let (waited, pause) = woken.unwrap_or_else(|poisoned| poisoned.into_inner());
                state = waited;
                if pause.timed_out() && state.queue.is_empty() {
                    // Closing a file takes time: not while the interface may ask for more.
                    drop(state);
                    readers.clear();
                    state = shared.lock();
                }
            }
        };

        let image = extract(&mut readers, &key).map(Arc::new);

        let waker = {
            let mut state = shared.lock();
            state.working = None;
            state.ready.insert(key.clone(), image);
            state.touch(&key);
            state.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }
}

fn extract(readers: &mut Vec<(PathBuf, VideoReader)>, key: &ThumbnailKey) -> Option<RgbaImage> {
    let position = match readers.iter().position(|(path, _)| *path == key.path) {
        Some(position) => position,
        None => {
            readers.push((key.path.clone(), VideoReader::open_threaded(&key.path).ok()?));
            if readers.len() > OPEN_READERS {
                readers.remove(0);
            }
            readers.len() - 1
        }
    };
    // Keep the reader just used at the end: it is the last to be closed.
    let entry = readers.remove(position);
    readers.push(entry);
    let reader = &mut readers.last_mut()?.1;
    let index = reader.frame_index_at(Time::from_millis(key.millis));
    let Ok(frame) = reader.frame_at(index) else {
        // It would fail for good: the file is opened again another time.
        readers.pop();
        return None;
    };
    let frame = frame?;
    Some(frame.to_rgba(THUMBNAIL_WIDTH).turned(key.turns.unwrap_or(reader.turns())))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;
    use crate::testutil;

    /// Poll `get` like a UI would, until the thumbnail is ready or has failed.
    fn wait(cache: &ThumbnailCache, path: &Path, time: Time) -> Option<Arc<RgbaImage>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(image) = cache.get(ThumbnailKey::new(path, time, None)) {
                return Some(image);
            }
            if cache.has_failed(path, time) {
                return None;
            }
            assert!(Instant::now() < deadline, "the thumbnail never arrived");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn poster_time_is_early_in_the_media() {
        assert_eq!(poster_time(Time::from_secs(5)), Time::from_millis(500));
        assert_eq!(poster_time(Time::from_secs(600)), Time::from_secs(1));
        assert_eq!(poster_time(Time::ZERO), Time::ZERO);
    }

    #[test]
    fn thumbnails_are_extracted_in_the_background_and_cached() {
        let Some(path) = testutil::make_test_video("thumbs.mp4", 2.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let cache = ThumbnailCache::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        cache.set_waker(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });

        // The first call only queues the work.
        assert!(cache.get(ThumbnailKey::new(&path, Time::from_millis(200), None)).is_none());
        let early = wait(&cache, &path, Time::from_millis(200)).unwrap();
        let late = wait(&cache, &path, Time::from_millis(1500)).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!((early.width, early.height), (THUMBNAIL_WIDTH, 108));
        assert_eq!(early.pixels.len(), (THUMBNAIL_WIDTH * 108 * 4) as usize);
        assert_ne!(early.pixels, late.pixels);
        assert!(wakes.load(Ordering::Relaxed) >= 2);
        // Served from memory from now on.
        assert!(Arc::ptr_eq(&early, &cache.get(ThumbnailKey::new(&path, Time::from_millis(200), None)).unwrap()));
        assert_eq!(cache.pending(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn a_video_is_closed_a_moment_after_its_thumbnail() {
        let Some(path) = testutil::make_test_video("thumbs-closed.mp4", 1.0) else { return };
        let cache = ThumbnailCache::new();
        wait(&cache, &path, Time::ZERO).unwrap();
        // How an export finds out whether it can replace a file.
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::fs::rename(&path, &path).is_err() {
            assert!(Instant::now() < deadline, "the video is still open");
            thread::sleep(Duration::from_millis(20));
        }
        // It is opened again when needed.
        assert!(wait(&cache, &path, Time::from_millis(500)).is_some());
        drop(cache);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn images_get_a_thumbnail_and_other_files_fail_once() {
        let cache = ThumbnailCache::new();
        if let Some(image) = testutil::make_test_image("thumb.png", "red") {
            let thumbnail = wait(&cache, &image, Time::ZERO).unwrap();
            std::fs::remove_file(&image).ok();
            assert_eq!((thumbnail.width, thumbnail.height), (64, 48));
            assert!(thumbnail.pixels[0] > 240 && thumbnail.pixels[1] < 15);
        }

        let sound = testutil::temp_path("thumb.wav");
        testutil::write_wav(&sound, 48_000, 2, &testutil::sine(48_000, 2, 0.1, 440.0));
        assert!(wait(&cache, &sound, Time::ZERO).is_none());
        // The failure is remembered: nothing is queued again.
        assert!(cache.get(ThumbnailKey::new(&sound, Time::ZERO, None)).is_none());
        assert_eq!(cache.pending(), 0);
        // Until told that the files may have changed.
        cache.retry_failed();
        assert!(!cache.has_failed(&sound, Time::ZERO));
        assert!(wait(&cache, &sound, Time::ZERO).is_none());
        std::fs::remove_file(&sound).ok();
    }

    #[test]
    fn what_was_scrolled_past_is_not_extracted() {
        // Without its worker: nothing is extracted meanwhile.
        let cache = ThumbnailCache { shared: Arc::default(), worker: None };
        let key = |second| ThumbnailKey::new(Path::new("clip.mp4"), Time::from_secs(second), None);
        for second in 0..1000 {
            assert!(cache.get(key(second)).is_none());
        }
        assert_eq!(cache.pending(), LONGEST_QUEUE);
        assert_eq!(cache.shared.lock().queue.last(), Some(&key(999)), "what is on screen comes first");
    }

    #[test]
    fn the_least_recently_used_thumbnails_are_dropped() {
        let mut state = State::default();
        let key = |index: usize| ThumbnailKey { path: PathBuf::from("clip.mp4"), millis: index as i64, turns: None };
        for index in 0..CAPACITY + 10 {
            state.ready.insert(key(index), None);
            state.touch(&key(index));
        }
        assert_eq!(state.ready.len(), CAPACITY);
        assert!(!state.ready.contains_key(&key(0)));
        assert!(state.ready.contains_key(&key(CAPACITY + 9)));

        // Using an old entry saves it from the next eviction.
        state.touch(&key(10));
        state.ready.insert(key(5000), None);
        state.touch(&key(5000));
        assert!(state.ready.contains_key(&key(10)));
        assert!(!state.ready.contains_key(&key(11)));
    }
}
