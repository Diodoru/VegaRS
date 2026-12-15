//! Event pan/crop: where the picture of a video event sits in the frame.
//!
//! [`Transform2D::place`] is the reference geometry: the GPU compositor
//! feeds the same matrix ([`Transform2D::matrix`]) to its vertex shader.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform2D {
    /// Offset of the picture centre from the frame centre, as a fraction of
    /// the frame size: `[0.5, 0.0]` puts the centre on the right edge.
    /// Positive Y goes down.
    pub position: [f32; 2],
    /// Horizontal and vertical zoom factors; `[1, 1]` fits the whole picture
    /// inside the frame. Projects saved with a single factor still load.
    #[serde(deserialize_with = "scale_from_number_or_pair")]
    pub scale: [f32; 2],
    /// Clockwise rotation, in degrees.
    pub rotation: f32,
}

/// Read a scale written either as `[x, y]` or, by earlier versions, as one number.
fn scale_from_number_or_pair<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<[f32; 2], D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scale {
        Uniform(f32),
        Pair([f32; 2]),
    }
    Ok(match Scale::deserialize(deserializer)? {
        Scale::Uniform(scale) => [scale, scale],
        Scale::Pair(pair) => pair,
    })
}

impl Default for Transform2D {
    fn default() -> Self {
        Self { position: [0.0, 0.0], scale: [1.0, 1.0], rotation: 0.0 }
    }
}

impl Transform2D {
    pub const POSITION_RANGE: (f32, f32) = (-2.0, 2.0);
    pub const SCALE_RANGE: (f32, f32) = (0.05, 10.0);
    pub const ROTATION_RANGE: (f32, f32) = (-360.0, 360.0);

    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }

    /// Every parameter brought back inside its range.
    pub fn clamped(self) -> Self {
        let clamp = |value: f32, range: (f32, f32)| value.clamp(range.0, range.1);
        Self {
            position: self.position.map(|value| clamp(value, Self::POSITION_RANGE)),
            scale: self.scale.map(|value| clamp(value, Self::SCALE_RANGE)),
            rotation: clamp(self.rotation, Self::ROTATION_RANGE),
        }
    }

    /// The affine map from picture coordinates to frame coordinates, as
    /// `[[a, b, tx], [c, d, ty]]` (`x' = a x + b y + tx`).
    ///
    /// Both spaces span `-1..=1` with Y pointing down: `[-1, -1]` is the top
    /// left corner. At scale 1 a picture of aspect ratio `content_aspect`
    /// (width / height) is fitted whole inside a frame of `frame_aspect`.
    pub fn matrix(&self, content_aspect: f32, frame_aspect: f32) -> [[f32; 3]; 2] {
        // Half size of the fitted picture, in units where the frame height is 2.
        let (half_width, half_height) = if content_aspect > frame_aspect {
            (frame_aspect, frame_aspect / content_aspect)
        } else {
            (content_aspect, 1.0)
        };
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (sx, sy) = (half_width * self.scale[0], half_height * self.scale[1]);
        // Scale, rotate (in square units, so the picture is not sheared),
        // then go back to frame coordinates where the width is also 2.
        [
            [cos * sx / frame_aspect, -sin * sy / frame_aspect, self.position[0] * 2.0],
            [sin * sx, cos * sy, self.position[1] * 2.0],
        ]
    }

    /// Where a point of the picture lands in the frame (see [`Transform2D::matrix`]).
    pub fn place(&self, point: [f32; 2], content_aspect: f32, frame_aspect: f32) -> [f32; 2] {
        let [[a, b, tx], [c, d, ty]] = self.matrix(content_aspect, frame_aspect);
        [a * point[0] + b * point[1] + tx, c * point[0] + d * point[1] + ty]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f32 = 16.0 / 9.0;

    fn close(actual: [f32; 2], expected: [f32; 2]) -> bool {
        (actual[0] - expected[0]).abs() < 1e-5 && (actual[1] - expected[1]).abs() < 1e-5
    }

    #[test]
    fn identity_fills_a_frame_of_the_same_shape() {
        let identity = Transform2D::default();
        assert!(identity.is_identity());
        for corner in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [0.0, 0.0]] {
            assert!(close(identity.place(corner, WIDE, WIDE), corner));
        }
    }

    #[test]
    fn other_shapes_are_fitted_inside_the_frame() {
        let identity = Transform2D::default();
        // A square picture in a 16:9 frame: full height, bars on the sides.
        assert!(close(identity.place([1.0, 1.0], 1.0, WIDE), [9.0 / 16.0, 1.0]));
        // A 16:9 picture in a square frame: full width, bars above and below.
        assert!(close(identity.place([1.0, 1.0], WIDE, 1.0), [1.0, 9.0 / 16.0]));
    }

    #[test]
    fn position_and_scale_move_and_zoom_the_picture() {
        let transform = Transform2D { position: [0.25, -0.5], scale: [0.5, 0.5], rotation: 0.0 };
        assert!(close(transform.place([0.0, 0.0], WIDE, WIDE), [0.5, -1.0]));
        assert!(close(transform.place([1.0, 1.0], WIDE, WIDE), [1.0, -0.5]));
    }

    #[test]
    fn rotation_is_clockwise_and_does_not_shear() {
        let quarter = Transform2D { rotation: 90.0, ..Default::default() };
        // The right edge of a square picture in a square frame goes to the bottom.
        assert!(close(quarter.place([1.0, 0.0], 1.0, 1.0), [0.0, 1.0]));
        // In a 16:9 frame, a 16:9 picture turned a quarter keeps its proportions:
        // its long side now runs vertically, 16/9 of the frame height.
        let top_right = quarter.place([1.0, -1.0], WIDE, WIDE);
        assert!(close(top_right, [9.0 / 16.0, WIDE]));
    }

    #[test]
    fn parameters_are_clamped_to_their_ranges() {
        let wild = Transform2D { position: [9.0, -9.0], scale: [0.0, 99.0], rotation: 1000.0 };
        assert_eq!(wild.clamped(), Transform2D { position: [2.0, -2.0], scale: [0.05, 10.0], rotation: 360.0 });
    }

    #[test]
    fn width_and_height_scale_independently() {
        let wide = Transform2D { scale: [1.0, 0.5], ..Default::default() };
        assert!(close(wide.place([1.0, 1.0], WIDE, WIDE), [1.0, 0.5]));
    }

    #[test]
    fn a_single_scale_from_an_older_project_still_loads() {
        let old: Transform2D = serde_json::from_str(r#"{"position":[0.1,0.0],"scale":2.0,"rotation":5.0}"#).unwrap();
        assert_eq!(old, Transform2D { position: [0.1, 0.0], scale: [2.0, 2.0], rotation: 5.0 });
        let json = serde_json::to_string(&old).unwrap();
        assert_eq!(serde_json::from_str::<Transform2D>(&json).unwrap(), old);
    }
}
