//! Chroma key: make a background colour, green most often, transparent.
//!
//! [`ChromaKey::apply`] is the reference of the shader of the same name.

use serde::{Deserialize, Serialize};

/// Weights of red, green and blue in the luma (BT.709).
pub(crate) const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromaKey {
    pub enabled: bool,
    /// The colour to remove, RGB in `0..=1`.
    pub color: [f32; 3],
    /// How different from it a colour can be and still be removed.
    pub tolerance: f32,
    /// From there, how much further colours become opaque.
    pub softness: f32,
    /// How much of the light the background casts on the subject is removed.
    pub spill: f32,
}

impl Default for ChromaKey {
    /// Off, on the green of most green screens.
    fn default() -> Self {
        Self { enabled: false, color: [0.0, 0.69, 0.25], tolerance: 0.12, softness: 0.08, spill: 0.7 }
    }
}

/// The colour of `rgb` whatever its brightness: its distance to grey towards
/// blue and towards red.
pub fn chroma([r, g, b]: [f32; 3]) -> [f32; 2] {
    let luma = LUMA[0] * r + LUMA[1] * g + LUMA[2] * b;
    [(b - luma) / 1.8556, (r - luma) / 1.5748]
}

/// Smooth progress from 0 at `low` to 1 at `high`.
pub(crate) fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl ChromaKey {
    pub const TOLERANCE_RANGE: (f32, f32) = (0.0, 0.5);
    pub const SOFTNESS_RANGE: (f32, f32) = (0.0, 0.5);

    /// Every parameter brought back inside its range.
    pub fn clamped(self) -> Self {
        Self {
            enabled: self.enabled,
            color: self.color.map(|channel| channel.clamp(0.0, 1.0)),
            tolerance: self.tolerance.clamp(Self::TOLERANCE_RANGE.0, Self::TOLERANCE_RANGE.1),
            softness: self.softness.clamp(Self::SOFTNESS_RANGE.0, Self::SOFTNESS_RANGE.1),
            spill: self.spill.clamp(0.0, 1.0),
        }
    }

    /// `rgb` without the light of the background, and its opacity.
    pub fn apply(&self, rgb: [f32; 3]) -> ([f32; 3], f32) {
        if !self.enabled {
            return (rgb, 1.0);
        }
        let ([cb, cr], [kb, kr]) = (chroma(rgb), chroma(self.color));
        let distance = (cb - kb).hypot(cr - kr);
        let alpha = smoothstep(self.tolerance, self.tolerance + self.softness.max(0.001), distance);
        let strength = kb.hypot(kr);
        if strength < 0.001 {
            return (rgb, alpha);
        }
        // Only what is more of the colour of the background than of any other
        // is taken away: skin and hair keep theirs.
        let (ub, ur) = (kb / strength, kr / strength);
        let along = cb * ub + cr * ur;
        let across = (cb * ur - cr * ub).abs();
        let excess = (along - across).max(0.0) * self.spill;
        let (cb, cr) = (cb - ub * excess, cr - ur * excess);
        let luma = LUMA[0] * rgb[0] + LUMA[1] * rgb[1] + LUMA[2] * rgb[2];
        let (r, b) = (luma + 1.5748 * cr, luma + 1.8556 * cb);
        let g = (luma - LUMA[0] * r - LUMA[2] * b) / LUMA[1];
        ([r, g, b].map(|channel| channel.clamp(0.0, 1.0)), alpha)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_background_goes_and_the_subject_stays() {
        let key = ChromaKey { enabled: true, ..Default::default() };
        let alpha = |rgb| key.apply(rgb).1;
        // The background, and the same less well lit.
        for green in [[0.0, 0.69, 0.25], [0.05, 0.6, 0.22], [0.02, 0.5, 0.18]] {
            assert!(alpha(green) < 0.05, "{green:?}: {}", alpha(green));
        }
        for kept in [[0.85, 0.65, 0.52], [0.1, 0.1, 0.1], [1.0; 3], [0.7, 0.1, 0.1], [0.1, 0.2, 0.7]] {
            assert_eq!(alpha(kept), 1.0, "{kept:?}");
        }
        assert_eq!(ChromaKey::default().apply([0.0, 0.69, 0.25]), ([0.0, 0.69, 0.25], 1.0));
    }

    #[test]
    fn the_green_cast_is_removed_without_changing_the_rest() {
        let key = ChromaKey { enabled: true, spill: 1.0, ..Default::default() };
        // Grey hair lit by the background becomes greyer, at the same luma.
        let (hair, _) = key.apply([0.45, 0.60, 0.50]);
        let spread =
            |rgb: [f32; 3]| rgb.iter().fold(0.0_f32, |m, c| m.max(*c)) - rgb.iter().fold(1.0_f32, |m, c| m.min(*c));
        assert!(spread(hair) < 0.05, "{hair:?}");
        let (skin, _) = key.apply([0.85, 0.65, 0.52]);
        assert!(skin.iter().zip([0.85, 0.65, 0.52]).all(|(a, b)| (a - b).abs() < 1e-4), "{skin:?}");
    }
}
