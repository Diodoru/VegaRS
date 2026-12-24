//! Exports brought to a given loudness.
//!
//! The loudness of a programme is only known once it was heard to the end:
//! the mix is made a first time to measure it, then again with the right gain.

use vegars_core::{MasterBus, MasterLimiter, Project, Time};
use vegars_media::dsp::from_db;
use vegars_media::dsp::loudness::LoudnessMeter;
use vegars_media::mixer::{Mixer, Sources, StretchCache};
use vegars_media::EXPORT_AUDIO_RATE;

/// True peak a normalised export never exceeds, in decibels: what platforms
/// ask for.
const CEILING_DB: f32 = -1.0;
/// Close enough to the target, in loudness units.
const TOLERANCE: f32 = 0.1;
/// Mixes made at most. The first is off by the whole gain; the next ones only
/// by what the limiter took away.
const PASSES: usize = 4;
/// Highest gain, in decibels: background noise is not a programme.
const MAX_GAIN_DB: f32 = 30.0;
/// Frames mixed between two checks for a cancellation.
const BLOCK_FRAMES: usize = EXPORT_AUDIO_RATE as usize;

/// The master bus of a normalised export: its limiter is always on.
pub fn normalised_master(master: MasterBus) -> MasterBus {
    let limiter = MasterLimiter { enabled: true, ceiling_db: master.limiter.ceiling_db.min(CEILING_DB) };
    MasterBus { limiter, ..master }
}

/// A position on the timeline, in seconds, on a whole sample: the sources are
/// then played as they are.
pub fn whole_sample(time: Time) -> f64 {
    let rate = f64::from(EXPORT_AUDIO_RATE);
    (time.as_secs_f64() * rate).round() / rate
}

/// Loudness of the part `start..end` of `project` mixed with `gain`. `None`
/// when it is silent or when `cancelled`.
fn measure(
    project: &Project,
    sources: &Sources,
    stretched: &StretchCache,
    (start, end): (Time, Time),
    gain: f32,
    cancelled: &dyn Fn() -> bool,
) -> Option<f32> {
    let rate = f64::from(EXPORT_AUDIO_RATE);
    let mut mixer = Mixer::new(EXPORT_AUDIO_RATE).with_gain(gain);
    let mut meter = LoudnessMeter::default();
    let mut left = ((end - start).as_secs_f64() * rate).round().max(0.0) as usize;
    // The same samples as the export.
    let mut position = whole_sample(start);
    let mut block = vec![0.0; BLOCK_FRAMES * 2];
    while left > 0 {
        if cancelled() {
            return None;
        }
        let frames = left.min(BLOCK_FRAMES);
        let block = &mut block[..frames * 2];
        mixer.mix(project, sources, Some(stretched), position, 1.0 / rate, block);
        meter.push(block);
        position += frames as f64 / rate;
        left -= frames;
    }
    meter.integrated()
}

/// The gain, applied before the limiter, that brings the part `range` of
/// `project` to `target` LUFS. The master bus must be a [`normalised_master`].
pub fn normalising_gain(
    project: &Project,
    sources: &Sources,
    stretched: &StretchCache,
    range: (Time, Time),
    target: f32,
    cancelled: &dyn Fn() -> bool,
) -> f32 {
    let mut gain_db = 0.0;
    for _ in 0..PASSES {
        let measured = measure(project, sources, stretched, range, from_db(gain_db), cancelled);
        let Some(measured) = measured else { break };
        let missing = target - measured;
        if missing.abs() <= TOLERANCE {
            break;
        }
        gain_db = (gain_db + missing).min(MAX_GAIN_DB);
    }
    from_db(gain_db)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use vegars_core::{AudioSource, EventSpec, TrackKind};
    use vegars_media::dsp::to_db;
    use vegars_media::PcmStore;

    use super::*;

    /// Ten seconds of noise that swells, at a level set by `amplitude`.
    fn programme(amplitude: f64) -> (Project, Sources) {
        let mut project = Project::new("loudness");
        let track = project.add_track(TrackKind::Audio, "A1");
        let media = project.add_media("noise.wav", Time::from_secs(10), None, None);
        let spec = EventSpec {
            name: "noise".into(),
            media: Some(media),
            start: Time::ZERO,
            length: Time::from_secs(10),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap();
        project.master = normalised_master(project.master);
        let mut seed = 1_u32;
        let samples: Vec<i16> = (0..480_000)
            .flat_map(|n| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = f64::from(seed >> 16) / 32_768.0 - 1.0;
                let swell = 0.6 + 0.4 * (f64::from(n) / 20_000.0).sin();
                [(noise * swell * amplitude * 32_767.0) as i16; 2]
            })
            .collect();
        let source = PcmStore::from_samples(&samples).snapshot();
        (project, HashMap::from([(AudioSource::main(media), source)]))
    }

    #[test]
    fn quiet_and_loud_programmes_reach_the_target() {
        let range = (Time::ZERO, Time::from_secs(10));
        let stretched = StretchCache::default();
        for (amplitude, target) in [(0.02, -14.0), (0.9, -23.0), (0.3, -14.0), (0.3, -10.0)] {
            let (project, sources) = programme(amplitude);
            let gain = normalising_gain(&project, &sources, &stretched, range, target, &|| false);
            let reached = measure(&project, &sources, &stretched, range, gain, &|| false).unwrap();
            assert!((reached - target).abs() < 0.3, "{amplitude}: {reached} LUFS with {} dB", to_db(gain));
        }
    }

    #[test]
    fn silence_and_cancelled_exports_keep_the_gain() {
        let (mut project, sources) = programme(0.5);
        let range = (Time::ZERO, Time::from_secs(10));
        let gain = |project: &Project, cancelled: bool| {
            normalising_gain(project, &sources, &StretchCache::default(), range, -14.0, &|| cancelled)
        };
        assert_eq!(gain(&project, true), 1.0);
        let track = project.tracks[0].id;
        project.track_mut(track).unwrap().mute = true;
        assert_eq!(gain(&project, false), 1.0);
    }

    #[test]
    fn the_ceiling_is_the_lowest_of_both() {
        let limiter = MasterLimiter { enabled: false, ceiling_db: 0.0 };
        let mut master = MasterBus { limiter, ..Default::default() };
        assert_eq!(normalised_master(master).limiter, MasterLimiter { enabled: true, ceiling_db: -1.0 });
        master.limiter.ceiling_db = -3.0;
        assert_eq!(normalised_master(master).limiter.ceiling_db, -3.0);
    }
}
