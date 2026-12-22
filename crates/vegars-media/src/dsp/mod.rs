//! Audio processing, in plain Rust: no device and no file, only samples.
//!
//! Processors work on interleaved stereo and keep a state from one call to
//! the next: what comes out does not depend on how the sound is cut in blocks.

pub mod biquad;
pub mod limiter;
pub mod loudness;
pub mod track_fx;
pub mod true_peak;

/// Decibels to a linear level.
pub fn from_db(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// A linear level in decibels; silence is minus infinity.
pub fn to_db(level: f32) -> f32 {
    20.0 * level.log10()
}

/// Test signals shared by the processors.
#[cfg(test)]
pub(crate) mod signals {
    /// Interleaved stereo sine of `amplitude`, at 48 kHz.
    pub fn sine(frequency: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
        let frames = (seconds * 48_000.0) as usize;
        let step = f64::from(frequency) * std::f64::consts::TAU / 48_000.0;
        (0..frames).flat_map(|n| [(n as f64 * step).sin() as f32 * amplitude; 2]).collect()
    }

    pub fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    pub fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }
}
