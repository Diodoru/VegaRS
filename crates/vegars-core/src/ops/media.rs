//! Edits of the media pool.

use std::collections::HashSet;
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::ids::MediaId;
use crate::media::{AudioStreamInfo, MediaSource, VideoStreamInfo};
use crate::project::Project;

/// The audio stream of a new file that stands for `streams[position]` of the
/// old one: the one with the same name, else the one at the same place.
fn counterpart(streams: &[AudioStreamInfo], position: usize, new: &[AudioStreamInfo]) -> Option<usize> {
    let title = streams[position].title.as_ref();
    let named = title.and_then(|title| new.iter().find(|stream| stream.title.as_ref() == Some(title)));
    named.or_else(|| new.get(position)).map(|stream| stream.index)
}

/// Give a media another file: the entry with the id of `source` becomes
/// `source`. Every event keeps its place, its length and its effects, and
/// plays the same part of the new file.
pub fn relink_media(project: &mut Project, source: MediaSource) -> EditResult<()> {
    let id = source.id;
    let position = project.media.iter().position(|media| media.id == id).ok_or(EditError::MediaNotFound(id))?;
    let old = Arc::clone(&project.media[position]);
    if *old == source {
        return Err(EditError::NothingToDo("the media already uses this file"));
    }
    let picture = old.video.is_some() && source.video.is_some();
    let sound = !old.audio.is_empty() && !source.audio.is_empty();
    let empty = old.video.is_none() && old.audio.is_empty();
    if !(picture || sound || empty) {
        return Err(EditError::MediaKindMismatch);
    }

    // The same recording saved in another container may number its streams differently.
    let moved: Vec<(usize, usize)> = (0..old.audio.len())
        .filter_map(|position| Some((old.audio[position].index, counterpart(&old.audio, position, &source.audio)?)))
        .filter(|(before, after)| before != after)
        .collect();
    if !moved.is_empty() {
        for track in &mut project.tracks {
            // Only the tracks that change are copied.
            let new_stream = |event: &crate::event::Event| {
                let stream = event.audio_stream.filter(|_| event.media == Some(id))?;
                moved.iter().find(|(before, _)| *before == stream).map(|(_, after)| *after)
            };
            if track.events.iter().any(|event| new_stream(event).is_some()) {
                for event in &mut Arc::make_mut(track).events {
                    event.audio_stream = new_stream(event).or(event.audio_stream);
                }
            }
        }
    }
    let mut source = source;
    // Photos have no length to tell them apart.
    let same = old.duration == source.duration && (old.duration > crate::Time::ZERO || old.name == source.name);
    if let (Some(old), Some(new), true) = (old.video, &mut source.video, same) {
        // The same video in another place keeps the turn it has here: clips may
        // have been framed for it. The same goes for the shape of its pixels,
        // which are square in the projects made before it was known.
        let kept = new.turned(old.turns);
        let shaped = old.turned(0).with_pixel_shape(new.pixel_shape).turned(old.turns);
        if (kept.width, kept.height) == (old.width, old.height) {
            *new = kept;
        } else if old.pixel_shape == [1, 1] && (kept.width, kept.height) == (shaped.width, shaped.height) {
            *new = VideoStreamInfo { frame_rate: new.frame_rate, ..old };
        }
    }
    project.media[position] = Arc::new(source);
    Ok(())
}

/// Turn the pictures of a media: `turns` quarter turns clockwise from how they
/// are in its file.
pub fn turn_media(project: &mut Project, id: MediaId, turns: u8) -> EditResult<()> {
    let media = project.media.iter_mut().find(|media| media.id == id).ok_or(EditError::MediaNotFound(id))?;
    let video = media.video.ok_or(EditError::MediaKindMismatch)?;
    let turned = video.turned(turns);
    if turned == video {
        return Err(EditError::NothingToDo("the media is already turned this way"));
    }
    Arc::make_mut(media).video = Some(turned);
    Ok(())
}

/// The media no event uses.
pub fn unused_media(project: &Project) -> Vec<MediaId> {
    let used: HashSet<MediaId> = project.all_events().filter_map(|event| event.media).collect();
    project.media.iter().map(|media| media.id).filter(|id| !used.contains(id)).collect()
}

/// Take media out of the project. The files themselves are left alone. Those
/// that events use are refused: the events would have nothing to show.
pub fn remove_media(project: &mut Project, ids: &[MediaId]) -> EditResult<()> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no media to remove"));
    }
    if let Some(missing) = ids.iter().find(|id| project.media(**id).is_none()) {
        return Err(EditError::MediaNotFound(*missing));
    }
    let unused = unused_media(project);
    if let Some(used) = ids.iter().find(|id| !unused.contains(id)) {
        return Err(EditError::MediaInUse(*used));
    }
    project.media.retain(|media| !ids.contains(&media.id));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;
    use crate::time::{FrameRate, Time};
    use crate::track::TrackKind;

    fn stream(index: usize, title: Option<&str>) -> AudioStreamInfo {
        AudioStreamInfo { sample_rate: 48_000, channels: 2, index, title: title.map(str::to_owned) }
    }

    const VIDEO: Option<VideoStreamInfo> = Some(VideoStreamInfo::new(1920, 1080, FrameRate::FPS_25));

    fn file(id: MediaId, path: &str, video: Option<VideoStreamInfo>, audio: Vec<AudioStreamInfo>) -> MediaSource {
        MediaSource { id, path: path.into(), name: path.into(), duration: Time::from_secs(60), video, audio }
    }

    #[test]
    fn events_follow_their_media_to_its_new_file() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let streams = [stream(1, Some("Jeu")), stream(2, Some("Micro")), stream(3, None)];
        let media = project.add_media("D:/obs.mkv", Time::from_secs(60), VIDEO, streams);
        let other = project.add_media("D:/voix.wav", Time::from_secs(60), None, [stream(1, None)]);
        let picture = add(&mut project, video, 0.0, 10.0);
        let sounds = [0.0, 20.0, 40.0, 60.0, 80.0].map(|start| add(&mut project, audio, start, 10.0));
        project.event_mut(picture).unwrap().media = Some(media);
        for (id, (media, stream)) in
            sounds.iter().zip([(media, Some(1)), (media, Some(2)), (media, Some(3)), (media, None), (other, Some(1))])
        {
            let event = project.event_mut(*id).unwrap();
            (event.media, event.audio_stream) = (Some(media), stream);
        }
        let before = project.clone();

        // Remuxed: sound first, and the two named streams swapped.
        let new = [stream(0, Some("Micro")), stream(1, Some("Jeu")), stream(2, None)];
        relink_media(&mut project, file(media, "E:/obs.mp4", VIDEO, new.to_vec())).unwrap();

        assert_eq!(project.media(media).unwrap().path, std::path::Path::new("E:/obs.mp4"));
        let playing = sounds.map(|id| project.event(id).unwrap().audio_stream);
        assert_eq!(playing, [Some(1), Some(0), Some(2), None, Some(1)]);
        assert_eq!(span(&project, picture), span(&before, picture));
        // The video track had nothing to change: it is still shared.
        assert!(Arc::ptr_eq(&project.tracks[0], &before.tracks[0]));
    }

    #[test]
    fn only_unused_media_leave_the_project() {
        let (mut project, video) = project_with_track();
        let [used, first, second] =
            ["a.mp4", "b.mp4", "c.mp4"].map(|path| project.add_media(path, Time::from_secs(60), VIDEO, []));
        let event = add(&mut project, video, 0.0, 10.0);
        project.event_mut(event).unwrap().media = Some(used);
        assert_eq!(unused_media(&project), [first, second]);

        let before = project.clone();
        assert_eq!(remove_media(&mut project, &[first, used]), Err(EditError::MediaInUse(used)));
        assert_eq!(remove_media(&mut project, &[MediaId(999)]), Err(EditError::MediaNotFound(MediaId(999))));
        assert_eq!(project, before);

        remove_media(&mut project, &[first, second]).unwrap();
        assert_eq!(project.media.iter().map(|media| media.id).collect::<Vec<_>>(), [used]);
        assert!(unused_media(&project).is_empty());
    }

    #[test]
    fn a_media_only_takes_a_file_of_its_kind() {
        let mut project = Project::new("test");
        let sound = project.add_media("a.wav", Time::from_secs(60), None, [stream(0, None)]);
        let before = project.clone();

        let photo = file(sound, "a.png", VIDEO, vec![]);
        assert_eq!(relink_media(&mut project, photo), Err(EditError::MediaKindMismatch));
        let same = project.media(sound).unwrap().clone();
        assert!(matches!(relink_media(&mut project, same), Err(EditError::NothingToDo(_))));
        let unknown = file(MediaId(999), "b.wav", None, vec![stream(0, None)]);
        assert_eq!(relink_media(&mut project, unknown), Err(EditError::MediaNotFound(MediaId(999))));
        assert_eq!(project, before);

        // The sound of a video will do for a sound.
        relink_media(&mut project, file(sound, "a.mp4", VIDEO, vec![stream(1, None)])).unwrap();
    }

    #[test]
    fn a_media_is_turned_and_stays_so_when_it_moves() {
        use crate::media::{turned_uv, VideoStreamInfo};
        let mut project = Project::new("test");
        let video = VideoStreamInfo::new(1920, 1080, FrameRate::FPS_25);
        let id = project.add_media("a.mp4", crate::Time::from_secs(5), Some(video), []);
        let shown = |project: &Project| project.media(id).unwrap().video.map(|v| (v.width, v.height, v.turns)).unwrap();
        // An old project, whose file asks for a turn it never had.
        let mut moved = project.media(id).unwrap().clone();
        moved.path = "b.mp4".into();
        moved.video = Some(video.turned(1));
        relink_media(&mut project, moved.clone()).unwrap();
        assert_eq!(shown(&project), (1920, 1080, 0));
        turn_media(&mut project, id, 3).unwrap();
        assert_eq!(shown(&project), (1080, 1920, 3));
        assert!(turn_media(&mut project, id, 7).is_err(), "the same turn");
        turn_media(&mut project, id, 2).unwrap();
        assert_eq!(shown(&project), (1920, 1080, 2));
        // Another video comes with its own, be it of the same size.
        moved.path = "c.mp4".into();
        moved.duration = crate::Time::from_secs(6);
        relink_media(&mut project, moved).unwrap();
        assert_eq!(shown(&project), (1080, 1920, 1));

        // Clockwise: the top left corner of the file goes to the top right.
        assert_eq!(turned_uv(1, [1.0, 0.0]), [0.0, 0.0]);
        assert_eq!(turned_uv(2, [1.0, 1.0]), [0.0, 0.0]);
        assert_eq!(turned_uv(3, [0.0, 1.0]), [0.0, 0.0]);
    }

    #[test]
    fn a_media_keeps_its_shape_when_it_moves() {
        // A DV video, as older projects saw it, as it is now, and saved again
        // with square pixels.
        let flat = VideoStreamInfo::new(720, 576, FrameRate::FPS_25);
        let dv = flat.with_pixel_shape([16, 11]);
        let square = VideoStreamInfo::new(1047, 576, FrameRate::FPS_25);
        // What the project knows, the new file, and what is kept.
        let cases = [
            (flat, dv, flat),
            (flat.turned(1), dv, flat.turned(1)),
            (flat, dv.turned(1), flat),
            (dv.turned(1), dv, dv.turned(1)),
            // The same picture, from pixels of another shape.
            (dv.turned(1), square, square.turned(1)),
            (square.turned(1), dv, dv.turned(1)),
        ];
        for (known, new, kept) in cases {
            let mut project = Project::new("test");
            let id = project.add_media("D:/dv.avi", Time::from_secs(60), Some(known), []);
            relink_media(&mut project, file(id, "E:/dv.avi", Some(new), vec![])).unwrap();
            assert_eq!(project.media(id).unwrap().video, Some(kept), "{known:?} given {new:?}");
        }
    }
}
