//! Media pool entries ("Project Media").

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::ids::MediaId;
use crate::time::{FrameRate, Time};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
}

/// One audio stream of a media file. Screen recorders such as OBS write
/// several: the game, the microphone, the voice chat...
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// Position of the stream among all the streams of the file, pictures
    /// included: what [`AudioSource::stream`] refers to.
    #[serde(default)]
    pub index: usize,
    /// Name the file gives to the stream, if any.
    #[serde(default)]
    pub title: Option<String>,
}

/// The sound an event plays: one audio stream of a media.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AudioSource {
    pub media: MediaId,
    /// [`AudioStreamInfo::index`] of the stream; `None` for the main audio
    /// stream of the file, which is all that earlier versions could play.
    pub stream: Option<usize>,
}

impl AudioSource {
    /// The main audio stream of `media`.
    pub fn main(media: MediaId) -> Self {
        Self { media, stream: None }
    }
}

/// A media file referenced by the project. Stream details are filled in by
/// the media layer when the file is probed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaSource {
    pub id: MediaId,
    pub path: PathBuf,
    pub name: String,
    pub duration: Time,
    pub video: Option<VideoStreamInfo>,
    /// The audio streams, in file order.
    #[serde(default, deserialize_with = "none_one_or_many")]
    pub audio: Vec<AudioStreamInfo>,
}

impl MediaSource {
    /// The name a media takes from its file.
    pub fn name_of(path: &Path) -> String {
        path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
    }
}

/// Read the audio streams written as a list or, by version 1 of the project
/// file, as a single stream or `null`.
fn none_one_or_many<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<AudioStreamInfo>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Streams {
        Many(Vec<AudioStreamInfo>),
        One(AudioStreamInfo),
    }
    Ok(match Option::deserialize(deserializer)? {
        None => Vec::new(),
        Some(Streams::One(stream)) => vec![stream],
        Some(Streams::Many(streams)) => streams,
    })
}
