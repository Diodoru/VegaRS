//! Keyframes: values given at some instants of an event, and how to go from
//! one to the next.

use serde::{Deserialize, Serialize};

use crate::time::Time;

/// How a value moves from one keyframe to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Interpolation {
    /// Constant speed.
    #[default]
    Linear,
    /// Eases in and out of the keyframes.
    Smooth,
    /// Starts gently.
    EaseIn,
    /// Ends gently.
    EaseOut,
    /// Stays put, then jumps to the next keyframe.
    Hold,
    /// A curve drawn by the user: the two control points `[x1, y1, x2, y2]` of
    /// a cubic Bezier from `(0, 0)` to `(1, 1)`, as in CSS. `y` can go past the
    /// ends, for a motion that overshoots.
    Bezier([f32; 4]),
}

impl Interpolation {
    /// How far below and above the ends the control points can go.
    pub const BEZIER_RANGE: (f32, f32) = (-1.0, 2.0);
    /// The curve to start drawing from: close to [`Interpolation::Smooth`].
    pub const DEFAULT_BEZIER: [f32; 4] = [0.4, 0.0, 0.2, 1.0];

    /// Progress of the motion for a linear progress `t` in `0..=1`.
    pub fn ease(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Interpolation::Linear => t,
            Interpolation::Smooth => t * t * (3.0 - 2.0 * t),
            Interpolation::EaseIn => t * t,
            Interpolation::EaseOut => t * (2.0 - t),
            Interpolation::Hold => f32::from(t >= 1.0),
            Interpolation::Bezier(controls) => bezier(controls, t),
        }
    }
}

/// The height of a cubic Bezier curve from `(0, 0)` to `(1, 1)` at `x`.
fn bezier([x1, y1, x2, y2]: [f32; 4], x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let along = |a: f32, b: f32, s: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * a + 3.0 * r * s * s * b + s * s * s
    };
    // With both control points in between, the curve only goes forward.
    let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        let middle = (low + high) / 2.0;
        if along(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    along(y1, y2, (low + high) / 2.0)
}

/// A value at an instant of an event.
pub trait Keyframe {
    type Value: Copy;

    /// Position of the keyframe, from the start of the event.
    fn time(&self) -> Time;
    fn value(&self) -> Self::Value;
    /// Shape of the motion from this keyframe to the next.
    fn interpolation(&self) -> Interpolation;
    /// The value `t` of the way from one to another.
    fn mix(from: &Self::Value, to: &Self::Value, t: f32) -> Self::Value;
}

/// The value given by keyframes (sorted by time) at `time` from the start of
/// the event. The first and last keyframes hold outside their span. `None`
/// without keyframes.
pub fn value_at<K: Keyframe>(keys: &[K], time: Time) -> Option<K::Value> {
    let (first, last) = (keys.first()?, keys.last()?);
    if time <= first.time() {
        return Some(first.value());
    }
    if time >= last.time() {
        return Some(last.value());
    }
    let next = keys.partition_point(|key| key.time() <= time);
    let (from, to) = (&keys[next - 1], &keys[next]);
    let progress = (time - from.time()).ratio(to.time() - from.time()) as f32;
    Some(K::mix(&from.value(), &to.value(), from.interpolation().ease(progress)))
}

/// Insert a keyframe in sorted `keys`, replacing one at the same time.
/// Returns its index.
pub fn insert<K: Keyframe>(keys: &mut Vec<K>, key: K) -> usize {
    match keys.binary_search_by_key(&key.time(), Keyframe::time) {
        Ok(index) => {
            keys[index] = key;
            index
        }
        Err(index) => {
            keys.insert(index, key);
            index
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_motion_starts_and_ends_at_its_keyframes() {
        use Interpolation::*;
        let wild = Bezier([0.3, -0.8, 0.6, 1.9]);
        for motion in [Linear, Smooth, EaseIn, EaseOut, Hold, Bezier(Interpolation::DEFAULT_BEZIER), wild] {
            assert_eq!((motion.ease(0.0), motion.ease(1.0)), (0.0, 1.0), "{motion:?}");
            assert_eq!((motion.ease(-1.0), motion.ease(2.0)), (0.0, 1.0), "{motion:?}");
        }
        assert_eq!((Hold.ease(0.99), EaseIn.ease(0.5), EaseOut.ease(0.5)), (0.0, 0.25, 0.75));
        assert!((0..100).any(|step| wild.ease(step as f32 / 100.0) < -0.05), "it goes back first");
    }

    #[test]
    fn a_bezier_curve_is_followed() {
        // The control points of a straight line, then CSS "ease", whose
        // values are known.
        let line = Interpolation::Bezier([1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0]);
        for step in 0..=20 {
            let t = step as f32 / 20.0;
            assert!((line.ease(t) - t).abs() < 1e-4);
        }
        let ease = Interpolation::Bezier([0.25, 0.1, 0.25, 1.0]);
        for (t, expected) in [(0.25, 0.4085), (0.5, 0.8024), (0.75, 0.9605)] {
            assert!((ease.ease(t) - expected).abs() < 1e-3, "{t}: {}", ease.ease(t));
        }
    }
}
