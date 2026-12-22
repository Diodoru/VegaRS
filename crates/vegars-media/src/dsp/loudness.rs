//! Loudness as people hear it, measured the way broadcasters and video
//! platforms do (ITU-R BS.1770, EBU R 128).

use super::biquad::{Biquad, State};

/// The only rate the filters below are for: the rate of exports.
const SAMPLE_RATE: usize = 48_000;
/// Frames in a tenth of a second. Levels are measured over four of them.
const STEP: usize = SAMPLE_RATE / 10;
const STEPS_PER_BLOCK: usize = 4;
/// Quieter blocks are silence.
const ABSOLUTE_GATE: f64 = -70.0;
/// Blocks this much quieter than the average do not count.
const RELATIVE_GATE: f64 = -10.0;

/// The two filters that imitate the ear: the effect of the head, and low
/// frequencies that count less.
const EAR: [Biquad; 2] = [
    Biquad {
        b: [1.535_124_859_586_97, -2.691_696_189_406_38, 1.198_392_810_852_85],
        a: [-1.690_659_293_182_41, 0.732_480_774_215_85],
    },
    Biquad { b: [1.0, -2.0, 1.0], a: [-1.990_047_454_833_98, 0.990_072_250_366_21] },
];

fn to_lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

/// Measures a whole stereo programme at 48 kHz.
#[derive(Default)]
pub struct LoudnessMeter {
    filters: [[State; 2]; 2],
    /// Energy of each tenth of a second.
    steps: Vec<f64>,
    current: f64,
    frames: usize,
}

impl LoudnessMeter {
    /// Take interleaved stereo that follows what was already given.
    pub fn push(&mut self, interleaved: &[f32]) {
        for frame in interleaved.as_chunks::<2>().0 {
            for (sample, states) in frame.iter().zip(&mut self.filters) {
                let heard = EAR
                    .iter()
                    .zip(states)
                    .fold(f64::from(*sample), |value, (filter, state)| state.process(filter, value));
                self.current += heard * heard;
            }
            self.frames += 1;
            if self.frames == STEP {
                self.steps.push(self.current / STEP as f64);
                (self.current, self.frames) = (0.0, 0);
            }
        }
    }

    /// Loudness of everything heard so far, in LUFS. `None` for silence, and
    /// for less than four tenths of a second.
    pub fn integrated(&self) -> Option<f32> {
        let blocks: Vec<f64> =
            self.steps.windows(STEPS_PER_BLOCK).map(|steps| steps.iter().sum::<f64>() / steps.len() as f64).collect();
        let mean_above = |gate: f64| {
            let (sum, count) = blocks
                .iter()
                .filter(|energy| to_lufs(**energy) > gate)
                .fold((0.0, 0), |(sum, count), energy| (sum + energy, count + 1));
            (count > 0).then(|| sum / f64::from(count))
        };
        let average = mean_above(ABSOLUTE_GATE)?;
        let gate = (to_lufs(average) + RELATIVE_GATE).max(ABSOLUTE_GATE);
        mean_above(gate).map(|energy| to_lufs(energy) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::super::from_db;
    use super::super::signals::sine;
    use super::*;

    fn measure(samples: &[f32]) -> Option<f32> {
        let mut meter = LoudnessMeter::default();
        samples.chunks(1001 * 2).for_each(|block| meter.push(block));
        meter.integrated()
    }

    #[test]
    fn reference_tones_read_as_the_standard_says() {
        // EBU Tech 3341: 1 kHz in both channels at -23 and -33 dBFS.
        for level in [-23.0, -33.0] {
            let loudness = measure(&sine(1000.0, from_db(level), 5.0)).unwrap();
            assert!((loudness - level).abs() < 0.1, "{loudness}");
        }
        assert_eq!(measure(&vec![0.0; 96_000]), None);
        assert_eq!(measure(&sine(1000.0, 0.5, 0.3)), None);
    }

    #[test]
    fn quiet_passages_do_not_lower_the_result() {
        // The third case of the same document: 10 s, 60 s and 10 s.
        let part = |level: f32, seconds: f32| sine(1000.0, from_db(level), seconds);
        let programme = [part(-36.0, 5.0), part(-23.0, 30.0), part(-36.0, 5.0), vec![0.0; 960_000]].concat();
        let loudness = measure(&programme).unwrap();
        assert!((loudness + 23.0).abs() < 0.1, "{loudness}");
    }

    #[test]
    fn the_result_agrees_with_ffmpeg() {
        // Something less regular than a tone: a moving mix of frequencies.
        let samples: Vec<f32> = (0..48_000 * 12)
            .flat_map(|n| {
                let time = n as f32 / 48_000.0;
                let swell = 0.05 + 0.4 * (time * 0.9).sin().powi(2);
                let tone = |frequency: f32| (time * frequency * std::f32::consts::TAU).sin();
                [swell * (tone(90.0) + 0.5 * tone(3100.0)) * 0.6, swell * (tone(700.0) + 0.7 * tone(9000.0)) * 0.5]
            })
            .collect();
        let path = crate::testutil::temp_path("loudness.wav");
        let pcm: Vec<i16> = samples.iter().map(|sample| (sample * 32_767.0) as i16).collect();
        crate::testutil::write_wav(&path, 48_000, 2, &pcm);
        let reference = crate::testutil::loudness_of(&path);
        std::fs::remove_file(&path).unwrap();
        let Some(reference) = reference else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let loudness = measure(&samples).unwrap();
        assert!((loudness - reference).abs() < 0.15, "{loudness} here, {reference} for FFmpeg");
    }
}
