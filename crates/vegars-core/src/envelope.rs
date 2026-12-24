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

/// The segment around `time`, as the index of its first point, when it is
/// curved in a way that cutting it there would change.
pub(crate) fn curved_around(points: &[EnvelopePoint], time: Time) -> Option<usize> {
    let next = points.partition_point(|point| point.time <= time);
    let first = next.checked_sub(1).filter(|_| next < points.len())?;
    (points[first].time < time && !points[first].curve.can_be_cut()).then_some(first)
}

/// Points joined by straight lines that follow an envelope closely strictly
/// between two instants.
pub(crate) fn straightened(points: &[EnvelopePoint], from: Time, to: Time) -> Vec<EnvelopePoint> {
    const PIECES: i64 = 8;
    let time_of = |piece: i64| from + Time::from_ticks((to - from).ticks() * piece / PIECES);
    let point = |time| value_at(points, time).map(|value| EnvelopePoint { time, value, curve: FadeCurve::Linear });
    (1..PIECES).filter_map(|piece| point(time_of(piece))).collect()
}

/// The part of an envelope between `from` and `to`, re-based so that `from`
/// becomes zero. Points are added at both ends so the shape is preserved
/// exactly, whatever was cut off; a curved segment that is cut keeps its far
/// end instead, outside of the part. An empty envelope stays empty.
pub fn slice(points: &[EnvelopePoint], from: Time, to: Time) -> Vec<EnvelopePoint> {
    let (Some(start_value), Some(end_value)) = (value_at(points, from), value_at(points, to)) else {
        return Vec::new();
    };
    let curve_at = |time: Time| {
        let before = points.partition_point(|p| p.time <= time);
        points[before.saturating_sub(1)].curve
    };
    let moved = |point: &EnvelopePoint| EnvelopePoint { time: point.time - from, ..*point };
    let mut sliced = vec![match curved_around(points, from) {
        Some(first) => moved(&points[first]),
        None => EnvelopePoint { time: Time::ZERO, value: start_value, curve: curve_at(from) },
    }];
    sliced.extend(points.iter().filter(|p| from < p.time && p.time < to).map(moved));
    match curved_around(points, to) {
        Some(first) if to > from => sliced.push(moved(&points[first + 1])),
        _ if to > from => sliced.push(EnvelopePoint { time: to - from, value: end_value, curve: curve_at(to) }),
        _ => {}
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
        let mut curve = self.points[self.points.partition_point(|point| point.time <= to).saturating_sub(1)].curve;
        let points = std::mem::take(&mut self.points);
        let (mut left, mut right): (Vec<EnvelopePoint>, Vec<EnvelopePoint>) =
            points.iter().copied().filter(|point| point.time < from || point.time >= to).partition(|p| p.time < from);
        // Curved segments that are cut become straight pieces.
        if let Some(first) = curved_around(&points, from) {
            if let Some(last) = left.last_mut() {
                last.curve = FadeCurve::Linear;
            }
            left.extend(straightened(&points, points[first].time, from));
        }
        if let Some(first) = curved_around(&points, to) {
            curve = FadeCurve::Linear;
            right.splice(0..0, straightened(&points, to, points[first + 1].time));
        }
        self.points = left;
        // Where the value does not change, a point that was right at the cut
        // may be all that says so.
        let at_cut = points.iter().rfind(|point| point.time == from).copied();
        self.points.extend(at_cut.filter(|_| level));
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

    /// Add time to the envelope from `at` on, for `length`. What is on either
    /// side keeps its values.
    pub fn insert_range(&mut self, at: Time, length: Time) {
        let Some(value) = self.value_at(at).filter(|_| self.points.last().is_some_and(|last| last.time > at)) else {
            return;
        };
        let stop = EnvelopePoint { time: at, value, curve: FadeCurve::Linear };
        let next = self.points.partition_point(|point| point.time < at);
        if self.points.get(next + 1).is_some_and(|after| self.points[next].time == at && after.value == value) {
            // It already stops there: that only lasts longer.
            return self.shift_after(at + Time::from_ticks(1), length);
        }
        // A value on its way to another one stops at `at`, and goes on once the
        // time that is added is over.
        let changes = next > 0 && {
            let (before, after) = (self.points[next - 1], self.points[next]);
            before.value != after.value && before.curve != FadeCurve::Hold
        };
        if changes && self.points[next].time > at {
            if let Some(first) = curved_around(&self.points, at) {
                // A curved segment that is cut becomes straight pieces.
                let (from, to) = (self.points[first].time, self.points[first + 1].time);
                let pieces = [straightened(&self.points, from, at), straightened(&self.points, at, to)].concat();
                self.points[first].curve = FadeCurve::Linear;
                pieces.into_iter().for_each(|piece| self.set_point(piece));
            }
            self.set_point(stop);
        }
        self.shift_after(at, length);
        if changes {
            self.set_point(stop);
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
    fn curves_keep_their_shape_when_they_are_cut() {
        for curve in [FadeCurve::Smooth, FadeCurve::Fast, FadeCurve::Hold] {
            let points =
                [EnvelopePoint { curve, ..point(2, 0.0) }, EnvelopePoint { curve, ..point(10, 1.0) }, point(12, 0.0)];
            for (from, to) in [(4, 7), (0, 5), (3, 11), (2, 10)] {
                let (start, end) = (Time::from_secs(from), Time::from_secs(to));
                let sliced = slice(&points, start, end);
                for step in 0..=20 {
                    let time = Time::from_ticks((end - start).ticks() * step / 20);
                    let (before, after) = (value_at(&points, start + time), value_at(&sliced, time));
                    assert!((before.unwrap() - after.unwrap()).abs() < 1e-5, "{curve:?} {from}..{to} at {time:?}");
                }
            }
            // Taking a stretch out of it leaves both sides as they were, but
            // for the curves being followed by short straight lines.
            let mut envelope = Envelope { kind: EnvelopeKind::Volume, points: points.to_vec() };
            envelope.remove_range(Time::from_secs(4), Time::from_secs(8));
            for tenth in 0..80 {
                let time = Time::from_millis(tenth * 100 + 50);
                let origin = if tenth < 40 { time } else { time + Time::from_secs(4) };
                let (before, after) = (value_at(&points, origin).unwrap(), envelope.value_at(time).unwrap());
                assert!((before - after).abs() < 0.01, "{curve:?} at {time:?}: {before} became {after}");
            }
        }
    }

    #[test]
    fn time_that_is_added_leaves_both_sides_as_they_were() {
        let tenths = |tenths: i64| Time::from_millis(tenths * 100);
        for curve in FadeCurve::BETWEEN_POINTS {
            let points =
                [EnvelopePoint { curve, ..point(2, 0.0) }, EnvelopePoint { curve, ..point(6, 1.0) }, point(9, 0.2)];
            // Before the first point, in a segment, on a point, and after the last one.
            for at in [10, 35, 60, 72, 90, 120] {
                let mut envelope = Envelope { kind: EnvelopeKind::Volume, points: points.to_vec() };
                envelope.insert_range(tenths(at), tenths(50));
                let longer = envelope.clone();
                envelope.insert_range(tenths(at), tenths(50));
                assert_eq!(envelope.points().len(), longer.points().len(), "more time at the same place");
                envelope.remove_range(tenths(at), tenths(at + 50));
                assert_eq!(envelope, longer);
                envelope.remove_range(tenths(at), tenths(at + 50));
                for tenth in 0..130 {
                    let time = tenths(tenth) + Time::from_millis(50);
                    let moved = if tenth < at { time } else { time + tenths(50) };
                    let before = value_at(&points, time).unwrap();
                    for (after, name) in [(longer.value_at(moved), "added"), (envelope.value_at(time), "and removed")] {
                        let after = after.unwrap();
                        assert!((before - after).abs() < 0.013, "{curve:?}, {name} at {at}: {before} became {after}");
                    }
                }
                if at >= 90 {
                    assert_eq!(longer.points(), points, "nothing changes from there on");
                }
            }
        }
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

    #[test]
    fn a_value_set_once_is_not_lost_with_the_time_removed() {
        let at = |points: &[(i64, f32, FadeCurve)], from: i64, to: i64, time: f64| {
            let mut envelope = Envelope::new(EnvelopeKind::Volume);
            for (secs, value, curve) in points {
                envelope.set_point(EnvelopePoint { time: Time::from_secs(*secs), value: *value, curve: *curve });
            }
            envelope.remove_range(Time::from_secs(from), Time::from_secs(to));
            envelope.value_at(Time::from_secs_f64(time))
        };
        let linear = FadeCurve::Linear;
        // The level of a whole track, whose first clip goes.
        assert_eq!(at(&[(0, 0.5, linear)], 0, 5, 1.0), Some(0.5));
        // The end of a ramp, right before what goes.
        let ramp = [(8, 0.0, linear), (10, 1.0, linear)];
        assert_eq!([9.0, 10.0, 15.0].map(|time| at(&ramp, 10, 20, time)), [0.5, 1.0, 1.0].map(Some));
        // A step, and one that lands where another was.
        let step = [(0, 1.0, FadeCurve::Hold), (5, 0.0, FadeCurve::Hold)];
        assert_eq!([4.0, 6.0].map(|time| at(&step, 5, 10, time)), [1.0, 0.0].map(Some));
        let same = [(5, 0.3, linear), (10, 0.3, linear), (12, 1.0, linear)];
        assert_eq!([2.0, 5.0, 6.0, 7.0].map(|time| at(&same, 5, 10, time)), [0.3, 0.3, 0.65, 1.0].map(Some));
    }
}
