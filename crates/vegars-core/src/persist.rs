//! Project files (`.vrs`): a versioned JSON envelope around the project.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::event::Event;
use crate::files::{follow, way_to};
use crate::project::{Project, ProjectSettings};
use crate::time::Time;

/// File extension of VegaRS projects, without the dot.
pub const PROJECT_EXTENSION: &str = "vrs";

const FORMAT: &str = "vegars-project";
/// Version 2 lists every audio stream of a media, where version 1 had one at
/// most. Version 3 came with track automation, audio effects, transitions and
/// blend modes: an earlier VegaRS would open such a project and lose them
/// without a word. Version 4 has velocity envelopes, for the same reason.
/// Version 5 has effect keyframes, more curves, keying, masks and LUTs.
/// Version 6 has turned videos, whose size would be wrong without the turn.
/// Version 7 has events that are muted, or play one channel of their sound.
const VERSION: u32 = 7;

#[derive(Debug, Error)]
pub enum PersistError {
    #[error("cannot access the project file: {0}")]
    Io(#[from] io::Error),
    #[error("the project file is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not a VegaRS project file (format \"{0}\")")]
    UnknownFormat(String),
    #[error("the project file is damaged: {0}")]
    Damaged(&'static str),
    #[error("the project was saved by a newer version of VegaRS (file version {0})")]
    UnsupportedVersion(u32),
}

#[derive(Serialize)]
struct FileRef<'a> {
    format: &'a str,
    version: u32,
    project: &'a Project,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ways: Vec<Way>,
}

/// Where a file of the project is from the project file, for when both have
/// been moved together. Earlier versions do without it.
#[derive(Serialize, Deserialize)]
struct Way {
    /// As it is called in the project.
    file: PathBuf,
    way: String,
    /// Its size when the project was saved: cameras give the same names again
    /// and again, and another file must not take its place.
    size: u64,
}

/// Read first without the payload, so that format and version problems are
/// reported as such rather than as obscure field errors.
#[derive(Deserialize)]
struct Header {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
struct File {
    project: Project,
    #[serde(default)]
    ways: Vec<Way>,
}

pub fn to_json(project: &Project) -> Result<String, PersistError> {
    write_json(project, Vec::new())
}

fn write_json(project: &Project, ways: Vec<Way>) -> Result<String, PersistError> {
    let file = FileRef { format: FORMAT, version: VERSION, project, ways };
    Ok(serde_json::to_string_pretty(&file)?)
}

pub fn from_json(json: &str) -> Result<Project, PersistError> {
    Ok(read_json(json)?.project)
}

fn read_json(json: &str) -> Result<File, PersistError> {
    let header: Header = serde_json::from_str(json)?;
    if header.format != FORMAT {
        return Err(PersistError::UnknownFormat(header.format));
    }
    if header.version > VERSION {
        return Err(PersistError::UnsupportedVersion(header.version));
    }
    let mut file: File = serde_json::from_str(json)?;
    check(&file.project)?;
    // Both fades of an event have to fit in it: the edits rely on that.
    for track in &mut file.project.tracks {
        Arc::make_mut(track).events.iter_mut().for_each(Event::clamp_fades);
    }
    Ok(file)
}

/// Refuse what no edit can lead to, and nothing could be done with.
fn check(project: &Project) -> Result<(), PersistError> {
    let ProjectSettings { width, height, frame_rate, .. } = project.settings;
    if width == 0 || height == 0 || frame_rate.num == 0 || frame_rate.den == 0 {
        return Err(PersistError::Damaged("the size or the frame rate of the project"));
    }
    if project.all_events().any(|event| event.length <= Time::ZERO || !event.rate.is_finite() || event.rate <= 0.0) {
        return Err(PersistError::Damaged("the length or the speed of an event"));
    }
    Ok(())
}

/// Save a project.
pub fn save(project: &Project, path: impl AsRef<Path>) -> Result<(), PersistError> {
    let path = path.as_ref();
    let folder = std::path::absolute(path)?.parent().map(Path::to_owned).unwrap_or_default();
    // Of a file that is not there now, on a drive left at home, only what was
    // known the last time is.
    let mut before: Option<Vec<Way>> = None;
    let mut known_before = |file: &Path, way: &str| {
        let ways = before.get_or_insert_with(|| read_file(path).map(|file| file.ways).unwrap_or_default());
        // The project may have moved without it since.
        let known = ways.iter().find(|known| known.file == file).or(ways.iter().find(|known| known.way == way))?;
        Some((known.way.clone(), known.size))
    };
    let way = |file: &Path| {
        let way = way_to(&folder, file);
        let (way, size) = match size_of(file) {
            Some(size) => (way?, size),
            None => known_before(file, way.as_deref().unwrap_or_default())?,
        };
        Some(Way { file: file.to_owned(), way, size })
    };
    let ways = project.files().into_iter().filter_map(way).collect();
    write_durably(path, &write_json(project, ways)?)?;
    Ok(())
}

fn size_of(file: &Path) -> Option<u64> {
    fs::metadata(file).ok().filter(fs::Metadata::is_file).map(|metadata| metadata.len())
}

/// Write `contents` next to `path`, wait for the disk to have them, then take
/// the place of `path`: neither a crash, a full disk nor a power cut can leave
/// a truncated file there.
pub fn write_durably(path: &Path, contents: &str) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let write = || {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    };
    let written = write().and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Read what is in a project file. The names of the sounds of a media may have been
/// written as they are in it, in an old encoding: nothing else is lost with them.
fn read_file(path: &Path) -> Result<File, PersistError> {
    read_json(&String::from_utf8_lossy(&fs::read(path)?))
}

/// Read a project. Files that are no longer where they were are looked for from
/// the project file; those below its folder are taken there first, for a copy of
/// the whole folder to use its own. Only a file of the same size will do.
pub fn load(path: impl AsRef<Path>) -> Result<Project, PersistError> {
    let path = path.as_ref();
    let File { mut project, ways } = read_file(path)?;
    let folder = std::path::absolute(path)?.parent().map(Path::to_owned).unwrap_or_default();
    project.move_files(|file| {
        let Way { way, size, .. } = ways.iter().find(|way| way.file == file)?;
        let found = follow(&folder, way);
        let wanted = !way.starts_with("..") || !file.exists();
        (wanted && found != file && size_of(&found) == Some(*size)).then_some(found)
    });
    Ok(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{EnvelopeKind, EnvelopePoint};
    use crate::fade::FadeCurve;
    use crate::media::{AudioSource, AudioStreamInfo, VideoStreamInfo};
    use crate::ops;
    use crate::project::testutil::*;
    use crate::time::FrameRate;
    use crate::track::TrackKind;

    fn rich_project() -> Project {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media(
            "C:/footage/take 01.mp4",
            secs(60.0),
            Some(VideoStreamInfo::new(1920, 1080, FrameRate::NTSC_29_97)),
            [
                AudioStreamInfo { sample_rate: 48_000, channels: 2, index: 1, title: Some("Jeu".into()) },
                AudioStreamInfo { sample_rate: 44_100, channels: 1, index: 2, title: None },
            ],
        );
        let v = add(&mut project, video, 0.0, 10.0);
        let a = add(&mut project, audio, 0.0, 10.0);
        add(&mut project, video, 8.0, 10.0);
        project.event_mut(v).unwrap().media = Some(media);
        project.event_mut(a).unwrap().media = Some(media);
        project.event_mut(a).unwrap().audio_stream = Some(2);
        project.event_mut(a).unwrap().channels = crate::Channels::Right;
        project.event_mut(a).unwrap().muted = true;
        project.event_mut(v).unwrap().fade_out.curve = FadeCurve::Smooth;
        ops::group_events(&mut project, &[v, a]).unwrap();
        ops::stretch_event_end(&mut project, a, secs(7.5)).unwrap();
        ops::add_marker(&mut project, secs(2.0), "intro").unwrap();
        ops::add_region(&mut project, secs(2.0), secs(6.0), "verse").unwrap();
        project.track_mut(audio).unwrap().envelope_mut(EnvelopeKind::Volume).set_point(EnvelopePoint {
            time: secs(1.0),
            value: 0.7,
            curve: FadeCurve::Fast,
        });
        let bezier = crate::Interpolation::Bezier([0.1, -0.5, 0.7, 1.2]);
        let fx = crate::VideoFx { exposure: 1.0, ..Default::default() };
        ops::set_fx_key(&mut project, v, crate::FxKey { time: secs(1.0), fx, interpolation: bezier }).unwrap();
        project.auto_ripple = true;
        project
    }

    #[test]
    fn json_round_trip_is_lossless() {
        let project = rich_project();
        let json = to_json(&project).unwrap();
        assert_eq!(from_json(&json).unwrap(), project);
    }

    #[test]
    fn projects_of_version_1_still_load() {
        // Written by VegaRS before media could have several audio streams.
        let project = from_json(include_str!("../tests/fixtures/version-1.vrs")).unwrap();

        let media = &project.media[0];
        assert_eq!(media.audio, vec![AudioStreamInfo { sample_rate: 48_000, channels: 2, ..Default::default() }]);
        // Its sound keeps playing the main stream of the file.
        let sound = &project.tracks[1].events[0];
        assert_eq!(sound.audio_source(), Some(AudioSource::main(media.id)));
        assert_eq!(project.all_events().count(), 3);
        assert!(project.all_events().all(|event| !event.muted && event.channels == crate::Channels::Both));
        // Nothing new is applied to its sound.
        assert!(!project.master.limiter.enabled && Project::new("new").master.limiter.enabled);

        // Media that had no sound were written with a null.
        let json = include_str!("../tests/fixtures/version-1.vrs");
        let from = json.find("\"audio\": {").unwrap();
        let to = from + json[from..].find('}').unwrap() + 1;
        let silent = format!("{}\"audio\": null{}", &json[..from], &json[to..]);
        assert!(from_json(&silent).unwrap().media[0].audio.is_empty());
    }

    #[test]
    fn values_that_make_no_sense_are_refused() {
        let json = serde_json::to_value(
            serde_json::from_str::<serde_json::Value>(&to_json(&rich_project()).unwrap()).unwrap(),
        );
        let json = json.unwrap();
        assert!(from_json(&json.to_string()).is_ok());
        for (place, value) in [
            ("/project/settings/frame_rate/num", 0.into()),
            ("/project/settings/width", 0.into()),
            ("/project/tracks/0/events/0/length", (-5).into()),
            ("/project/tracks/0/events/0/rate", serde_json::json!(0.0)),
        ] {
            let mut damaged = json.clone();
            *damaged.pointer_mut(place).unwrap() = value;
            assert!(matches!(from_json(&damaged.to_string()), Err(PersistError::Damaged(_))), "{place}");
        }
    }

    #[test]
    fn a_fade_longer_than_its_event_is_brought_back_inside() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 4.0);
        project.event_mut(event).unwrap().fade_in.length = secs(5.0);
        let mut loaded = from_json(&to_json(&project).unwrap()).unwrap();
        assert_eq!(loaded.event(event).unwrap().fade_in.length, secs(4.0));
        ops::set_fade_out(&mut loaded, event, secs(1.0)).unwrap();
        assert_eq!(loaded.event(event).unwrap().fade_out.length, Time::ZERO);
    }

    #[test]
    fn ids_keep_growing_after_a_reload() {
        let project = rich_project();
        let known: Vec<_> = project.all_events().map(|e| e.id).collect();
        let mut reloaded = from_json(&to_json(&project).unwrap()).unwrap();
        let track = reloaded.tracks[0].id;

        let fresh = add(&mut reloaded, track, 100.0, 1.0);

        assert!(!known.contains(&fresh));
    }

    #[test]
    fn file_round_trip() {
        let project = rich_project();
        let path = std::env::temp_dir().join(format!("vegars-persist-test-{}.{PROJECT_EXTENSION}", std::process::id()));

        save(&project, &path).unwrap();
        let loaded = load(&path);
        fs::remove_file(&path).unwrap();

        assert_eq!(loaded.unwrap(), project);
    }

    #[test]
    fn a_name_in_an_old_encoding_does_not_lock_the_project() {
        let path = std::env::temp_dir().join(format!("vegars-persist-encoding-{}.vrs", std::process::id()));
        save(&rich_project(), &path).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let name = bytes.windows(3).position(|bytes| bytes == b"Jeu").unwrap();
        // An "é" of the first Macs.
        bytes[name + 1] = 0x8E;
        fs::write(&path, bytes).unwrap();

        let loaded = load(&path);
        fs::remove_file(&path).unwrap();

        let loaded = loaded.unwrap();
        assert_eq!(loaded.media[0].audio[0].title.as_deref(), Some("J\u{FFFD}u"));
        assert_eq!(loaded.tracks, rich_project().tracks);
    }

    #[test]
    fn a_save_that_fails_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("vegars-persist-taken-{}", std::process::id()));
        // A folder in the way: it cannot be replaced.
        let path = folder.join("film.vrs");
        fs::create_dir_all(path.join("inside")).unwrap();
        assert!(matches!(save(&rich_project(), &path), Err(PersistError::Io(_))));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn foreign_and_future_files_are_rejected() {
        assert!(matches!(
            from_json(r#"{"format":"something-else","version":1,"project":{}}"#),
            Err(PersistError::UnknownFormat(format)) if format == "something-else"
        ));
        assert!(matches!(
            from_json(r#"{"format":"vegars-project","version":99,"project":{}}"#),
            Err(PersistError::UnsupportedVersion(99))
        ));
        assert!(matches!(from_json("not json"), Err(PersistError::Json(_))));
        assert!(matches!(load("Z:/does/not/exist.vrs"), Err(PersistError::Io(_))));
    }

    #[test]
    fn a_project_moved_with_its_files_finds_them() {
        let root = std::env::temp_dir().join(format!("vegars-persist-moved-{}", std::process::id()));
        let (old, new) = (root.join("avant"), root.join("apres"));
        fs::create_dir_all(old.join("projet/medias")).unwrap();
        for file in ["projet/medias/a.mp4", "b.mp4"] {
            fs::write(old.join(file), "x").unwrap();
        }
        let mut project = Project::new("film");
        for file in ["projet/medias/a.mp4", "b.mp4", "projet/perdu.mp4"] {
            project.add_media(old.join(file), secs(1.0), None, None);
        }
        save(&project, old.join("projet/film.vrs")).unwrap();
        // In place, nothing changes.
        assert_eq!(load(old.join("projet/film.vrs")).unwrap(), project);

        // A copy of the project folder uses its own media, and those that were
        // not copied where they still are.
        fs::create_dir_all(new.join("projet/medias")).unwrap();
        for file in ["projet/medias/a.mp4", "projet/film.vrs"] {
            fs::copy(old.join(file), new.join(file)).unwrap();
        }
        let files = |project: &Project| project.media.iter().map(|media| media.path.clone()).collect::<Vec<_>>();
        let same = |a: &Path, b: &Path| a.components().eq(b.components());
        let copied = files(&load(new.join("projet/film.vrs")).unwrap());
        let expected = [new.join("projet/medias/a.mp4"), old.join("b.mp4"), old.join("projet/perdu.mp4")];
        assert!(copied.iter().zip(&expected).all(|(a, b)| same(a, b)), "{copied:?}");

        // Everything has moved.
        fs::rename(old.join("b.mp4"), new.join("b.mp4")).unwrap();
        let moved = files(&load(new.join("projet/film.vrs")).unwrap());
        assert!(same(&moved[1], &new.join("b.mp4")), "{moved:?}");

        // Another take of the same name is not it, whether the original is there
        // or not.
        fs::write(new.join("projet/medias/a.mp4"), "another take").unwrap();
        for _ in 0..2 {
            let kept = files(&load(new.join("projet/film.vrs")).unwrap());
            assert!(same(&kept[0], &old.join("projet/medias/a.mp4")), "{kept:?}");
            let _ = fs::remove_file(old.join("projet/medias/a.mp4"));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_that_was_away_when_saving_is_still_followed() {
        let root = std::env::temp_dir().join(format!("vegars-persist-away-{}", std::process::id()));
        let (old, new) = (root.join("avant"), root.join("apres"));
        fs::create_dir_all(old.join("medias")).unwrap();
        fs::write(old.join("medias/a.mp4"), "abc").unwrap();
        let mut project = Project::new("film");
        project.add_media(old.join("medias/a.mp4"), secs(1.0), None, None);
        save(&project, old.join("film.vrs")).unwrap();
        // The folder of the media is on a drive that was unplugged.
        fs::rename(old.join("medias"), root.join("ailleurs")).unwrap();
        for _ in 0..2 {
            save(&project, old.join("film.vrs")).unwrap();
        }
        fs::rename(root.join("ailleurs"), old.join("medias")).unwrap();
        fs::rename(&old, &new).unwrap();
        let found = load(new.join("film.vrs")).unwrap().media[0].path.clone();
        assert!(found.components().eq(new.join("medias/a.mp4").components()), "{found:?}");
        // The project moved first, was saved, then its files followed.
        let later = root.join("plus-tard");
        fs::create_dir_all(&later).unwrap();
        fs::rename(new.join("film.vrs"), later.join("film.vrs")).unwrap();
        fs::rename(new.join("medias"), root.join("ailleurs")).unwrap();
        let opened = load(later.join("film.vrs")).unwrap();
        save(&opened, later.join("film.vrs")).unwrap();
        fs::rename(root.join("ailleurs"), later.join("medias")).unwrap();
        let found = load(later.join("film.vrs")).unwrap().media[0].path.clone();
        assert!(found.components().eq(later.join("medias/a.mp4").components()), "{found:?}");
        // Still not another file of the same name.
        fs::rename(later.join("film.vrs"), new.join("film.vrs")).unwrap();
        fs::create_dir_all(new.join("medias")).unwrap();
        fs::write(new.join("medias/a.mp4"), "another").unwrap();
        assert_eq!(load(new.join("film.vrs")).unwrap(), project);
        fs::remove_dir_all(&root).unwrap();
    }
}
