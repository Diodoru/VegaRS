//! Automation envelopes (volume, pan, opacity) attached to tracks.

use serde::{Deserialize, Serialize};

use crate::fade::FadeCurve;
use crate::time::Time;

/// The parameter an envelope automates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EnvelopeKind {
    /// Audio gain (linear, 1.0 = unity).
    Volume,
    /// Stereo pan (-1.0 = left, 1.0 = right).
    Pan,
    /// Video composite level (0.0 = transparent, 1.0 = opaque).
    Opacity,
}

impl EnvelopeKind {
    /// The value that changes nothing: envelopes apply on top of the volume,
    /// the pan or the opacity of the track itself.
    pub fn neutral(self) -> f32 {
        match self {
            EnvelopeKind::Volume | EnvelopeKind::Opacity => 1.0,
            EnvelopeKind::Pan => 0.0,
        }
    }

    /// Lowest and highest values.
    pub fn range(self) -> (f32, f32) {
        match self {
            // +6 dB, like events.
            EnvelopeKind::Volume => (0.0, 2.0),
            EnvelopeKind::Pan => (-1.0, 1.0),
            EnvelopeKind::Opacity => (0.0, 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnvelopePoint {
    pub time: Time,
    pub value: f32,
    /// Shape of the segment leaving this point.
    pub curve: FadeCurve,
}

/// Interpolated value of sorted `points` at `time`: the first and last values
/// are held outside the points. `None` when there are no points.
pub fn value_at(points: &[EnvelopePoint], time: Time) -> Option<f32> {
    let (first, last) = (points.first()?, points.last()?);
    if time <= first.time {
        return Some(first.value);
    }
    if time >= last.time {
        return Some(last.value);
    }
    let next = points.partition_point(|p| p.time <= time);
    let (a, b) = (&points[next - 1], &points[next]);
    let progress = (time - a.time).ratio(b.time - a.time) as f32;
    Some(a.value + (b.value - a.value) * a.curve.eval(progress))
}

/// Insert a point in sorted `points`, replacing any point at the same time.
/// Returns the index of the point.
pub fn insert_point(points: &mut Vec<EnvelopePoint>, point: EnvelopePoint) -> usize {
    match points.binary_search_by_key(&point.time, |p| p.time) {
        Ok(index) => {
            points[index] = point;
            index
        }
        Err(index) => {
            points.insert(index, point);
            index
        }
    }
}

/// The part of an envelope between `from` and `to`, re-based so that `from`
/// becomes zero. Points are added at both ends so the shape is preserved
/// exactly, whatever was cut off. An empty envelope stays empty.
pub fn slice(points: &[EnvelopePoint], from: Time, to: Time) -> Vec<EnvelopePoint> {
    let (Some(start_value), Some(end_value)) = (value_at(points, from), value_at(points, to)) else {
        return Vec::new();
    };
    let curve_at = |time: Time| {
        let before = points.partition_point(|p| p.time <= time);
        points[before.saturating_sub(1)].curve
    };
    let mut sliced = vec![EnvelopePoint { time: Time::ZERO, value: start_value, curve: curve_at(from) }];
    sliced.extend(
        points.iter().filter(|p| from < p.time && p.time < to).map(|p| EnvelopePoint { time: p.time - from, ..*p }),
    );
    if to > from {
        sliced.push(EnvelopePoint { time: to - from, value: end_value, curve: curve_at(to) });
    }
    sliced
}

/// A list of points kept sorted by time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub kind: EnvelopeKind,
    points: Vec<EnvelopePoint>,
}

impl Envelope {
    pub fn new(kind: EnvelopeKind) -> Self {
        Self { kind, points: Vec::new() }
    }

    pub fn points(&self) -> &[EnvelopePoint] {
        &self.points
    }

    /// Insert a point, replacing any existing point at the same time.
    pub fn set_point(&mut self, point: EnvelopePoint) {
        insert_point(&mut self.points, point);
    }

    pub fn remove_point(&mut self, index: usize) -> Option<EnvelopePoint> {
        (index < self.points.len()).then(|| self.points.remove(index))
    }

    /// Interpolated value at `time`; `None` when the envelope has no points.
    pub fn value_at(&self, time: Time) -> Option<f32> {
        value_at(&self.points, time)
    }

    /// Cut the time from `from` to `to` out of the envelope. What is on either
    /// side keeps its values: they meet in a step where they differ.
    pub fn remove_range(&mut self, from: Time, to: Time) {
        let (Some(before), Some(after)) = (self.value_at(from), self.value_at(to)) else { return };
        let inside = |point: &EnvelopePoint| from < point.time && point.time < to;
        let level = before == after && !self.points.iter().any(inside);
        let curve = self.points[self.points.partition_point(|point| point.time <= to).saturating_sub(1)].curve;
        let points = std::mem::take(&mut self.points);
        let (left, right): (Vec<_>, Vec<_>) =
            points.into_iter().filter(|point| point.time < from || point.time >= to).partition(|p| p.time < from);
        self.points = left;
        let mut start = from;
        if !level && from > Time::ZERO {
            self.points.push(EnvelopePoint { time: from, value: before, curve: FadeCurve::Linear });
            start = from + Time::from_ticks(1);
        }
        if !level {
            self.points.push(EnvelopePoint { time: start, value: after, curve });
        }
        for point in right {
            self.set_point(EnvelopePoint { time: (point.time - (to - from)).max(start), ..point });
        }
    }

    /// Shift every point at or after `from` by `delta` (used by ripple edits).
    pub fn shift_after(&mut self, from: Time, delta: Time) {
        for point in self.points.iter_mut().filter(|p| p.time >= from) {
            point.time = (point.time + delta).max(Time::ZERO);
        }
        self.points.sort_by_key(|p| p.time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(secs: i64, value: f32) -> EnvelopePoint {
        EnvelopePoint { time: Time::from_secs(secs), value, curve: FadeCurve::Linear }
    }

    #[test]
    fn slicing_preserves_the_shape() {
        let points = [point(2, 0.0), point(6, 1.0), point(10, 0.5)];

        let sliced = slice(&points, Time::from_secs(4), Time::from_secs(8));

        let times: Vec<Time> = sliced.iter().map(|p| p.time).collect();
        assert_eq!(times, [0, 2, 4].map(Time::from_secs));
        for second in 0..=4 {
            let original = value_at(&points, Time::from_secs(4 + second));
            assert_eq!(value_at(&sliced, Time::from_secs(second)), original, "at {second}");
        }
        assert!(slice(&[], Time::ZERO, Time::from_secs(1)).is_empty());
    }

    #[test]
    fn slicing_beyond_the_points_holds_the_end_values() {
        let points = [point(2, 0.25), point(4, 0.75)];
        let sliced = slice(&points, Time::from_secs(-2), Time::from_secs(10));
        assert_eq!(value_at(&sliced, Time::ZERO), Some(0.25));
        assert_eq!(value_at(&sliced, Time::from_secs(5)), Some(0.5));
        assert_eq!(value_at(&sliced, Time::from_secs(12)), Some(0.75));
    }

    #[test]
    fn empty_envelope_has_no_value() {
        assert_eq!(Envelope::new(EnvelopeKind::Volume).value_at(Time::ZERO), None);
    }

    #[test]
    fn interpolates_and_holds_at_the_ends() {
        let mut env = Envelope::new(EnvelopeKind::Volume);
        env.set_point(point(4, 0.0));
        env.set_point(point(2, 1.0));
        assert_eq!(env.points()[0].time, Time::from_secs(2));
        assert_eq!(env.value_at(Time::ZERO), Some(1.0));
        assert_eq!(env.value_at(Time::from_secs(3)), Some(0.5));
        assert_eq!(env.value_at(Time::from_secs(9)), Some(0.0));
    }

    #[test]
    fn setting_a_point_at_an_existing_time_replaces_it() {
        let mut env = Envelope::new(EnvelopeKind::Opacity);
        env.set_point(point(1, 0.2));
        env.set_point(point(1, 0.8));
        assert_eq!(env.points().len(), 1);
        assert_eq!(env.value_at(Time::from_secs(1)), Some(0.8));
    }
}
