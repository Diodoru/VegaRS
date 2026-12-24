//! `vegars-media`: everything that touches real media.
//!
//! - [`probe`]: duration and stream properties of a file (FFmpeg);
//! - [`decode`] and [`pcm`]: audio decoded for random access, on disk and
//!   through the bounded memory of [`chunks`];
//! - [`peaks`]: multi-resolution waveform peaks;
//! - [`library`]: background import of media files;
//! - [`mixer`] and [`engine`]: real-time audio mix and output (cpal), whose
//!   sample counter is the master clock of playback.

pub(crate) mod ahead;
pub mod chunks;
pub mod color;
pub mod decode;
pub mod dsp;
pub mod encode;
pub mod encoders;
pub mod engine;
pub mod error;
pub mod frames;
pub(crate) mod gate;
pub mod hwaccel;
pub mod library;
pub mod media_cache;
pub mod mixer;
pub(crate) mod packets;
pub mod pcm;
pub mod peaks;
pub mod probe;
pub mod proxy;
pub mod stretch;
pub mod thumbnails;
pub mod video;

#[cfg(test)]
pub(crate) mod testutil;

pub use color::ColorMatrix;
pub use encode::{ExportSettings, Mp4Encoder, Nv12Picture, EXPORT_AUDIO_RATE};
pub use encoders::{available_encoders, EncoderFamily, RateControl, VideoCodec, VideoEncoder};
pub use engine::{AudioEngine, OutputDevice};
pub use error::MediaError;
pub use frames::{FrameCache, FramePool};
pub use library::{AudioAsset, LibraryEvent, MediaAsset, MediaLibrary};
pub use media_cache::MediaCache;
pub use pcm::{PcmSnapshot, PcmStore, PCM_RATE};
pub use peaks::Peaks;
pub use probe::{probe, MediaInfo};
pub use proxy::{ProxyLibrary, ProxySize, ProxyState};
pub use thumbnails::{poster_time, ThumbnailCache};
pub use video::{is_image_path, PixelLayout, RgbaImage, VideoFrame, VideoReader, IMAGE_EXTENSIONS};
