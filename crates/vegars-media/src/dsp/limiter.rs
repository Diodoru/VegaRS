//! A limiter that sees peaks coming: the gain goes down smoothly before each
//! of them and never lets one through, so nothing is clipped.

use std::collections::VecDeque;

use super::true_peak::{self, TruePeak};

/// How long before a peak the gain starts to go down, in seconds.
const LOOKAHEAD: f64 = 0.005;
/// Time constant of the return to normal, in seconds.
const RELEASE: f64 = 0.1;

#[derive(Clone, Debug)]
pub struct Limiter {
    /// Frames over which the gain moves.
    window: usize,
    /// Part of the way back to normal done at each frame.
    release: f32,
    meter: TruePeak,
    /// Frames received and not returned yet, oldest first.
    delay: VecDeque<[f32; 2]>,
    /// Highest gain allowed around the last frame, with its release.
    allowed: f32,
    /// Lowest allowed gains of the window, with the frame they are for: each
    /// is lower than all those before it.
    lowest: VecDeque<(u64, f32)>,
    /// The last `window` minima, and their sum: their mean is the gain.
    minima: VecDeque<f32>,
    sum: f64,
    received: u64,
}

impl Limiter {
    pub fn new(sample_rate: f64) -> Self {
        let window = ((LOOKAHEAD * sample_rate) as usize).max(1);
        Self {
            window,
            release: 1.0 - (-1.0 / (RELEASE * sample_rate)).exp() as f32,
            meter: TruePeak::default(),
            // Silence comes out first.
            delay: vec![[0.0; 2]; window - 1 + true_peak::LATENCY].into(),
            allowed: 1.0,
            lowest: VecDeque::new(),
            minima: vec![1.0; window].into(),
            sum: window as f64,
            received: 0,
        }
    }

    /// Frames between what comes in and what comes out.
    pub fn latency(&self) -> usize {
        self.delay.len()
    }

    /// Take a frame and return the one received [`latency`](Self::latency)
    /// frames ago, kept under `ceiling`.
    pub fn push(&mut self, frame: [f32; 2], ceiling: f32) -> [f32; 2] {
        let peak = self.meter.push(frame);
        let needed = if peak > ceiling { ceiling / peak } else { 1.0 };
        // Down at once, back up slowly.
        self.allowed = needed.min(self.allowed + (1.0 - self.allowed) * self.release);

        // The lowest gain of the window...
        while self.lowest.back().is_some_and(|(_, gain)| *gain >= self.allowed) {
            self.lowest.pop_back();
        }
        self.lowest.push_back((self.received, self.allowed));
        if self.lowest.front().is_some_and(|(at, _)| at + self.window as u64 <= self.received) {
            self.lowest.pop_front();
        }
        self.received += 1;
        let minimum = self.lowest.front().map_or(1.0, |(_, gain)| *gain);
        // ... averaged over the window. Every value averaged takes into
        // account the frame that comes out now: it cannot exceed the ceiling.
        self.sum += f64::from(minimum) - f64::from(self.minima.pop_front().unwrap_or(1.0));
        self.minima.push_back(minimum);
        let gain = (self.sum / self.window as f64) as f32;

        self.delay.push_back(frame);
        self.delay.pop_front().unwrap_or_default().map(|sample| sample * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::super::signals::{peak, rms, sine};
    use super::super::true_peak::true_peak;
    use super::*;

    fn limit(samples: &[f32], ceiling: f32) -> Vec<f32> {
        let mut limiter = Limiter::new(48_000.0);
        let latency = limiter.latency();
        let silence = vec![[0.0; 2]; latency];
        let frames = samples.as_chunks::<2>().0.iter().copied().chain(silence);
        let out: Vec<f32> = frames.flat_map(|frame| limiter.push(frame, ceiling)).collect();
        out[latency * 2..].to_vec()
    }

    #[test]
    fn a_sound_under_the_ceiling_comes_out_untouched() {
        let quiet = sine(440.0, 0.5, 0.5);
        assert_eq!(limit(&quiet, 0.89), quiet);
    }

    #[test]
    fn nothing_goes_over_the_ceiling_between_the_samples_either() {
        for frequency in [60.0, 997.0, 7000.0, 11_900.0] {
            // Three times too loud, starting from nothing.
            let mut loud = vec![0.0; 9600];
            loud.extend(sine(frequency, 3.0, 0.5));
            loud.extend(sine(frequency, 0.3, 0.5));
            let out = limit(&loud, 0.8913);
            assert!(peak(&out) <= 0.8913 + 1e-4, "{frequency} Hz: {}", peak(&out));
            assert!(true_peak(&out) < 0.8913 * 1.02, "{frequency} Hz: {}", true_peak(&out));
            // It limits, it does not mute.
            assert!(rms(&out[20_000..50_000]) > 0.5, "{frequency} Hz: {}", rms(&out[20_000..50_000]));
        }
    }

    #[test]
    fn the_gain_returns_to_normal_after_a_peak() {
        let mut samples = sine(440.0, 0.5, 2.0);
        samples[20_000] = 4.0;
        let out = limit(&samples, 0.9);
        assert!(peak(&out[19_000..21_000]) <= 0.9 + 1e-4);
        let end = samples.len() - 2000;
        assert!(out[end..].iter().zip(&samples[end..]).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    #[test]
    fn both_channels_move_together() {
        // The balance does not change when only one side is too loud.
        let samples: Vec<f32> =
            sine(200.0, 1.0, 0.5).as_chunks::<2>().0.iter().flat_map(|[a, _]| [a * 2.0, a * 0.4]).collect();
        let out = limit(&samples, 0.5);
        assert!(out.as_chunks::<2>().0.iter().all(|[left, right]| (left * 0.2 - right).abs() < 1e-5));
    }
}
