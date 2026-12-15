//! Events that are not backed by a media file: adjustment events and
//! generated media (solid colour, text), plus the per-event video effects.

use crate::error::{EditError, EditResult};
use crate::event::{EventContent, EventSpec};
use crate::fx::VideoFx;
use crate::ids::{EventId, TrackId};
use crate::ops::edit::for_each_event;
use crate::ops::ripple::insert_event;
use crate::project::Project;
use crate::time::Time;
use crate::track::TrackKind;
use crate::transform::Transform2D;

/// Insert an adjustment event or a generated media event on a video track.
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
    let id = insert_event(project, track, spec)?;
    project.event_mut(id)?.content = content;
    Ok(id)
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

/// Set the video effects of the given events.
pub fn set_event_fx(project: &mut Project, ids: &[EventId], fx: VideoFx) -> EditResult<()> {
    let fx = fx.clamped();
    for_each_event(project, ids, |event| event.fx = fx)
}

/// Set the pan/crop of the given events.
pub fn set_event_transform(project: &mut Project, ids: &[EventId], transform: Transform2D) -> EditResult<()> {
    let transform = transform.clamped();
    for_each_event(project, ids, |event| event.transform = transform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;

    fn solid() -> EventContent {
        EventContent::SolidColor { color: [200, 30, 30, 255] }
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
    fn fx_are_stored_clamped() {
        let (mut project, video) = project_with_track();
        let id = add(&mut project, video, 0.0, 5.0);
        assert!(project.event(id).unwrap().fx.is_neutral());

        set_event_fx(&mut project, &[id], VideoFx { exposure: 10.0, saturation: 0.5, ..Default::default() }).unwrap();

        let fx = project.event(id).unwrap().fx;
        assert_eq!((fx.exposure, fx.saturation), (3.0, 0.5));
    }
}
