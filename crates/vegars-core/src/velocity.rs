//! Velocity envelopes: the speed of a video event, animated by keyframes.
//!
//! A velocity of 1 is the normal speed of the event, 0 a freeze frame, and a
//! negative one goes back in the source. Where the event is in its source is
//! the area under the curve, computed exactly rather than frame by frame: any
//! instant can be asked for, in any order.

use crate::envelope::EnvelopePoint;
use crate::time::Time;

/// Fastest backwards and forwards.
pub const MIN_VELOCITY: f32 = -1.0;
pub const MAX_VELOCITY: f32 = 3.0;

/// Area under the curve from the first point to `time`, in seconds; negative
/// before that point. The first and last values are held outside the points.
fn area(points: &[EnvelopePoint], time: Time) -> f64 {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return 0.0 };
    if time <= first.time {
        return (time - first.time).as_secs_f64() * f64::from(first.value);
    }
    let mut total = 0.0;
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let length = b.time - a.time;
        let progress = (time - a.time).ratio(length).min(1.0);
        let (start, change) = (f64::from(a.value), f64::from(b.value) - f64::from(a.value));
        total += length.as_secs_f64() * (start * progress + change * a.curve.integral(progress));
        if time <= b.time {
            return total;
        }
    }
    total + (time - last.time).as_secs_f64() * f64::from(last.value)
}

/// Seconds of source gone through, at the normal rate, between two instants of
/// an event; negative when more of it went backwards than forwards.
pub fn travelled(points: &[EnvelopePoint], from: Time, to: Time) -> f64 {
    area(points, to) - area(points, from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::value_at;
    use crate::fade::FadeCurve;

    fn point(time: f64, value: f32, curve: FadeCurve) -> EnvelopePoint {
        EnvelopePoint { time: Time::from_secs_f64(time), value, curve }
    }

    #[test]
    fn a_flat_velocity_is_a_constant_speed() {
        for (value, expected) in [(1.0, 4.0), (0.0, 0.0), (-1.0, -4.0), (3.0, 12.0)] {
            let points = [point(2.0, value, FadeCurve::Linear)];
            assert_eq!(travelled(&points, Time::ZERO, Time::from_secs(4)), expected);
        }
        assert_eq!(travelled(&[], Time::ZERO, Time::from_secs(4)), 0.0);
    }

    #[test]
    fn the_distance_is_the_sum_of_the_speeds_whatever_the_curves() {
        for curve in FadeCurve::ALL {
            // Normal speed, a freeze, backwards, then as fast as possible.
            let points = [
                point(1.0, 1.0, curve),
                point(2.0, 0.0, curve),
                point(3.0, 0.0, curve),
                point(4.5, -1.0, curve),
                point(6.0, 3.0, curve),
            ];
            let (mut sum, step) = (0.0, Time::from_millis(1));
            for index in 0..8000 {
                let time = Time::from_millis(index);
                assert!((travelled(&points, Time::ZERO, time) - sum).abs() < 1e-3, "{curve:?} at {index} ms");
                let middle = time + Time::from_ticks(step.ticks() / 2);
                sum += f64::from(value_at(&points, middle).unwrap()) * step.as_secs_f64();
            }
        }
    }
}
