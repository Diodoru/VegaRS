//! Bringing media files into a project: registering them in the media pool
//! and placing them on the timeline.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::Response;
use vegars_core::{
    ops, AudioStreamInfo, EditResult, EventId, EventSpec, MediaId, Project, Time, Track, TrackId, TrackKind,
};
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

/// A part of a media file, to place on the timeline. Also the drag-and-drop
/// payload of what is dragged from the Trimmer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub path: PathBuf,
    /// Positions in the file.
    pub start: Time,
    pub end: Time,
    /// Whether to place its picture and its sound.
    pub picture: bool,
    pub sound: bool,
}

impl Part {
    /// The whole of a file.
    pub fn whole(path: &Path, info: &MediaInfo) -> Self {
        let end = if info.duration > Time::ZERO { info.duration } else { STILL_LENGTH };
        Self { path: path.to_owned(), start: Time::ZERO, end, picture: true, sound: true }
    }
}

/// Make the widget behind `response` a drag source for the file at `path`.
/// It must sense both clicks and drags: a second widget over it, for the
/// drags alone, would keep the clicks from reaching it.
pub fn drag_source(response: &Response, path: &Path) {
    debug_assert!(response.sense.senses_click() && response.sense.senses_drag());
    if response.drag_started() {
        egui::DragAndDrop::set_payload(&response.ctx, MediaDrag(path.to_owned()));
    }
}

/// Length given to events of media without a duration (still images).
const STILL_LENGTH: Time = Time::from_secs(5);

/// Add the file to the media pool of the project, unless it is already there.
pub fn register_media(project: &mut Project, path: &Path, info: &MediaInfo) -> MediaId {
    refresh_media(project, path, info);
    match project.media.iter().find(|media| media.path == path) {
        Some(media) => media.id,
        None => project.add_media(path, info.duration, info.video, info.audio.iter().cloned()),
    }
}

/// Bring what is listed for a file already in the pool in line with what the
/// file holds: projects saved by earlier versions only list one of its audio
/// streams, and too short a duration, if any, for a file that does not tell it.
/// One that was still being recorded gets longer too.
pub fn refresh_media(project: &mut Project, path: &Path, info: &MediaInfo) {
    for media in project.media.iter_mut().filter(|media| media.path == path) {
        if media.audio != info.audio {
            Arc::make_mut(media).audio = info.audio.clone();
        }
        if media.duration < info.duration {
            Arc::make_mut(media).duration = info.duration;
        }
    }
}

/// `track` if it is of the given kind.
fn of_kind(project: &Project, track: Option<TrackId>, kind: TrackKind) -> Option<TrackId> {
    track.filter(|id| project.track(*id).is_some_and(|track| track.kind == kind))
}

/// The track of `kind` to place an event on: `preferred` if it has the right
/// kind, else the main one of that kind, else a new one. The main video track is
/// the lowest: titles and overlays go above it.
fn target_track(project: &mut Project, kind: TrackKind, preferred: Option<TrackId>) -> TrackId {
    if let Some(id) = of_kind(project, preferred, kind) {
        return id;
    }
    let mut tracks = project.tracks.iter().filter(|track| track.kind == kind);
    let main = if kind == TrackKind::Video { tracks.next_back() } else { tracks.next() };
    if let Some(track) = main {
        return track.id;
    }
    let name = match kind {
        TrackKind::Video => "Vidéo 1",
        TrackKind::Audio => "Audio 1",
    };
    project.add_track(kind, name)
}

/// Name of an audio stream: the one in the file, or its number.
fn stream_name(stream: &AudioStreamInfo, position: usize) -> String {
    stream.title.clone().unwrap_or_else(|| format!("Audio {}", position + 1))
}

/// Whether a track is called "Audio" and a number, as new tracks are.
fn has_default_name(track: &Track) -> bool {
    track.name.strip_prefix("Audio ").is_some_and(|number| number.parse::<u32>().is_ok())
}

/// The tracks to place the audio streams of a file on, one each.
///
/// A single stream goes where any sound would. Several get a track of their
/// own, named after them: the one that already has that name, so that all the
/// recordings of a session line up; else an unused track, which takes the
/// name; else a new one.
fn audio_tracks(project: &mut Project, streams: &[AudioStreamInfo], preferred: Option<TrackId>) -> Vec<TrackId> {
    if streams.len() <= 1 {
        return streams.iter().map(|_| target_track(project, TrackKind::Audio, preferred)).collect();
    }
    // The track under the pointer, if any, is for the first stream.
    let mut chosen: Vec<TrackId> = of_kind(project, preferred, TrackKind::Audio).into_iter().collect();
    for (position, stream) in streams.iter().enumerate().skip(chosen.len()) {
        let name = stream_name(stream, position);
        let free = |track: &&Arc<Track>| track.kind == TrackKind::Audio && !chosen.contains(&track.id);
        let named = project.tracks.iter().filter(free).find(|track| track.name == name).map(|track| track.id);
        let unused = || {
            let unused = |track: &&Arc<Track>| track.events.is_empty() && has_default_name(track);
            project.tracks.iter().filter(free).find(unused).map(|track| track.id)
        };
        let track = named.or_else(unused).unwrap_or_else(|| project.add_track(TrackKind::Audio, name.clone()));
        if stream.title.is_some() {
            if let Ok(track) = project.track_mut(track) {
                track.name = name;
            }
        }
        chosen.push(track);
    }
    chosen
}

/// Place a whole media file on the timeline (see [`place_part`]).
pub fn place_media(
    project: &mut Project,
    path: &Path,
    info: &MediaInfo,
    placement: Placement,
) -> EditResult<Vec<EventId>> {
    place_part(project, &Part::whole(path, info), info, placement)
}

/// Place a part of a media file on the timeline: a video event if it has a
/// picture, and an audio event for each of its audio streams, all grouped.
/// Returns the created events.
pub fn place_part(
    project: &mut Project,
    part: &Part,
    info: &MediaInfo,
    placement: Placement,
) -> EditResult<Vec<EventId>> {
    let path = part.path.as_path();
    let media = register_media(project, path, info);
    let streams = if part.sound { info.audio.as_slice() } else { &[] };
    let name = path.file_stem().map_or_else(|| "Média".to_owned(), |stem| stem.to_string_lossy().into_owned());
    let length = part.end - part.start;
    let start = placement.at.max(Time::ZERO);
    let spec = |name: String| EventSpec { name, media: Some(media), start, length, source_offset: part.start };

    // Adding tracks changes their positions: remember the track itself.
    let preferred = placement.track_index.and_then(|index| project.tracks.get(index)).map(|track| track.id);
    let mut events = Vec::new();
    if part.picture && info.video.is_some() {
        events.push((target_track(project, TrackKind::Video, preferred), spec(name.clone())));
    }
    let pictures = events.len();
    for (position, track) in audio_tracks(project, streams, preferred).into_iter().enumerate() {
        let stream = &streams[position];
        let several = streams.len() > 1;
        events.push((
            track,
            spec(if several { format!("{name} – {}", stream_name(stream, position)) } else { name.clone() }),
        ));
    }

    let created = ops::insert_events(project, events)?;
    for (id, stream) in created[pictures..].iter().zip(streams) {
        project.event_mut(*id)?.audio_stream = Some(stream.index);
    }
    if created.len() > 1 {
        ops::group_events(project, &created)?;
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use vegars_core::{FrameRate, RippleScope, VideoStreamInfo};

    use super::*;

    fn info(video: bool, audio: bool) -> MediaInfo {
        MediaInfo {
            duration: Time::from_secs(12),
            video: video.then_some(VideoStreamInfo::new(1920, 1080, FrameRate::FPS_25)),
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

    /// A recording with a picture and an audio stream per title, as OBS makes them.
    fn recording(titles: &[Option<&str>]) -> MediaInfo {
        let stream = |(position, title): (usize, &Option<&str>)| AudioStreamInfo {
            sample_rate: 48_000,
            channels: 2,
            index: position + 1,
            title: title.map(str::to_owned),
        };
        MediaInfo { audio: titles.iter().enumerate().map(stream).collect(), main_audio: Some(1), ..info(true, false) }
    }

    /// Name and number of events of each audio track.
    fn audio_layout(project: &Project) -> Vec<(&str, usize)> {
        let audio = project.tracks.iter().filter(|track| track.kind == TrackKind::Audio);
        audio.map(|track| (track.name.as_str(), track.events.len())).collect()
    }

    #[test]
    fn every_audio_stream_gets_a_track_named_after_it() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "Vidéo 1");
        project.add_track(TrackKind::Audio, "Audio 1");
        let session = recording(&[Some("Jeu"), Some("Micro"), None]);

        let created = place_media(&mut project, Path::new("partie 1.mkv"), &session, at(2)).unwrap();

        // The unused default track is taken over, the others are created.
        assert_eq!(audio_layout(&project), [("Jeu", 1), ("Micro", 1), ("Audio 3", 1)]);
        let sounds: Vec<_> = created[1..].iter().map(|id| project.event(*id).unwrap()).collect();
        assert_eq!(sounds.iter().map(|event| event.audio_stream).collect::<Vec<_>>(), [Some(1), Some(2), Some(3)]);
        assert_eq!(sounds[1].name, "partie 1 – Micro");
        let picture = project.event(created[0]).unwrap();
        assert_eq!((picture.name.as_str(), picture.audio_stream), ("partie 1", None));
        assert!(picture.group.is_some() && sounds.iter().all(|event| event.group == picture.group));
        assert!(sounds.iter().all(|event| (event.start, event.media) == (picture.start, picture.media)));
        // One file, one entry in the media pool.
        assert_eq!((project.media.len(), project.media[0].audio.len()), (1, 3));

        // The next recording of the session lines up on the same tracks.
        place_media(&mut project, Path::new("partie 2.mkv"), &session, at(20)).unwrap();
        assert_eq!(audio_layout(&project), [("Jeu", 2), ("Micro", 2), ("Audio 3", 2)]);
    }

    #[test]
    fn untitled_streams_are_numbered_and_used_tracks_keep_their_name() {
        let mut project = Project::new("test");
        place_media(&mut project, Path::new("musique.wav"), &info(false, true), at(0)).unwrap();
        // "Audio 1" is in use: it is shared by the stream of that name, never renamed.
        place_media(&mut project, Path::new("a.mkv"), &recording(&[None, None]), at(20)).unwrap();
        assert_eq!(audio_layout(&project), [("Audio 1", 2), ("Audio 2", 1)]);
        place_media(&mut project, Path::new("b.mkv"), &recording(&[Some("Jeu"), None]), at(40)).unwrap();
        assert_eq!(audio_layout(&project), [("Audio 1", 2), ("Audio 2", 2), ("Jeu", 1)]);
    }

    #[test]
    fn dropped_on_an_audio_track_the_first_stream_goes_there() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Audio, "Ambiance");
        project.add_track(TrackKind::Audio, "Voix");
        let dropped = Placement { at: Time::ZERO, track_index: Some(1) };
        place_media(&mut project, Path::new("a.mkv"), &recording(&[None, Some("Micro")]), dropped).unwrap();
        assert_eq!(audio_layout(&project), [("Ambiance", 0), ("Voix", 1), ("Micro", 1)]);
    }

    #[test]
    fn a_recording_dropped_with_ripple_stays_in_sync() {
        let mut project = Project::new("test");
        let session = recording(&[Some("Jeu"), Some("Micro")]);
        let first = place_media(&mut project, Path::new("1.mkv"), &session, at(0)).unwrap();
        (project.auto_ripple, project.ripple_scope) = (true, RippleScope::AllTracks);

        let second = place_media(&mut project, Path::new("2.mkv"), &session, at(0)).unwrap();

        let starts = |ids: &[EventId]| ids.iter().map(|id| project.event(*id).unwrap().start).collect::<Vec<_>>();
        assert_eq!(starts(&second), [Time::ZERO; 3]);
        assert_eq!(starts(&first), [Time::from_secs(12); 3]);
    }

    #[test]
    fn the_streams_of_a_known_file_are_brought_up_to_date() {
        // As opened from a project of an earlier version: a single stream.
        let mut project = Project::new("test");
        let path = Path::new("obs.mkv");
        let old = AudioStreamInfo { sample_rate: 48_000, channels: 2, ..Default::default() };
        project.add_media(path, Time::from_secs(12), None, Some(old));

        refresh_media(&mut project, path, &recording(&[Some("Jeu"), Some("Micro")]));

        assert_eq!(project.media[0].audio.len(), 2);
        assert_eq!(project.media[0].audio[1].title.as_deref(), Some("Micro"));
    }

    #[test]
    fn a_recording_longer_than_was_known_gets_its_duration() {
        // Once taken for a still, wrongly guessed, or not over when it was imported.
        for known in [0, 8] {
            let mut project = Project::new("test");
            let path = Path::new("crashed.mkv");
            project.add_media(path, Time::from_secs(known), None, None);
            refresh_media(&mut project, path, &info(true, true));
            assert_eq!(project.media[0].duration, Time::from_secs(12));
        }
    }

    #[test]
    fn media_without_duration_get_a_default_length() {
        let mut project = Project::new("test");
        let still = MediaInfo { duration: Time::ZERO, ..info(true, false) };
        let created = place_media(&mut project, Path::new("photo.png"), &still, at(0)).unwrap();
        assert_eq!(project.event(created[0]).unwrap().length, STILL_LENGTH);
    }

    #[test]
    fn footage_goes_under_the_tracks_added_for_titles() {
        let mut project = Project::new("test");
        let main = project.add_track(TrackKind::Video, "Vidéo 1");
        project.add_track_in_front(TrackKind::Video, "Titres");
        let anywhere = Placement { at: Time::ZERO, track_index: None };
        place_media(&mut project, Path::new("clip.mp4"), &info(true, false), anywhere).unwrap();
        assert_eq!(project.track(main).unwrap().events.len(), 1);
    }
}
