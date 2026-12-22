//! Transitions and blend modes.

use crate::error::{EditError, EditResult};
use crate::event::EventContent;
use crate::ids::{EventId, TrackId};
use crate::project::Project;
use crate::track::TrackKind;
use crate::transition::{BlendMode, Transition};

/// Choose how video events replace the one they overlap at their start.
/// Sounds among `ids` are left alone: a clip is often selected with its own.
pub fn set_transition(project: &mut Project, ids: &[EventId], transition: Option<Transition>) -> EditResult<()> {
    let mut pictures = Vec::new();
    for id in ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        if track.kind == TrackKind::Video && event.content != EventContent::Adjustment {
            pictures.push(*id);
        }
    }
    if pictures.is_empty() {
        return Err(EditError::NothingToDo("no picture selected"));
    }
    for id in pictures {
        project.event_mut(id)?.transition = transition;
    }
    Ok(())
}

pub fn set_track_blend(project: &mut Project, id: TrackId, blend: BlendMode) -> EditResult<()> {
    let track = project.track_mut(id)?;
    if track.kind != TrackKind::Video {
        return Err(EditError::TrackKindMismatch);
    }
    track.blend = blend;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::split_event;
    use crate::project::testutil::*;
    use crate::transition::{Direction, TransitionKind};

    const WIPE: Transition = Transition { kind: TransitionKind::Wipe, direction: Direction::Up };

    #[test]
    fn a_transition_replaces_the_crossfade_and_nothing_else() {
        let (mut project, track) = project_with_track();
        let first = add(&mut project, track, 0.0, 10.0);
        let second = add(&mut project, track, 8.0, 10.0);
        assert_eq!(project.track(track).unwrap().transition_at(secs(9.0)), None);
        set_transition(&mut project, &[second], Some(WIPE)).unwrap();
        crate::ops::set_fade_in(&mut project, first, secs(20.0)).unwrap();

        let active = project.track(track).unwrap().transition_at(secs(9.0)).unwrap();
        assert_eq!((active.outgoing, active.incoming, active.transition), (first, second, WIPE));
        assert_eq!(active.progress, 0.5);
        // The fades of the events themselves still count.
        assert!((active.gains[0] - 0.9).abs() < 1e-6 && active.gains[1] == 1.0, "{:?}", active.gains);
        for time in [7.9, 10.0] {
            assert_eq!(project.track(track).unwrap().transition_at(secs(time)), None);
        }
    }

    #[test]
    fn a_split_leaves_the_transition_on_the_left_part() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        set_transition(&mut project, &[event], Some(WIPE)).unwrap();
        let right = split_event(&mut project, event, secs(5.0)).unwrap();
        assert_eq!(project.event(event).unwrap().transition, Some(WIPE));
        assert_eq!(project.event(right).unwrap().transition, None);
    }

    #[test]
    fn only_pictures_take_transitions_and_blend_modes() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "A");
        let (picture, sound) = (add(&mut project, video, 0.0, 5.0), add(&mut project, audio, 0.0, 5.0));
        set_transition(&mut project, &[picture, sound], Some(WIPE)).unwrap();
        assert_eq!(project.event(sound).unwrap().transition, None);
        assert!(set_transition(&mut project, &[sound], Some(WIPE)).is_err());
        assert!(set_track_blend(&mut project, audio, BlendMode::Screen).is_err());
        set_track_blend(&mut project, video, BlendMode::Screen).unwrap();
        assert_eq!(project.track(video).unwrap().blend, BlendMode::Screen);
    }
}
