//! Event levels: the flat gain and the keyframed level envelope drawn on
//! each event (opacity for video, volume for audio).

use crate::envelope::{self, EnvelopePoint};
use crate::error::{EditError, EditResult};
use crate::ids::EventId;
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
/// point time is relative to the event start and is kept inside the event.
pub fn set_envelope_point(
    project: &mut Project,
    id: EventId,
    index: Option<usize>,
    point: EnvelopePoint,
) -> EditResult<()> {
    let max = max_level(project, id)?;
    let event = project.event_mut(id)?;
    if let Some(index) = index {
        if index >= event.envelope.len() {
            return Err(EditError::NothingToDo("no such keyframe"));
        }
        event.envelope.remove(index);
    }
    let point =
        EnvelopePoint { time: point.time.clamp(Time::ZERO, event.length), value: point.value.clamp(0.0, max), ..point };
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
}
