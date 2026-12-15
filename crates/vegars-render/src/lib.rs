//! `vegars-render`: the GPU compositor of VegaRS.

pub mod scene;
pub mod text;

pub use scene::{build_scene, content_seed, placeholder_rgb, Scene};
