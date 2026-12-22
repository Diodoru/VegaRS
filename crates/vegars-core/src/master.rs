//! The master bus: what the mix goes through before it is heard or exported.

use serde::{Deserialize, Serialize};

/// Keeps the mix under a ceiling without distorting it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MasterLimiter {
    pub enabled: bool,
    /// Highest level let through, in decibels below full scale (true peak).
    pub ceiling_db: f32,
}

impl MasterLimiter {
    /// Ceilings that can be set, in decibels.
    pub const CEILINGS: (f32, f32) = (-24.0, 0.0);

    /// The ceiling as a linear level.
    pub fn ceiling(&self) -> f32 {
        10.0_f32.powf(self.ceiling_db.clamp(Self::CEILINGS.0, Self::CEILINGS.1) / 20.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MasterBus {
    pub limiter: MasterLimiter,
    /// Loudness exports are brought to, in LUFS; `None` to leave the mix as
    /// it is heard.
    #[serde(default)]
    pub loudness: Option<f32>,
}

impl Default for MasterBus {
    /// One decibel of room, which lossy encoders need not to overshoot.
    fn default() -> Self {
        Self { limiter: MasterLimiter { enabled: true, ceiling_db: -1.0 }, loudness: None }
    }
}

impl MasterBus {
    /// The loudness music and video platforms play everything at.
    pub const STREAMING_LOUDNESS: f32 = -14.0;
    /// Loudness exports can be brought to, in LUFS.
    pub const LOUDNESSES: (f32, f32) = (-40.0, -5.0);

    /// The master bus of projects made before it existed: opening one must
    /// not change how it sounds.
    pub(crate) fn absent() -> Self {
        let limiter = MasterLimiter { enabled: false, ..Self::default().limiter };
        Self { limiter, ..Self::default() }
    }
}
