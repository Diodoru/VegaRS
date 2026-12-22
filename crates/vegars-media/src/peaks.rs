//! Multi-resolution waveform peaks.
//!
//! Level 0 stores the minimum and maximum of every [`BASE_FRAMES_PER_PEAK`]
//! frames; each following level summarises [`LEVEL_FACTOR`] peaks of the
//! previous one. Drawing a waveform at any zoom then only needs a handful of
//! peaks per pixel. Peaks are built incrementally while the audio is decoded,
//! so the waveform grows on screen as decoding progresses.

/// Frames summarised by one peak of the finest level.
pub const BASE_FRAMES_PER_PEAK: usize = 256;
/// Peaks of one level summarised by one peak of the next.
pub const LEVEL_FACTOR: usize = 4;
const LEVEL_COUNT: usize = 6;

type Peak = [i16; 2];

fn merge(a: Peak, b: Peak) -> Peak {
    [a[0].min(b[0]), a[1].max(b[1])]
}

#[derive(Clone, Debug, Default)]
pub struct Peaks {
    /// `levels[n]` holds one `[min, max]` per `BASE_FRAMES_PER_PEAK * LEVEL_FACTOR^n` frames.
    levels: [Vec<Peak>; LEVEL_COUNT],
    /// Peak of the frames not yet forming a complete level 0 entry.
    partial: Option<Peak>,
    partial_frames: usize,
    frames: u64,
}

impl Peaks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Peaks of a complete block of interleaved stereo samples.
    pub fn from_samples(interleaved: &[i16]) -> Self {
        let mut peaks = Self::new();
        peaks.push(interleaved);
        peaks.finish();
        peaks
    }

    /// Frames covered so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Frames summarised by one peak of `level`.
    fn frames_per_peak(level: usize) -> usize {
        BASE_FRAMES_PER_PEAK * LEVEL_FACTOR.pow(level as u32)
    }

    /// Add interleaved stereo samples. Both channels feed the same peak.
    pub fn push(&mut self, interleaved: &[i16]) {
        for frame in interleaved.as_chunks::<2>().0 {
            let peak = [frame[0].min(frame[1]), frame[0].max(frame[1])];
            self.partial = Some(self.partial.map_or(peak, |partial| merge(partial, peak)));
            self.partial_frames += 1;
            self.frames += 1;
            if self.partial_frames == BASE_FRAMES_PER_PEAK {
                self.flush_partial();
            }
        }
    }

    /// Account for a trailing incomplete peak once decoding is over.
    pub fn finish(&mut self) {
        self.flush_partial();
    }

    /// The peaks of a finished sound as bytes, to be saved.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.frames.to_le_bytes().to_vec();
        for level in &self.levels {
            bytes.extend((level.len() as u64).to_le_bytes());
            bytes.extend(level.iter().flatten().flat_map(|value| value.to_le_bytes()));
        }
        bytes
    }

    /// Read back what [`to_bytes`](Self::to_bytes) made; `None` if it is damaged.
    pub(crate) fn from_bytes(mut bytes: &[u8]) -> Option<Self> {
        let number = |bytes: &mut &[u8]| {
            let (value, rest) = bytes.split_first_chunk::<8>()?;
            *bytes = rest;
            Some(u64::from_le_bytes(*value))
        };
        let mut peaks = Self { frames: number(&mut bytes)?, ..Self::default() };
        for level in &mut peaks.levels {
            let length = usize::try_from(number(&mut bytes)?).ok()?.checked_mul(4)?;
            let (values, rest) = bytes.split_at_checked(length)?;
            bytes = rest;
            let value = |pair: [u8; 2]| i16::from_le_bytes(pair);
            *level = values.as_chunks::<4>().0.iter().map(|[a, b, c, d]| [value([*a, *b]), value([*c, *d])]).collect();
        }
        bytes.is_empty().then_some(peaks)
    }

    fn flush_partial(&mut self) {
        let Some(peak) = self.partial.take() else { return };
        self.partial_frames = 0;
        self.levels[0].push(peak);
        // Each time a level completes a group, summarise it one level up.
        for level in 1..LEVEL_COUNT {
            let below = &self.levels[level - 1];
            if !below.len().is_multiple_of(LEVEL_FACTOR) {
                break;
            }
            let group = below[below.len() - LEVEL_FACTOR..].iter().copied().reduce(merge).unwrap_or(peak);
            self.levels[level].push(group);
        }
    }

    /// The parts of the frames `from..to` where the sound stays under `level`
    /// (`0.0..=1.0`) for at least `shortest` frames. They are precise to one
    /// peak. There is no sound after the end of the audio.
    pub fn silences(&self, from: u64, to: u64, level: f32, shortest: u64) -> Vec<(u64, u64)> {
        let limit = (level.clamp(0.0, 1.0) * 32_768.0) as i32;
        let quiet = |[min, max]: &Peak| i32::from(*max) <= limit && i32::from(*min) >= -limit;
        let width = BASE_FRAMES_PER_PEAK as u64;
        let mut silences = Vec::new();
        let mut start = None;
        let mut close = |start: &mut Option<u64>, end: u64| {
            if let Some(start) = start.take().filter(|start| end - start >= shortest.max(1)) {
                silences.push((start, end));
            }
        };
        for index in from / width..to.div_ceil(width) {
            let first = (index * width).max(from);
            if self.levels[0].get(index as usize).is_none_or(quiet) {
                start = start.or(Some(first));
            } else {
                close(&mut start, first);
            }
        }
        close(&mut start, to);
        silences
    }

    /// Minimum and maximum (in `-1.0..=1.0`) of the frames in `from..to`.
    /// `None` when that range has not been decoded yet or is empty.
    pub fn range(&self, from: f64, to: f64) -> Option<(f32, f32)> {
        let (from, to) = (from.max(0.0), to.min(self.frames as f64));
        if to <= from {
            return None;
        }
        // The coarsest level that still has at least one peak for the span.
        let span = to - from;
        let level = (0..LEVEL_COUNT)
            .rev()
            .find(|level| Self::frames_per_peak(*level) as f64 <= span && !self.levels[*level].is_empty())
            .unwrap_or(0);
        let [min, max] = self.collect(level, from, to)?;
        Some((f32::from(min) / 32_768.0, f32::from(max) / 32_768.0))
    }

    /// Peak of the frames in `from..to`, read from `level` where it is
    /// complete and from the finer levels for the tail it does not cover yet.
    fn collect(&self, level: usize, from: f64, to: f64) -> Option<Peak> {
        let width = Self::frames_per_peak(level) as f64;
        let peaks = &self.levels[level];
        let covered = peaks.len() as f64 * width;
        let head = (from < covered)
            .then(|| {
                let first = (from / width).floor() as usize;
                let last = ((to.min(covered) / width).ceil() as usize).clamp(first + 1, peaks.len());
                peaks[first..last].iter().copied().reduce(merge)
            })
            .flatten();
        let tail = match (to > covered, level) {
            (false, _) => None,
            (true, 0) => self.partial,
            (true, _) => self.collect(level - 1, from.max(covered), to),
        };
        [head, tail].into_iter().flatten().reduce(merge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silences_are_the_quiet_parts_that_last() {
        // A tone, a long pause, a tone, a short pause, a tone, a faint noise.
        let mut samples = Vec::new();
        for (blocks, level) in [(4, 8000), (10, 0), (4, 8000), (2, 0), (4, -8000), (6, 100)] {
            samples.extend(std::iter::repeat_n(level as i16, blocks * BASE_FRAMES_PER_PEAK * 2));
        }
        let peaks = Peaks::from_samples(&samples);
        let block = |count: u64| count * BASE_FRAMES_PER_PEAK as u64;
        let found = |level, shortest| peaks.silences(0, block(30), level, shortest);
        assert_eq!(found(0.01, block(5)), [(block(4), block(14)), (block(24), block(30))]);
        assert_eq!(found(0.01, 1).len(), 3);
        assert_eq!(found(0.001, block(5)), [(block(4), block(14))]);
        assert_eq!(found(0.5, 1), [(0, block(30))]);
        // Part of the sound, starting in the pause; and past its end.
        assert_eq!(peaks.silences(block(6) + 10, block(15), 0.01, 1), [(block(6) + 10, block(14))]);
        assert_eq!(peaks.silences(block(20), block(40), 0.01, 1), [(block(24), block(40))]);
        assert!(peaks.silences(block(5), block(5), 0.01, 1).is_empty());
    }

    /// Stereo samples where frame `n` holds `value(n)` on both channels.
    fn signal(frames: usize, value: impl Fn(usize) -> i16) -> Vec<i16> {
        (0..frames).flat_map(|n| [value(n); 2]).collect()
    }

    fn approx(actual: Option<(f32, f32)>, min: f32, max: f32) -> bool {
        actual.is_some_and(|(a, b)| (a - min).abs() < 1e-4 && (b - max).abs() < 1e-4)
    }

    #[test]
    fn peaks_bound_the_signal() {
        // A burst of +0.5 between frames 1000 and 1100, -0.25 elsewhere.
        let samples = signal(8192, |n| if (1000..1100).contains(&n) { 16_384 } else { -8192 });
        let peaks = Peaks::from_samples(&samples);

        assert_eq!(peaks.frames(), 8192);
        assert!(approx(peaks.range(0.0, 8192.0), -0.25, 0.5));
        assert!(approx(peaks.range(0.0, 512.0), -0.25, -0.25));
        assert!(approx(peaks.range(768.0, 1280.0), -0.25, 0.5));
        assert!(approx(peaks.range(4096.0, 8192.0), -0.25, -0.25));
    }

    #[test]
    fn both_channels_contribute() {
        let samples: Vec<i16> = (0..512).flat_map(|_| [16_384, -16_384]).collect();
        assert!(approx(Peaks::from_samples(&samples).range(0.0, 512.0), -0.5, 0.5));
    }

    #[test]
    fn incremental_and_one_shot_builds_agree() {
        let samples = signal(70_000, |n| ((n * 37) % 20_000) as i16 - 10_000);
        let whole = Peaks::from_samples(&samples);
        let mut incremental = Peaks::new();
        for piece in samples.chunks(1234 * 2) {
            incremental.push(piece);
        }
        incremental.finish();

        for (from, to) in [(0.0, 70_000.0), (5.0, 300.0), (10_000.0, 30_000.0), (69_000.0, 70_000.0)] {
            assert_eq!(incremental.range(from, to), whole.range(from, to), "{from}..{to}");
        }
    }

    #[test]
    fn saved_peaks_are_read_back_unless_damaged() {
        let peaks = Peaks::from_samples(&signal(100_000, |n| (n % 9_000) as i16 - 4_000));
        let bytes = peaks.to_bytes();
        let read = Peaks::from_bytes(&bytes).unwrap();
        assert_eq!((read.frames(), &read.levels), (peaks.frames(), &peaks.levels));
        assert!(Peaks::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        assert!(Peaks::from_bytes(&[bytes.as_slice(), &[0]].concat()).is_none());
        assert!(Peaks::from_bytes(&[0xFF; 64]).is_none());
    }

    #[test]
    fn the_undecoded_part_has_no_peaks() {
        let mut peaks = Peaks::new();
        peaks.push(&signal(1000, |_| 3277));
        assert!(peaks.range(2000.0, 3000.0).is_none());
        assert!(peaks.range(10.0, 10.0).is_none());
        // What has been pushed is visible even before `finish`.
        assert!(approx(peaks.range(900.0, 1000.0), 0.1, 0.1));
        assert!(approx(peaks.range(0.0, 5000.0), 0.1, 0.1));
    }

    #[test]
    fn coarse_levels_include_the_incomplete_tail() {
        // 5 base peaks: level 1 has one entry (4 peaks), the 5th only exists in level 0.
        let samples = signal(5 * BASE_FRAMES_PER_PEAK, |n| if n >= 4 * BASE_FRAMES_PER_PEAK { 16_384 } else { 0 });
        let peaks = Peaks::from_samples(&samples);
        assert!(approx(peaks.range(0.0, (5 * BASE_FRAMES_PER_PEAK) as f64), 0.0, 0.5));
    }
}
