//! Decoded audio, waveform peaks and video proxies, kept on disk from one
//! session to the next.
//!
//! There is one file per proxy, and one per audio stream: the chunks of a
//! [`PcmStore`](crate::pcm::PcmStore), followed by its index and its peaks.
//! It is written under a temporary name and renamed once complete, so a file
//! with its final name is always whole, whatever happens to the application,
//! and several windows can share the folder.
//!
//! A media is recognised by its content, not by its place: moving or renaming
//! it does not lose its cache.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use crate::chunks::ChunkCache;
use crate::pcm::{write_all_at, PcmStore, Slot, CHUNK_BYTES, CHUNK_FRAMES};
use crate::peaks::Peaks;

/// Disk space the sound can take: about thirty hours of it.
pub const DEFAULT_BUDGET: u64 = 20 * 1024 * 1024 * 1024;
/// Disk space the proxies can take besides.
const PROXY_BUDGET: u64 = 20 * 1024 * 1024 * 1024;

/// Ends every complete file. Change it with the format, or when decoding gives
/// another sound: 02 fills the gaps with silence, 03 the one before a late
/// start, 04 plays mono sounds as loud as they are.
const MAGIC: &[u8; 8] = b"VRSAUD04";
const EXTENSION: &str = "audio";
const PROXY_EXTENSION: &str = "proxy";
const UNFINISHED: &str = "part";
/// Unfinished files older than this were left by a crash.
const ABANDONED: Duration = Duration::from_secs(24 * 3600);
/// Marks a silent chunk in the index.
const SILENT: u32 = u32::MAX;
/// How much is read at both ends of a media to recognise it.
const SAMPLE_BYTES: u64 = 64 * 1024;
/// Blocks read in between when there is only silence at both ends, and how much
/// of each.
const BLOCKS: u64 = 63;
const BLOCK_BYTES: u64 = 4 * 1024;

pub struct MediaCache {
    dir: PathBuf,
    budget: u64,
    chunks: Arc<ChunkCache>,
    /// Files this window is using.
    in_use: Mutex<HashSet<PathBuf>>,
}

/// A stream being decoded into the cache.
pub(crate) struct Draft {
    pub store: PcmStore,
    file: File,
    unfinished: PathBuf,
    finished: PathBuf,
}

/// FNV-1a: stable from one version of the application to the next.
fn hash(bytes: &[u8], seed: u64) -> u64 {
    bytes.iter().fold(seed, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01B3))
}

/// What identifies the content of a file: its size, its date, its first and
/// its last bytes, and some more in between if these tell nothing.
fn fingerprint(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    let date = metadata.modified()?.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let mut sample = Vec::new();
    Read::by_ref(&mut file).take(SAMPLE_BYTES).read_to_end(&mut sample)?;
    file.seek(SeekFrom::Start(size.saturating_sub(SAMPLE_BYTES)))?;
    Read::by_ref(&mut file).take(SAMPLE_BYTES).read_to_end(&mut sample)?;
    // The tracks of a song have the same length, often the same date, and start
    // and end with silence: nearly nothing but the same few bytes, zeros or
    // others. The other files are spared the reading, and keep the name they had
    // in the cache.
    let mut counts = [0; 256];
    sample.iter().for_each(|byte| counts[usize::from(*byte)] += 1);
    counts.sort_unstable();
    if counts[240..].iter().sum::<usize>() > sample.len() / 4 * 3 {
        for block in 1..=BLOCKS {
            file.seek(SeekFrom::Start(size / (BLOCKS + 1) * block))?;
            Read::by_ref(&mut file).take(BLOCK_BYTES).read_to_end(&mut sample)?;
        }
    }
    sample.extend(date.to_le_bytes());
    // Two independent hashes make an accidental match out of the question.
    let (a, b) = (hash(&sample, 0xCBF2_9CE4_8422_2325), hash(&sample, 0x9E37_79B9_7F4A_7C15));
    Ok(format!("{size:x}-{a:016x}{b:016x}"))
}

/// A name no other file being written has, in this window or in another.
fn unique_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The end of a file: where its chunks are and its peaks.
fn footer(slots: &[Slot], frames: u64, peaks: &Peaks) -> Vec<u8> {
    let mut bytes = frames.to_le_bytes().to_vec();
    bytes.extend((slots.len() as u64).to_le_bytes());
    for slot in slots {
        let position = if let Slot::Disk(position) = slot { *position } else { SILENT };
        bytes.extend(position.to_le_bytes());
    }
    bytes.extend(peaks.to_bytes());
    bytes.extend((bytes.len() as u64).to_le_bytes());
    bytes.extend(MAGIC);
    bytes
}

/// Read back a [`footer`]; `None` if the file is not one of ours, or damaged.
fn read_footer(file: &mut File) -> Option<(Vec<Slot>, u64, Peaks)> {
    let size = file.metadata().ok()?.len();
    let mut end = [0; 16];
    file.seek(SeekFrom::End(-16)).ok()?;
    file.read_exact(&mut end).ok()?;
    let length = u64::from_le_bytes(*end.first_chunk()?);
    if end[8..] != MAGIC[..] || length.checked_add(16)? > size {
        return None;
    }
    let start = size - 16 - length;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0; usize::try_from(length).ok()?];
    file.read_exact(&mut bytes).ok()?;

    let (frames, rest) = bytes.split_first_chunk::<8>()?;
    let (count, rest) = rest.split_first_chunk::<8>()?;
    let (frames, count) = (u64::from_le_bytes(*frames), u64::from_le_bytes(*count));
    let (index, peaks) = rest.split_at_checked(usize::try_from(count.checked_mul(4)?).ok()?)?;
    let slots: Vec<Slot> = index
        .as_chunks::<4>()
        .0
        .iter()
        .map(|position| match u32::from_le_bytes(*position) {
            SILENT => Slot::Silent,
            position => Slot::Disk(position),
        })
        .collect();
    // The chunks take exactly the room before the footer.
    let stored = slots.iter().filter(|slot| **slot != Slot::Silent).count() as u64;
    let consistent = stored * CHUNK_BYTES as u64 == start && frames.div_ceil(CHUNK_FRAMES as u64) == count;
    consistent.then_some((slots, frames, Peaks::from_bytes(peaks)?))
}

impl MediaCache {
    /// A cache in the folder `dir`, created if needed, of at most `budget` bytes.
    pub fn new(dir: impl Into<PathBuf>, budget: u64) -> Self {
        let cache = Self { dir: dir.into(), budget, chunks: Arc::default(), in_use: Mutex::default() };
        // Without the folder nothing can be written: the audio stays in memory.
        let _ = fs::create_dir_all(&cache.dir);
        cache
    }

    fn in_use(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.in_use.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Name under which the streams of the media at `path` are kept.
    pub(crate) fn key(&self, path: &Path) -> Option<String> {
        fingerprint(path).ok()
    }

    fn path_of(&self, key: &str, stream: usize) -> PathBuf {
        self.dir.join(format!("{key}-{stream}.{EXTENSION}"))
    }

    /// The sound and the peaks of a stream, if they are in the cache.
    pub(crate) fn open(&self, key: &str, stream: usize) -> Option<(PcmStore, Peaks)> {
        let path = self.path_of(key, stream);
        let mut file = File::options().read(true).write(true).open(&path).ok()?;
        let Some((slots, frames, peaks)) = read_footer(&mut file) else {
            // Damaged, or from another version: it will be made again.
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        };
        // The date tells which files were used last.
        let _ = file.set_modified(SystemTime::now());
        self.in_use().insert(path);
        Some((PcmStore::from_disk(file, Arc::clone(&self.chunks), slots, frames), peaks))
    }

    /// Start keeping a stream. `None` when the folder cannot be written.
    pub(crate) fn create(&self, key: &str, stream: usize) -> Option<Draft> {
        let finished = self.path_of(key, stream);
        let unfinished = self.dir.join(format!("{key}-{stream}.{}.{UNFINISHED}", unique_name()));
        let file = File::options().read(true).write(true).create_new(true).open(&unfinished).ok()?;
        let store = PcmStore::on_disk(file.try_clone().ok()?, Arc::clone(&self.chunks));
        Some(Draft { store, file, unfinished, finished })
    }

    /// Keep a stream that was entirely decoded.
    pub(crate) fn finish(&self, draft: Draft, store: &PcmStore, peaks: &Peaks) {
        let written = store.disk_slots().is_some_and(|slots| {
            // At an explicit place: the sound may be playing already, and
            // reading it moves the cursor of the file.
            let chunks = slots.iter().filter(|slot| **slot != Slot::Silent).count() as u64;
            write_all_at(&draft.file, &footer(&slots, store.frames(), peaks), chunks * CHUNK_BYTES as u64).is_ok()
        });
        if !written || fs::rename(&draft.unfinished, &draft.finished).is_err() {
            // Also when another window has just kept the same stream.
            self.abandon(&draft);
            return;
        }
        self.in_use().insert(draft.finished);
        self.make_room();
    }

    fn proxy_path(&self, key: &str, height: u32) -> PathBuf {
        self.dir.join(format!("{key}-{height}.{PROXY_EXTENSION}"))
    }

    /// The proxy of a media, if it is in the cache.
    pub(crate) fn open_proxy(&self, key: &str, height: u32) -> Option<PathBuf> {
        let path = self.proxy_path(key, height);
        // The date tells which files were used last.
        File::options().write(true).open(&path).ok()?.set_modified(SystemTime::now()).ok()?;
        self.in_use().insert(path.clone());
        Some(path)
    }

    /// Where to write the proxy of a media before it is [kept](Self::keep_proxy).
    pub(crate) fn unfinished_proxy(&self, key: &str, height: u32) -> PathBuf {
        self.dir.join(format!("{key}-{height}.{}.{UNFINISHED}", unique_name()))
    }

    /// Keep a proxy that is complete, and return its final place.
    pub(crate) fn keep_proxy(&self, unfinished: &Path, key: &str, height: u32) -> io::Result<PathBuf> {
        let path = self.proxy_path(key, height);
        fs::rename(unfinished, &path)?;
        self.in_use().insert(path.clone());
        self.make_room();
        Ok(path)
    }

    /// Give up keeping a stream. Its sound stays readable: the file only
    /// disappears when it is closed.
    pub(crate) fn abandon(&self, draft: &Draft) {
        let _ = fs::remove_file(&draft.unfinished);
    }

    /// Delete the files used longest ago until the cache fits its budget, and
    /// what crashes left behind.
    pub(crate) fn make_room(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        let (mut sounds, mut proxies) = (Vec::new(), Vec::new());
        for entry in entries.flatten() {
            let (path, Ok(metadata)) = (entry.path(), entry.metadata()) else { continue };
            let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            // Only our own files: the user may have chosen a shared folder.
            match path.extension().and_then(|extension| extension.to_str()) {
                Some(EXTENSION) => sounds.push((used, metadata.len(), path)),
                Some(PROXY_EXTENSION) => proxies.push((used, metadata.len(), path)),
                Some(UNFINISHED) if used.elapsed().is_ok_and(|age| age > ABANDONED) => {
                    let _ = fs::remove_file(&path);
                }
                _ => {}
            }
        }
        for (mut files, budget) in [(sounds, self.budget), (proxies, PROXY_BUDGET)] {
            files.sort();
            let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
            let in_use = self.in_use();
            for (_, size, path) in files {
                if total <= budget {
                    break;
                }
                if !in_use.contains(&path) && fs::remove_file(&path).is_ok() {
                    total -= size;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcm::PcmWriter;
    use crate::testutil;

    fn cache(name: &str, budget: u64) -> MediaCache {
        MediaCache::new(testutil::temp_path(name), budget)
    }

    fn sound(frames: usize) -> Vec<i16> {
        (0..frames).flat_map(|n| [(n % 20_000) as i16 + 1, -((n % 7_000) as i16) - 1]).collect()
    }

    /// Keep `samples` as the stream 1 of `key`.
    fn keep(cache: &MediaCache, key: &str, samples: &[i16]) {
        let mut draft = cache.create(key, 1).unwrap();
        let store = std::mem::take(&mut draft.store);
        let mut writer = PcmWriter::new(&store);
        writer.push(samples);
        writer.finish();
        cache.finish(draft, &store, &Peaks::from_samples(samples));
    }

    fn names(cache: &MediaCache) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(&cache.dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_kept_stream_is_read_back_by_the_next_session() {
        let first = cache("kept", DEFAULT_BUDGET);
        // Sound, silence, then a short end.
        let mut samples = sound(CHUNK_FRAMES * 2);
        samples.extend(vec![0; CHUNK_FRAMES * 2 * 3]);
        samples.extend(sound(500));
        assert!(first.open("media", 1).is_none());
        keep(&first, "media", &samples);
        assert_eq!(names(&first), ["media-1.audio"]);

        let next = MediaCache::new(&first.dir, DEFAULT_BUDGET);
        let (store, peaks) = next.open("media", 1).unwrap();
        assert!(store.is_complete());
        assert_eq!(store.frames(), samples.len() as u64 / 2);
        assert_eq!(store.snapshot().read(0, store.frames()), samples);
        assert_eq!(peaks.range(0.0, 60_000.0), Peaks::from_samples(&samples).range(0.0, 60_000.0));
        assert!(next.open("media", 2).is_none() && next.open("other", 1).is_none());
        drop((store, first));
        fs::remove_dir_all(&next.dir).unwrap();
    }

    #[test]
    fn a_damaged_file_is_made_again() {
        let cache = cache("damaged", DEFAULT_BUDGET);
        keep(&cache, "media", &sound(CHUNK_FRAMES + 9));
        let path = cache.path_of("media", 1);
        let whole = fs::read(&path).unwrap();
        for damaged in [&whole[..whole.len() - 1], &whole[1..], &whole[whole.len() - 16..], &[]] {
            fs::write(&path, damaged).unwrap();
            assert!(cache.open("media", 1).is_none(), "{} bytes", damaged.len());
            assert!(!path.exists());
        }
        fs::remove_dir_all(&cache.dir).unwrap();
    }

    #[test]
    fn an_abandoned_stream_leaves_nothing_but_stays_readable() {
        let cache = cache("abandoned", DEFAULT_BUDGET);
        let mut draft = cache.create("media", 1).unwrap();
        let store = std::mem::take(&mut draft.store);
        let samples = sound(CHUNK_FRAMES * 2);
        let mut writer = PcmWriter::new(&store);
        writer.push(&samples);
        writer.finish();
        cache.abandon(&draft);
        drop(draft);
        assert_eq!(store.snapshot().read(0, store.frames()), samples);
        drop(store);
        assert!(names(&cache).is_empty());
        fs::remove_dir_all(&cache.dir).unwrap();
    }

    #[test]
    fn the_files_used_longest_ago_make_room_for_the_others() {
        let writer = cache("room", DEFAULT_BUDGET);
        for key in ["a", "b", "c"] {
            keep(&writer, key, &sound(CHUNK_FRAMES * 4));
        }
        fs::write(writer.dir.join("notes.txt"), "mine").unwrap();
        for (age, key) in [(300, "a"), (200, "b"), (100, "c")] {
            let file = File::options().write(true).open(writer.path_of(key, 1)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        }
        // Room for two and a half; the oldest is in use.
        let size = fs::metadata(writer.path_of("a", 1)).unwrap().len();
        let next = MediaCache::new(&writer.dir, size * 5 / 2);
        let held = next.open("a", 1).unwrap();
        File::options()
            .write(true)
            .open(next.path_of("a", 1))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(300))
            .unwrap();
        next.make_room();
        assert_eq!(names(&next), ["a-1.audio", "c-1.audio", "notes.txt"]);
        drop(held);
        fs::remove_dir_all(&next.dir).unwrap();
    }

    #[test]
    fn a_media_is_recognised_wherever_it_is() {
        let (here, there) = (testutil::temp_path("here.wav"), testutil::temp_path("there.wav"));
        fs::write(&here, vec![7; 300_000]).unwrap();
        let known = fingerprint(&here).unwrap();
        fs::rename(&here, &there).unwrap();
        assert_eq!(fingerprint(&there).unwrap(), known);

        // Another content of the same size and date is another media.
        let date = fs::metadata(&there).unwrap().modified().unwrap();
        let mut other = vec![7; 300_000];
        other[299_999] = 8;
        fs::write(&there, other).unwrap();
        File::options().write(true).open(&there).unwrap().set_modified(date).unwrap();
        assert_ne!(fingerprint(&there).unwrap(), known);
        fs::remove_file(&there).unwrap();
    }

    #[test]
    fn sounds_silent_at_both_ends_are_not_mistaken_for_one_another() {
        let date = SystemTime::now();
        // The silence of a sound in 16 bits, in 8 bits, and what fills an MP3.
        for silence in [[0, 0], [0x80, 0x80], [0xAA, 0x55]] {
            // A header, silence, and a voice in the middle.
            let known = [12, 3].map(|voice: u8| {
                let path = testutil::temp_path("stem.wav");
                let sound = (0..144_000).map(|n| if (48_000..96_000).contains(&n) { [voice, 0] } else { silence });
                fs::write(&path, [&[7; 1000][..], sound.collect::<Vec<_>>().as_flattened()].concat()).unwrap();
                File::options().write(true).open(&path).unwrap().set_modified(date).unwrap();
                let fingerprint = fingerprint(&path).unwrap();
                fs::remove_file(&path).unwrap();
                fingerprint
            });
            assert_ne!(known[0], known[1], "{silence:?}");
        }
    }
}
