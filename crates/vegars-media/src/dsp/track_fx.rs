//! The effects of an audio track (see [`vegars_core::AudioFx`]).
//!
//! Both channels always get the same gain, so that the stereo image stays
//! where it is.

use vegars_core::{AudioFx, Compressor, Ducking, Equalizer, Gate};

use super::biquad::{Biquad, State};
use super::{from_db, to_db};

/// Time the gate takes to open: fast enough to keep the start of a word.
const GATE_ATTACK_MS: f32 = 1.0;
/// How long a level is remembered between two crests of a sound. It must
/// outlast a period of the lowest voices.
const LEVEL_HOLD_MS: f32 = 30.0;
/// An open gate closes this much below its threshold, so that a sound just
/// at the threshold does not make it flutter.
const HYSTERESIS_DB: f32 = 6.0;
/// Width of the zone around the threshold where compression sets in gradually.
const KNEE_DB: f32 = 6.0;

/// Part of the way to its target a value goes at each frame, to get there
/// with the time constant `ms`.
fn pace(ms: f32, rate: f32) -> f32 {
    1.0 - (-1000.0 / (ms * rate)).exp()
}

/// The level of a sound: rises at once, falls slowly.
#[derive(Clone, Copy, Debug, Default)]
struct Level(f32);

impl Level {
    fn follow(&mut self, sample: f32, fall: f32) -> f32 {
        self.0 = sample.max(self.0 * (1.0 - fall));
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct GateState {
    level: Level,
    open: bool,
    gain: f32,
}

impl GateState {
    fn process(&mut self, gate: &Gate, rate: f32, bus: &mut [f32]) {
        let open_above = from_db(gate.threshold_db);
        let close_below = from_db(gate.threshold_db - HYSTERESIS_DB);
        let (fall, attack, release) =
            (pace(LEVEL_HOLD_MS, rate), pace(GATE_ATTACK_MS, rate), pace(gate.release_ms, rate));
        for [left, right] in bus.as_chunks_mut::<2>().0 {
            let level = self.level.follow(left.abs().max(right.abs()), fall);
            self.open = level > if self.open { close_below } else { open_above };
            let (target, pace) = if self.open { (1.0, attack) } else { (0.0, release) };
            self.gain += (target - self.gain) * pace;
            (*left, *right) = (*left * self.gain, *right * self.gain);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct EqualizerState {
    /// The settings the filters were made for.
    made_for: Option<Equalizer>,
    filters: [Option<Biquad>; 4],
    channels: [[State; 4]; 2],
}

impl EqualizerState {
    fn process(&mut self, eq: &Equalizer, rate: f32, bus: &mut [f32]) {
        if self.made_for != Some(*eq) {
            self.made_for = Some(*eq);
            let designs = [Biquad::low_shelf, Biquad::bell, Biquad::bell, Biquad::high_shelf];
            for ((filter, design), band) in self.filters.iter_mut().zip(designs).zip(eq.bands) {
                // A flat band costs nothing.
                *filter = (band.gain_db != 0.0)
                    .then(|| design(rate.into(), band.frequency.into(), band.gain_db.into(), band.q.into()));
            }
        }
        for frame in bus.as_chunks_mut::<2>().0 {
            for (sample, states) in frame.iter_mut().zip(&mut self.channels) {
                let mut value = f64::from(*sample);
                for (filter, state) in self.filters.iter().zip(states) {
                    if let Some(filter) = filter {
                        value = state.process(filter, value);
                    }
                }
                *sample = value as f32;
            }
        }
    }
}

/// Decibels to take off a sound of `level_db`.
fn reduction(compressor: &Compressor, level_db: f32) -> f32 {
    let over = level_db - compressor.threshold_db;
    let slope = 1.0 - 1.0 / compressor.ratio;
    if over <= -KNEE_DB / 2.0 {
        0.0
    } else if over < KNEE_DB / 2.0 {
        slope * (over + KNEE_DB / 2.0).powi(2) / (2.0 * KNEE_DB)
    } else {
        slope * over
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct CompressorState {
    level: Level,
    /// Current reduction, in decibels.
    reduction: f32,
}

impl CompressorState {
    fn process(&mut self, compressor: &Compressor, rate: f32, bus: &mut [f32]) {
        let fall = pace(LEVEL_HOLD_MS, rate);
        let (attack, release) = (pace(compressor.attack_ms, rate), pace(compressor.release_ms, rate));
        for [left, right] in bus.as_chunks_mut::<2>().0 {
            let level = self.level.follow(left.abs().max(right.abs()), fall);
            let target = reduction(compressor, to_db(level.max(1e-6)));
            self.reduction += (target - self.reduction) * if target > self.reduction { attack } else { release };
            let gain = from_db(compressor.makeup_db - self.reduction);
            (*left, *right) = (*left * gain, *right * gain);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct DuckingState {
    level: Level,
    /// Current reduction, in decibels.
    reduction: f32,
}

impl DuckingState {
    /// `key` is the level of the other track at each frame.
    fn process(&mut self, ducking: &Ducking, rate: f32, key: &[f32], bus: &mut [f32]) {
        let threshold = from_db(ducking.threshold_db);
        let fall = pace(LEVEL_HOLD_MS, rate);
        let (attack, release) = (pace(ducking.attack_ms, rate), pace(ducking.release_ms, rate));
        for (index, [left, right]) in bus.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let heard = self.level.follow(key.get(index).copied().unwrap_or(0.0), fall) > threshold;
            let (target, pace) = if heard { (ducking.amount_db, attack) } else { (0.0, release) };
            self.reduction += (target - self.reduction) * pace;
            let gain = from_db(-self.reduction);
            (*left, *right) = (*left * gain, *right * gain);
        }
    }
}

/// The effects of a track at work.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrackFx {
    gate: GateState,
    eq: EqualizerState,
    compressor: CompressorState,
    ducking: DuckingState,
}

impl TrackFx {
    /// Process interleaved stereo in place. `key` is the level, at each
    /// frame, of the track that ducks this one; empty when it is silent.
    pub fn process(&mut self, fx: &AudioFx, sample_rate: f64, key: &[f32], bus: &mut [f32]) {
        let rate = sample_rate as f32;
        if fx.gate.enabled {
            self.gate.process(&fx.gate, rate, bus);
        }
        if fx.eq.enabled {
            self.eq.process(&fx.eq, rate, bus);
        }
        if fx.compressor.enabled {
            self.compressor.process(&fx.compressor, rate, bus);
        }
        if fx.ducking.enabled {
            self.ducking.process(&fx.ducking, rate, key, bus);
        }
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::EqBand;

    use super::super::signals::{rms, sine};
    use super::*;

    const RATE: f64 = 48_000.0;

    fn process(fx: &AudioFx, key: &[f32], samples: &[f32]) -> Vec<f32> {
        let mut out = samples.to_vec();
        TrackFx::default().process(fx, RATE, key, &mut out);
        out
    }

    /// Gain between two sounds once settled, in decibels.
    fn gain_db(before: &[f32], after: &[f32]) -> f32 {
        let end = before.len() / 2;
        to_db(rms(&after[end..]) / rms(&before[end..]))
    }

    fn near(actual: f32, expected: f32, tolerance: f32) -> bool {
        (actual - expected).abs() <= tolerance
    }

    #[test]
    fn the_gate_mutes_what_stays_under_its_threshold() {
        let fx = AudioFx { gate: Gate { enabled: true, threshold_db: -40.0, release_ms: 50.0 }, ..Default::default() };
        let (voice, noise) = (sine(200.0, 0.3, 1.0), sine(3000.0, from_db(-50.0), 1.0));
        assert!(near(gain_db(&voice, &process(&fx, &[], &voice)), 0.0, 0.05));
        assert!(gain_db(&noise, &process(&fx, &[], &noise)) < -60.0);

        // Between the two levels of the hysteresis it stays as it was: open here.
        let fading = [sine(200.0, 0.3, 0.5), sine(200.0, from_db(-43.0), 1.0)].concat();
        assert!(near(gain_db(&fading, &process(&fx, &[], &fading)), 0.0, 0.1));
        // The start of a sound gets through.
        let start = [vec![0.0; 9600], sine(1000.0, 0.3, 0.1)].concat();
        let out = process(&fx, &[], &start);
        assert!(rms(&out[9600 + 480..9600 + 960]) > 0.19, "{}", rms(&out[9600 + 480..9600 + 960]));
    }

    #[test]
    fn each_band_of_the_equaliser_acts_around_its_frequency() {
        let gains_at = |bands: [f32; 4], frequency: f32| {
            let mut fx = AudioFx::default();
            fx.eq.enabled = true;
            for (band, gain_db) in fx.eq.bands.iter_mut().zip(bands) {
                *band = EqBand { gain_db, ..*band };
            }
            let sound = sine(frequency, 0.1, 0.5);
            gain_db(&sound, &process(&fx, &[], &sound))
        };
        // Low shelf at 100 Hz, bells at 400 and 3000 Hz, high shelf at 10 kHz.
        for (bands, frequency, expected) in [
            ([12.0, 0.0, 0.0, 0.0], 25.0, 12.0),
            ([12.0, 0.0, 0.0, 0.0], 3000.0, 0.0),
            ([0.0, -9.0, 0.0, 0.0], 400.0, -9.0),
            ([0.0, -9.0, 0.0, 0.0], 8000.0, 0.0),
            ([0.0, 0.0, 6.0, 0.0], 3000.0, 6.0),
            ([0.0, 0.0, 6.0, 0.0], 100.0, 0.0),
            ([0.0, 0.0, 0.0, -12.0], 19_000.0, -12.0),
            ([0.0, 0.0, 0.0, -12.0], 500.0, 0.0),
            ([0.0; 4], 1000.0, 0.0),
        ] {
            let gain = gains_at(bands, frequency);
            assert!(near(gain, expected, 0.6), "{bands:?} at {frequency} Hz: {gain} dB");
        }
    }

    #[test]
    fn the_compressor_turns_down_by_its_ratio_above_the_threshold() {
        let mut fx = AudioFx {
            compressor: Compressor { enabled: true, threshold_db: -20.0, ratio: 4.0, ..Default::default() },
            ..Default::default()
        };
        let gain = |level_db: f32, fx: &AudioFx| {
            let sound = sine(1000.0, from_db(level_db), 2.0);
            gain_db(&sound, &process(fx, &[], &sound))
        };
        assert!(near(gain(-30.0, &fx), 0.0, 0.05), "{}", gain(-30.0, &fx));
        // 12 dB over become 3: 9 less.
        assert!(near(gain(-8.0, &fx), -9.0, 0.3), "{}", gain(-8.0, &fx));
        fx.compressor.makeup_db = 5.0;
        assert!(near(gain(-8.0, &fx), -4.0, 0.3), "{}", gain(-8.0, &fx));
    }

    #[test]
    fn ducking_follows_the_other_track() {
        let fx = AudioFx {
            ducking: Ducking { enabled: true, threshold_db: -30.0, amount_db: 15.0, ..Default::default() },
            ..Default::default()
        };
        let music = sine(300.0, 0.4, 4.0);
        // The voice speaks during the second second, then only breathes.
        let mut key = vec![0.0; 48_000];
        key.extend(sine(150.0, 0.5, 1.0).iter().step_by(2).map(|sample| sample.abs()));
        key.extend(vec![from_db(-45.0); 96_000]);
        let out = process(&fx, &key, &music);
        let gain = |from: f32, to: f32| {
            let part = (from * 96_000.0) as usize..(to * 96_000.0) as usize;
            to_db(rms(&out[part.clone()]) / rms(&music[part]))
        };
        assert!(near(gain(0.1, 0.9), 0.0, 0.01));
        assert!(near(gain(1.6, 1.95), -15.0, 0.2), "{}", gain(1.6, 1.95));
        // Down quickly, back slowly.
        assert!(gain(1.2, 1.3) < -13.0 && (-14.0..-6.0).contains(&gain(2.1, 2.2)));
        assert!(near(gain(3.9, 4.0), 0.0, 1.0), "{}", gain(3.9, 4.0));
    }

    #[test]
    fn the_result_does_not_depend_on_the_blocks_and_all_off_changes_nothing() {
        let sound = [sine(120.0, 0.8, 0.3), sine(4000.0, 0.02, 0.3), sine(700.0, 0.5, 0.3)].concat();
        assert_eq!(process(&AudioFx::default(), &[], &sound), sound);

        let mut fx = AudioFx::default();
        (fx.gate.enabled, fx.eq.enabled, fx.compressor.enabled) = (true, true, true);
        fx.eq.bands[1].gain_db = 6.0;
        let whole = process(&fx, &[], &sound);
        let mut state = TrackFx::default();
        let mut cut = sound.clone();
        cut.chunks_mut(514).for_each(|block| state.process(&fx, RATE, &[], block));
        assert_eq!(cut, whole);
    }
}
