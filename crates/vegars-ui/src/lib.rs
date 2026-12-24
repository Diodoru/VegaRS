//! `vegars-ui`: the VegaRS interface, a Vegas Pro 16 style docked workspace
//! built on egui with the wgpu backend.
//!
//! Everything that decides *what* an action does lives in [`editor`] and is
//! unit tested without a window; the other modules only paint and translate
//! input into editor calls.

pub mod app;
pub mod attributes_dialog;
pub mod audio;
pub mod audio_output;
pub mod autosave;
pub mod chapters;
pub mod cleanup;
pub mod clipboard;
pub mod collect;
pub mod config;
#[cfg(test)]
mod demo;
pub mod dock;
pub mod editor;
pub mod icons;
pub mod import;
pub mod imports;
pub mod keyboard_edits;
pub mod logs;
pub mod panels;
pub mod placeholder;
pub mod precompositions;
pub mod preview_gpu;
pub mod project_dialog;
pub mod proxies;
pub mod recovery;
pub mod relink;
pub mod render_checks;
pub mod render_dialog;
pub mod render_parts;
pub mod render_queue;
pub mod shortcut_keys;
pub mod shortcuts;
pub mod shortcuts_dialog;
pub mod silences;
pub mod snap;
pub mod snapshot;
pub mod subtitles;
pub mod theme;
pub mod thumbs;
pub mod timeline;
pub mod transport;
pub mod trimmer;

pub use app::{run, show_failure, VegarsApp};
