//! Media pool entries ("Project Media").

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::ids::MediaId;
use crate::time::{FrameRate, Time};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    /// Size of the picture as it is shown, once turned.
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    /// Quarter turns clockwise to give to the pictures of the file: phones
    /// write them as the sensor sees them. Projects made before this was known
    /// have none, for the clips that were straightened by hand to stay so.
    #[serde(default)]
    pub turns: u8,
    /// How wide then how high each pixel of the file is shown: 4 and 3 for the
    /// 1440x1080 of some camcorders, which fill 1920x1080. Projects made before
    /// this was known have square ones, as their clips were framed with.
    #[serde(default = "square")]
    pub pixel_shape: [u32; 2],
}

const fn square() -> [u32; 2] {
    [1, 1]
}

impl VideoStreamInfo {
    /// A video whose pictures are shown as they are in its file.
    pub const fn new(width: u32, height: u32, frame_rate: FrameRate) -> Self {
        Self { width, height, frame_rate, turns: 0, pixel_shape: square() }
    }

    /// The same video, which was seen so far with square pixels, with pixels of
    /// the given shape.
    pub fn with_pixel_shape(self, [wide, high]: [u32; 2]) -> Self {
        let width = (f64::from(self.width) * f64::from(wide) / f64::from(high)).round() as u32;
        Self { width, pixel_shape: [wide, high], ..self }
    }

    /// The same video turned by `turns` quarter turns instead.
    pub fn turned(self, turns: u8) -> Self {
        let turns = turns % 4;
        let swapped = (turns + self.turns) % 2 == 1;
        let (width, height) = if swapped { (self.height, self.width) } else { (self.width, self.height) };
        Self { width, height, turns, ..self }
    }
}

/// Where in the pictures of a file is the point `[u, v]`, from the top left to
/// the bottom right corner, of what is shown after `turns` quarter turns.
pub fn turned_uv(turns: u8, [u, v]: [f32; 2]) -> [f32; 2] {
    match turns % 4 {
        0 => [u, v],
        1 => [v, 1.0 - u],
        2 => [1.0 - u, 1.0 - v],
        _ => [1.0 - v, u],
    }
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
