//! Events that are not backed by a media file: adjustment events and
//! generated media (solid colour, text), plus the per-event video effects.

use crate::error::{EditError, EditResult};
use crate::event::{EventContent, EventSpec};
use crate::fx::{FxKey, VideoFx};
use crate::ids::{EventId, TrackId};
use crate::keyframe;
use crate::ops::edit::for_each_event;
use crate::project::Project;
use crate::time::Time;
use crate::track::TrackKind;
use crate::transform::{Transform2D, TransformKey};

/// Insert an adjustment event or a generated media event on a video track.
/// Nothing else moves, even with auto-ripple on: it goes with the picture that
/// is there already.
pub fn insert_generated(
    project: &mut Project,
    track: TrackId,
    name: &str,
    start: Time,
    length: Time,
    content: EventContent,
) -> EditResult<EventId> {
    if content == EventContent::Media {
        return Err(EditError::NothingToDo("not a generated content"));
    }
    let kind = project.track(track).ok_or(EditError::TrackNotFound(track))?.kind;
    if kind != TrackKind::Video {
        return Err(EditError::TrackKindMismatch);
    }
    let spec = EventSpec { name: name.to_owned(), media: None, start, length, source_offset: Time::ZERO };
    let id = project.add_event(track, spec)?;
    project.event_mut(id)?.content = content;
    Ok(id)
}

/// Insert a generated event over the picture: on the nearest video track above
/// all that shows meanwhile, or on a new one called `new_track`.
pub fn insert_over_picture(
    project: &mut Project,
    new_track: &str,
    name: &str,
    start: Time,
    length: Time,
    content: EventContent,
) -> EditResult<EventId> {
    let start = start.max(Time::ZERO);
    let videos: Vec<(TrackId, bool)> = project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .map(|track| (track.id, track.is_free(start, start + length)))
        .collect();
    let above = videos.iter().take_while(|(_, free)| *free);
    let track = match above.last() {
        // An empty timeline: the lowest track is for the footage to come.
        Some(_) if videos.iter().all(|(_, free)| *free) => videos[0].0,
        Some((track, _)) => *track,
        None => project.add_track_in_front(TrackKind::Video, new_track),
    };
    insert_generated(project, track, name, start, length, content)
}

/// Change the properties of a generated event (colour, text...).
pub fn set_event_content(project: &mut Project, id: EventId, content: EventContent) -> EditResult<()> {
    let event = project.event_mut(id)?;
    if std::mem::discriminant(&event.content) != std::mem::discriminant(&content) {
        return Err(EditError::NothingToDo("an event cannot change kind"));
    }
    event.content = content;
    Ok(())
}

/// Set the video effects of the given events. Those animated by keyframes keep
/// following them.
pub fn set_event_fx(project: &mut Project, ids: &[EventId], fx: VideoFx) -> EditResult<()> {
    let fx = fx.clamped();
    for_each_event(project, ids, |event| event.fx = fx)
}

/// Add an effect keyframe, or replace the one at the same time. The time is
/// kept inside the event.
pub fn set_fx_key(project: &mut Project, id: EventId, key: FxKey) -> EditResult<()> {
    let event = project.event_mut(id)?;
    let key = FxKey { time: key.time.clamp(Time::ZERO, event.length), fx: key.fx.clamped(), ..key };
    keyframe::insert(&mut event.fx_keys, key);
    Ok(())
}

/// Remove an effect keyframe. Removing the last one leaves the event with the
/// fixed effects that keyframe held.
pub fn remove_fx_key(project: &mut Project, id: EventId, index: usize) -> EditResult<()> {
    let event = project.event_mut(id)?;
    if index >= event.fx_keys.len() {
        return Err(EditError::NothingToDo("no such keyframe"));
    }
    let removed = event.fx_keys.remove(index);
    if event.fx_keys.is_empty() {
        event.fx = removed.fx;
    }
    Ok(())
}

/// Set the pan/crop of the given events.
pub fn set_event_transform(project: &mut Project, ids: &[EventId], transform: Transform2D) -> EditResult<()> {
    let transform = transform.clamped();
    for_each_event(project, ids, |event| event.transform = transform)
}

/// Add a pan/crop keyframe, or replace the one at the same time. The time is
/// kept inside the event.
pub fn set_transform_key(project: &mut Project, id: EventId, key: TransformKey) -> EditResult<()> {
    let event = project.event_mut(id)?;
    let key =
        TransformKey { time: key.time.clamp(Time::ZERO, event.length), transform: key.transform.clamped(), ..key };
    keyframe::insert(&mut event.transform_keys, key);
    Ok(())
}

/// Remove a pan/crop keyframe. Removing the last one leaves the event with
/// the fixed transform that keyframe held.
pub fn remove_transform_key(project: &mut Project, id: EventId, index: usize) -> EditResult<()> {
    let event = project.event_mut(id)?;
    if index >= event.transform_keys.len() {
        return Err(EditError::NothingToDo("no such keyframe"));
    }
    let removed = event.transform_keys.remove(index);
    if event.transform_keys.is_empty() {
        event.transform = removed.transform;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;

    fn solid() -> EventContent {
        EventContent::SolidColor { color: [200, 30, 30, 255] }
    }

    #[test]
    fn effects_follow_their_keyframes() {
        use crate::keyframe::Interpolation;
        let (mut project, track) = project_with_track();
        let id = add(&mut project, track, 10.0, 8.0);
        let key = |time, exposure, interpolation| FxKey {
            time: secs(time),
            fx: VideoFx { exposure, ..Default::default() },
            interpolation,
        };
        set_fx_key(&mut project, id, key(4.0, 2.0, Interpolation::Hold)).unwrap();
        set_fx_key(&mut project, id, key(0.0, 0.0, Interpolation::Linear)).unwrap();
        // Outside of the event and of the ranges: brought back.
        set_fx_key(&mut project, id, key(99.0, 9.0, Interpolation::Linear)).unwrap();
        let exposure = |project: &Project, id, time| project.event(id).unwrap().fx_at(secs(time)).exposure;
        for (time, expected) in [(10.0, 0.0), (12.0, 1.0), (14.0, 2.0), (17.9, 2.0), (18.0, 3.0)] {
            assert_eq!(exposure(&project, id, time), expected, "at {time}");
        }
        // Cut in two, both parts keep changing as they did.
        let right = crate::ops::split_event(&mut project, id, secs(13.0)).unwrap();
        assert_eq!((exposure(&project, id, 12.0), exposure(&project, right, 13.5)), (1.0, 1.75));

        for _ in 0..3 {
            remove_fx_key(&mut project, id, 0).unwrap();
        }
        assert_eq!((project.event(id).unwrap().fx.exposure, exposure(&project, id, 12.0)), (3.0, 3.0));
        assert!(remove_fx_key(&mut project, id, 0).is_err());
    }

    #[test]
    fn generated_events_go_on_video_tracks_only() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");

        let id = insert_generated(&mut project, video, "Rouge", secs(2.0), secs(5.0), solid()).unwrap();

        let event = project.event(id).unwrap();
        assert_eq!((event.content.clone(), event.name.as_str()), (solid(), "Rouge"));
        assert_eq!(span(&project, id), (2.0, 7.0));
        assert_eq!(
            insert_generated(&mut project, audio, "x", secs(0.0), secs(1.0), EventContent::Adjustment),
            Err(EditError::TrackKindMismatch)
        );
        assert!(matches!(
            insert_generated(&mut project, video, "x", secs(0.0), secs(1.0), EventContent::Media),
            Err(EditError::NothingToDo(_))
        ));
    }

    #[test]
    fn content_properties_can_change_but_not_the_kind() {
        let (mut project, video) = project_with_track();
        let id = insert_generated(&mut project, video, "Rouge", secs(0.0), secs(5.0), solid()).unwrap();

        let blue = EventContent::SolidColor { color: [0, 0, 255, 255] };
        set_event_content(&mut project, id, blue.clone()).unwrap();
        assert_eq!(project.event(id).unwrap().content, blue);
        assert!(matches!(
            set_event_content(&mut project, id, EventContent::Adjustment),
            Err(EditError::NothingToDo(_))
        ));
    }

    #[test]
    fn transforms_are_stored_clamped() {
        let (mut project, video) = project_with_track();
        let id = add(&mut project, video, 0.0, 5.0);
        assert!(project.event(id).unwrap().transform.is_identity());

        let wanted = Transform2D { position: [0.25, 0.0], scale: [50.0, 2.0], rotation: 45.0 };
        set_event_transform(&mut project, &[id], wanted).unwrap();

        assert_eq!(project.event(id).unwrap().transform, Transform2D { scale: [10.0, 2.0], ..wanted });
    }

    #[test]
    fn keyframes_animate_the_pan_crop_and_follow_edits() {
        use crate::keyframe::Interpolation;
        use crate::ops::{split_event, stretch_event_end, trim_event_start};
        let (mut project, video) = project_with_track();
        let id = add(&mut project, video, 10.0, 10.0);
        let key = |at: f64, x: f32| TransformKey {
            time: secs(at),
            transform: Transform2D { position: [x, 0.0], ..Default::default() },
            interpolation: Interpolation::Linear,
        };
        set_transform_key(&mut project, id, key(0.0, 0.0)).unwrap();
        set_transform_key(&mut project, id, key(10.0, 1.0)).unwrap();
        // Out of range: brought back inside the event and the parameter ranges.
        set_transform_key(&mut project, id, key(99.0, 7.0)).unwrap();
        assert_eq!(project.event(id).unwrap().transform_keys.len(), 2);
        assert_eq!(project.event(id).unwrap().transform_keys[1].transform.position[0], 2.0);
        set_transform_key(&mut project, id, key(10.0, 1.0)).unwrap();
        let x = |project: &Project, id, at: f64| project.event(id).unwrap().transform_at(secs(at)).position[0];
        assert_eq!(x(&project, id, 15.0), 0.5);

        // The motion stays where it was on the timeline through trims and splits.
        trim_event_start(&mut project, id, secs(12.0)).unwrap();
        assert_eq!(x(&project, id, 15.0), 0.5);
        let right = split_event(&mut project, id, secs(16.0)).unwrap();
        assert_eq!(x(&project, id, 15.0), 0.5);
        assert!((x(&project, right, 18.0) - 0.8).abs() < 1e-6);
        // Stretched to half its length, the right part moves twice as fast.
        stretch_event_end(&mut project, right, secs(18.0)).unwrap();
        assert!((x(&project, right, 17.0) - 0.8).abs() < 1e-6);
    }

    #[test]
    fn removing_the_last_keyframe_keeps_its_transform() {
        let (mut project, video) = project_with_track();
        let id = add(&mut project, video, 0.0, 5.0);
        let transform = Transform2D { rotation: 30.0, ..Default::default() };
        let key = TransformKey { time: secs(1.0), transform, interpolation: Default::default() };
        set_transform_key(&mut project, id, key).unwrap();

        remove_transform_key(&mut project, id, 0).unwrap();

        let event = project.event(id).unwrap();
        assert!(event.transform_keys.is_empty());
        assert_eq!(event.transform_at(secs(3.0)), transform);
        assert!(matches!(remove_transform_key(&mut project, id, 0), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn fx_are_stored_clamped() {
        let (mut project, video) = project_with_track();
        let id = add(&mut project, video, 0.0, 5.0);
        assert!(project.event(id).unwrap().fx.is_neutral());

        set_event_fx(&mut project, &[id], VideoFx { exposure: 10.0, saturation: 0.5, ..Default::default() }).unwrap();

        let fx = project.event(id).unwrap().fx;
        assert_eq!((fx.exposure, fx.saturation), (3.0, 0.5));
    }

    #[test]
    fn a_title_goes_over_all_that_shows_meanwhile() {
        let (mut project, footage) = project_with_track();
        project.auto_ripple = true;
        project.ripple_scope = crate::RippleScope::AllTracks;
        add(&mut project, footage, 0.0, 20.0);
        let after = add(&mut project, footage, 20.0, 5.0);
        let mut title = |start: f64| {
            let content = EventContent::default_text();
            insert_over_picture(&mut project, "Titres", "Titre", secs(start), secs(5.0), content).unwrap()
        };
        let ids = [title(2.0), title(10.0), title(4.0)];
        // The first two share a new track; the third overlaps the first.
        let track = |id| project.find_event(id).unwrap().0;
        assert_eq!(ids.map(|id| project.track_index(track(id).id).unwrap()), [1, 1, 0]);
        assert_eq!((project.tracks.len(), track(ids[0]).name.as_str()), (3, "Titres"));
        assert_eq!([ids[0], after].map(|id| span(&project, id)), [(2.0, 7.0), (20.0, 25.0)]);
        // The same on a track that was chosen.
        let titles = project.tracks[1].id;
        insert_generated(&mut project, titles, "Titre", secs(16.0), secs(2.0), solid()).unwrap();
        assert_eq!([ids[0], after].map(|id| span(&project, id)), [(2.0, 7.0), (20.0, 25.0)]);
    }
}
