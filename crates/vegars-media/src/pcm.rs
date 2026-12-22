//! Decoded audio kept in memory: stereo, 16-bit, at [`PCM_RATE`].
//!
//! A [`PcmStore`] is filled chunk by chunk by a decoding thread while other
//! threads read it. Readers take a [`PcmSnapshot`], a cheap list of
//! reference-counted chunks, and then access samples without any locking:
//! that is what lets the mixer read at arbitrary positions and speeds,
//! forwards or backwards.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// Sample rate every source is converted to when decoded.
pub const PCM_RATE: u32 = 48_000;

/// Frames per chunk. Decoded audio becomes readable one chunk at a time.
pub const CHUNK_FRAMES: usize = 1 << 14;

/// A chunk of silence, shared by all stores. Recordings with a stream per
/// source are silent most of the time on some of them (a muted microphone, a
/// voice chat nobody speaks in): that must not cost memory.
fn silent_chunk() -> Arc<[i16]> {
    static SILENCE: OnceLock<Arc<[i16]>> = OnceLock::new();
    Arc::clone(SILENCE.get_or_init(|| vec![0; CHUNK_FRAMES * 2].into()))
}

#[derive(Default)]
pub struct PcmStore {
    /// Interleaved stereo chunks: all hold `CHUNK_FRAMES` frames except the last.
    chunks: RwLock<Vec<Arc<[i16]>>>,
    frames: AtomicU64,
    complete: AtomicBool,
}

impl PcmStore {
    pub fn new() -> Self {
        Self::default()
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
        self.frames.load(Ordering::Acquire)
    }

    /// Whether decoding has finished.
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// A consistent view of what has been decoded so far.
    pub fn snapshot(&self) -> PcmSnapshot {
        // A poisoned lock only means the writer panicked: what it had already
        // published is still valid.
        let chunks = self.chunks.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        let frames = chunks.iter().map(|chunk| chunk.len() as u64 / 2).sum();
        PcmSnapshot { chunks: chunks.clone(), frames }
    }

    fn publish(&self, chunk: Vec<i16>) {
        let frames = chunk.len() as u64 / 2;
        let silent = chunk.len() == CHUNK_FRAMES * 2 && chunk.iter().all(|sample| *sample == 0);
        let chunk = if silent { silent_chunk() } else { chunk.into() };
        self.chunks.write().unwrap_or_else(|poisoned| poisoned.into_inner()).push(chunk);
        self.frames.fetch_add(frames, Ordering::AcqRel);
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
                self.store.publish(chunk);
            }
        }
    }

    /// Publish what is left and mark the store complete.
    pub fn finish(mut self) {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            self.store.publish(rest);
        }
        self.store.complete.store(true, Ordering::Release);
    }
}

/// Lock-free random access to the audio decoded when the snapshot was taken.
#[derive(Clone, Default)]
pub struct PcmSnapshot {
    chunks: Vec<Arc<[i16]>>,
    frames: u64,
}

impl PcmSnapshot {
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Whether this is the same audio as `earlier`, or what it became as
    /// decoding went on, rather than the sound of another file. Cheap: the
    /// samples are shared, not compared.
    pub fn continues(&self, earlier: &Self) -> bool {
        self.chunks.len() >= earlier.chunks.len()
            && self.chunks.iter().zip(&earlier.chunks).all(|(now, before)| Arc::ptr_eq(now, before))
    }

    /// The stereo frame at `index`, as floats in `-1.0..=1.0`; silence outside the audio.
    pub fn frame(&self, index: i64) -> [f32; 2] {
        if index < 0 || index as u64 >= self.frames {
            return [0.0; 2];
        }
        let index = index as usize;
        let chunk = &self.chunks[index / CHUNK_FRAMES];
        let at = (index % CHUNK_FRAMES) * 2;
        [f32::from(chunk[at]) / 32_768.0, f32::from(chunk[at + 1]) / 32_768.0]
    }

    /// Interleaved samples of the frames `from..to`; silence where there is no audio.
    pub fn read(&self, from: u64, to: u64) -> Vec<i16> {
        let mut samples = Vec::with_capacity((to.saturating_sub(from) * 2) as usize);
        for index in from..to {
            if index < self.frames {
                let chunk = &self.chunks[index as usize / CHUNK_FRAMES];
                let at = (index as usize % CHUNK_FRAMES) * 2;
                samples.extend_from_slice(&chunk[at..at + 2]);
            } else {
                samples.extend_from_slice(&[0, 0]);
            }
        }
        samples
    }

    /// The audio at a fractional frame position, linearly interpolated.
    pub fn sample(&self, position: f64) -> [f32; 2] {
        let base = position.floor();
        let fraction = (position - base) as f32;
        let (a, b) = (self.frame(base as i64), self.frame(base as i64 + 1));
        [a[0] + (b[0] - a[0]) * fraction, a[1] + (b[1] - a[1]) * fraction]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn silence_is_stored_once() {
        let mut samples = vec![0; CHUNK_FRAMES * 2 * 3 + 20];
        // A single sample is enough for a chunk to have its own storage.
        samples[CHUNK_FRAMES * 2 + 7] = 1;
        let (a, b) = (PcmStore::from_samples(&samples).snapshot(), PcmStore::from_samples(&samples).snapshot());

        assert_eq!(a.frames(), CHUNK_FRAMES as u64 * 3 + 10);
        assert_eq!(a.read(0, a.frames()), samples);
        assert!(Arc::ptr_eq(&a.chunks[0], &a.chunks[2]) && Arc::ptr_eq(&a.chunks[0], &b.chunks[0]));
        assert!(!Arc::ptr_eq(&a.chunks[1], &b.chunks[1]));
        // An incomplete last chunk keeps its own length.
        assert_eq!(a.chunks[3].len(), 20);
    }

    #[test]
    fn snapshots_read_any_frame_and_are_silent_outside() {
        let store = PcmStore::from_samples(&ramp(CHUNK_FRAMES + 10));
        let snapshot = store.snapshot();

        assert_eq!(snapshot.frames(), CHUNK_FRAMES as u64 + 10);
        assert_eq!(snapshot.frame(0), [0.0, 0.0]);
        assert_eq!(snapshot.frame(1), [1.0 / 32_768.0, -1.0 / 32_768.0]);
        let last = CHUNK_FRAMES as i64 + 9;
        assert_eq!(snapshot.frame(last)[0], last as f32 / 32_768.0);
        assert_eq!(snapshot.frame(-1), [0.0; 2]);
        assert_eq!(snapshot.frame(last + 1), [0.0; 2]);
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
        let store = PcmStore::from_samples(&[0, 0, 16_384, -16_384]);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.sample(0.5), [0.25, -0.25]);
        assert_eq!(snapshot.sample(1.0), [0.5, -0.5]);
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
