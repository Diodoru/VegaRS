//! Masks: the part of a picture that is shown, or that an adjustment event
//! changes.
//!
//! [`Mask::coverage`] is the reference of the shader of the same name.

use serde::{Deserialize, Serialize};

use crate::keying::smoothstep;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaskShape {
    /// No mask: everything is shown.
    #[default]
    None,
    Ellipse,
    Rectangle,
}

/// Positions and sizes are fractions of the picture the mask is on: that of
/// the event, before its pan/crop, or the frame for an adjustment event.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mask {
    pub shape: MaskShape,
    /// From `[0, 0]`, the top left corner, to `[1, 1]`.
    pub center: [f32; 2],
    pub size: [f32; 2],
    /// Clockwise, in degrees.
    pub rotation: f32,
    /// Width of the soft edge, as a fraction of the height of the picture.
    pub feather: f32,
    /// Show what is outside of the shape instead.
    pub inverted: bool,
}

impl Default for Mask {
    fn default() -> Self {
        Self { shape: MaskShape::None, center: [0.5; 2], size: [0.5; 2], rotation: 0.0, feather: 0.05, inverted: false }
    }
}

impl Mask {
    /// The centre can be a little out of the picture.
    pub const CENTER_RANGE: (f32, f32) = (-0.5, 1.5);
    pub const SIZE_RANGE: (f32, f32) = (0.01, 3.0);
    pub const FEATHER_RANGE: (f32, f32) = (0.0, 1.0);

    /// Every parameter brought back inside its range.
    pub fn clamped(self) -> Self {
        Self {
            center: self.center.map(|value| value.clamp(Self::CENTER_RANGE.0, Self::CENTER_RANGE.1)),
            size: self.size.map(|value| value.clamp(Self::SIZE_RANGE.0, Self::SIZE_RANGE.1)),
            rotation: self.rotation.clamp(-360.0, 360.0),
            feather: self.feather.clamp(Self::FEATHER_RANGE.0, Self::FEATHER_RANGE.1),
            ..self
        }
    }

    /// How much of the picture shows at `[x, y]`, from 0 to 1, in a picture of
    /// aspect ratio `aspect`.
    pub fn coverage(&self, [x, y]: [f32; 2], aspect: f32) -> f32 {
        // In units of the height of the picture, so that circles are round.
        let (dx, dy) = ((x - self.center[0]) * aspect, y - self.center[1]);
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (px, py) = (dx * cos + dy * sin, dy * cos - dx * sin);
        let half = [self.size[0] * aspect / 2.0, self.size[1] / 2.0];
        // Distance to the edge, negative inside.
        let distance = match self.shape {
            MaskShape::None => return 1.0,
            MaskShape::Ellipse => ((px / half[0]).hypot(py / half[1]) - 1.0) * half[0].min(half[1]),
            MaskShape::Rectangle => (px.abs() - half[0]).max(py.abs() - half[1]),
        };
        let soft = self.feather.max(1e-4) / 2.0;
        let inside = 1.0 - smoothstep(-soft, soft, distance);
        if self.inverted {
            1.0 - inside
        } else {
            inside
        }
    }

    /// The mask `t` of the way from `self` to `other`. Its shape changes at the end.
    pub fn lerp(&self, other: &Mask, t: f32) -> Mask {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let pair = |a: [f32; 2], b: [f32; 2]| [mix(a[0], b[0]), mix(a[1], b[1])];
        Mask {
            center: pair(self.center, other.center),
            size: pair(self.size, other.size),
            rotation: mix(self.rotation, other.rotation),
            feather: mix(self.feather, other.feather),
            ..*self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f32 = 16.0 / 9.0;

    #[test]
    fn a_mask_shows_what_is_inside_its_shape() {
        let ellipse = Mask { shape: MaskShape::Ellipse, feather: 0.0, ..Default::default() };
        let rectangle = Mask { shape: MaskShape::Rectangle, ..ellipse };
        // The corner of the box is out of the ellipse that fits in it.
        let corner = [0.27, 0.27];
        assert_eq!((ellipse.coverage([0.5; 2], WIDE), ellipse.coverage(corner, WIDE)), (1.0, 0.0));
        assert_eq!((rectangle.coverage(corner, WIDE), rectangle.coverage([0.2, 0.5], WIDE)), (1.0, 0.0));
        let outside = Mask { inverted: true, ..rectangle };
        assert_eq!((outside.coverage(corner, WIDE), outside.coverage([0.2, 0.5], WIDE)), (0.0, 1.0));
        assert_eq!(Mask::default().coverage([9.0; 2], WIDE), 1.0);
    }

    #[test]
    fn turning_and_softening_a_mask() {
        // A wide bar standing up once turned.
        let bar =
            Mask { shape: MaskShape::Rectangle, size: [0.5, 0.1], rotation: 90.0, feather: 0.0, ..Default::default() };
        assert_eq!((bar.coverage([0.5, 0.2], WIDE), bar.coverage([0.7, 0.5], WIDE)), (1.0, 0.0));
        let soft = Mask { shape: MaskShape::Rectangle, feather: 0.2, ..Default::default() };
        let edge = soft.coverage([0.5, 0.25], WIDE);
        assert!((edge - 0.5).abs() < 1e-5, "{edge}");
        assert_eq!((soft.coverage([0.5, 0.36], WIDE), soft.coverage([0.5, 0.14], WIDE)), (1.0, 0.0));
    }
}
