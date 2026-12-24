//! Errors of the media layer.

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("cannot read {path}: {source}")]
    Ffmpeg {
        path: PathBuf,
        #[source]
        source: ffmpeg_next::Error,
    },
    #[error("cannot read {0}: its name is not valid Unicode")]
    Name(PathBuf),
    /// The drive stopped answering: what was read is only a part of the file.
    #[error("cannot read {path} to its end: {source}")]
    Cut {
        path: PathBuf,
        #[source]
        source: ffmpeg_next::Error,
    },
    /// The thread that read it is gone.
    #[error("reading {0} stopped unexpectedly")]
    Stopped(PathBuf),
    #[error("{0} contains no video or audio stream")]
    NoStreams(PathBuf),
    #[error("{0} contains no audio stream")]
    NoAudio(PathBuf),
    #[error("{0} contains no video stream")]
    NoVideo(PathBuf),
    #[error("cannot encode: {0}")]
    Encoder(String),
    #[error("audio output unavailable: {0}")]
    AudioOutput(String),
}

impl MediaError {
    /// Attach the file being read to an FFmpeg error.
    pub(crate) fn ffmpeg(path: &std::path::Path) -> impl Fn(ffmpeg_next::Error) -> MediaError + '_ {
        move |source| MediaError::Ffmpeg { path: path.to_owned(), source }
    }
}
