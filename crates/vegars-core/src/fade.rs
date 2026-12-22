//! Fade curves shared by event fades, crossfades and envelopes.

use serde::{Deserialize, Serialize};

use crate::time::Time;

/// Interpolation shape of a fade.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FadeCurve {
    #[default]
    Linear,
    /// Rises quickly then flattens.
    Fast,
    /// Starts flat then rises quickly.
    Slow,
    /// S-curve, gentle at both ends.
    Smooth,
    /// Inverse S-curve, steep at both ends.
    Sharp,
    /// Nothing, then everything at once. For envelopes only: as a fade it
    /// would be no fade.
    Hold,
}

impl FadeCurve {
    /// The curves of fades and crossfades.
    pub const ALL: [FadeCurve; 5] =
        [FadeCurve::Linear, FadeCurve::Fast, FadeCurve::Slow, FadeCurve::Smooth, FadeCurve::Sharp];

    /// The curves from one point of an envelope to the next.
    pub const BETWEEN_POINTS: [FadeCurve; 6] =
        [FadeCurve::Linear, FadeCurve::Smooth, FadeCurve::Fast, FadeCurve::Slow, FadeCurve::Sharp, FadeCurve::Hold];

    /// Whether a part of the curve is another curve of the same kind, so that
    /// it can be cut anywhere without changing its shape.
    pub(crate) fn can_be_cut(self) -> bool {
        matches!(self, FadeCurve::Linear | FadeCurve::Hold)
    }

    /// Gain of a fade-in at progress `x` (clamped to `0..=1`). Every curve is
    /// monotonic with `eval(0) == 0` and `eval(1) == 1`; a fade-out evaluates
    /// the same curve with the progress reversed.
    pub fn eval(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            FadeCurve::Linear => x,
            FadeCurve::Fast => 1.0 - (1.0 - x) * (1.0 - x),
            FadeCurve::Slow => x * x,
            FadeCurve::Smooth => x * x * (3.0 - 2.0 * x),
            FadeCurve::Sharp => {
                let d = 2.0 * x - 1.0;
                0.5 + 0.5 * d * d * d
            }
            FadeCurve::Hold => f32::from(x >= 1.0),
        }
    }
}

impl FadeCurve {
    /// Area under [`eval`](Self::eval) from 0 to `x` (clamped to `0..=1`).
    pub fn integral(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            FadeCurve::Linear => x * x / 2.0,
            FadeCurve::Fast => x * x - x * x * x / 3.0,
            FadeCurve::Slow => x * x * x / 3.0,
            FadeCurve::Smooth => x * x * x - x * x * x * x / 2.0,
            FadeCurve::Sharp => x / 2.0 + ((2.0 * x - 1.0).powi(4) - 1.0) / 16.0,
            FadeCurve::Hold => 0.0,
        }
    }
}

/// A fade handle at one end of an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fade {
    pub length: Time,
    pub curve: FadeCurve,
}

impl Fade {
    /// Gain when `elapsed` has passed since the silent end of the fade.
    pub fn gain(&self, elapsed: Time) -> f32 {
        if self.length <= Time::ZERO || elapsed >= self.length {
            1.0
        } else {
            self.curve.eval(elapsed.ratio(self.length) as f32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_hit_endpoints_and_are_monotonic() {
        for curve in FadeCurve::ALL {
            assert!(curve.eval(0.0).abs() < 1e-6, "{curve:?}");
            assert!((curve.eval(1.0) - 1.0).abs() < 1e-6, "{curve:?}");
            let mut previous = 0.0;
            for step in 1..=100 {
                let value = curve.eval(step as f32 / 100.0);
                assert!(value + 1e-6 >= previous, "{curve:?} not monotonic at {step}");
                previous = value;
            }
        }
    }

    #[test]
    fn integrals_are_the_areas_under_the_curves() {
        for curve in FadeCurve::ALL {
            let mut area = 0.0;
            for step in 0..1000 {
                assert!((curve.integral(f64::from(step) / 1000.0) - area).abs() < 1e-5, "{curve:?} at {step}");
                area += f64::from(curve.eval((step as f32 + 0.5) / 1000.0)) / 1000.0;
            }
            assert!((curve.integral(1.0) - area).abs() < 1e-5, "{curve:?}");
        }
    }

    #[test]
    fn zero_length_fade_is_transparent() {
        assert_eq!(Fade::default().gain(Time::ZERO), 1.0);
    }

    #[test]
    fn fade_gain_follows_curve() {
        let fade = Fade { length: Time::from_secs(2), curve: FadeCurve::Linear };
        assert_eq!(fade.gain(Time::ZERO), 0.0);
        assert!((fade.gain(Time::from_secs(1)) - 0.5).abs() < 1e-6);
        assert_eq!(fade.gain(Time::from_secs(5)), 1.0);
    }
}
