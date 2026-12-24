//! Time-stretching that keeps the pitch (WSOLA).
//!
//! Playing audio faster or slower by resampling shifts its pitch. WSOLA
//! (waveform similarity overlap-add) instead rebuilds the sound from short
//! windows of the original taken at a different pace. Each window is placed
//! where it lines up best with the end of the previous one, so periodic
//! sounds keep their period — their pitch — whatever the speed.
//!
//! Only where the windows go has to be computed beforehand: that is a
//! [`StretchMap`], a few hundred bytes per second. The sound itself is put
//! together from the original when it is played.
//!
//! A sound is stretched part by part, always cut at the same places. Where its
//! windows go depends on the sound and on the speed only, not on the events that
//! play it: cutting, trimming or moving one does not change what is heard.

use std::ops::Range;
use std::sync::OnceLock;

use crate::pcm::{interpolate, PcmSnapshot, PcmWindow};

/// Window length, in frames (about 21 ms at 48 kHz).
const WINDOW: usize = 1024;
/// Distance between two windows in the output.
const HOP: usize = WINDOW / 2;
/// How far around its ideal position a window may be moved to line up.
const TOLERANCE: i64 = 384;
/// The similarity search looks at one lag in `LAG_STEP` and one sample in `STRIDE`.
const LAG_STEP: usize = 2;
const STRIDE: usize = 4;
/// Frames read at a time while looking for the positions.
const READ_FRAMES: i64 = 1 << 16;
/// Windows of a part: about twenty seconds of stretched sound.
const PART: usize = 2048;
/// Windows, about a second, among which a part gives way to the next one.
const JOIN: usize = 96;
/// How far a window may be moved, in frames, to come in step with the next part.
const GLIDE: i64 = 4;

/// Weight of each sample of a window.
fn weights() -> &'static [f32; WINDOW] {
    static WEIGHTS: OnceLock<[f32; WINDOW]> = OnceLock::new();
    WEIGHTS
        .get_or_init(|| std::array::from_fn(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / WINDOW as f32).cos()))
}

/// A mono mix of the part of the source being searched: it decides where
/// windows go, and both channels then move together.
struct Search<'a> {
    source: &'a PcmSnapshot,
    frames: i64,
    /// Position of the first sample held.
    base: i64,
    mono: Vec<f32>,
}

impl Search<'_> {
    /// Hold the samples `from..to`, and forget those far before.
    fn hold(&mut self, from: i64, to: i64) {
        let held = self.base + self.mono.len() as i64;
        if from - self.base > 2 * READ_FRAMES {
            let forgotten = (from - READ_FRAMES - self.base).min(self.mono.len() as i64);
            self.mono.drain(..forgotten as usize);
            self.base += forgotten;
        }
        if to > held {
            let samples = self.source.read(held as u64, (to + READ_FRAMES) as u64);
            let mixed =
                samples.as_chunks::<2>().0.iter().map(|[left, right]| (f32::from(*left) + f32::from(*right)) * 0.5);
            self.mono.extend(mixed);
        }
    }

    fn segment(&self, from: i64) -> &[f32] {
        let start = (from - self.base) as usize;
        &self.mono[start..start + HOP]
    }

    fn similarity(&self, a: i64, b: i64) -> f32 {
        // Nearly all the time goes here. Several sums at once are several times
        // faster than one, where each addition waits for the one before.
        const SUMS: usize = 8;
        let [a, b] = [a, b].map(|from| self.segment(from).as_chunks::<{ SUMS * STRIDE }>().0);
        let mut sums = [0.0; SUMS];
        for (a, b) in a.iter().zip(b) {
            for (index, sum) in sums.iter_mut().enumerate() {
                *sum += a[index * STRIDE] * b[index * STRIDE];
            }
        }
        sums.iter().sum()
    }

    /// The position near `ideal` whose content is most similar to what
    /// naturally follows the previous window (`natural`), so that the two
    /// overlap without a phase jump.
    fn best_position(&mut self, ideal: i64, natural: i64) -> i64 {
        let hop = HOP as i64;
        if natural < 0 || natural + hop > self.frames {
            return ideal;
        }
        self.hold(natural.min(ideal - TOLERANCE).max(0), natural.max(ideal + TOLERANCE) + hop);
        let mut best = (f32::NEG_INFINITY, ideal);
        for lag in (-TOLERANCE..=TOLERANCE).step_by(LAG_STEP) {
            let candidate = ideal + lag;
            if candidate < 0 || candidate + hop > self.frames {
                continue;
            }
            let score = self.similarity(natural, candidate);
            // Among equally good positions, stay closest to the ideal one.
            if score > best.0 || (score == best.0 && lag.abs() < (best.1 - ideal).abs()) {
                best = (score, candidate);
            }
        }
        best.1
    }

    /// The shortest way from `near` to a position in step with `other`: a voice
    /// or a note has one at each of its periods, all about as good.
    fn way_to(&mut self, near: i64, other: i64) -> i64 {
        self.hold(other.min(near - TOLERANCE), other.max(near + TOLERANCE) + HOP as i64);
        let lags = (-TOLERANCE..=TOLERANCE).step_by(LAG_STEP);
        let scores: Vec<f32> = lags.clone().map(|lag| self.similarity(other, near + lag)).collect();
        let enough = scores.iter().copied().fold(0.0, f32::max) * 0.8;
        let peaks = lags.skip(1).zip(scores.windows(3));
        let peaks = peaks.filter(|(_, near)| near[1] >= enough && near[1] >= near[0].max(near[2]));
        peaks.map(|(lag, _)| lag).min_by_key(|lag| lag.abs()).unwrap_or(0)
    }

    /// How much is heard of a window at `position` where the sound would
    /// naturally go on from `natural`.
    fn jump(&mut self, natural: i64, position: i64) -> f32 {
        self.hold(natural.min(position), natural.max(position) + HOP as i64);
        self.segment(natural).iter().zip(self.segment(position)).map(|(a, b)| (a - b).powi(2)).sum()
    }
}

/// Where a window of the sound played `rate` times faster would go, were it not
/// lined up with the others.
fn ideal(window: usize, rate: f64) -> i64 {
    if window == 0 {
        // The sound starts with its start.
        return 0;
    }
    // Its middle, where it is heard the most, is what has to be at its place.
    // The speed may come from a damaged project.
    let middle = ((window + 1) * HOP) as f64 * rate.clamp(0.05, 20.0);
    (middle.round() as i64 - HOP as i64).max(0)
}

/// The positions of some windows, each one lined up with the one before it, and
/// the search to go on from there.
fn line_up(source: &PcmSnapshot, windows: Range<usize>, rate: f64) -> (Search<'_>, Vec<i64>) {
    let first = ideal(windows.start, rate);
    let base = (first - TOLERANCE).max(0);
    let mut search = Search { source, frames: source.frames() as i64, base, mono: Vec::new() };
    let mut positions = vec![first];
    for window in windows.skip(1) {
        let natural = positions[positions.len() - 1] + HOP as i64;
        positions.push(search.best_position(ideal(window, rate), natural));
    }
    (search, positions)
}

/// How to play a part of a sound faster or slower at the same pitch.
pub struct StretchMap {
    /// Number of the first window, counted from the start of the sound.
    first: usize,
    /// Position of each window in the source.
    positions: Vec<i64>,
}

impl StretchMap {
    /// The part to play from a frame of the stretched sound on, for a second at
    /// most.
    pub fn part_of(frame: i64) -> usize {
        (frame.max(0) as usize / HOP).saturating_sub(JOIN) / PART
    }

    /// The frames of the source that a part looks at.
    pub fn looks_at(part: usize, rate: f64) -> Range<u64> {
        let (from, to) = (ideal(part * PART, rate) - TOLERANCE, ideal((part + 1) * PART + 2 * JOIN, rate) + TOLERANCE);
        from.max(0) as u64..to as u64 + WINDOW as u64
    }

    /// Look for the windows of a part of `source` played `rate` times faster
    /// (slower below 1).
    pub fn new(source: &PcmSnapshot, part: usize, rate: f64) -> Self {
        let (first, end) = (part * PART, (part + 1) * PART);
        let (mut search, mut positions) = line_up(source, first..end, rate);
        // The next part starts afresh, whatever this one does: this one ends by
        // following it. Until then it comes in step with it, little by little,
        // and gives way where that is heard the least.
        let (_, next) = line_up(source, end..end + 2 * JOIN, rate);
        let mut join = (f32::INFINITY, 0);
        // Not at the last ones: whoever reads the next part also needs the
        // window before, and has to find the same.
        for (index, other) in next[..JOIN - 2].iter().enumerate() {
            let natural = positions[PART + index - 1] + HOP as i64;
            let jump = search.jump(natural, *other);
            if jump < join.0 {
                join = (jump, index);
            }
            let position = search.best_position(ideal(end + index, rate), natural);
            let step = search.way_to(position, *other) / (JOIN - index) as i64;
            positions.push(position + step.clamp(-GLIDE, GLIDE));
        }
        positions.truncate(PART + join.1);
        positions.extend(&next[join.1..]);
        Self { first, positions }
    }

    /// The part of the source needed to play the stretched frames `from..to`.
    pub fn window(&self, source: &PcmSnapshot, from: i64, to: i64) -> PcmWindow {
        let hop = |frame: i64| (frame.max(0) as usize / HOP).saturating_sub(self.first).min(self.positions.len());
        // A frame also belongs to the window before its own.
        let used = &self.positions[hop(from).saturating_sub(1)..(hop(to) + 1).min(self.positions.len())];
        let (Some(first), Some(last)) = (used.iter().min(), used.iter().max()) else { return source.window(0, 0) };
        source.window(*first, *last + WINDOW as i64)
    }

    /// A frame of the stretched sound, from a [`window`](Self::window) that covers it.
    fn frame(&self, window: &PcmWindow, index: i64) -> [f32; 2] {
        if index < 0 {
            return [0.0; 2];
        }
        let (hop, within) = (index as usize / HOP, index as usize % HOP);
        let mut sum = [0.0; 2];
        let mut add = |hop: usize, within: usize, weight: f32| {
            let position = hop.checked_sub(self.first).and_then(|hop| self.positions.get(hop));
            let Some(position) = position else { return };
            let [left, right] = window.frame(position + within as i64);
            sum = [sum[0] + left * weight, sum[1] + right * weight];
        };
        if hop == 0 {
            // The very first half window has nothing to overlap with: keep it whole.
            add(0, within, 1.0);
        } else {
            add(hop, within, weights()[within]);
            add(hop - 1, within + HOP, weights()[within + HOP]);
        }
        sum
    }

    /// The stretched sound at a fractional position, linearly interpolated.
    pub fn sample(&self, window: &PcmWindow, position: f64) -> [f32; 2] {
        interpolate(position, |index| self.frame(window, index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcm::PcmStore;

    /// The whole of `input` stretched, put together like the mixer does.
    fn time_stretch(input: &[i16], rate: f64) -> Vec<i16> {
        let source = PcmStore::from_samples(input).snapshot();
        let frames = (source.frames() as f64 / rate).round() as i64;
        let maps: Vec<_> = (0..=StretchMap::part_of(frames)).map(|part| StretchMap::new(&source, part, rate)).collect();
        let starts = (0..frames).step_by(256);
        starts
            .flat_map(|start| {
                let (end, map) = ((start + 256).min(frames), &maps[StretchMap::part_of(start)]);
                let window = map.window(&source, start, end);
                (start..end).flat_map(|index| map.frame(&window, index)).collect::<Vec<_>>()
            })
            .map(|value| (value * 32_768.0).round() as i16)
            .collect()
    }

    const RATE: f64 = 48_000.0;

    /// A stereo sine at half scale.
    fn sine(frequency: f64, seconds: f64) -> Vec<i16> {
        (0..(RATE * seconds) as usize)
            .flat_map(|n| {
                let value = ((n as f64 * frequency * std::f64::consts::TAU / RATE).sin() * 16_384.0) as i16;
                [value, value]
            })
            .collect()
    }

    /// Frequency of the left channel, from its upward zero crossings.
    fn frequency(samples: &[i16]) -> f64 {
        let left: Vec<i16> = samples.as_chunks::<2>().0.iter().map(|frame| frame[0]).collect();
        let crossings = left.windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
        crossings as f64 / (left.len() as f64 / RATE)
    }

    fn rms(samples: &[i16]) -> f64 {
        (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt() / 32_768.0
    }

    #[test]
    fn the_length_changes_and_the_pitch_does_not() {
        let input = sine(440.0, 2.0);
        for rate in [0.25, 0.5, 0.8, 1.5, 2.0, 4.0] {
            let output = time_stretch(&input, rate);
            let seconds = output.len() as f64 / 2.0 / RATE;
            assert!((seconds - 2.0 / rate).abs() < 0.001, "rate {rate}: {seconds} s");
            // Away from the very ends, where windows run out of input.
            let middle = &output[output.len() / 8..output.len() * 7 / 8];
            let pitch = frequency(middle);
            assert!((pitch - 440.0).abs() < 6.0, "rate {rate}: {pitch} Hz");
            let level = rms(middle);
            assert!((level - 0.3536).abs() < 0.03, "rate {rate}: level {level}");
        }
    }

    #[test]
    fn resampling_would_have_shifted_the_pitch() {
        // The reference point of the test above: plain speed change doubles the frequency.
        let input = sine(440.0, 1.0);
        let resampled: Vec<i16> =
            input.as_chunks::<2>().0.iter().step_by(2).flat_map(|frame| [frame[0], frame[1]]).collect();
        assert!((frequency(&resampled) - 880.0).abs() < 6.0);
    }

    #[test]
    fn channels_stay_separate() {
        // Left: 300 Hz, right: silence.
        let input: Vec<i16> = sine(300.0, 1.0).as_chunks::<2>().0.iter().flat_map(|frame| [frame[0], 0]).collect();
        let output = time_stretch(&input, 2.0);
        assert!(output.as_chunks::<2>().0.iter().all(|frame| frame[1] == 0));
        assert!((frequency(&output[4096..output.len() - 4096]) - 300.0).abs() < 6.0);

        assert!(time_stretch(&[], 2.0).is_empty());
    }

    #[test]
    fn a_complex_sound_keeps_its_components() {
        // Two tones a fifth apart: the stretched sound still crosses zero at
        // the pace of the mix, and keeps its energy.
        let (low, high) = (sine(220.0, 2.0), sine(330.0, 2.0));
        let input: Vec<i16> = low.iter().zip(&high).map(|(a, b)| a / 2 + b / 2).collect();
        let output = time_stretch(&input, 0.5);
        let middle = &output[output.len() / 8..output.len() * 7 / 8];
        let reference = &input[input.len() / 8..input.len() * 7 / 8];
        assert!(
            (frequency(middle) - frequency(reference)).abs() < 8.0,
            "{} vs {}",
            frequency(middle),
            frequency(reference)
        );
        assert!((rms(middle) - rms(reference)).abs() < 0.03);
    }

    #[test]
    fn a_part_plays_the_same_from_anywhere_and_in_any_order() {
        // Long enough for the search to read its source in several times.
        let input = sine(440.0, 6.0);
        let source = PcmStore::from_samples(&input).snapshot();
        let map = StretchMap::new(&source, 0, 1.3);
        let end = (source.frames() as f64 / 1.3) as i64;
        let whole = map.window(&source, 0, end);
        for start in [100_000, 3, 57_123, 140_000] {
            let window = map.window(&source, start, start + 100);
            for index in start..start + 100 {
                assert_eq!(map.frame(&window, index), map.frame(&whole, index), "frame {index}");
            }
        }
        assert_eq!(map.frame(&whole, -1), [0.0; 2]);
        assert_eq!(map.frame(&whole, end + 48_000), [0.0; 2]);
    }

    #[test]
    fn a_slowed_sound_stays_with_its_picture() {
        // Beeps of 30 ms every half second, over something quiet.
        let beep = |t: f64| if t % 0.5 < 0.03 { 0.5 * (t * 6283.0).sin() } else { 0.02 * (t * 817.0).sin() };
        let input: Vec<i16> =
            (0..96_000).flat_map(|n| [(beep(f64::from(n) / RATE + 0.25) * 32_767.0) as i16; 2]).collect();
        for rate in [0.25, 0.5, 2.0] {
            let output = time_stretch(&input, rate);
            for shown in [0.265, 0.765, 1.265] {
                let middle = shown / rate * RATE;
                let around = (middle - 0.2 / rate * RATE) as usize..(middle + 0.2 / rate * RATE) as usize;
                let (mut energy, mut moment) = (0.0, 0.0);
                for frame in around.filter(|frame| output[frame * 2].abs() > 3000) {
                    let power = f64::from(output[frame * 2]).powi(2);
                    (energy, moment) = (energy + power, moment + power * frame as f64);
                }
                // Seconds of the source. A window can be moved by 8 ms to line up.
                let late = (moment / energy - middle) / RATE * rate;
                assert!(late.abs() < 0.009, "{late} s late at {rate}x");
            }
        }
    }

    #[test]
    fn a_part_gives_way_to_the_next_one_without_being_heard() {
        // A note that lasts: nothing hides a window that is out of step.
        let input = sine(440.0, 27.0);
        let output = time_stretch(&input, 1.1);
        let ends = ((PART - 1) * HOP * 2, (PART + JOIN + 1) * HOP * 2);
        assert!(output.len() > ends.1);
        let levels: Vec<f64> = output[ends.0..ends.1].as_chunks::<960>().0.iter().map(|part| rms(part)).collect();
        assert!(levels.iter().all(|level| (level - 0.3536).abs() < 0.015), "{levels:?}");
        // Whatever comes first, both know the same windows where they meet.
        let source = PcmStore::from_samples(&input).snapshot();
        let [before, after] = [0, 1].map(|part| StretchMap::new(&source, part, 1.1));
        assert_eq!(before.positions[PART + JOIN - 2..], after.positions[JOIN - 2..2 * JOIN]);
    }
}
