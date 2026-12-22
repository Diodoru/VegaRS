//! Per-event video effects (colour grading and blur).
//!
//! The parameters are stored on each event and will be consumed by the GPU
//! shaders. [`VideoFx::grade`] is the reference implementation of the colour
//! maths: the shaders must produce the same result.

use serde::{Deserialize, Serialize};

use crate::keyframe::{Interpolation, Keyframe};
use crate::keying::ChromaKey;
use crate::lut::LutUse;
use crate::mask::Mask;
use crate::time::Time;

/// Settings missing from a project file, because they did not exist when it
/// was saved, are neutral.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoFx {
    /// Exposure in stops.
    pub exposure: f32,
    /// Contrast around mid grey; 0 is neutral.
    pub contrast: f32,
    /// Saturation; 1 is neutral, 0 is greyscale.
    pub saturation: f32,
    /// White balance from cool (negative) to warm (positive).
    pub temperature: f32,
    /// White balance from green (negative) to magenta (positive).
    pub tint: f32,
    /// Gaussian blur radius, in pixels at project resolution.
    pub blur: f32,
    /// Balance of the dark, middle and light tones.
    pub wheels: Wheels,
    /// Has no effect on adjustment events, which have nothing behind them.
    pub key: ChromaKey,
    pub mask: Mask,
    pub lut: Option<LutUse>,
}

/// Red, green and blue added to the dark tones (`lift`), bent in the middle ones
/// (`gamma`) and multiplied in the light ones (`gain`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wheels {
    pub lift: [f32; 3],
    pub gamma: [f32; 3],
    pub gain: [f32; 3],
}

impl Default for Wheels {
    fn default() -> Self {
        Self { lift: [0.0; 3], gamma: [1.0; 3], gain: [1.0; 3] }
    }
}

impl Wheels {
    pub const LIFT_RANGE: (f32, f32) = (-0.5, 0.5);
    pub const GAMMA_RANGE: (f32, f32) = (0.2, 4.0);
    pub const GAIN_RANGE: (f32, f32) = (0.0, 4.0);

    fn clamped(self) -> Self {
        let clamp = |values: [f32; 3], range: (f32, f32)| values.map(|value| value.clamp(range.0, range.1));
        Self {
            lift: clamp(self.lift, Self::LIFT_RANGE),
            gamma: clamp(self.gamma, Self::GAMMA_RANGE),
            gain: clamp(self.gain, Self::GAIN_RANGE),
        }
    }

    fn apply(&self, value: f32, channel: usize) -> f32 {
        let lifted = value + self.lift[channel] * (1.0 - value);
        (lifted * self.gain[channel]).max(0.0).powf(1.0 / self.gamma[channel])
    }
}

impl Default for VideoFx {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 0.0,
            saturation: 1.0,
            temperature: 0.0,
            tint: 0.0,
            blur: 0.0,
            wheels: Wheels::default(),
            key: ChromaKey::default(),
            mask: Mask::default(),
            lut: None,
        }
    }
}

impl VideoFx {
    pub const EXPOSURE_RANGE: (f32, f32) = (-3.0, 3.0);
    pub const CONTRAST_RANGE: (f32, f32) = (-1.0, 1.0);
    pub const SATURATION_RANGE: (f32, f32) = (0.0, 2.0);
    pub const TEMPERATURE_RANGE: (f32, f32) = (-1.0, 1.0);
    pub const TINT_RANGE: (f32, f32) = (-1.0, 1.0);
    pub const BLUR_RANGE: (f32, f32) = (0.0, 100.0);

    /// Strength of the white balance shift at full temperature or tint.
    const BALANCE_STRENGTH: f32 = 0.3;

    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// Every parameter brought back inside its range.
    pub fn clamped(self) -> Self {
        let clamp = |value: f32, range: (f32, f32)| value.clamp(range.0, range.1);
        Self {
            exposure: clamp(self.exposure, Self::EXPOSURE_RANGE),
            contrast: clamp(self.contrast, Self::CONTRAST_RANGE),
            saturation: clamp(self.saturation, Self::SATURATION_RANGE),
            temperature: clamp(self.temperature, Self::TEMPERATURE_RANGE),
            tint: clamp(self.tint, Self::TINT_RANGE),
            blur: clamp(self.blur, Self::BLUR_RANGE),
            wheels: self.wheels.clamped(),
            key: self.key.clamped(),
            mask: self.mask.clamped(),
            lut: self.lut.map(|lut| LutUse { amount: lut.amount.clamp(0.0, 1.0), ..lut }),
        }
    }

    /// The effects `t` of the way from `self` to `other`. What is on or off
    /// changes at the end.
    pub fn lerp(&self, other: &VideoFx, t: f32) -> VideoFx {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let mix3 = |a: [f32; 3], b: [f32; 3]| [0, 1, 2].map(|channel| mix(a[channel], b[channel]));
        // A motion that overshoots must not leave the ranges.
        VideoFx {
            exposure: mix(self.exposure, other.exposure),
            contrast: mix(self.contrast, other.contrast),
            saturation: mix(self.saturation, other.saturation),
            temperature: mix(self.temperature, other.temperature),
            tint: mix(self.tint, other.tint),
            blur: mix(self.blur, other.blur),
            wheels: Wheels {
                lift: mix3(self.wheels.lift, other.wheels.lift),
                gamma: mix3(self.wheels.gamma, other.wheels.gamma),
                gain: mix3(self.wheels.gain, other.wheels.gain),
            },
            key: ChromaKey {
                enabled: self.key.enabled,
                color: mix3(self.key.color, other.key.color),
                tolerance: mix(self.key.tolerance, other.key.tolerance),
                softness: mix(self.key.softness, other.key.softness),
                spill: mix(self.key.spill, other.key.spill),
            },
            mask: self.mask.lerp(&other.mask, t),
            lut: self.lut.map(|lut| match other.lut.filter(|next| next.id == lut.id) {
                Some(next) => LutUse { amount: mix(lut.amount, next.amount), ..lut },
                None => lut,
            }),
        }
        .clamped()
    }

    /// Apply the colour grade to an RGB value in `0..=1`. Order: exposure,
    /// white balance, wheels, contrast, saturation. Blur and masks are spatial
    /// and have no effect on a single colour; the LUT comes after.
    pub fn grade(&self, rgb: [f32; 3]) -> [f32; 3] {
        let gain = 2.0_f32.powf(self.exposure);
        let balance = [
            1.0 + Self::BALANCE_STRENGTH * self.temperature,
            1.0 - Self::BALANCE_STRENGTH * self.tint,
            1.0 - Self::BALANCE_STRENGTH * self.temperature,
        ];
        let mut out = [0.0; 3];
        for channel in 0..3 {
            let balanced = self.wheels.apply(rgb[channel] * gain * balance[channel], channel);
            out[channel] = (balanced - 0.5) * (1.0 + self.contrast) + 0.5;
        }
        let luma = 0.2126 * out[0] + 0.7152 * out[1] + 0.0722 * out[2];
        out.map(|value| (luma + (value - luma) * self.saturation).clamp(0.0, 1.0))
    }
}

/// The effects of an event at one of its instants.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxKey {
    /// Position of the keyframe, from the start of the event.
    pub time: Time,
    pub fx: VideoFx,
    /// Shape of the change from this keyframe to the next.
    pub interpolation: Interpolation,
}

impl Keyframe for FxKey {
    type Value = VideoFx;

    fn time(&self) -> Time {
        self.time
    }

    fn value(&self) -> VideoFx {
        self.fx
    }

    fn interpolation(&self) -> Interpolation {
        self.interpolation
    }

    fn mix(from: &VideoFx, to: &VideoFx, t: f32) -> VideoFx {
        from.lerp(to, t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn wheels_act_on_the_tones_they_are_for() {
        let grade = |wheels, value| VideoFx { wheels, ..Default::default() }.grade([value; 3])[0];
        let lift = Wheels { lift: [0.2; 3], ..Default::default() };
        assert!((grade(lift, 0.0) - 0.2).abs() < 1e-6 && (grade(lift, 1.0) - 1.0).abs() < 1e-6);
        let gain = Wheels { gain: [0.5; 3], ..Default::default() };
        assert_eq!((grade(gain, 0.0), grade(gain, 1.0)), (0.0, 0.5));
        let gamma = Wheels { gamma: [2.0; 3], ..Default::default() };
        assert_eq!((grade(gamma, 0.0), grade(gamma, 1.0)), (0.0, 1.0));
        assert!((grade(gamma, 0.25) - 0.5).abs() < 1e-6);
        // Each channel is on its own.
        let warm = VideoFx { wheels: Wheels { gain: [1.0, 0.8, 0.5], ..Default::default() }, ..Default::default() };
        let [r, g, b] = warm.grade([0.8; 3]);
        assert!((r - 0.8).abs() < 1e-6 && (g - 0.64).abs() < 1e-6 && (b - 0.4).abs() < 1e-6);
    }

    #[test]
    fn settings_unknown_to_an_older_version_are_neutral() {
        let old: VideoFx = serde_json::from_str(r#"{ "exposure": 1.5, "contrast": 0.2 }"#).unwrap();
        assert_eq!(old, VideoFx { exposure: 1.5, contrast: 0.2, ..Default::default() });
    }

    #[test]
    fn neutral_settings_change_nothing() {
        let fx = VideoFx::default();
        assert!(fx.is_neutral());
        assert!(close(fx.grade([0.2, 0.5, 0.8]), [0.2, 0.5, 0.8]));
    }

    #[test]
    fn exposure_is_in_stops() {
        let fx = VideoFx { exposure: 1.0, ..Default::default() };
        assert!(close(fx.grade([0.1, 0.2, 0.3]), [0.2, 0.4, 0.6]));
        assert!(close(fx.grade([0.9, 0.9, 0.9]), [1.0, 1.0, 1.0]));
    }

    #[test]
    fn zero_saturation_is_greyscale_and_contrast_pivots_on_mid_grey() {
        let grey = VideoFx { saturation: 0.0, ..Default::default() }.grade([1.0, 0.0, 0.0]);
        assert!(close(grey, [0.2126, 0.2126, 0.2126]));

        let contrast = VideoFx { contrast: 1.0, ..Default::default() };
        assert!(close(contrast.grade([0.5, 0.5, 0.5]), [0.5, 0.5, 0.5]));
        assert!(close(contrast.grade([0.6, 0.6, 0.6]), [0.7, 0.7, 0.7]));
    }

    #[test]
    fn temperature_and_tint_shift_the_balance() {
        let warm = VideoFx { temperature: 1.0, ..Default::default() }.grade([0.5, 0.5, 0.5]);
        assert!(warm[0] > warm[1] && warm[1] > warm[2]);
        let magenta = VideoFx { tint: 1.0, ..Default::default() }.grade([0.5, 0.5, 0.5]);
        assert!(magenta[1] < magenta[0] && magenta[0] == magenta[2]);
    }

    #[test]
    fn clamping_keeps_parameters_in_range() {
        let wild = VideoFx {
            exposure: 9.0,
            contrast: -4.0,
            saturation: 5.0,
            temperature: 2.0,
            tint: -2.0,
            blur: -1.0,
            ..Default::default()
        };
        let expected = VideoFx {
            exposure: 3.0,
            contrast: -1.0,
            saturation: 2.0,
            temperature: 1.0,
            tint: -1.0,
            blur: 0.0,
            ..Default::default()
        };
        assert_eq!(wild.clamped(), expected);
    }
}
