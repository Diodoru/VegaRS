//! Errors returned by editing operations.

use thiserror::Error;

use crate::ids::{EventId, MarkerId, MediaId, RegionId, TrackId};

#[derive(Clone, Debug, PartialEq, Error)]
pub enum EditError {
    #[error("event {0} not found")]
    EventNotFound(EventId),
    #[error("track {0} not found")]
    TrackNotFound(TrackId),
    #[error("marker {0} not found")]
    MarkerNotFound(MarkerId),
    #[error("region {0} not found")]
    RegionNotFound(RegionId),
    #[error("split position is not strictly inside event {0}")]
    SplitOutsideEvent(EventId),
    #[error("an event must have a strictly positive length")]
    InvalidLength,
    #[error("a time range must end after it starts")]
    InvalidRange,
    #[error("playback rate {0} is outside the supported 0.25x-4x range")]
    InvalidRate(f64),
    #[error("the move would push an event outside the track list")]
    TrackOutOfRange,
    #[error("events cannot move between video and audio tracks")]
    TrackKindMismatch,
    #[error("media {0} not found")]
    MediaNotFound(MediaId),
    #[error("media {0} is used by an event")]
    MediaInUse(MediaId),
    #[error("the file has neither the picture nor the sound of the media it would replace")]
    MediaKindMismatch,
    #[error("invalid project properties: {0}")]
    InvalidSettings(&'static str),
    #[error("a track is turned down by sounds that are not among the events")]
    DuckedFromOutside,
    #[error("nothing to do: {0}")]
    NothingToDo(&'static str),
}

pub type EditResult<T> = Result<T, EditError>;
