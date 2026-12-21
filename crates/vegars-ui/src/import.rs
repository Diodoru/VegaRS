//! Bringing media files into a project: registering them in the media pool
//! and placing them on the timeline.

use std::path::{Path, PathBuf};

use egui::{Response, Sense, Ui};
use vegars_core::{ops, EditResult, EventId, EventSpec, MediaId, Project, Time, TrackId, TrackKind};
use vegars_media::MediaInfo;

/// Where an imported file goes on the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub at: Time,
    /// Track the file was dropped on, if any.
    pub track_index: Option<usize>,
}

/// Drag-and-drop payload: a media file being dragged from the explorer or
/// from the project media list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaDrag(pub PathBuf);

/// Make the widget behind `response` a drag source for the file at `path`.
pub fn drag_source(ui: &Ui, response: &Response, path: &Path) {
    let drag = ui.interact(response.rect, response.id.with("media_drag"), Sense::drag());
    if drag.drag_started() {
        egui::DragAndDrop::set_payload(ui.ctx(), MediaDrag(path.to_owned()));
    }
}

/// Length given to events of media without a duration (still images).
const STILL_LENGTH: Time = Time::from_secs(5);

/// Add the file to the media pool of the project, unless it is already there.
pub fn register_media(project: &mut Project, path: &Path, info: &MediaInfo) -> MediaId {
    match project.media.iter().find(|media| media.path == path) {
        Some(media) => media.id,
        None => project.add_media(path, info.duration, info.video, info.audio.iter().cloned()),
    }
}

/// The track of `kind` to place an event on: the one at `preferred` if it
/// has the right kind, else the first one of that kind, else a new one.
fn target_track(project: &mut Project, kind: TrackKind, preferred: Option<usize>) -> TrackId {
    let of_kind =
        |project: &Project, index: usize| project.tracks.get(index).filter(|track| track.kind == kind).map(|t| t.id);
    if let Some(id) = preferred.and_then(|index| of_kind(project, index)) {
        return id;
    }
    if let Some(track) = project.tracks.iter().find(|track| track.kind == kind) {
        return track.id;
    }
    let name = match kind {
        TrackKind::Video => "Vidéo 1",
        TrackKind::Audio => "Audio 1",
    };
    project.add_track(kind, name)
}

/// Place a media file on the timeline: a video event and an audio event,
/// grouped, for a file that has both streams. Returns the created events.
pub fn place_media(
    project: &mut Project,
    path: &Path,
    info: &MediaInfo,
    placement: Placement,
) -> EditResult<Vec<EventId>> {
    let media = register_media(project, path, info);
    let name = path.file_stem().map_or_else(|| "Média".to_owned(), |stem| stem.to_string_lossy().into_owned());
    let length = if info.duration > Time::ZERO { info.duration } else { STILL_LENGTH };
    let spec =
        EventSpec { name, media: Some(media), start: placement.at.max(Time::ZERO), length, source_offset: Time::ZERO };

    let mut created = Vec::new();
    let kinds = [(TrackKind::Video, info.video.is_some()), (TrackKind::Audio, !info.audio.is_empty())];
    for (kind, _) in kinds.into_iter().filter(|(_, present)| *present) {
        let track = target_track(project, kind, placement.track_index);
        created.push(ops::insert_event(project, track, spec.clone())?);
    }
    if created.len() > 1 {
        ops::group_events(project, &created)?;
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use vegars_core::{AudioStreamInfo, FrameRate, VideoStreamInfo};

    use super::*;

    fn info(video: bool, audio: bool) -> MediaInfo {
        MediaInfo {
            duration: Time::from_secs(12),
            video: video.then_some(VideoStreamInfo { width: 1920, height: 1080, frame_rate: FrameRate::FPS_25 }),
            audio: audio
                .then(|| AudioStreamInfo { sample_rate: 48_000, channels: 2, index: usize::from(video), title: None })
                .into_iter()
                .collect(),
            main_audio: audio.then_some(usize::from(video)),
        }
    }

    fn at(seconds: i64) -> Placement {
        Placement { at: Time::from_secs(seconds), track_index: None }
    }

    #[test]
    fn a_file_with_both_streams_becomes_a_grouped_pair() {
        let mut project = Project::new("test");
        let path = Path::new("C:/footage/interview 01.mp4");

        let created = place_media(&mut project, path, &info(true, true), at(3)).unwrap();

        assert_eq!(created.len(), 2);
        let (video, audio) = (&project.tracks[0], &project.tracks[1]);
        assert_eq!((video.kind, audio.kind), (TrackKind::Video, TrackKind::Audio));
        let (picture, sound) = (&video.events[0], &audio.events[0]);
        assert_eq!(picture.name, "interview 01");
        assert_eq!((picture.start, picture.length), (Time::from_secs(3), Time::from_secs(12)));
        assert_eq!((sound.start, sound.length), (picture.start, picture.length));
        assert!(picture.group.is_some() && picture.group == sound.group);
        assert_eq!(picture.media, sound.media);
        assert_eq!(project.media.len(), 1);
        assert_eq!(project.media[0].duration, Time::from_secs(12));
    }

    #[test]
    fn placing_the_same_file_again_reuses_its_media_entry() {
        let mut project = Project::new("test");
        let path = Path::new("music.wav");
        place_media(&mut project, path, &info(false, true), at(0)).unwrap();

        let created = place_media(&mut project, path, &info(false, true), at(20)).unwrap();

        assert_eq!(created.len(), 1);
        assert_eq!(project.media.len(), 1);
        // Audio only: no video track was created, and nothing is grouped.
        assert_eq!(project.tracks.len(), 1);
        assert_eq!(project.tracks[0].events.len(), 2);
        assert!(project.tracks[0].events.iter().all(|event| event.group.is_none()));
    }

    #[test]
    fn the_track_under_the_drop_is_used_when_its_kind_matches() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "Vidéo 1");
        let second_video = project.add_track(TrackKind::Video, "Vidéo 2");
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let dropped_on_second = Placement { at: Time::ZERO, track_index: Some(1) };

        place_media(&mut project, Path::new("clip.mp4"), &info(true, true), dropped_on_second).unwrap();

        assert_eq!(project.track(second_video).unwrap().events.len(), 1);
        assert_eq!(project.track(audio).unwrap().events.len(), 1);
        assert!(project.tracks[0].events.is_empty());
    }

    #[test]
    fn media_without_duration_get_a_default_length() {
        let mut project = Project::new("test");
        let still = MediaInfo { duration: Time::ZERO, ..info(true, false) };
        let created = place_media(&mut project, Path::new("photo.png"), &still, at(0)).unwrap();
        assert_eq!(project.event(created[0]).unwrap().length, STILL_LENGTH);
    }
}
