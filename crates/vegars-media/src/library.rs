//! Background import of media files.
//!
//! [`MediaLibrary::import`] returns immediately. A worker thread probes the
//! file, then decodes its audio and builds its waveform peaks; progress is
//! reported through [`LibraryEvent`]s that the UI polls once per frame. The
//! UI thread never waits on the disk or on a decoder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};

use crate::decode::decode_audio;
use crate::pcm::{PcmStore, PcmWriter, PCM_RATE};
use crate::peaks::Peaks;
use crate::probe::{probe, MediaInfo};

/// A media file known to the library.
pub struct MediaAsset {
    pub path: PathBuf,
    pub info: MediaInfo,
    /// Decoded audio, filled progressively. `None` for files without audio.
    pub pcm: Option<Arc<PcmStore>>,
    /// Waveform peaks, filled progressively along with `pcm`.
    pub peaks: Option<Arc<RwLock<Peaks>>>,
}

impl MediaAsset {
    /// Fraction of the audio decoded so far, `1.0` when done or without audio.
    pub fn audio_progress(&self) -> f32 {
        let Some(pcm) = &self.pcm else { return 1.0 };
        if pcm.is_complete() {
            return 1.0;
        }
        let expected = self.info.duration.as_secs_f64() * f64::from(PCM_RATE);
        if expected <= 0.0 {
            return 0.0;
        }
        (pcm.frames() as f64 / expected).clamp(0.0, 0.99) as f32
    }

    /// Whether everything that will be decoded has been.
    pub fn is_ready(&self) -> bool {
        self.pcm.as_ref().is_none_or(|pcm| pcm.is_complete())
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
    waker: Mutex<Option<Waker>>,
    sender: Sender<LibraryEvent>,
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
        let (sender, receiver) = crossbeam_channel::unbounded();
        let shared = Shared {
            assets: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            waker: Mutex::new(None),
            sender,
        };
        Self { shared: Arc::new(shared), receiver }
    }
}

impl MediaLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Function called from worker threads whenever there is something new
    /// to show (an event, or more decoded audio): typically a repaint request.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.shared.waker) = Some(Arc::new(waker));
    }

    pub fn get(&self, path: &Path) -> Option<Arc<MediaAsset>> {
        lock(&self.shared.assets).get(path).cloned()
    }

    /// Whether some audio is still being decoded.
    pub fn is_busy(&self) -> bool {
        !lock(&self.shared.in_flight).is_empty()
    }

    /// Start importing `path`. A [`LibraryEvent::Probed`] or
    /// [`LibraryEvent::Failed`] always follows, even for a file that is
    /// already known (in which case nothing is decoded again).
    pub fn import(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        if let Some(asset) = self.get(&path) {
            self.shared.send(LibraryEvent::Probed(asset));
            return;
        }
        if !lock(&self.shared.in_flight).insert(path.clone()) {
            // Already being probed: its event is on its way.
            return;
        }
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            import_file(&shared, &path);
            lock(&shared.in_flight).remove(&path);
            shared.wake();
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

/// Body of an import worker thread.
fn import_file(shared: &Shared, path: &Path) {
    let info = match probe(path) {
        Ok(info) => info,
        Err(error) => {
            shared.send(LibraryEvent::Failed { path: path.to_owned(), error: error.to_string() });
            return;
        }
    };
    let pcm = info.main_audio.map(|_| Arc::new(PcmStore::new()));
    let peaks = info.main_audio.map(|_| Arc::new(RwLock::new(Peaks::new())));
    let asset = Arc::new(MediaAsset { path: path.to_owned(), info, pcm: pcm.clone(), peaks: peaks.clone() });
    lock(&shared.assets).insert(path.to_owned(), Arc::clone(&asset));
    shared.send(LibraryEvent::Probed(asset));

    let (Some(pcm), Some(peaks)) = (pcm, peaks) else { return };
    let write_peaks = |update: &mut dyn FnMut(&mut Peaks)| {
        update(&mut peaks.write().unwrap_or_else(|poisoned| poisoned.into_inner()));
    };
    let mut writer = PcmWriter::new(&pcm);
    let result = decode_audio(path, |samples| {
        let before = pcm.frames();
        writer.push(samples);
        write_peaks(&mut |peaks| peaks.push(samples));
        if pcm.frames() != before {
            // A new chunk is readable: let the waveform grow on screen.
            shared.wake();
        }
        true
    });
    writer.finish();
    write_peaks(&mut |peaks| peaks.finish());
    match result {
        Ok(()) => shared.send(LibraryEvent::AudioReady(path.to_owned())),
        Err(error) => shared.send(LibraryEvent::Failed { path: path.to_owned(), error: error.to_string() }),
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
        assert_eq!(asset.pcm.as_ref().unwrap().frames(), u64::from(PCM_RATE));
        let peaks = asset.peaks.as_ref().unwrap().read().unwrap();
        assert_eq!(peaks.frames(), u64::from(PCM_RATE));
        let (min, max) = peaks.range(0.0, f64::from(PCM_RATE)).unwrap();
        assert!((max - 0.5).abs() < 0.01 && (min + 0.5).abs() < 0.01);
        assert!(wakes.load(Ordering::Relaxed) >= 2);
        assert!(library.get(&path).is_some());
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
