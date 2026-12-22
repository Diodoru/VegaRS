//! True peak: the level a sound reaches between its samples, once it is
//! turned back into a continuous signal. Two samples just under full scale
//! can hide a crest well over it.

use std::sync::OnceLock;

/// Samples on each side of the interval looked at.
const REACH: usize = 6;
const TAPS: usize = REACH * 2;
/// Points looked at between two samples (four times oversampling).
const BETWEEN: usize = 3;

/// Frames between a frame and the call that tells its peak.
pub const LATENCY: usize = REACH;

fn coefficients() -> &'static [[f32; TAPS]; BETWEEN] {
    static TABLE: OnceLock<[[f32; TAPS]; BETWEEN]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|point| {
            let fraction = (point + 1) as f64 / (BETWEEN + 1) as f64;
            let taps: [f64; TAPS] = std::array::from_fn(|tap| {
                // Distance from the tap to the point, in samples: never zero.
                let distance = tap as f64 - (REACH - 1) as f64 - fraction;
                let angle = distance * std::f64::consts::PI;
                let window = (angle / (2.0 * REACH as f64)).cos();
                angle.sin() / angle * window * window
            });
            // A constant stays a constant.
            let sum: f64 = taps.iter().sum();
            taps.map(|tap| (tap / sum) as f32)
        })
    })
}

/// Follows a stereo sound and tells its peaks, [`LATENCY`] frames later.
#[derive(Clone, Debug, Default)]
pub struct TruePeak {
    history: [[f32; TAPS]; 2],
    /// Peak between the frame reported last and the next one.
    before: f32,
}

impl TruePeak {
    /// Take a frame, and return the peak around the frame received
    /// [`LATENCY`] calls ago: its own level and that of the intervals on both sides.
    pub fn push(&mut self, frame: [f32; 2]) -> f32 {
        let (mut at, mut after) = (0.0_f32, 0.0_f32);
        for (history, sample) in self.history.iter_mut().zip(frame) {
            history.copy_within(1.., 0);
            history[TAPS - 1] = sample;
            at = at.max(history[REACH - 1].abs());
            for taps in coefficients() {
                let value: f32 = history.iter().zip(taps).map(|(sample, tap)| sample * tap).sum();
                after = after.max(value.abs());
            }
        }
        let peak = at.max(after).max(self.before);
        self.before = after;
        peak
    }
}

/// The true peak of a whole sound.
pub fn true_peak(interleaved: &[f32]) -> f32 {
    let mut meter = TruePeak::default();
    let frames = interleaved.as_chunks::<2>().0.iter().copied();
    frames.chain([[0.0; 2]; LATENCY]).map(|frame| meter.push(frame)).fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::super::signals::{peak, sine};
    use super::*;

    #[test]
    fn crests_between_samples_are_found() {
        // A quarter of the sample rate, sampled away from its crests: the
        // samples only reach 0.707.
        let hidden: Vec<f32> =
            (0..4800).flat_map(|n| [((n as f32 + 0.5) * std::f32::consts::FRAC_PI_2).sin(); 2]).collect();
        assert!((peak(&hidden) - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3);
        let found = true_peak(&hidden[..]);
        assert!((0.97..1.06).contains(&found), "{found}");

        let plain = true_peak(&sine(997.0, 0.5, 0.2));
        assert!((plain - 0.5).abs() < 0.005, "{plain}");
        assert_eq!(true_peak(&[0.0; 200]), 0.0);
    }

    #[test]
    fn a_peak_is_told_after_the_latency() {
        let mut meter = TruePeak::default();
        let mut told = Vec::new();
        for n in 0..30 {
            told.push(meter.push([if n == 10 { 1.0 } else { 0.0 }, 0.0]));
        }
        let loudest = told.iter().position(|peak| *peak >= 1.0);
        assert_eq!(loudest, Some(10 + LATENCY));
    }
}
