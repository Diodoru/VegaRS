//! `vegars-render`: the GPU compositor of VegaRS.
//!
//! - [`scene`]: the project at one instant, flattened into tracks of layers
//!   (pure, no GPU);
//! - [`compositor`]: the `wgpu` passes that draw a scene — YUV conversion,
//!   colour grading, blur, pan/crop, crossfades, track opacity, adjustment
//!   events;
//! - [`scopes`]: waveform, vectorscope and histogram of the picture;
//! - [`readback`]: finished pictures brought back for the video encoder;
//! - [`lut`]: colour tables;
//! - [`text`]: titles rasterised into pictures.

pub mod compositor;
pub mod export;
pub mod fonts;
pub mod lut;
pub mod readback;
pub mod scene;
pub mod scopes;
pub mod snapshot;
pub mod text;

pub use compositor::{headless_device, Compositor, FrameSource, OUTPUT_FORMAT};
pub use export::{ExportJob, ExportRequest, Outcome, Preset, PRESETS};
pub use fonts::{system_fonts, FontEntry};
pub use lut::Cube;
pub use readback::Nv12Readback;
pub use scene::{build_scene, content_seed, placeholder_rgb, Scene};
pub use scopes::{ScopeKind, Scopes};
pub use wgpu;

#[cfg(test)]
mod compositor_tests;
#[cfg(test)]
mod testutil;
