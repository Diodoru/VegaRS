//! `vegars-core`: the pure data model of VegaRS.
//!
//! No I/O beyond project files, no threads, no GPU: only the timeline model,
//! the editing operations and their undo history, so everything here is unit
//! testable and shared as-is by the UI, media and render crates.

pub mod audio_fx;
pub mod crossfade;
pub mod envelope;
pub mod error;
pub mod event;
pub mod fade;
pub mod files;
pub mod fx;
pub mod history;
pub mod ids;
pub mod keyframe;
pub mod keying;
pub mod lut;
pub mod marker;
pub mod mask;
pub mod master;
pub mod media;
pub mod ops;
pub mod persist;
pub mod project;
pub mod subtitles;
pub mod time;
pub mod track;
pub mod transform;
pub mod transition;
pub mod velocity;

pub use audio_fx::{AudioFx, Compressor, Ducking, EqBand, Equalizer, Gate};
pub use crossfade::{compute_overlaps, event_gain_at, Overlap, OverlapKind, TrackOverlaps};
pub use envelope::{Envelope, EnvelopeKind, EnvelopePoint};
pub use error::{EditError, EditResult};
pub use event::{Channels, Event, EventContent, EventSpec, TextAlign, TextStyle};
pub use fade::{Fade, FadeCurve};
pub use fx::{FxKey, VideoFx, Wheels};
pub use history::{Command, Edit, EditCommand, FnCommand, History};
pub use ids::{EventId, GroupId, LutId, MarkerId, MediaId, RegionId, TrackId};
pub use keyframe::Interpolation;
pub use keying::ChromaKey;
pub use lut::{Lut, LutUse};
pub use marker::{Marker, Region};
pub use mask::{Mask, MaskShape};
pub use master::{MasterBus, MasterLimiter};
pub use media::{turned_uv, AudioSource, AudioStreamInfo, MediaSource, VideoStreamInfo};
pub use persist::PersistError;
pub use project::{Project, ProjectSettings, RippleScope};
pub use time::{FrameRate, Time, TICKS_PER_SECOND};
pub use track::{Track, TrackKind};
pub use transform::{Transform2D, TransformKey};
pub use transition::{ActiveTransition, BlendMode, Direction, Transition, TransitionKind};
