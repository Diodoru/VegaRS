//! Automatic crossfades.
//!
//! Overlaps are never stored: they are derived from event positions, so
//! moving an event over its neighbour creates the crossfade and moving it
//! away removes it, with no state to keep in sync.

use serde::{Deserialize, Serialize};

use crate::event::Event;
use crate::ids::EventId;
use crate::time::Time;
use crate::track::Track;
use crate::transition::Transition;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlapKind {
    /// Partial overlap: `outgoing` fades out while `incoming` fades in.
    Crossfade,
    /// `incoming` lies entirely inside `outgoing` and replaces it (a cut in
    /// and a cut out, no fade).
    PunchIn,
}

/// The zone where two events of the same track overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlap {
    pub kind: OverlapKind,
    /// Crossfade: the event that ends in the zone. Punch-in: the outer event.
    pub outgoing: EventId,
    /// Crossfade: the event that starts in the zone. Punch-in: the inner event.
    pub incoming: EventId,
    pub start: Time,
    pub end: Time,
}

impl Overlap {
    pub fn length(&self) -> Time {
        self.end - self.start
    }

    pub fn contains(&self, time: Time) -> bool {
        self.start <= time && time < self.end
    }

    /// Crossfade progress at `time`, from 0 at the zone start to 1 at its end.
    pub fn progress(&self, time: Time) -> f32 {
        (time - self.start).ratio(self.length()).clamp(0.0, 1.0) as f32
    }
}

/// Overlap between two events, `first` starting no later than `second`.
fn overlap_of(first: &Event, second: &Event) -> Option<Overlap> {
    if second.start >= first.end() {
        return None;
    }
    let (kind, outer, inner) = if second.end() <= first.end() {
        (OverlapKind::PunchIn, first, second)
    } else if second.start == first.start {
        // Same start, `second` longer: `first` is the contained one.
        (OverlapKind::PunchIn, second, first)
    } else {
        return Some(Overlap {
            kind: OverlapKind::Crossfade,
            outgoing: first.id,
            incoming: second.id,
            start: second.start,
            end: first.end(),
        });
    };
    Some(Overlap { kind, outgoing: outer.id, incoming: inner.id, start: inner.start, end: inner.end() })
}

/// Every overlap between the given events, ordered by zone start. The events
/// are expected sorted by start time, as stored in a [`Track`].
pub fn compute_overlaps(events: &[Event]) -> Vec<Overlap> {
    let mut overlaps = Vec::new();
    for (index, first) in events.iter().enumerate() {
        let followers = events[index + 1..].iter().take_while(|e| e.start < first.end());
        overlaps.extend(followers.filter_map(|second| overlap_of(first, second)));
    }
    overlaps.sort_by_key(|o| (o.start, o.end));
    overlaps
}

/// Gain of an event at `time` once its own fade handles and the automatic
/// crossfades with its neighbours are applied. `None` if the event is not on
/// the track. The result still has to be multiplied by the event and track
/// levels.
pub fn event_gain_at(track: &Track, id: EventId, time: Time) -> Option<f32> {
    gain_at(track, id, time, None)
}

/// Like [`event_gain_at`], leaving out the crossfade towards `incoming`: a
/// transition takes care of that one.
fn gain_at(track: &Track, id: EventId, time: Time, incoming: Option<EventId>) -> Option<f32> {
    let event = track.event(id)?;
    let mut gain = event.fade_gain_at(time);
    if gain == 0.0 {
        return Some(0.0);
    }
    for overlap in compute_overlaps(&track.events) {
        let replaced = overlap.kind == OverlapKind::Crossfade && Some(overlap.incoming) == incoming;
        if !overlap.contains(time) || replaced {
            continue;
        }
        let progress = overlap.progress(time);
        match overlap.kind {
            OverlapKind::Crossfade if overlap.incoming == id => {
                gain *= event.fade_in.curve.eval(progress);
            }
            OverlapKind::Crossfade if overlap.outgoing == id => {
                gain *= event.fade_out.curve.eval(1.0 - progress);
            }
            OverlapKind::PunchIn if overlap.outgoing == id => return Some(0.0),
            _ => {}
        }
    }
    Some(gain)
}

/// Two events in the middle of a transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveTransition {
    pub transition: Transition,
    pub outgoing: EventId,
    pub incoming: EventId,
    /// From 0, only the outgoing event, to 1, only the incoming one. It
    /// follows the fade-in curve of the incoming event.
    pub progress: f32,
    /// Gains of both events, without the crossfade between them.
    pub gains: [f32; 2],
}

impl Track {
    /// The transition at work at `time`, if any. With three events on top of
    /// each other, the last one to start decides.
    pub fn transition_at(&self, time: Time) -> Option<ActiveTransition> {
        let crossfades = compute_overlaps(&self.events)
            .into_iter()
            .filter(|overlap| overlap.kind == OverlapKind::Crossfade && overlap.contains(time));
        crossfades.rev().find_map(|overlap| {
            let incoming = self.event(overlap.incoming)?;
            let gain = |id| gain_at(self, id, time, Some(overlap.incoming)).unwrap_or(0.0);
            Some(ActiveTransition {
                transition: incoming.transition?,
                outgoing: overlap.outgoing,
                incoming: overlap.incoming,
                progress: incoming.fade_in.curve.eval(overlap.progress(time)),
                gains: [gain(overlap.outgoing), gain(overlap.incoming)],
            })
        })
    }

    /// Automatic crossfades and punch-ins between the events of the track.
    pub fn overlaps(&self) -> Vec<Overlap> {
        compute_overlaps(&self.events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fade::FadeCurve;
    use crate::project::testutil::*;

    #[test]
    fn separate_or_touching_events_do_not_overlap() {
        let (mut project, track) = project_with_track();
        add(&mut project, track, 0.0, 5.0);
        add(&mut project, track, 5.0, 5.0);
        add(&mut project, track, 12.0, 5.0);
        assert!(project.track(track).unwrap().overlaps().is_empty());
    }

    #[test]
    fn partial_overlap_is_a_crossfade() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 10.0);
        let b = add(&mut project, track, 8.0, 10.0);

        let overlaps = project.track(track).unwrap().overlaps();

        assert_eq!(
            overlaps,
            vec![Overlap { kind: OverlapKind::Crossfade, outgoing: a, incoming: b, start: secs(8.0), end: secs(10.0) }]
        );
        assert_eq!(overlaps[0].length(), secs(2.0));
    }

    #[test]
    fn contained_event_is_a_punch_in() {
        let (mut project, track) = project_with_track();
        let outer = add(&mut project, track, 0.0, 10.0);
        let inner = add(&mut project, track, 3.0, 2.0);

        let overlaps = project.track(track).unwrap().overlaps();

        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].kind, OverlapKind::PunchIn);
        assert_eq!((overlaps[0].outgoing, overlaps[0].incoming), (outer, inner));
        assert_eq!((overlaps[0].start, overlaps[0].end), (secs(3.0), secs(5.0)));
    }

    #[test]
    fn same_start_treats_the_shorter_event_as_inner() {
        let (mut project, track) = project_with_track();
        let short = add(&mut project, track, 0.0, 2.0);
        let long = add(&mut project, track, 0.0, 10.0);

        let overlaps = project.track(track).unwrap().overlaps();

        assert_eq!(overlaps[0].kind, OverlapKind::PunchIn);
        assert_eq!((overlaps[0].outgoing, overlaps[0].incoming), (long, short));
    }

    #[test]
    fn chained_events_produce_one_crossfade_per_junction() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 10.0);
        let b = add(&mut project, track, 9.0, 10.0);
        let c = add(&mut project, track, 18.0, 10.0);

        let overlaps = project.track(track).unwrap().overlaps();

        let pairs: Vec<_> = overlaps.iter().map(|o| (o.outgoing, o.incoming)).collect();
        assert_eq!(pairs, vec![(a, b), (b, c)]);
    }

    #[test]
    fn linear_crossfade_gains_are_complementary() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 10.0);
        let b = add(&mut project, track, 8.0, 10.0);
        let track = project.track(track).unwrap();

        for (time, expected_in) in [(8.0, 0.0), (8.5, 0.25), (9.0, 0.5), (9.5, 0.75)] {
            let out_gain = event_gain_at(track, a, secs(time)).unwrap();
            let in_gain = event_gain_at(track, b, secs(time)).unwrap();
            assert!((in_gain - expected_in).abs() < 1e-5, "at {time}");
            assert!((out_gain + in_gain - 1.0).abs() < 1e-5, "at {time}");
        }
        // Outside the zone both events play at full level.
        assert_eq!(event_gain_at(track, a, secs(4.0)), Some(1.0));
        assert_eq!(event_gain_at(track, b, secs(12.0)), Some(1.0));
        assert_eq!(event_gain_at(track, a, secs(11.0)), Some(0.0));
    }

    #[test]
    fn crossfade_uses_each_event_curve() {
        let (mut project, track_id) = project_with_track();
        let a = add(&mut project, track_id, 0.0, 10.0);
        let b = add(&mut project, track_id, 8.0, 10.0);
        project.event_mut(a).unwrap().fade_out.curve = FadeCurve::Fast;
        project.event_mut(b).unwrap().fade_in.curve = FadeCurve::Slow;
        let track = project.track(track_id).unwrap();

        // Midpoint: Fast gives 0.75 on the way out, Slow gives 0.25 on the way in.
        assert!((event_gain_at(track, a, secs(9.0)).unwrap() - 0.75).abs() < 1e-5);
        assert!((event_gain_at(track, b, secs(9.0)).unwrap() - 0.25).abs() < 1e-5);
    }

    #[test]
    fn punch_in_silences_the_outer_event() {
        let (mut project, track_id) = project_with_track();
        let outer = add(&mut project, track_id, 0.0, 10.0);
        let inner = add(&mut project, track_id, 3.0, 2.0);
        let track = project.track(track_id).unwrap();

        assert_eq!(event_gain_at(track, outer, secs(4.0)), Some(0.0));
        assert_eq!(event_gain_at(track, inner, secs(4.0)), Some(1.0));
        assert_eq!(event_gain_at(track, outer, secs(6.0)), Some(1.0));
    }
}
