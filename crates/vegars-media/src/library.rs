//! Background import of media files.
//!
//! [`MediaLibrary::import`] returns immediately. A worker thread probes the
//! file, then decodes its audio and builds its waveform peaks, unless an
//! earlier session kept them (see [`MediaCache`]); progress is reported through [`LibraryEvent`]s that the UI polls once per frame. The
//! UI thread never waits on the disk or on a decoder.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::thread;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, Sender};

use crate::decode::decode_audio_streams;
use crate::error::MediaError;
use crate::gate::Gate;
use crate::media_cache::MediaCache;
use crate::pcm::{PcmStore, PcmWriter, PCM_RATE};
use crate::peaks::Peaks;
use crate::probe::{probe, MediaInfo};

/// Files decoded at the same time.
const DECODERS: usize = 2;
/// Files recognised at the same time: a photo is read whole for that.
const PROBES: usize = 4;

/// How long a file has to be left alone before it is read again.
const SETTLED: Duration = Duration::from_secs(5);

/// What changes when a file is written again: its size and its date.
type Stamp = (u64, SystemTime);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// The sound of one audio stream of a file.
pub struct AudioAsset {
    /// Index of the stream in the file.
    pub stream: usize,
    /// Decoded audio, filled progressively.
    pub pcm: Arc<PcmStore>,
    /// Waveform peaks, filled progressively along with `pcm`.
    pub peaks: Arc<RwLock<Peaks>>,
}

/// A media file known to the library.
pub struct MediaAsset {
    pub path: PathBuf,
    pub info: MediaInfo,
    /// One entry per audio stream, in file order; empty without audio.
    pub audio: Vec<AudioAsset>,
}

impl MediaAsset {
    /// The sound of an audio stream: the one at index `stream` in the file,
    /// or the main one for `None`.
    pub fn audio_stream(&self, stream: Option<usize>) -> Option<&AudioAsset> {
        let wanted = stream.or(self.info.main_audio)?;
        self.audio.iter().find(|audio| audio.stream == wanted)
    }

    /// Fraction of the audio decoded so far, `1.0` when done or without audio.
    pub fn audio_progress(&self) -> f32 {
        if self.is_ready() {
            return 1.0;
        }
        let expected = self.info.duration.as_secs_f64() * f64::from(PCM_RATE);
        if expected <= 0.0 {
            return 0.0;
        }
        // The streams are decoded together: the most advanced one tells how
        // far into the file the decoder is.
        let decoded = self.audio.iter().map(|audio| audio.pcm.frames()).max().unwrap_or(0);
        (decoded as f64 / expected).clamp(0.0, 0.99) as f32
    }

    /// Whether everything that will be decoded has been.
    pub fn is_ready(&self) -> bool {
        self.audio.iter().all(|audio| audio.pcm.is_complete())
    }
}

pub enum LibraryEvent {
    /// The file was recognised: its properties are known and its audio, if
    /// any, has started decoding.
    Probed(Arc<MediaAsset>),
    /// The audio of the file is entirely decoded.
    AudioReady(PathBuf),
    /// The file could not be read. If it had been probed, what was decoded
    /// before the failure stays usable.
    Failed { path: PathBuf, error: String },
}

type Waker = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The protected maps stay consistent even if a holder panicked.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// State shared with the worker threads.
struct Shared {
    assets: Mutex<HashMap<PathBuf, Arc<MediaAsset>>>,
    in_flight: Mutex<HashSet<PathBuf>>,
    /// The files as they were when they were read.
    stamps: Mutex<HashMap<PathBuf, Stamp>>,
    /// Files whose sound could not be read to the end.
    incomplete: Mutex<HashSet<PathBuf>>,
    waker: Mutex<Option<Waker>>,
    sender: Sender<LibraryEvent>,
    /// Where decoded audio is kept; `None` to keep it in memory.
    cache: Option<Arc<MediaCache>>,
    /// Files decoded together are limited: they share the same disk.
    gate: Gate,
    probes: Gate,
}

impl Shared {
    fn send(&self, event: LibraryEvent) {
        // The receiver lives as long as the library: a failed send only
        // means the application is shutting down.
        let _ = self.sender.send(event);
        self.wake();
    }

    fn wake(&self) {
        let waker = lock(&self.waker).clone();
        if let Some(waker) = waker {
            waker();
        }
    }
}

pub struct MediaLibrary {
    shared: Arc<Shared>,
    receiver: Receiver<LibraryEvent>,
}

impl Default for MediaLibrary {
    fn default() -> Self {
        Self::build(None)
    }
}

impl MediaLibrary {
    /// A library that keeps decoded audio in memory.
    pub fn new() -> Self {
        Self::default()
    }

    /// A library that keeps decoded audio on disk, in `cache`.
    pub fn with_cache(cache: impl Into<Arc<MediaCache>>) -> Self {
        Self::build(Some(cache.into()))
    }

    fn build(cache: Option<Arc<MediaCache>>) -> Self {
        let (sender, receiver) = crossbeam_channel::unbounded();
        let shared = Shared {
            assets: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            stamps: Mutex::new(HashMap::new()),
            incomplete: Mutex::new(HashSet::new()),
            waker: Mutex::new(None),
            sender,
            cache,
            gate: Gate::new(DECODERS),
            probes: Gate::new(PROBES),
        };
        Self { shared: Arc::new(shared), receiver }
    }

    /// Function called from worker threads whenever there is something new
    /// to show (an event, or more decoded audio): typically a repaint request.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.waker) = Some(Arc::new(waker));
    }

    pub fn get(&self, path: &Path) -> Option<Arc<MediaAsset>> {
        lock(&self.shared.assets).get(path).cloned()
    }

    /// Whether `path` is being read.
    pub fn is_importing(&self, path: &Path) -> bool {
        lock(&self.shared.in_flight).contains(path)
    }

    /// Whether the end of the sound of `path` is missing: it could not be read.
    /// Importing the file again tries again.
    pub fn is_incomplete(&self, path: &Path) -> bool {
        lock(&self.shared.incomplete).contains(path)
    }

    /// Whether some audio is still being decoded.
    pub fn is_busy(&self) -> bool {
        !lock(&self.shared.in_flight).is_empty()
    }

    /// Start importing `path`. A [`LibraryEvent::Probed`] or
    /// [`LibraryEvent::Failed`] always follows, even for a file that is
    /// already known (in which case nothing is decoded again, unless it could
    /// not be read to the end, or has been written again since).
    pub fn import(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        let stale = |path: &Path| lock(&self.shared.incomplete).contains(path) || self.shared.has_changed(path);
        if let Some(asset) = self.get(&path).filter(|_| !stale(&path)) {
            self.shared.send(LibraryEvent::Probed(asset));
            return;
        }
        if !self.shared.start(path.clone()) {
            // It is being read: what is known of it, if anything, will do.
            if let Some(asset) = self.get(&path) {
                self.shared.send(LibraryEvent::Probed(asset));
            }
        }
    }

    /// Read again, in the background, the files that another application has
    /// written since they were read.
    pub fn refresh(&self) {
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            // One written a moment ago may still be being recorded, or exported:
            // it is looked at again a little later, then the next time.
            let settled = |path: &PathBuf| {
                stamp(path).and_then(|(_, date)| date.elapsed().ok()).is_some_and(|elapsed| elapsed >= SETTLED)
            };
            for _ in 0..2 {
                let known: Vec<PathBuf> = lock(&shared.assets).keys().cloned().collect();
                let changed = known.into_iter().filter(|path| shared.has_changed(path));
                let (ready, waiting): (Vec<_>, Vec<_>) = changed.partition(settled);
                for path in ready {
                    shared.start(path);
                }
                if waiting.is_empty() {
                    return;
                }
                thread::sleep(SETTLED + Duration::from_millis(500));
            }
        });
    }

    /// Events received since the last call.
    pub fn poll(&self) -> Vec<LibraryEvent> {
        self.receiver.try_iter().collect()
    }

    /// Wait for the next event, for tests and tools.
    pub fn wait(&self, timeout: Duration) -> Option<LibraryEvent> {
        self.receiver.recv_timeout(timeout).ok()
    }
}

impl Shared {
    /// Whether the file is there, and is not the one that was read.
    fn has_changed(&self, path: &Path) -> bool {
        let read = lock(&self.stamps).get(path).copied();
        read.is_some_and(|read| stamp(path).is_some_and(|now| now != read))
    }

    /// Read a file on a thread of its own, unless it is being read.
    /// Tells whether it was started.
    fn start(self: &Arc<Self>, path: PathBuf) -> bool {
        if !lock(&self.in_flight).insert(path.clone()) {
            // Its event is on its way, or was sent.
            return false;
        }
        let shared = Arc::clone(self);
        thread::spawn(move || {
            // Whatever happens, the file must not stay "being read": no render could start.
            if catch_unwind(AssertUnwindSafe(|| import_file(&shared, &path))).is_err() {
                if lock(&shared.assets).contains_key(&path) {
                    lock(&shared.incomplete).insert(path.clone());
                }
                let error = MediaError::Stopped(path.clone()).to_string();
                shared.send(LibraryEvent::Failed { path: path.clone(), error });
            }
            lock(&shared.in_flight).remove(&path);
            shared.wake();
        });
        true
    }
}

/// Body of an import worker thread.
fn import_file(shared: &Shared, path: &Path) {
    let before = stamp(path);
    let probed = {
        let _place = shared.probes.enter();
        probe(path)
    };
    let info = match probed {
        Ok(info) => info,
        Err(error) => {
            shared.send(LibraryEvent::Failed { path: path.to_owned(), error: error.to_string() });
            return;
        }
    };
    // What an earlier session kept is ready at once.
    let cache = shared.cache.as_deref();
    let key = cache.filter(|_| !info.audio.is_empty()).and_then(|cache| cache.key(path));
    let kept = cache.zip(key.as_deref());
    let mut missing = Vec::new();
    let mut drafts = Vec::new();
    let mut audio = Vec::new();
    for stream in info.audio.iter().map(|stream| stream.index) {
        let (pcm, peaks) = match kept.and_then(|(cache, key)| cache.open(key, stream)) {
            Some(found) => found,
            None => {
                missing.push(audio.len());
                let mut draft = kept.and_then(|(cache, key)| cache.create(key, stream));
                let store = draft.as_mut().map(|draft| std::mem::take(&mut draft.store)).unwrap_or_default();
                drafts.push(draft);
                (store, Peaks::new())
            }
        };
        audio.push(AudioAsset { stream, pcm: Arc::new(pcm), peaks: Arc::new(RwLock::new(peaks)) });
    }
    let asset = Arc::new(MediaAsset { path: path.to_owned(), info, audio });
    lock(&shared.assets).insert(path.to_owned(), Arc::clone(&asset));
    if let Some(stamp) = before {
        lock(&shared.stamps).insert(path.to_owned(), stamp);
    }
    shared.send(LibraryEvent::Probed(Arc::clone(&asset)));
    if asset.audio.is_empty() {
        return;
    }
    if missing.is_empty() {
        shared.send(LibraryEvent::AudioReady(path.to_owned()));
        return;
    }

    let _place = shared.gate.enter();
    let write_peaks = |audio: &AudioAsset, update: &dyn Fn(&mut Peaks)| {
        update(&mut audio.peaks.write().unwrap_or_else(|poisoned| poisoned.into_inner()));
    };
    let decoded: Vec<&AudioAsset> = missing.iter().map(|index| &asset.audio[*index]).collect();
    let streams: Vec<usize> = decoded.iter().map(|audio| audio.stream).collect();
    let mut writers: Vec<PcmWriter> = decoded.iter().map(|audio| PcmWriter::new(&audio.pcm)).collect();
    lock(&shared.incomplete).remove(path);
    let result = decode_audio_streams(path, &streams, |position, samples| {
        let audio = decoded[position];
        let before = audio.pcm.frames();
        writers[position].push(samples);
        write_peaks(audio, &|peaks| peaks.push(samples));
        if audio.pcm.frames() != before {
            // A new chunk is readable: let the waveform grow on screen.
            shared.wake();
        }
        true
    });
    for ((audio, writer), draft) in decoded.iter().zip(writers).zip(drafts) {
        writer.finish();
        write_peaks(audio, &Peaks::finish);
        let (Some(cache), Some(draft)) = (cache, draft) else { continue };
        if result.is_ok() {
            cache.finish(draft, &audio.pcm, &audio.peaks.read().unwrap_or_else(|poisoned| poisoned.into_inner()));
        } else {
            // It may be read better another time.
            cache.abandon(&draft);
        }
    }
    match result {
        Ok(()) => shared.send(LibraryEvent::AudioReady(path.to_owned())),
        Err(error) => {
            // A stream that cannot be decoded would not be any better.
            if matches!(error, MediaError::Cut { .. }) {
                lock(&shared.incomplete).insert(path.to_owned());
            }
            shared.send(LibraryEvent::Failed { path: path.to_owned(), error: error.to_string() });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use vegars_core::Time;

    use super::*;
    use crate::testutil;

    const TIMEOUT: Duration = Duration::from_secs(20);

    #[test]
    fn importing_probes_then_decodes_in_the_background() {
        let path = testutil::temp_path("library.wav");
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 1.0, 440.0));
        let library = MediaLibrary::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        library.set_waker(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });

        library.import(&path);

        let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
        assert_eq!(asset.info.duration, Time::from_secs(1));
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(ready)) if ready == path));
        std::fs::remove_file(&path).unwrap();

        assert!(asset.is_ready());
        assert_eq!(asset.audio_progress(), 1.0);
        let sound = asset.audio_stream(None).unwrap();
        assert_eq!(sound.pcm.frames(), u64::from(PCM_RATE));
        let peaks = sound.peaks.read().unwrap();
        assert_eq!(peaks.frames(), u64::from(PCM_RATE));
        let (min, max) = peaks.range(0.0, f64::from(PCM_RATE)).unwrap();
        assert!((max - 0.5).abs() < 0.01 && (min + 0.5).abs() < 0.01);
        assert!(wakes.load(Ordering::Relaxed) >= 2);
        assert!(library.get(&path).is_some());
    }

    #[test]
    fn an_import_that_panics_ends_and_can_be_tried_again() {
        let path = testutil::temp_path("panic.wav");
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 0.1, 440.0));
        let library = MediaLibrary::new();
        let calls = AtomicUsize::new(0);
        // Called first from the import, once the file is recognised.
        library.set_waker(move || assert!(calls.fetch_add(1, Ordering::Relaxed) > 0, "on purpose"));
        let read = |library: &MediaLibrary| {
            library.import(&path);
            assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::Probed(_))));
            let end = library.wait(TIMEOUT);
            let deadline = std::time::Instant::now() + TIMEOUT;
            while library.is_busy() {
                assert!(std::time::Instant::now() < deadline, "the import never ended");
                thread::sleep(Duration::from_millis(2));
            }
            end
        };
        assert!(matches!(read(&library), Some(LibraryEvent::Failed { .. })));
        assert!(library.is_incomplete(&path));
        assert!(matches!(read(&library), Some(LibraryEvent::AudioReady(_))));
        assert!(!library.is_incomplete(&path) && library.get(&path).unwrap().is_ready());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn every_audio_stream_gets_its_own_sound_and_waveform() {
        let Some(path) = testutil::make_multitrack_video("library.mkv") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let library = MediaLibrary::new();
        library.import(&path);
        let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
        std::fs::remove_file(&path).unwrap();

        assert_eq!(asset.audio.iter().map(|audio| audio.stream).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(asset.is_ready());
        for audio in &asset.audio {
            let frames = audio.pcm.frames();
            assert!((frames as i64 - 2 * i64::from(PCM_RATE)).abs() < 4800, "stream {}: {frames} frames", audio.stream);
            assert_eq!(audio.peaks.read().unwrap().frames(), frames);
        }
        // Three different sounds, and `None` stands for the main one.
        let first = |stream| asset.audio_stream(stream).unwrap().pcm.snapshot().read(20_000, 20_400);
        assert!(first(Some(1)) != first(Some(2)) && first(Some(2)) != first(Some(3)));
        assert_eq!(first(None), first(asset.info.main_audio));
        assert!(asset.audio_stream(Some(0)).is_none() && asset.audio_stream(Some(7)).is_none());
    }

    #[test]
    fn the_next_session_finds_the_audio_already_decoded() {
        let Some(path) = testutil::make_multitrack_video("sessions.mkv") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let folder = testutil::temp_path("sessions");
        let import = |path: &Path| {
            let library = MediaLibrary::with_cache(MediaCache::new(&folder, u64::MAX));
            library.import(path);
            let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
            let ready = asset.is_ready();
            assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
            let sounds: Vec<_> =
                asset.audio.iter().map(|audio| audio.pcm.snapshot().read(0, audio.pcm.frames())).collect();
            let peaks: Vec<_> =
                asset.audio.iter().map(|audio| audio.peaks.read().unwrap().range(0.0, 90_000.0)).collect();
            (ready, sounds, peaks)
        };
        let (_, sounds, peaks) = import(&path);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);

        // Moved meanwhile, and with one of its three streams lost.
        let moved = testutil::temp_path("moved.mkv");
        std::fs::rename(&path, &moved).unwrap();
        let again = import(&moved);
        assert_eq!(again, (true, sounds.clone(), peaks.clone()));
        let one = std::fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path();
        std::fs::remove_file(one).unwrap();
        let (ready, sounds_again, peaks_again) = import(&moved);
        assert!(!ready && sounds_again == sounds && peaks_again == peaks);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);

        std::fs::remove_file(&moved).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Windows refuses to read a locked file, as it does one on a lost drive.
    #[cfg(windows)]
    #[test]
    fn a_sound_read_in_part_is_not_kept_and_is_read_again() {
        let (path, folder) = (testutil::temp_path("cut.wav"), testutil::temp_path("cut"));
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 20.0, 440.0));
        let library = MediaLibrary::with_cache(MediaCache::new(&folder, u64::MAX));
        // Locked from the decoding thread, as soon as it has read something.
        let lock = Arc::new(Mutex::new(None));
        let (held, locked) = (Arc::clone(&lock), path.clone());
        let probed = AtomicUsize::new(0);
        library.set_waker(move || {
            if probed.fetch_add(1, Ordering::Relaxed) == 1 {
                let file = std::fs::File::open(&locked).unwrap();
                file.lock().unwrap();
                *held.lock().unwrap() = Some(file);
            }
        });
        library.import(&path);
        let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::Failed { .. })));
        let frames = asset.audio[0].pcm.frames();
        assert!(frames > 0 && frames < 20 * u64::from(PCM_RATE), "{frames} frames");
        assert!(std::fs::read_dir(&folder).unwrap().next().is_none(), "nothing is kept");
        assert!(library.is_incomplete(&path));

        // The drive is back.
        lock.lock().unwrap().take();
        while library.is_busy() {
            thread::sleep(Duration::from_millis(1));
        }
        library.import(&path);
        let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
        assert_eq!(asset.audio[0].pcm.frames(), 20 * u64::from(PCM_RATE));
        assert!(!library.is_incomplete(&path));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        drop((asset, library));
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_written_again_is_read_again() {
        let path = testutil::temp_path("again.wav");
        let write =
            |seconds: f64| testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, seconds, 440.0));
        let library = MediaLibrary::new();
        let read = |ask: &dyn Fn()| {
            ask();
            let Some(LibraryEvent::Probed(asset)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
            assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
            while library.is_busy() {
                thread::sleep(Duration::from_millis(1));
            }
            asset.audio[0].pcm.frames() / u64::from(PCM_RATE)
        };
        write(1.0);
        assert_eq!(read(&|| library.import(&path)), 1);
        write(2.0);
        assert_eq!(read(&|| library.import(&path)), 2);
        write(3.0);
        library.refresh();
        thread::sleep(Duration::from_millis(50));
        assert!(library.poll().is_empty(), "it may not be over");
        let past = SystemTime::now() - 2 * SETTLED;
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(past).unwrap();
        assert_eq!(read(&|| library.refresh()), 3);
        // Nothing to do for those that did not change.
        library.refresh();
        thread::sleep(Duration::from_millis(50));
        assert!(library.poll().is_empty() && !library.is_busy());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_asked_for_while_it_is_read_is_answered() {
        let path = testutil::temp_path("growing.wav");
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 1.0, 440.0));
        let library = MediaLibrary::new();
        library.import(&path);
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::Probed(_))));
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
        // It has grown, and is being read.
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 2.0, 440.0));
        lock(&library.shared.in_flight).insert(path.clone());
        library.import(&path);
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::Probed(_))));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_known_file_is_not_decoded_twice() {
        let path = testutil::temp_path("twice.wav");
        testutil::write_wav(&path, PCM_RATE, 2, &testutil::sine(PCM_RATE, 2, 0.2, 440.0));
        let library = MediaLibrary::new();
        library.import(&path);
        let Some(LibraryEvent::Probed(first)) = library.wait(TIMEOUT) else { panic!("expected a probe result") };
        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::AudioReady(_))));
        std::fs::remove_file(&path).unwrap();

        // The file is gone: only the cached asset can answer.
        library.import(&path);

        let Some(LibraryEvent::Probed(second)) = library.wait(TIMEOUT) else { panic!("expected the cached asset") };
        assert!(Arc::ptr_eq(&first, &second));
        assert!(library.poll().is_empty());
    }

    #[test]
    fn unreadable_files_fail_without_becoming_assets() {
        let library = MediaLibrary::new();
        let path = PathBuf::from("Z:/vegars/missing.mp4");

        library.import(&path);

        assert!(matches!(library.wait(TIMEOUT), Some(LibraryEvent::Failed { path: failed, .. }) if failed == path));
        assert!(library.get(&path).is_none());
    }
}
