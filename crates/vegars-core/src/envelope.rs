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

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnvelopePoint {
    pub time: Time,
    pub value: f32,
    /// Shape of the segment leaving this point.
    pub curve: FadeCurve,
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
        match self.points.binary_search_by_key(&point.time, |p| p.time) {
            Ok(index) => self.points[index] = point,
            Err(index) => self.points.insert(index, point),
        }
    }

    pub fn remove_point(&mut self, index: usize) -> Option<EnvelopePoint> {
        (index < self.points.len()).then(|| self.points.remove(index))
    }

    /// Interpolated value at `time`; `None` when the envelope has no points.
    pub fn value_at(&self, time: Time) -> Option<f32> {
        let (first, last) = (self.points.first()?, self.points.last()?);
        if time <= first.time {
            return Some(first.value);
        }
        if time >= last.time {
            return Some(last.value);
        }
        let next = self.points.partition_point(|p| p.time <= time);
        let (a, b) = (&self.points[next - 1], &self.points[next]);
        let progress = (time - a.time).ratio(b.time - a.time) as f32;
        Some(a.value + (b.value - a.value) * a.curve.eval(progress))
    }

    /// Shift every point at or after `from` by `delta` (used by ripple edits).
    pub fn shift_after(&mut self, from: Time, delta: Time) {
        for point in self.points.iter_mut().filter(|p| p.time >= from) {
            point.time += delta;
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
