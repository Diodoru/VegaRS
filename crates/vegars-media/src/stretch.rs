//! Time-stretching that keeps the pitch (WSOLA).
//!
//! Playing audio faster or slower by resampling shifts its pitch. WSOLA
//! (waveform similarity overlap-add) instead rebuilds the sound from short
//! windows of the original taken at a different pace. Each window is placed
//! where it lines up best with the end of the previous one, so periodic
//! sounds keep their period — their pitch — whatever the speed.

/// Window length, in frames (about 21 ms at 48 kHz).
const WINDOW: usize = 1024;
/// Distance between two windows in the output.
const HOP: usize = WINDOW / 2;
/// How far around its ideal position a window may be moved to line up.
const TOLERANCE: i64 = 384;
/// The similarity search looks at one lag in `LAG_STEP` and one sample in `STRIDE`.
const LAG_STEP: usize = 2;
const STRIDE: usize = 4;

/// Stretch interleaved stereo audio so that it plays `rate` times faster
/// (slower below 1) at the same pitch. The result holds about
/// `frames / rate` frames.
pub fn time_stretch(input: &[i16], rate: f64) -> Vec<i16> {
    let frames = input.len() / 2;
    let rate = rate.clamp(0.05, 20.0);
    let out_frames = (frames as f64 / rate).round() as usize;
    if frames == 0 || out_frames == 0 {
        return Vec::new();
    }
    if (rate - 1.0).abs() < 1e-9 {
        return input[..frames * 2].to_vec();
    }
    // A mono mix decides where windows go; both channels then move together.
    let mono: Vec<f32> =
        input.as_chunks::<2>().0.iter().map(|frame| (f32::from(frame[0]) + f32::from(frame[1])) * 0.5).collect();
    let sample = |frame: i64, channel: usize| -> f32 {
        if frame < 0 || frame as usize >= frames {
            0.0
        } else {
            f32::from(input[frame as usize * 2 + channel])
        }
    };
    let window: Vec<f32> =
        (0..WINDOW).map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / WINDOW as f32).cos()).collect();

    let mut out = vec![0.0_f32; (out_frames + WINDOW) * 2];
    let last_start = frames as i64 - 1;
    // Where the previous window was taken in the input.
    let mut previous: i64 = 0;
    let mut index = 0;
    while index * HOP < out_frames {
        let ideal = ((index * HOP) as f64 * rate).round() as i64;
        let position = if index == 0 { 0 } else { best_position(&mono, ideal, previous + HOP as i64) };
        let position = position.clamp(0, last_start.max(0));
        for (n, weight) in window.iter().enumerate() {
            // The very first half window has nothing to overlap with: keep it whole.
            let weight = if index == 0 && n < HOP { 1.0 } else { *weight };
            let at = (index * HOP + n) * 2;
            out[at] += weight * sample(position + n as i64, 0);
            out[at + 1] += weight * sample(position + n as i64, 1);
        }
        previous = position;
        index += 1;
    }
    out.truncate(out_frames * 2);
    out.into_iter().map(|value| value.round().clamp(-32_768.0, 32_767.0) as i16).collect()
}

/// The input position near `ideal` whose content is most similar to what
/// naturally follows the previous window (`natural`), so that the two
/// overlap without a phase jump.
fn best_position(mono: &[f32], ideal: i64, natural: i64) -> i64 {
    let frames = mono.len() as i64;
    if natural < 0 || natural + HOP as i64 > frames {
        return ideal;
    }
    let reference = &mono[natural as usize..natural as usize + HOP];
    let mut best = (f32::NEG_INFINITY, ideal);
    let mut lag = -TOLERANCE;
    while lag <= TOLERANCE {
        let candidate = ideal + lag;
        if candidate >= 0 && candidate + HOP as i64 <= frames {
            let segment = &mono[candidate as usize..candidate as usize + HOP];
            let score: f32 = reference.iter().zip(segment).step_by(STRIDE).map(|(a, b)| a * b).sum();
            // Among equally good positions, stay closest to the ideal one.
            if score > best.0 || (score == best.0 && lag.abs() < (best.1 - ideal).abs()) {
                best = (score, candidate);
            }
        }
        lag += LAG_STEP as i64;
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    /// A stereo sine at half scale.
    fn sine(frequency: f64, seconds: f64) -> Vec<i16> {
        (0..(RATE * seconds) as usize)
            .flat_map(|n| {
                let value = ((n as f64 * frequency * std::f64::consts::TAU / RATE).sin() * 16_384.0) as i16;
                [value, value]
            })
            .collect()
    }

    /// Frequency of the left channel, from its upward zero crossings.
    fn frequency(samples: &[i16]) -> f64 {
        let left: Vec<i16> = samples.as_chunks::<2>().0.iter().map(|frame| frame[0]).collect();
        let crossings = left.windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
        crossings as f64 / (left.len() as f64 / RATE)
    }

    fn rms(samples: &[i16]) -> f64 {
        (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt() / 32_768.0
    }

    #[test]
    fn the_length_changes_and_the_pitch_does_not() {
        let input = sine(440.0, 2.0);
        for rate in [0.25, 0.5, 0.8, 1.5, 2.0, 4.0] {
            let output = time_stretch(&input, rate);
            let seconds = output.len() as f64 / 2.0 / RATE;
            assert!((seconds - 2.0 / rate).abs() < 0.001, "rate {rate}: {seconds} s");
            // Away from the very ends, where windows run out of input.
            let middle = &output[output.len() / 8..output.len() * 7 / 8];
            let pitch = frequency(middle);
            assert!((pitch - 440.0).abs() < 6.0, "rate {rate}: {pitch} Hz");
            let level = rms(middle);
            assert!((level - 0.3536).abs() < 0.03, "rate {rate}: level {level}");
        }
    }

    #[test]
    fn resampling_would_have_shifted_the_pitch() {
        // The reference point of the test above: plain speed change doubles the frequency.
        let input = sine(440.0, 1.0);
        let resampled: Vec<i16> =
            input.as_chunks::<2>().0.iter().step_by(2).flat_map(|frame| [frame[0], frame[1]]).collect();
        assert!((frequency(&resampled) - 880.0).abs() < 6.0);
    }

    #[test]
    fn channels_stay_separate_and_unit_rate_is_untouched() {
        // Left: 300 Hz, right: silence.
        let input: Vec<i16> = sine(300.0, 1.0).as_chunks::<2>().0.iter().flat_map(|frame| [frame[0], 0]).collect();
        let output = time_stretch(&input, 2.0);
        assert!(output.as_chunks::<2>().0.iter().all(|frame| frame[1] == 0));
        assert!((frequency(&output[4096..output.len() - 4096]) - 300.0).abs() < 6.0);

        assert_eq!(time_stretch(&input, 1.0), input);
        assert!(time_stretch(&[], 2.0).is_empty());
    }

    #[test]
    fn a_complex_sound_keeps_its_components() {
        // Two tones a fifth apart: the stretched sound still crosses zero at
        // the pace of the mix, and keeps its energy.
        let (low, high) = (sine(220.0, 2.0), sine(330.0, 2.0));
        let input: Vec<i16> = low.iter().zip(&high).map(|(a, b)| a / 2 + b / 2).collect();
        let output = time_stretch(&input, 0.5);
        let middle = &output[output.len() / 8..output.len() * 7 / 8];
        let reference = &input[input.len() / 8..input.len() * 7 / 8];
        assert!(
            (frequency(middle) - frequency(reference)).abs() < 8.0,
            "{} vs {}",
            frequency(middle),
            frequency(reference)
        );
        assert!((rms(middle) - rms(reference)).abs() < 0.03);
    }
}
