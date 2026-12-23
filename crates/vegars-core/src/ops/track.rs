//! Track-level edits from the track header menu.

use std::sync::Arc;

use crate::audio_fx::AudioFx;
use crate::error::{EditError, EditResult};
use crate::ids::{EventId, TrackId};
use crate::project::Project;
use crate::track::{Track, TrackKind};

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

/// Put a track at position `to` of the list. Video tracks are laid over those
/// below them.
pub fn move_track(project: &mut Project, id: TrackId, to: usize) -> EditResult<()> {
    let from = project.track_index(id).ok_or(EditError::TrackNotFound(id))?;
    let to = to.min(project.tracks.len() - 1);
    if from == to {
        return Err(EditError::NothingToDo("the track is already there"));
    }
    let track = project.tracks.remove(from);
    project.tracks.insert(to, track);
    Ok(())
}

pub fn rename_track(project: &mut Project, id: TrackId, name: &str) -> EditResult<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(EditError::NothingToDo("a track needs a name"));
    }
    project.track_mut(id)?.name = name.to_owned();
    Ok(())
}

/// Change the effects of an audio track.
pub fn set_track_audio_fx(project: &mut Project, id: TrackId, fx: AudioFx) -> EditResult<()> {
    let is_audio = |track: Option<&Track>| track.map(|track| track.kind == TrackKind::Audio);
    if !is_audio(project.track(id)).ok_or(EditError::TrackNotFound(id))? {
        return Err(EditError::TrackKindMismatch);
    }
    if let Some(source) = fx.ducking.source {
        if source == id {
            return Err(EditError::NothingToDo("a track cannot make room for itself"));
        }
        if is_audio(project.track(source)) == Some(false) {
            return Err(EditError::TrackKindMismatch);
        }
    }
    project.track_mut(id)?.audio_fx = fx.within_limits();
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

    #[test]
    fn audio_effects_only_go_on_audio_tracks_and_stay_within_limits() {
        let (mut project, video) = project_with_track();
        let music = project.add_track(TrackKind::Audio, "Musique");
        let voice = project.add_track(TrackKind::Audio, "Voix");
        assert_eq!(set_track_audio_fx(&mut project, video, AudioFx::default()), Err(EditError::TrackKindMismatch));
        let mut fx = AudioFx::default();
        assert!(!fx.is_active());
        fx.compressor.enabled = true;
        fx.compressor.ratio = 1000.0;
        fx.eq.bands[2].frequency = 0.0;
        fx.ducking.source = Some(voice);
        set_track_audio_fx(&mut project, music, fx).unwrap();
        let set = project.track(music).unwrap().audio_fx;
        assert!(set.is_active());
        assert_eq!((set.compressor.ratio, set.eq.bands[2].frequency), (20.0, 20.0));

        for source in [music, video] {
            fx.ducking.source = Some(source);
            assert!(set_track_audio_fx(&mut project, music, fx).is_err());
        }
        assert_eq!(project.track(music).unwrap().audio_fx, set);
        // The track listened to may have been deleted since.
        project.remove_track(voice).unwrap();
        assert!(set_track_audio_fx(&mut project, music, set).is_ok());
    }

    #[test]
    fn tracks_can_be_put_anywhere() {
        let mut project = Project::new("test");
        let ids = ["A", "B", "C"].map(|name| project.add_track(TrackKind::Video, name));
        let order = |project: &Project| project.tracks.iter().map(|track| track.name.clone()).collect::<String>();
        move_track(&mut project, ids[2], 0).unwrap();
        assert_eq!(order(&project), "CAB");
        // Beyond the end: last.
        move_track(&mut project, ids[2], 9).unwrap();
        assert_eq!(order(&project), "ABC");
        assert!(move_track(&mut project, ids[1], 1).is_err());
        project.add_track_in_front(TrackKind::Audio, "S");
        project.add_track_in_front(TrackKind::Video, "V");
        assert_eq!(order(&project), "VABCS");
    }
}
