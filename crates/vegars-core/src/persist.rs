//! Project files (`.vrs`): a versioned JSON envelope around the project.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::project::Project;

/// File extension of VegaRS projects, without the dot.
pub const PROJECT_EXTENSION: &str = "vrs";

const FORMAT: &str = "vegars-project";
/// Version 2 lists every audio stream of a media, where version 1 had one at
/// most. Version 3 came with track automation, audio effects, transitions and
/// blend modes: an earlier VegaRS would open such a project and lose them
/// without a word. Version 4 has velocity envelopes, for the same reason.
/// Version 5 has effect keyframes, more curves, keying, masks and LUTs.
/// Version 6 has turned videos, whose size would be wrong without the turn.
const VERSION: u32 = 6;

#[derive(Debug, Error)]
pub enum PersistError {
    #[error("cannot access the project file: {0}")]
    Io(#[from] io::Error),
    #[error("the project file is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not a VegaRS project file (format \"{0}\")")]
    UnknownFormat(String),
    #[error("the project was saved by a newer version of VegaRS (file version {0})")]
    UnsupportedVersion(u32),
}

#[derive(Serialize)]
struct FileRef<'a> {
    format: &'a str,
    version: u32,
    project: &'a Project,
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
}

pub fn to_json(project: &Project) -> Result<String, PersistError> {
    let file = FileRef { format: FORMAT, version: VERSION, project };
    Ok(serde_json::to_string_pretty(&file)?)
}

pub fn from_json(json: &str) -> Result<Project, PersistError> {
    let header: Header = serde_json::from_str(json)?;
    if header.format != FORMAT {
        return Err(PersistError::UnknownFormat(header.format));
    }
    if header.version > VERSION {
        return Err(PersistError::UnsupportedVersion(header.version));
    }
    let file: File = serde_json::from_str(json)?;
    Ok(file.project)
}

/// Save a project.
pub fn save(project: &Project, path: impl AsRef<Path>) -> Result<(), PersistError> {
    write_durably(path.as_ref(), &to_json(project)?)?;
    Ok(())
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

pub fn load(path: impl AsRef<Path>) -> Result<Project, PersistError> {
    from_json(&fs::read_to_string(path)?)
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
            Some(VideoStreamInfo { turns: 0, width: 1920, height: 1080, frame_rate: FrameRate::NTSC_29_97 }),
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
}
