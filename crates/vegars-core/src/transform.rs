//! Event pan/crop: where the picture of a video event sits in the frame.
//!
//! [`Transform2D::place`] is the reference geometry: the GPU compositor
//! feeds the same matrix ([`Transform2D::matrix`]) to its vertex shader.

use serde::{Deserialize, Serialize};

use crate::time::Time;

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

/// Half size of a picture fitted whole inside a frame, in units where the
/// height of the frame is 2.
fn fitted_half_size(content_aspect: f32, frame_aspect: f32) -> (f32, f32) {
    if content_aspect > frame_aspect {
        (frame_aspect, frame_aspect / content_aspect)
    } else {
        (content_aspect, 1.0)
    }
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

    /// The picture centred and as large as it can be without being cut.
    pub fn fitting(rotation: f32) -> Self {
        Self { rotation, ..Self::default() }
    }

    /// The picture centred and just large enough to leave no part of the frame
    /// empty, whatever its rotation. The aspect ratios are those of
    /// [`Transform2D::matrix`].
    pub fn filling(rotation: f32, content_aspect: f32, frame_aspect: f32) -> Self {
        // Half sizes, in units where the frame height is 2.
        let (width, height) = fitted_half_size(content_aspect, frame_aspect);
        let (sin, cos) = rotation.to_radians().sin_cos();
        let (sin, cos) = (sin.abs(), cos.abs());
        // What the frame spans along the sides of the picture.
        let scale = ((frame_aspect * cos + sin) / width).max((frame_aspect * sin + cos) / height);
        Self { scale: [scale; 2], ..Self::fitting(rotation) }.clamped()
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
        let (half_width, half_height) = fitted_half_size(content_aspect, frame_aspect);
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

/// How the pan/crop moves from one keyframe to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpolation {
    /// Constant speed.
    #[default]
    Linear,
    /// Eases in and out of the keyframes.
    Smooth,
}

impl Interpolation {
    /// Progress of the motion for a linear progress `t` in `0..=1`.
    pub fn ease(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Interpolation::Linear => t,
            Interpolation::Smooth => t * t * (3.0 - 2.0 * t),
        }
    }
}

/// A pan/crop keyframe of an event.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransformKey {
    /// Position of the keyframe, from the start of the event.
    pub time: Time,
    pub transform: Transform2D,
    /// Shape of the motion from this keyframe to the next.
    pub interpolation: Interpolation,
}

impl Transform2D {
    /// The transform `t` of the way from `self` to `other`.
    pub fn lerp(&self, other: &Transform2D, t: f32) -> Transform2D {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Transform2D {
            position: [mix(self.position[0], other.position[0]), mix(self.position[1], other.position[1])],
            scale: [mix(self.scale[0], other.scale[0]), mix(self.scale[1], other.scale[1])],
            rotation: mix(self.rotation, other.rotation),
        }
    }
}

/// The pan/crop given by keyframes (sorted by time) at `time` from the start
/// of the event. The first and last keyframes hold outside their span.
/// `None` without keyframes.
pub fn transform_at(keys: &[TransformKey], time: Time) -> Option<Transform2D> {
    let (first, last) = (keys.first()?, keys.last()?);
    if time <= first.time {
        return Some(first.transform);
    }
    if time >= last.time {
        return Some(last.transform);
    }
    let next = keys.partition_point(|key| key.time <= time);
    let (from, to) = (&keys[next - 1], &keys[next]);
    let progress = (time - from.time).ratio(to.time - from.time) as f32;
    Some(from.transform.lerp(&to.transform, from.interpolation.ease(progress)))
}

/// Insert a keyframe in sorted `keys`, replacing one at the same time.
/// Returns its index.
pub fn insert_key(keys: &mut Vec<TransformKey>, key: TransformKey) -> usize {
    match keys.binary_search_by_key(&key.time, |existing| existing.time) {
        Ok(index) => {
            keys[index] = key;
            index
        }
        Err(index) => {
            keys.insert(index, key);
            index
        }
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
    fn a_filling_picture_covers_the_frame_and_no_more() {
        for (content, frame) in [(16.0 / 9.0, 9.0 / 16.0), (9.0 / 16.0, 16.0 / 9.0), (1.0, 1.5), (1.5, 1.5)] {
            for rotation in [0.0, 90.0, -30.0, 12.5] {
                let transform = Transform2D::filling(rotation, content, frame);
                // The smallest margin between the corners of the frame and the
                // sides of the picture, in picture coordinates.
                let [[a, b, _], [c, d, _]] = transform.matrix(content, frame);
                let determinant = a * d - b * c;
                let corners = [[-1.0_f32, -1.0_f32], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
                let reach = corners
                    .map(|[x, y]| ((d * x - b * y) / determinant).abs().max(((a * y - c * x) / determinant).abs()));
                let furthest = reach.into_iter().fold(0.0, f32::max);
                assert!((furthest - 1.0).abs() < 1e-4, "{content} in {frame} at {rotation}: {furthest}");
            }
        }
        assert_eq!(Transform2D::filling(0.0, 1.5, 1.5), Transform2D::default());
        assert!((Transform2D::filling(0.0, 16.0 / 9.0, 9.0 / 16.0).scale[0] - 256.0 / 81.0).abs() < 1e-4);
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

    fn key(secs: i64, x: f32, interpolation: Interpolation) -> TransformKey {
        let transform = Transform2D { position: [x, 0.0], scale: [1.0 + x, 1.0], rotation: x * 90.0 };
        TransformKey { time: Time::from_secs(secs), transform, interpolation }
    }

    #[test]
    fn keyframes_interpolate_every_parameter_and_hold_at_the_ends() {
        let keys = [key(2, 0.0, Interpolation::Linear), key(6, 1.0, Interpolation::Linear)];
        assert_eq!(transform_at(&[], Time::from_secs(1)), None);
        assert_eq!(transform_at(&keys, Time::ZERO), Some(keys[0].transform));
        assert_eq!(transform_at(&keys, Time::from_secs(9)), Some(keys[1].transform));

        let quarter = transform_at(&keys, Time::from_secs(3)).unwrap();
        assert_eq!(quarter, Transform2D { position: [0.25, 0.0], scale: [1.25, 1.0], rotation: 22.5 });
    }

    #[test]
    fn smooth_keyframes_ease_in_and_out() {
        let keys = [key(0, 0.0, Interpolation::Smooth), key(4, 1.0, Interpolation::Linear)];
        let x = |secs: i64| transform_at(&keys, Time::from_secs(secs)).unwrap().position[0];
        // Slower than linear near the keyframes, equal in the middle.
        assert!(x(1) < 0.25 && x(3) > 0.75);
        assert_eq!(x(2), 0.5);
        assert_eq!(Interpolation::Smooth.ease(0.0), 0.0);
        assert_eq!(Interpolation::Smooth.ease(1.0), 1.0);
    }

    #[test]
    fn keyframes_stay_sorted_and_unique_in_time() {
        let mut keys = Vec::new();
        assert_eq!(insert_key(&mut keys, key(5, 0.5, Interpolation::Linear)), 0);
        assert_eq!(insert_key(&mut keys, key(1, 0.1, Interpolation::Linear)), 0);
        assert_eq!(insert_key(&mut keys, key(9, 0.9, Interpolation::Linear)), 2);
        // Same time: replaced, not duplicated.
        assert_eq!(insert_key(&mut keys, key(5, 0.7, Interpolation::Smooth)), 1);
        let times: Vec<i64> = keys.iter().map(|key| key.time.ticks() / Time::from_secs(1).ticks()).collect();
        assert_eq!(times, vec![1, 5, 9]);
        assert_eq!(keys[1].interpolation, Interpolation::Smooth);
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
