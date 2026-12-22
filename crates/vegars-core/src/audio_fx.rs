//! Audio effects of a track: noise gate, equaliser, compressor and ducking,
//! in the order the sound goes through them. Only the settings are here; the
//! mixer does the processing.

use serde::{Deserialize, Serialize};

use crate::ids::TrackId;

/// Mutes the track when only its background noise is left.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub enabled: bool,
    /// The gate opens above this level, in decibels.
    pub threshold_db: f32,
    /// Time to close, in milliseconds.
    pub release_ms: f32,
}

impl Default for Gate {
    fn default() -> Self {
        Self { enabled: false, threshold_db: -45.0, release_ms: 150.0 }
    }
}

/// One band of the equaliser.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    /// Centre of the band, or corner of a shelf, in hertz.
    pub frequency: f32,
    pub gain_db: f32,
    /// Narrowness of the band.
    pub q: f32,
}

/// Four bands: a low shelf, two bells and a high shelf.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Equalizer {
    pub enabled: bool,
    pub bands: [EqBand; 4],
}

impl Default for Equalizer {
    fn default() -> Self {
        let band = |frequency, q| EqBand { frequency, gain_db: 0.0, q };
        Self { enabled: false, bands: [band(100.0, 0.71), band(400.0, 1.0), band(3000.0, 1.0), band(10_000.0, 0.71)] }
    }
}

/// Evens out the level: what is above the threshold is turned down.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Compressor {
    pub enabled: bool,
    pub threshold_db: f32,
    /// Decibels above the threshold that become one.
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Gain applied afterwards, to make up for the reduction.
    pub makeup_db: f32,
}

impl Default for Compressor {
    fn default() -> Self {
        Self { enabled: false, threshold_db: -18.0, ratio: 3.0, attack_ms: 10.0, release_ms: 150.0, makeup_db: 0.0 }
    }
}

/// Turns the track down while another one is heard: music under a voice.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ducking {
    pub enabled: bool,
    /// The track that is listened to.
    pub source: Option<TrackId>,
    /// The other track is considered heard above this level, in decibels.
    pub threshold_db: f32,
    /// How much this track is turned down, in decibels.
    pub amount_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

impl Default for Ducking {
    fn default() -> Self {
        Self { enabled: false, source: None, threshold_db: -35.0, amount_db: 12.0, attack_ms: 80.0, release_ms: 600.0 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioFx {
    pub gate: Gate,
    pub eq: Equalizer,
    pub compressor: Compressor,
    pub ducking: Ducking,
}

impl AudioFx {
    /// Whether some effect is on.
    pub fn is_active(&self) -> bool {
        self.gate.enabled || self.eq.enabled || self.compressor.enabled || self.ducking.enabled
    }

    /// The same settings, each within what the processing can do.
    pub(crate) fn within_limits(mut self) -> Self {
        let level = |db: f32| db.clamp(-80.0, 0.0);
        let time = |ms: f32| ms.clamp(0.1, 5000.0);
        self.gate.threshold_db = level(self.gate.threshold_db);
        self.gate.release_ms = time(self.gate.release_ms);
        for band in &mut self.eq.bands {
            band.frequency = band.frequency.clamp(20.0, 20_000.0);
            band.gain_db = band.gain_db.clamp(-24.0, 24.0);
            band.q = band.q.clamp(0.1, 10.0);
        }
        let compressor = &mut self.compressor;
        compressor.threshold_db = level(compressor.threshold_db);
        compressor.ratio = compressor.ratio.clamp(1.0, 20.0);
        compressor.attack_ms = time(compressor.attack_ms);
        compressor.release_ms = time(compressor.release_ms);
        compressor.makeup_db = compressor.makeup_db.clamp(0.0, 24.0);
        let ducking = &mut self.ducking;
        ducking.threshold_db = level(ducking.threshold_db);
        ducking.amount_db = ducking.amount_db.clamp(0.0, 60.0);
        ducking.attack_ms = time(ducking.attack_ms);
        ducking.release_ms = time(ducking.release_ms);
        self
    }
}
