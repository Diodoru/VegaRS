//! Synthetic content standing in for real media until the media layer is
//! connected (phase 3): a deterministic waveform and a colour per event.
//!
//! Both are functions of the *source* time, so splitting, trimming and
//! time-stretching an event visibly transform its content the way they will
//! with real media.

use egui::Color32;
use vegars_core::{Event, EventId, Time};

fn hash(mut value: u64) -> u64 {
    value ^= value >> 33;
    value = value.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    value ^= value >> 33;
    value = value.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    value ^ (value >> 33)
}

/// Stable identity of an event's content: its media when it has one, its
/// name otherwise. The two halves of a split share it.
pub fn content_seed(event: &Event) -> u64 {
    match event.media {
        Some(media) => hash(media.0),
        None => event.name.bytes().fold(0xCBF2_9CE4_8422_2325, |acc, byte| hash(acc ^ u64::from(byte))),
    }
}

/// Peak amplitude (0..=1) of the synthetic waveform at a source position.
pub fn amplitude(seed: u64, source: Time) -> f32 {
    let t = source.as_secs_f64();
    let phase = (seed % 1000) as f64 / 1000.0 * std::f64::consts::TAU;
    // Slow "phrasing" envelope, a beat, and fine grain noise.
    let phrase = 0.55 + 0.45 * (t * 0.37 + phase).sin();
    let beat = (1.0 - (t * 2.0 + phase).fract().abs()).powi(3);
    let grain = (hash(seed ^ (t * 90.0).floor() as u64) % 1000) as f64 / 1000.0;
    (phrase * (0.25 + 0.45 * beat + 0.30 * grain)).clamp(0.0, 1.0) as f32
}

/// Colour standing in for the picture of a video event.
pub fn picture_color(id_seed: u64) -> Color32 {
    let hue = (id_seed % 360) as f32 / 360.0;
    egui::ecolor::Hsva::new(hue, 0.55, 0.75, 1.0).into()
}

/// Per-event colour seed that differs between events sharing content.
pub fn event_seed(id: EventId) -> u64 {
    hash(id.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amplitude_is_deterministic_and_bounded() {
        for step in 0..500 {
            let time = Time::from_millis(step * 37);
            let value = amplitude(42, time);
            assert!((0.0..=1.0).contains(&value));
            assert_eq!(value, amplitude(42, time));
        }
    }

    #[test]
    fn different_content_gives_different_waveforms() {
        let differing = (0..100)
            .filter(|step| {
                let time = Time::from_millis(step * 50);
                (amplitude(1, time) - amplitude(2, time)).abs() > 1e-3
            })
            .count();
        assert!(differing > 50);
    }
}
