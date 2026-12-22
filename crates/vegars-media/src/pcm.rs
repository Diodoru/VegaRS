//! Decoded audio: stereo, 16-bit, at [`PCM_RATE`].
//!
//! A [`PcmStore`] is filled chunk by chunk by a decoding thread while other
//! threads read it. Its chunks are written to a file as they come, so that
//! the length of a recording costs no memory; without a file, or if it cannot
//! be written, they stay in memory.
//!
//! Readers take a [`PcmSnapshot`], then a [`PcmWindow`] on the part they are
//! about to use. A window holds its samples: reading them takes no lock,
//! which lets the mixer read at arbitrary positions and speeds, forwards or
//! backwards.

use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard};

use crate::chunks::{Chunk, ChunkCache};

/// Sample rate every source is converted to when decoded.
pub const PCM_RATE: u32 = 48_000;

/// Frames per chunk. Decoded audio becomes readable one chunk at a time.
pub const CHUNK_FRAMES: usize = 1 << 14;
/// Size of a chunk in a file.
pub(crate) const CHUNK_BYTES: usize = CHUNK_FRAMES * 4;

/// A chunk of silence, shared by all stores. Recordings with a stream per
/// source are silent most of the time on some of them (a muted microphone, a
/// voice chat nobody speaks in): that must cost neither memory nor disk space.
fn silent_chunk() -> Chunk {
    static SILENCE: OnceLock<Chunk> = OnceLock::new();
    Arc::clone(SILENCE.get_or_init(|| vec![0; CHUNK_FRAMES * 2].into()))
}

/// Where the samples of a chunk are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    Silent,
    Memory(Chunk),
    /// Position in the file, counted in chunks.
    Disk(u32),
}

/// The file behind a store.
struct Disk {
    file: File,
    chunks: Arc<ChunkCache>,
}

#[cfg(windows)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, offset)
}
#[cfg(windows)]
fn write_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, buffer, offset)
}
#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, offset)
}
#[cfg(unix)]
fn write_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, buffer, offset)
}

/// Read or write a whole buffer at `offset`, in as many calls as it takes.
fn whole(length: usize, mut step: impl FnMut(usize) -> io::Result<usize>) -> io::Result<()> {
    let mut done = 0;
    while done < length {
        match step(done) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => done += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Write `bytes` at `offset`, wherever the cursor of the file is.
pub(crate) fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    whole(bytes.len(), |done| write_at(file, &bytes[done..], offset + done as u64))
}

impl Disk {
    fn write(&self, position: u32, chunk: &[i16]) -> io::Result<()> {
        let bytes: Vec<u8> = chunk.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let offset = u64::from(position) * CHUNK_BYTES as u64;
        write_all_at(&self.file, &bytes, offset)
    }

    fn read(&self, position: u32) -> io::Result<Chunk> {
        let mut bytes = vec![0; CHUNK_BYTES];
        let offset = u64::from(position) * CHUNK_BYTES as u64;
        whole(CHUNK_BYTES, |done| read_at(&self.file, &mut bytes[done..], offset + done as u64))?;
        Ok(bytes.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect())
    }
}

struct Inner {
    /// Tells the chunks of this store from those of the others in the cache.
    id: u64,
    /// The chunks readable so far; the last one is completed with silence.
    slots: RwLock<Vec<Slot>>,
    frames: AtomicU64,
    complete: AtomicBool,
    disk: Option<Disk>,
    /// Chunks in the file.
    on_disk: AtomicU64,
}

impl Inner {
    fn slots(&self) -> RwLockReadGuard<'_, Vec<Slot>> {
        // A poisoned lock only means the writer panicked: what it had already
        // published is still valid.
        self.slots.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A chunk straight from where it is.
    fn load(&self, slot: &Slot) -> Chunk {
        match (slot, &self.disk) {
            (Slot::Memory(chunk), _) => Arc::clone(chunk),
            // A file that cannot be read any more is silent: playback goes on.
            (Slot::Disk(position), Some(disk)) => disk.read(*position).unwrap_or_else(|_| silent_chunk()),
            _ => silent_chunk(),
        }
    }

    /// A chunk through the cache.
    fn chunk(&self, slot: &Slot) -> Chunk {
        match (slot, &self.disk) {
            (Slot::Disk(position), Some(disk)) => disk.chunks.get((self.id, *position), || self.load(slot)),
            _ => self.load(slot),
        }
    }
}

pub struct PcmStore {
    inner: Arc<Inner>,
}

impl Default for PcmStore {
    fn default() -> Self {
        Self::build(None, Vec::new(), 0, false)
    }
}

impl PcmStore {
    /// An empty store that keeps its samples in memory.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store that writes its samples to `file`, and reads them back
    /// through `chunks`.
    pub(crate) fn on_disk(file: File, chunks: Arc<ChunkCache>) -> Self {
        Self::build(Some(Disk { file, chunks }), Vec::new(), 0, false)
    }

    /// A complete store whose samples are already in `file`.
    pub(crate) fn from_disk(file: File, chunks: Arc<ChunkCache>, slots: Vec<Slot>, frames: u64) -> Self {
        Self::build(Some(Disk { file, chunks }), slots, frames, true)
    }

    fn build(disk: Option<Disk>, slots: Vec<Slot>, frames: u64, complete: bool) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let on_disk = slots.iter().filter(|slot| matches!(slot, Slot::Disk(_))).count() as u64;
        let inner = Inner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            slots: RwLock::new(slots),
            frames: AtomicU64::new(frames),
            complete: AtomicBool::new(complete),
            disk,
            on_disk: AtomicU64::new(on_disk),
        };
        Self { inner: Arc::new(inner) }
    }

    /// A complete store holding the given interleaved stereo samples.
    pub fn from_samples(interleaved: &[i16]) -> Self {
        let store = Self::new();
        let mut writer = PcmWriter::new(&store);
        writer.push(interleaved);
        writer.finish();
        store
    }

    /// Frames readable so far.
    pub fn frames(&self) -> u64 {
        self.inner.frames.load(Ordering::Acquire)
    }

    /// Whether decoding has finished.
    pub fn is_complete(&self) -> bool {
        self.inner.complete.load(Ordering::Acquire)
    }

    /// A consistent view of what has been decoded so far.
    pub fn snapshot(&self) -> PcmSnapshot {
        PcmSnapshot { inner: Arc::clone(&self.inner), frames: self.frames() }
    }

    /// Where the chunks are, for the file to be read again later. `None` when
    /// some are only in memory.
    pub(crate) fn disk_slots(&self) -> Option<Vec<Slot>> {
        let slots = self.inner.slots().clone();
        slots.iter().all(|slot| !matches!(slot, Slot::Memory(_))).then_some(slots)
    }

    /// Append `chunk` to the store: `frames` frames followed by silence.
    fn publish(&self, chunk: Vec<i16>, frames: usize) {
        let inner = &*self.inner;
        let slot = if chunk.iter().all(|sample| *sample == 0) {
            Slot::Silent
        } else {
            let position = inner.on_disk.load(Ordering::Relaxed) as u32;
            match &inner.disk {
                Some(disk) if disk.write(position, &chunk).is_ok() => {
                    inner.on_disk.fetch_add(1, Ordering::Relaxed);
                    Slot::Disk(position)
                }
                // Without a file, or on a full disk.
                _ => Slot::Memory(chunk.into()),
            }
        };
        inner.slots.write().unwrap_or_else(|poisoned| poisoned.into_inner()).push(slot);
        inner.frames.fetch_add(frames as u64, Ordering::AcqRel);
    }
}

/// Appends decoded audio to a [`PcmStore`]. There must be a single writer.
pub struct PcmWriter<'a> {
    store: &'a PcmStore,
    pending: Vec<i16>,
}

impl<'a> PcmWriter<'a> {
    pub fn new(store: &'a PcmStore) -> Self {
        Self { store, pending: Vec::with_capacity(CHUNK_FRAMES * 2) }
    }

    /// Append interleaved stereo samples.
    pub fn push(&mut self, mut interleaved: &[i16]) {
        while !interleaved.is_empty() {
            let room = CHUNK_FRAMES * 2 - self.pending.len();
            let (now, later) = interleaved.split_at(room.min(interleaved.len()));
            self.pending.extend_from_slice(now);
            interleaved = later;
            if self.pending.len() == CHUNK_FRAMES * 2 {
                let chunk = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK_FRAMES * 2));
                self.store.publish(chunk, CHUNK_FRAMES);
            }
        }
    }

    /// Publish what is left and mark the store complete.
    pub fn finish(mut self) {
        if !self.pending.is_empty() {
            let mut rest = std::mem::take(&mut self.pending);
            let frames = rest.len() / 2;
            rest.resize(CHUNK_FRAMES * 2, 0);
            self.store.publish(rest, frames);
        }
        self.store.inner.complete.store(true, Ordering::Release);
    }
}

/// The audio decoded when the snapshot was taken.
#[derive(Clone)]
pub struct PcmSnapshot {
    inner: Arc<Inner>,
    frames: u64,
}

impl PcmSnapshot {
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Whether this is the same audio as `earlier`, or what it became as
    /// decoding went on, rather than the sound of another file.
    pub fn continues(&self, earlier: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &earlier.inner) && self.frames >= earlier.frames
    }

    /// Indices of the chunks that hold the frames `from..to`.
    fn chunks_of(&self, from: i64, to: i64) -> std::ops::Range<usize> {
        let (from, to) = (from.max(0) as u64, to.clamp(0, self.frames as i64) as u64);
        if from >= to {
            return 0..0;
        }
        (from / CHUNK_FRAMES as u64) as usize..to.div_ceil(CHUNK_FRAMES as u64) as usize
    }

    /// The frames `from..to`, ready to be read. What is not in memory yet is
    /// read from the disk, and what is on either side is read ahead: playback
    /// gets there next, in one direction or the other.
    pub fn window(&self, from: i64, to: i64) -> PcmWindow {
        let wanted = self.chunks_of(from, to);
        let nearby = wanted.start.saturating_sub(1)..wanted.end + 1;
        let slots: Vec<Slot> = {
            let slots = self.inner.slots();
            slots[nearby.start.min(slots.len())..nearby.end.min(slots.len())].to_vec()
        };
        let chunk_at = |index: usize| slots.get(index - nearby.start);
        let chunks = wanted.clone().filter_map(chunk_at).map(|slot| self.inner.chunk(slot)).collect();
        if !wanted.is_empty() {
            let edges = [wanted.start.checked_sub(1), Some(wanted.end)];
            edges.into_iter().flatten().filter_map(chunk_at).for_each(|slot| self.read_ahead(slot));
        }
        PcmWindow { first: wanted.start as i64, chunks, frames: self.frames as i64 }
    }

    fn read_ahead(&self, slot: &Slot) {
        let (Slot::Disk(position), Some(disk)) = (slot, &self.inner.disk) else { return };
        if !disk.chunks.contains((self.inner.id, *position)) {
            let (inner, slot) = (Arc::downgrade(&self.inner), slot.clone());
            disk.chunks.read_ahead(move || {
                if let Some(inner) = inner.upgrade() {
                    inner.chunk(&slot);
                }
            });
        }
    }

    /// Interleaved samples of the frames `from..to`; silence where there is
    /// no audio. For going through long parts once: they do not enter the cache.
    pub fn read(&self, from: u64, to: u64) -> Vec<i16> {
        let mut samples = vec![0; (to.saturating_sub(from) * 2) as usize];
        let wanted = self.chunks_of(from as i64, to as i64);
        let slots = self.inner.slots()[wanted.clone()].to_vec();
        let end = to.min(self.frames);
        for (index, slot) in wanted.zip(&slots) {
            let chunk_start = index as u64 * CHUNK_FRAMES as u64;
            let (first, last) = (from.max(chunk_start), end.min(chunk_start + CHUNK_FRAMES as u64));
            let at = |frame: u64, origin: u64| (frame - origin) as usize * 2;
            samples[at(first, from)..at(last, from)]
                .copy_from_slice(&self.inner.load(slot)[at(first, chunk_start)..at(last, chunk_start)]);
        }
        samples
    }
}

/// A part of some audio, held in memory.
pub struct PcmWindow {
    /// Index of the first chunk held.
    first: i64,
    chunks: Vec<Chunk>,
    /// Frames of the whole audio.
    frames: i64,
}

impl PcmWindow {
    /// The stereo frame at `index`, as floats in `-1.0..=1.0`; silence
    /// outside the audio and outside the window.
    pub fn frame(&self, index: i64) -> [f32; 2] {
        if index < 0 || index >= self.frames {
            return [0.0; 2];
        }
        let chunk = usize::try_from(index / CHUNK_FRAMES as i64 - self.first).ok();
        let Some(chunk) = chunk.and_then(|chunk| self.chunks.get(chunk)) else { return [0.0; 2] };
        let at = (index as usize % CHUNK_FRAMES) * 2;
        [f32::from(chunk[at]) / 32_768.0, f32::from(chunk[at + 1]) / 32_768.0]
    }

    /// The audio at a fractional frame position, linearly interpolated.
    pub fn sample(&self, position: f64) -> [f32; 2] {
        interpolate(position, |index| self.frame(index))
    }
}

/// The value between two frames, linearly interpolated.
pub(crate) fn interpolate(position: f64, frame: impl Fn(i64) -> [f32; 2]) -> [f32; 2] {
    let base = position.floor();
    let fraction = (position - base) as f32;
    let (a, b) = (frame(base as i64), frame(base as i64 + 1));
    [a[0] + (b[0] - a[0]) * fraction, a[1] + (b[1] - a[1]) * fraction]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunks::DEFAULT_BUDGET;

    /// Stereo ramp: frame `n` holds `(n, -n)`.
    fn ramp(frames: usize) -> Vec<i16> {
        (0..frames).flat_map(|n| [n as i16, -(n as i16)]).collect()
    }

    #[test]
    fn audio_becomes_readable_chunk_by_chunk() {
        let store = PcmStore::new();
        let mut writer = PcmWriter::new(&store);
        let samples = ramp(CHUNK_FRAMES + 100);

        writer.push(&samples[..2 * (CHUNK_FRAMES - 1)]);
        assert_eq!(store.frames(), 0);
        writer.push(&samples[2 * (CHUNK_FRAMES - 1)..]);
        assert_eq!(store.frames(), CHUNK_FRAMES as u64);
        assert!(!store.is_complete());

        writer.finish();
        assert_eq!(store.frames(), CHUNK_FRAMES as u64 + 100);
        assert!(store.is_complete());
    }

    #[test]
    fn silence_is_not_stored() {
        let mut samples = vec![0; CHUNK_FRAMES * 2 * 3 + 20];
        // A single sample is enough for a chunk to have its own storage.
        samples[CHUNK_FRAMES * 2 + 7] = 1;
        let (store, path) = temporary_store("silence", DEFAULT_BUDGET);
        fill(&store, &samples);

        assert_eq!(store.frames(), CHUNK_FRAMES as u64 * 3 + 10);
        assert_eq!(store.snapshot().read(0, store.frames()), samples);
        assert_eq!(store.disk_slots(), Some(vec![Slot::Silent, Slot::Disk(0), Slot::Silent, Slot::Silent]));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), CHUNK_BYTES as u64);
        std::fs::remove_file(&path).unwrap();
    }

    /// An empty store on a temporary file, with its own cache.
    fn temporary_store(name: &str, budget: usize) -> (PcmStore, std::path::PathBuf) {
        let path = crate::testutil::temp_path(name);
        let file = File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        (PcmStore::on_disk(file, Arc::new(ChunkCache::with_budget(budget))), path)
    }

    fn fill(store: &PcmStore, samples: &[i16]) {
        let mut writer = PcmWriter::new(store);
        writer.push(samples);
        writer.finish();
    }

    /// Each frame tells where it is in the audio.
    fn landmarks(frames: usize) -> Vec<i16> {
        (0..frames).flat_map(|n| [(n % 30_011) as i16, (n / 1000) as i16]).collect()
    }

    #[test]
    fn memory_stays_bounded_however_long_the_audio_and_in_both_directions() {
        // Ten chunks' worth of memory for a hundred chunks of audio.
        let budget = 10 * CHUNK_BYTES;
        let (store, path) = temporary_store("bounded", budget);
        let samples = landmarks(100 * CHUNK_FRAMES + 77);
        fill(&store, &samples);
        let snapshot = store.snapshot();
        let cache = Arc::clone(&store.inner.disk.as_ref().unwrap().chunks);

        let check = |frame: i64, window: &PcmWindow| {
            let expected = [0, 1].map(|channel| f32::from(samples[frame as usize * 2 + channel]) / 32_768.0);
            assert_eq!(window.frame(frame), expected, "frame {frame}");
        };
        let mut starts: Vec<i64> = (0..samples.len() as i64 / 2 - 300).step_by(5000).collect();
        for _ in 0..2 {
            for start in &starts {
                let window = snapshot.window(*start, start + 300);
                (*start..start + 300).step_by(37).for_each(|frame| check(frame, &window));
                assert!(cache.bytes() <= budget);
            }
            // Then backwards, as with J.
            starts.reverse();
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn what_comes_next_is_read_ahead_on_both_sides() {
        let (store, path) = temporary_store("ahead", DEFAULT_BUDGET);
        fill(&store, &landmarks(8 * CHUNK_FRAMES));
        let cache = Arc::clone(&store.inner.disk.as_ref().unwrap().chunks);
        let middle = 4 * CHUNK_FRAMES as i64 + 10;
        store.snapshot().window(middle, middle + 100);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while ![3, 4, 5].iter().all(|chunk| cache.contains((store.inner.id, *chunk))) {
            assert!(std::time::Instant::now() < deadline, "nothing was read ahead");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(cache.bytes(), 3 * CHUNK_BYTES);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_written_leaves_the_audio_in_memory() {
        let path = crate::testutil::temp_path("read-only");
        std::fs::write(&path, b"").unwrap();
        let store = PcmStore::on_disk(File::open(&path).unwrap(), Arc::default());
        let samples = landmarks(CHUNK_FRAMES + 5);
        fill(&store, &samples);
        assert_eq!(store.snapshot().read(0, store.frames()), samples);
        assert_eq!(store.disk_slots(), None);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn windows_read_any_frame_and_are_silent_outside() {
        let store = PcmStore::from_samples(&ramp(CHUNK_FRAMES + 10));
        let snapshot = store.snapshot();
        let window = snapshot.window(-5, CHUNK_FRAMES as i64 * 9);

        assert_eq!(snapshot.frames(), CHUNK_FRAMES as u64 + 10);
        assert_eq!(window.frame(0), [0.0, 0.0]);
        assert_eq!(window.frame(1), [1.0 / 32_768.0, -1.0 / 32_768.0]);
        let last = CHUNK_FRAMES as i64 + 9;
        assert_eq!(window.frame(last)[0], last as f32 / 32_768.0);
        assert_eq!(window.frame(-1), [0.0; 2]);
        assert_eq!(window.frame(last + 1), [0.0; 2]);
        // Past the end, or before the start, there is nothing to hold.
        assert_eq!(snapshot.window(last + 1, last + 900).frame(last), [0.0; 2]);
        assert_eq!(snapshot.window(-900, 0).frame(0), [0.0; 2]);
    }

    #[test]
    fn ranges_are_read_back_padded_with_silence() {
        let store = PcmStore::from_samples(&ramp(CHUNK_FRAMES + 2));
        let snapshot = store.snapshot();
        let last = CHUNK_FRAMES as i16 + 1;
        let read = snapshot.read(CHUNK_FRAMES as u64 - 1, CHUNK_FRAMES as u64 + 4);
        assert_eq!(read, vec![last - 2, 2 - last, last - 1, 1 - last, last, -last, 0, 0, 0, 0]);
        assert!(snapshot.read(5, 5).is_empty());
    }

    #[test]
    fn fractional_positions_are_interpolated() {
        let window = PcmStore::from_samples(&[0, 0, 16_384, -16_384]).snapshot().window(0, 2);
        assert_eq!(window.sample(0.5), [0.25, -0.25]);
        assert_eq!(window.sample(1.0), [0.5, -0.5]);
    }

    #[test]
    fn a_snapshot_is_not_affected_by_later_writes() {
        let store = PcmStore::new();
        let mut writer = PcmWriter::new(&store);
        writer.push(&ramp(CHUNK_FRAMES));
        let early = store.snapshot();
        writer.push(&ramp(CHUNK_FRAMES));
        writer.finish();

        assert_eq!(early.frames(), CHUNK_FRAMES as u64);
        assert_eq!(store.snapshot().frames(), 2 * CHUNK_FRAMES as u64);
    }
}
