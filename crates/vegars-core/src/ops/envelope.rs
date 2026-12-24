//! Event levels: the flat gain and the keyframed level envelope drawn on
//! each event (opacity for video, volume for audio). Track envelopes, whose
//! times are positions on the timeline.

use crate::envelope::{self, EnvelopeKind, EnvelopePoint};
use crate::error::{EditError, EditResult};
use crate::ids::{EventId, TrackId};
use crate::project::Project;
use crate::time::Time;

/// Highest level reachable by `id`, which depends on its track kind.
fn max_level(project: &Project, id: EventId) -> EditResult<f32> {
    project.find_event(id).map(|(track, _)| track.kind.max_level()).ok_or(EditError::EventNotFound(id))
}

/// Set the flat level of events (dragging the level line of an event that
/// has no keyframes).
pub fn set_event_gain(project: &mut Project, ids: &[EventId], gain: f32) -> EditResult<()> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no event selected"));
    }
    for id in ids {
        let max = max_level(project, *id)?;
        project.event_mut(*id)?.gain = gain.clamp(0.0, max);
    }
    Ok(())
}

/// Add a keyframe (`index` is `None`) or move the keyframe at `index`. The
/// point time is relative to the event start and is kept inside the event,
/// unless a cut left the keyframe outside of it and it stays where it was.
pub fn set_envelope_point(
    project: &mut Project,
    id: EventId,
    index: Option<usize>,
    point: EnvelopePoint,
) -> EditResult<()> {
    let max = max_level(project, id)?;
    let event = project.event_mut(id)?;
    let mut time = point.time.clamp(Time::ZERO, event.length);
    if let Some(index) = index {
        if index >= event.envelope.len() {
            return Err(EditError::NothingToDo("no such keyframe"));
        }
        if event.envelope.remove(index).time == point.time {
            time = point.time;
        }
    }
    let point = EnvelopePoint { time, value: point.value.clamp(0.0, max), ..point };
    envelope::insert_point(&mut event.envelope, point);
    Ok(())
}

pub fn remove_envelope_point(project: &mut Project, id: EventId, index: usize) -> EditResult<()> {
    let event = project.event_mut(id)?;
    if index >= event.envelope.len() {
        return Err(EditError::NothingToDo("no such keyframe"));
    }
    let removed = event.envelope.remove(index);
    if event.envelope.is_empty() {
        // Back to a flat level: keep what the last keyframe showed.
        event.gain = removed.value;
    }
    Ok(())
}

/// Raise or lower a whole keyframed envelope (dragging the line between keyframes).
pub fn offset_envelope(project: &mut Project, id: EventId, delta: f32) -> EditResult<()> {
    let max = max_level(project, id)?;
    let event = project.event_mut(id)?;
    if event.envelope.is_empty() {
        return Err(EditError::NothingToDo("the event has no keyframes"));
    }
    for point in &mut event.envelope {
        point.value = (point.value + delta).clamp(0.0, max);
    }
    Ok(())
}

/// The points of an envelope of `track`, which must have some.
fn track_points(project: &Project, track: TrackId, kind: EnvelopeKind) -> EditResult<Vec<EnvelopePoint>> {
    let track = project.track(track).ok_or(EditError::TrackNotFound(track))?;
    let points = track.envelope(kind).map(|envelope| envelope.points().to_vec()).unwrap_or_default();
    if points.is_empty() {
        return Err(EditError::NothingToDo("the track has no such envelope"));
    }
    Ok(points)
}

/// Replace the points of an envelope of `track`; without any, it goes away.
fn set_track_points(
    project: &mut Project,
    track: TrackId,
    kind: EnvelopeKind,
    points: Vec<EnvelopePoint>,
) -> EditResult<()> {
    let track = project.track_mut(track)?;
    track.envelopes.retain(|envelope| envelope.kind != kind);
    if !points.is_empty() {
        let envelope = track.envelope_mut(kind);
        points.into_iter().for_each(|point| envelope.set_point(point));
    }
    Ok(())
}

fn within(kind: EnvelopeKind, point: EnvelopePoint) -> EnvelopePoint {
    let (low, high) = kind.range();
    EnvelopePoint { time: point.time.max(Time::ZERO), value: point.value.clamp(low, high), ..point }
}

/// Give an envelope to a track: a flat line that changes nothing yet.
pub fn add_track_envelope(project: &mut Project, track: TrackId, kind: EnvelopeKind) -> EditResult<()> {
    let found = project.track(track).ok_or(EditError::TrackNotFound(track))?;
    if !found.envelope_kinds().contains(&kind) {
        return Err(EditError::TrackKindMismatch);
    }
    if found.envelope(kind).is_some_and(|envelope| !envelope.points().is_empty()) {
        return Err(EditError::NothingToDo("the track already has this envelope"));
    }
    let point = EnvelopePoint { time: Time::ZERO, value: kind.neutral(), curve: Default::default() };
    set_track_points(project, track, kind, vec![point])
}

pub fn remove_track_envelope(project: &mut Project, track: TrackId, kind: EnvelopeKind) -> EditResult<()> {
    track_points(project, track, kind)?;
    set_track_points(project, track, kind, Vec::new())
}

/// Add a point (`index` is `None`) or move the point at `index`.
pub fn set_track_envelope_point(
    project: &mut Project,
    track: TrackId,
    kind: EnvelopeKind,
    index: Option<usize>,
    point: EnvelopePoint,
) -> EditResult<()> {
    let mut points = track_points(project, track, kind)?;
    if let Some(index) = index {
        if index >= points.len() {
            return Err(EditError::NothingToDo("no such keyframe"));
        }
        points.remove(index);
    }
    points.push(within(kind, point));
    // The point set last wins over one at the same time.
    set_track_points(project, track, kind, points)
}

/// Remove a point; the envelope goes away with its last one.
pub fn remove_track_envelope_point(
    project: &mut Project,
    track: TrackId,
    kind: EnvelopeKind,
    index: usize,
) -> EditResult<()> {
    let mut points = track_points(project, track, kind)?;
    if index >= points.len() {
        return Err(EditError::NothingToDo("no such keyframe"));
    }
    points.remove(index);
    set_track_points(project, track, kind, points)
}

/// Raise or lower a whole envelope of a track.
pub fn offset_track_envelope(project: &mut Project, track: TrackId, kind: EnvelopeKind, delta: f32) -> EditResult<()> {
    let points = track_points(project, track, kind)?;
    let moved = points.into_iter().map(|point| within(kind, EnvelopePoint { value: point.value + delta, ..point }));
    set_track_points(project, track, kind, moved.collect())
}

/// Remove every keyframe and return to unity level.
pub fn reset_level(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    crate::ops::edit::for_each_event(project, ids, |event| {
        event.envelope.clear();
        event.gain = 1.0;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    fn point(at: f64, value: f32) -> EnvelopePoint {
        EnvelopePoint { time: secs(at), value, curve: Default::default() }
    }

    #[test]
    fn gain_is_limited_by_the_track_kind() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let picture = add(&mut project, video, 0.0, 5.0);
        let sound = add(&mut project, audio, 0.0, 5.0);

        set_event_gain(&mut project, &[picture, sound], 1.5).unwrap();

        assert_eq!(project.event(picture).unwrap().gain, 1.0);
        assert_eq!(project.event(sound).unwrap().gain, 1.5);
    }

    #[test]
    fn keyframes_are_added_moved_and_removed() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 10.0);
        project.event_mut(event).unwrap().gain = 0.8;

        set_envelope_point(&mut project, event, None, point(6.0, 0.8)).unwrap();
        set_envelope_point(&mut project, event, None, point(2.0, 0.2)).unwrap();
        // Out of range values are brought back inside the event and the level range.
        set_envelope_point(&mut project, event, None, point(99.0, 7.0)).unwrap();
        let times = |project: &Project| -> Vec<Time> {
            project.event(event).unwrap().envelope.iter().map(|p| p.time).collect()
        };
        assert_eq!(times(&project), [2.0, 6.0, 10.0].map(secs));
        assert_eq!(project.event(event).unwrap().envelope[2].value, 1.0);
        assert_eq!(project.event(event).unwrap().level_at(secs(14.0)), 0.5);

        // Moving the first keyframe past the second keeps the list sorted.
        set_envelope_point(&mut project, event, Some(0), point(8.0, 0.4)).unwrap();
        assert_eq!(times(&project), [6.0, 8.0, 10.0].map(secs));

        remove_envelope_point(&mut project, event, 0).unwrap();
        remove_envelope_point(&mut project, event, 0).unwrap();
        remove_envelope_point(&mut project, event, 0).unwrap();
        let flat = project.event(event).unwrap();
        assert!(flat.envelope.is_empty());
        assert_eq!(flat.gain, 1.0);
        assert!(matches!(remove_envelope_point(&mut project, event, 0), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn offset_moves_the_whole_envelope() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        assert!(matches!(offset_envelope(&mut project, event, 0.1), Err(EditError::NothingToDo(_))));
        set_envelope_point(&mut project, event, None, point(0.0, 0.5)).unwrap();
        set_envelope_point(&mut project, event, None, point(10.0, 0.9)).unwrap();

        offset_envelope(&mut project, event, 0.25).unwrap();

        let values: Vec<f32> = project.event(event).unwrap().envelope.iter().map(|p| p.value).collect();
        assert_eq!(values, vec![0.75, 1.0]);

        reset_level(&mut project, &[event]).unwrap();
        assert_eq!(project.event(event).unwrap().level_at(secs(3.0)), 1.0);
    }

    #[test]
    fn trimming_and_stretching_carry_the_envelope() {
        use crate::ops::{stretch_event_end, trim_event_end, trim_event_start};
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        set_envelope_point(&mut project, event, None, point(0.0, 0.0)).unwrap();
        set_envelope_point(&mut project, event, None, point(10.0, 1.0)).unwrap();
        let level = |project: &Project, at: f64| project.event(event).unwrap().level_at(secs(at));

        trim_event_start(&mut project, event, secs(2.0)).unwrap();
        trim_event_end(&mut project, event, secs(8.0)).unwrap();
        assert!((level(&project, 2.0) - 0.2).abs() < 1e-6);
        assert!((level(&project, 5.0) - 0.5).abs() < 1e-6);
        assert!((level(&project, 7.9) - 0.79).abs() < 1e-3);

        // Stretching to half the length plays the same shape twice as fast.
        stretch_event_end(&mut project, event, secs(5.0)).unwrap();
        assert!((level(&project, 3.5) - 0.5).abs() < 1e-6);
    }

    fn points(project: &Project, track: TrackId, kind: EnvelopeKind) -> Vec<(f64, f32)> {
        let envelope = project.track(track).unwrap().envelope(kind);
        envelope.map_or(Vec::new(), |envelope| {
            envelope.points().iter().map(|point| (point.time.as_secs_f64(), point.value)).collect()
        })
    }

    #[test]
    fn a_track_envelope_lives_on_the_timeline() {
        let (mut project, _) = project_with_track();
        let track = project.add_track(crate::TrackKind::Audio, "A");
        let kind = EnvelopeKind::Volume;
        let at = |time: f64, value: f32| EnvelopePoint { time: secs(time), value, curve: Default::default() };
        assert!(set_track_envelope_point(&mut project, track, kind, None, at(1.0, 1.0)).is_err());

        add_track_envelope(&mut project, track, kind).unwrap();
        assert!(add_track_envelope(&mut project, track, kind).is_err());
        project.track_mut(track).unwrap().level = 0.5;
        assert_eq!(project.track(track).unwrap().level_at(secs(7.0)), 0.5);

        set_track_envelope_point(&mut project, track, kind, None, at(10.0, 9.0)).unwrap();
        assert_eq!(points(&project, track, kind), [(0.0, 1.0), (10.0, 2.0)]);
        assert_eq!(project.track(track).unwrap().level_at(secs(5.0)), 0.75);
        // Moved past the other one, and onto it.
        set_track_envelope_point(&mut project, track, kind, Some(0), at(12.0, 0.5)).unwrap();
        assert_eq!(points(&project, track, kind), [(10.0, 2.0), (12.0, 0.5)]);
        set_track_envelope_point(&mut project, track, kind, Some(0), at(12.0, 0.2)).unwrap();
        assert_eq!(points(&project, track, kind), [(12.0, 0.2)]);
        offset_track_envelope(&mut project, track, kind, -0.5).unwrap();
        assert_eq!(points(&project, track, kind), [(12.0, 0.0)]);
        remove_track_envelope_point(&mut project, track, kind, 0).unwrap();
        assert!(project.track(track).unwrap().envelopes.is_empty());
        assert!(remove_track_envelope(&mut project, track, kind).is_err());
    }

    #[test]
    fn a_pan_envelope_moves_the_slider_and_tracks_only_take_their_kinds() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(crate::TrackKind::Audio, "A");
        add_track_envelope(&mut project, audio, EnvelopeKind::Pan).unwrap();
        let point = EnvelopePoint { time: Time::ZERO, value: -0.75, curve: Default::default() };
        set_track_envelope_point(&mut project, audio, EnvelopeKind::Pan, Some(0), point).unwrap();
        project.track_mut(audio).unwrap().pan = 0.25;
        assert_eq!(project.track(audio).unwrap().pan_at(secs(1.0)), -0.5);
        project.track_mut(audio).unwrap().pan = -0.75;
        assert_eq!(project.track(audio).unwrap().pan_at(secs(1.0)), -1.0);

        add_track_envelope(&mut project, video, EnvelopeKind::Opacity).unwrap();
        for (track, kind) in [(video, EnvelopeKind::Pan), (audio, EnvelopeKind::Opacity)] {
            assert_eq!(add_track_envelope(&mut project, track, kind), Err(EditError::TrackKindMismatch));
        }
    }
}
