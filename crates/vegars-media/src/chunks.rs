//! Pieces of audio read from disk and kept in memory for a while.
//!
//! The cache is bounded: however long the recordings are, what stays in
//! memory is what was played last, and what comes next.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use crossbeam_channel::Sender;

/// Memory used at most by the chunks of all the media together.
pub const DEFAULT_BUDGET: usize = 64 * 1024 * 1024;

/// A store, and one of its chunks.
pub(crate) type ChunkKey = (u64, u32);
/// Interleaved stereo samples.
pub(crate) type Chunk = Arc<[i16]>;

type Load = Box<dyn FnOnce() + Send>;

struct State {
    /// Each chunk with the moment it was last used.
    chunks: HashMap<ChunkKey, (Chunk, u64)>,
    clock: u64,
    bytes: usize,
}

pub struct ChunkCache {
    state: Mutex<State>,
    budget: usize,
    /// Work for the thread that reads ahead.
    ahead: Sender<Load>,
}

impl Default for ChunkCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }
}

fn size(chunk: &Chunk) -> usize {
    std::mem::size_of_val::<[i16]>(chunk)
}

impl ChunkCache {
    /// A cache holding at most `budget` bytes.
    pub fn with_budget(budget: usize) -> Self {
        // When this many requests are waiting, the disk does not follow:
        // chunks will be read when they are needed.
        let (ahead, requests) = crossbeam_channel::bounded::<Load>(64);
        thread::Builder::new()
            .name("vegars-read-ahead".to_owned())
            .spawn(move || requests.into_iter().for_each(|load| load()))
            .ok();
        Self { state: Mutex::new(State { chunks: HashMap::new(), clock: 0, bytes: 0 }), budget, ahead }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent even if a holder panicked.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Bytes of audio held.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    pub(crate) fn contains(&self, key: ChunkKey) -> bool {
        self.lock().chunks.contains_key(&key)
    }

    /// The chunk `key`, read with `load` if it is not in memory.
    pub(crate) fn get(&self, key: ChunkKey, load: impl FnOnce() -> Chunk) -> Chunk {
        {
            let mut state = self.lock();
            state.clock += 1;
            let now = state.clock;
            if let Some((chunk, used)) = state.chunks.get_mut(&key) {
                *used = now;
                return Arc::clone(chunk);
            }
        }
        // Read without holding the lock: others can go on meanwhile.
        let chunk = load();
        let mut state = self.lock();
        let now = state.clock;
        state.bytes += size(&chunk);
        if let Some((replaced, _)) = state.chunks.insert(key, (Arc::clone(&chunk), now)) {
            state.bytes -= size(&replaced);
        }
        while state.bytes > self.budget && state.chunks.len() > 1 {
            let oldest = state.chunks.iter().filter(|(other, _)| **other != key).min_by_key(|(_, (_, used))| *used);
            let Some(oldest) = oldest.map(|(key, _)| *key) else { break };
            if let Some((dropped, _)) = state.chunks.remove(&oldest) {
                state.bytes -= size(&dropped);
            }
        }
        chunk
    }

    /// Run `load`, which should [`get`](Self::get) a chunk, on the thread that reads ahead.
    pub(crate) fn read_ahead(&self, load: impl FnOnce() + Send + 'static) {
        let _ = self.ahead.try_send(Box::new(load));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(value: i16) -> Chunk {
        vec![value; 50].into()
    }

    #[test]
    fn the_least_recently_used_chunks_leave_first() {
        let cache = ChunkCache::with_budget(300);
        for index in 0..3 {
            cache.get((1, index), || chunk(index as i16));
        }
        assert_eq!(cache.bytes(), 300);

        // Chunk 0 is used again: 1 is now the oldest.
        assert_eq!(cache.get((1, 0), || panic!("it is in memory"))[0], 0);
        cache.get((2, 0), || chunk(9));
        assert!(cache.contains((1, 0)) && !cache.contains((1, 1)) && cache.contains((1, 2)) && cache.contains((2, 0)));
        assert_eq!(cache.bytes(), 300);
    }
}
