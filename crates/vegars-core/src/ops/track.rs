//! Track-level edits from the track header menu.

use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::ids::{EventId, TrackId};
use crate::project::Project;

/// Duplicate a track with all its events, right below the original. The
/// copied events get fresh ids and are not grouped with anything.
pub fn duplicate_track(project: &mut Project, id: TrackId) -> EditResult<TrackId> {
    let index = project.track_index(id).ok_or(EditError::TrackNotFound(id))?;
    let mut copy = project.tracks[index].as_ref().clone();
    copy.id = TrackId(project.alloc_id());
    copy.name = format!("{} (copie)", copy.name);
    copy.solo = false;
    for event in &mut copy.events {
        event.id = EventId(project.alloc_id());
        event.group = None;
    }
    let new_id = copy.id;
    project.tracks.insert(index + 1, Arc::new(copy));
    Ok(new_id)
}

pub fn rename_track(project: &mut Project, id: TrackId, name: &str) -> EditResult<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(EditError::NothingToDo("a track needs a name"));
    }
    project.track_mut(id)?.name = name.to_owned();
    Ok(())
}

pub fn set_track_color(project: &mut Project, id: TrackId, color: [u8; 3]) -> EditResult<()> {
    project.track_mut(id)?.color = color;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::group::group_events;
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    #[test]
    fn duplicate_copies_events_below_the_original() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let a = add(&mut project, video, 0.0, 5.0);
        let b = add(&mut project, audio, 0.0, 5.0);
        group_events(&mut project, &[a, b]).unwrap();

        let copy = duplicate_track(&mut project, video).unwrap();

        let order: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![video, copy, audio]);
        let copied = project.track(copy).unwrap().events.clone();
        assert_eq!(copied.len(), 1);
        assert_ne!(copied[0].id, a);
        assert_eq!(copied[0].group, None);
        assert_eq!(span(&project, copied[0].id), (0.0, 5.0));
        assert_eq!(project.track(copy).unwrap().name, "Video 1 (copie)");
        // The original group is untouched.
        assert_eq!(project.expand_groups(&[a]), vec![a, b]);
    }

    #[test]
    fn rename_and_recolor() {
        let (mut project, track) = project_with_track();
        rename_track(&mut project, track, "  Interviews ").unwrap();
        set_track_color(&mut project, track, [1, 2, 3]).unwrap();
        let track_ref = project.track(track).unwrap();
        assert_eq!((track_ref.name.as_str(), track_ref.color), ("Interviews", [1, 2, 3]));
        assert!(matches!(rename_track(&mut project, track, "   "), Err(EditError::NothingToDo(_))));
        assert_eq!(rename_track(&mut project, TrackId(999), "x"), Err(EditError::TrackNotFound(TrackId(999))));
    }

    #[test]
    fn height_is_clamped() {
        let (mut project, track) = project_with_track();
        let track = project.track_mut(track).unwrap();
        track.set_height(5.0);
        assert_eq!(track.height, crate::track::MIN_TRACK_HEIGHT);
        track.set_height(5000.0);
        assert_eq!(track.height, crate::track::MAX_TRACK_HEIGHT);
    }
}
