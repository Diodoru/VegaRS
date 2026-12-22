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
    /// The part of the source to stretch starts here.
    origin: u64,
    frames: i64,
    /// Position of the first sample held.
    base: i64,
    mono: Vec<f32>,
}

impl Search<'_> {
    /// Hold the samples `from..to`, and forget those far before.
    fn hold(&mut self, from: i64, to: i64) {
        let held = self.base + self.mono.len() as i64;
        if from - self.base > READ_FRAMES {
            let forgotten = (from - self.base).min(self.mono.len() as i64);
            self.mono.drain(..forgotten as usize);
            self.base += forgotten;
        }
        let to = to.min(self.frames);
        if to > held {
            let end = (to + READ_FRAMES).min(self.frames);
            let samples = self.source.read(self.origin + held as u64, self.origin + end as u64);
            let mixed =
                samples.as_chunks::<2>().0.iter().map(|[left, right]| (f32::from(*left) + f32::from(*right)) * 0.5);
            self.mono.extend(mixed);
        }
    }

    fn segment(&self, from: i64) -> &[f32] {
        let start = (from - self.base) as usize;
        &self.mono[start..start + HOP]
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
        let reference = self.segment(natural);
        let mut best = (f32::NEG_INFINITY, ideal);
        for lag in (-TOLERANCE..=TOLERANCE).step_by(LAG_STEP) {
            let candidate = ideal + lag;
            if candidate < 0 || candidate + hop > self.frames {
                continue;
            }
            let score: f32 = reference.iter().zip(self.segment(candidate)).step_by(STRIDE).map(|(a, b)| a * b).sum();
            // Among equally good positions, stay closest to the ideal one.
            if score > best.0 || (score == best.0 && lag.abs() < (best.1 - ideal).abs()) {
                best = (score, candidate);
            }
        }
        best.1
    }
}

/// How to play a part of a sound `rate` times faster at the same pitch.
pub struct StretchMap {
    /// Where the part starts in the source.
    origin: i64,
    /// Position of each window in the part.
    positions: Vec<i32>,
    out_frames: i64,
}

impl StretchMap {
    /// Look for the windows that play the frames `from..to` of `source`
    /// `rate` times faster (slower below 1).
    pub fn new(source: &PcmSnapshot, from: u64, to: u64, rate: f64) -> Self {
        let frames = to.saturating_sub(from) as i64;
        let rate = rate.clamp(0.05, 20.0);
        let out_frames = (frames as f64 / rate).round() as i64;
        let mut search = Search { source, origin: from, frames, base: 0, mono: Vec::new() };
        let mut positions: Vec<i32> = Vec::with_capacity((out_frames as usize).div_ceil(HOP));
        // The positions fit: a part is at most 12 hours long.
        while ((positions.len() * HOP) as i64) < out_frames {
            let position = match positions.last() {
                None => 0,
                Some(previous) => {
                    let ideal = ((positions.len() * HOP) as f64 * rate).round() as i64;
                    search.best_position(ideal, i64::from(*previous) + HOP as i64)
                }
            };
            positions.push(position.clamp(0, (frames - 1).max(0)) as i32);
        }
        Self { origin: from as i64, positions, out_frames }
    }

    /// Frames of the stretched sound.
    pub fn frames(&self) -> i64 {
        self.out_frames
    }

    /// The part of the source needed to play the stretched frames `from..to`.
    pub fn window(&self, source: &PcmSnapshot, from: i64, to: i64) -> PcmWindow {
        let hop = |frame: i64| (frame.clamp(0, self.out_frames) as usize / HOP).min(self.positions.len());
        // A frame also belongs to the window before its own.
        let used = &self.positions[hop(from).saturating_sub(1)..(hop(to) + 1).min(self.positions.len())];
        let (Some(first), Some(last)) = (used.iter().min(), used.iter().max()) else { return source.window(0, 0) };
        source.window(self.origin + i64::from(*first), self.origin + i64::from(*last) + WINDOW as i64)
    }

    /// A frame of the stretched sound, from a [`window`](Self::window) that covers it.
    fn frame(&self, window: &PcmWindow, index: i64) -> [f32; 2] {
        if index < 0 || index >= self.out_frames {
            return [0.0; 2];
        }
        let (hop, within) = (index as usize / HOP, index as usize % HOP);
        let mut sum = [0.0; 2];
        let mut add = |hop: usize, within: usize, weight: f32| {
            let Some(position) = self.positions.get(hop) else { return };
            let [left, right] = window.frame(self.origin + i64::from(*position) + within as i64);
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
        let map = StretchMap::new(&source, 0, source.frames(), rate);
        let starts = (0..map.frames()).step_by(256);
        starts
            .flat_map(|start| {
                let end = (start + 256).min(map.frames());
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
        let (from, to) = (48_000, 5 * 48_000);
        let map = StretchMap::new(&source, from, to, 1.3);
        assert_eq!(map.frames(), (4.0 * 48_000.0 / 1.3_f64).round() as i64);
        let whole = map.window(&source, 0, map.frames());
        for start in [100_000, 3, 57_123, 140_000] {
            let window = map.window(&source, start, start + 100);
            for index in start..start + 100 {
                assert_eq!(map.frame(&window, index), map.frame(&whole, index), "frame {index}");
            }
        }
        assert_eq!(map.frame(&whole, -1), [0.0; 2]);
        assert_eq!(map.frame(&whole, map.frames()), [0.0; 2]);
    }
}
