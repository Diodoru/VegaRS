//! Transitions between two video events that overlap, and blend modes of the
//! video tracks.

use serde::{Deserialize, Serialize};

use crate::ids::EventId;

/// How the picture of an event takes the place of the previous one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionKind {
    /// Through black.
    DipToBlack,
    /// Through white.
    DipToWhite,
    /// An edge crosses the frame.
    Wipe,
    /// The new picture pushes the old one out.
    Push,
    /// The new picture slides over the old one.
    Slide,
    /// Zoom into the old picture, out of which comes the new one.
    Zoom,
    /// A burst of light hides the cut.
    Flash,
    /// As if the camera was swung from one to the other.
    WhipPan,
}

impl TransitionKind {
    pub const ALL: [Self; 8] = [
        Self::DipToBlack,
        Self::DipToWhite,
        Self::Wipe,
        Self::Push,
        Self::Slide,
        Self::Zoom,
        Self::Flash,
        Self::WhipPan,
    ];

    /// Whether the direction matters.
    pub fn is_directional(self) -> bool {
        matches!(self, Self::Wipe | Self::Push | Self::Slide | Self::WhipPan)
    }
}

/// Where the movement of a transition goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    #[default]
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Up, Self::Down];

    /// Unit vector in the frame, Y down.
    pub fn vector(self) -> [f32; 2] {
        match self {
            Self::Left => [-1.0, 0.0],
            Self::Right => [1.0, 0.0],
            Self::Up => [0.0, -1.0],
            Self::Down => [0.0, 1.0],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Transition {
    pub kind: TransitionKind,
    #[serde(default)]
    pub direction: Direction,
}

/// Two events in the middle of a transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveTransition {
    pub transition: Transition,
    pub outgoing: EventId,
    pub incoming: EventId,
    /// From 0, only the outgoing event, to 1, only the incoming one. It
    /// follows the fade-in curve of the incoming event.
    pub progress: f32,
    /// Gains of both events, without the crossfade between them.
    pub gains: [f32; 2],
}

/// How a video track is laid over those below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Screen,
    Multiply,
    Overlay,
    Difference,
}

impl BlendMode {
    pub const ALL: [Self; 6] = [Self::Normal, Self::Add, Self::Screen, Self::Multiply, Self::Overlay, Self::Difference];

    /// Colour of `source` over `below`, both opaque, channel by channel: the
    /// reference for the shader.
    pub fn blend(self, below: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|channel| {
            let (b, s) = (below[channel], source[channel]);
            match self {
                Self::Normal => s,
                Self::Add => (b + s).min(1.0),
                Self::Screen => b + s - b * s,
                Self::Multiply => b * s,
                Self::Overlay if b <= 0.5 => 2.0 * b * s,
                Self::Overlay => 1.0 - 2.0 * (1.0 - b) * (1.0 - s),
                Self::Difference => (b - s).abs(),
            }
        })
    }
}
