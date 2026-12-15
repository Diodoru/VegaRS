//! YUV to RGB conversion: the reference implementation.
//!
//! The GPU shader converts decoded frames with the very same coefficients
//! ([`ColorMatrix::coefficients`]); this CPU version is used for thumbnails
//! and to check the shader in tests.

/// Which standard defines the luma/chroma weights of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    /// Standard definition.
    Bt601,
    /// High definition.
    Bt709,
}

impl ColorMatrix {
    /// Matrix assumed for a frame that does not say: HD frames use BT.709.
    pub fn for_height(height: u32) -> Self {
        if height >= 720 {
            ColorMatrix::Bt709
        } else {
            ColorMatrix::Bt601
        }
    }

    /// `[kr, kb]`: weights of red and blue in the luma (green is the rest).
    pub fn luma_weights(self) -> [f32; 2] {
        match self {
            ColorMatrix::Bt601 => [0.299, 0.114],
            ColorMatrix::Bt709 => [0.2126, 0.0722],
        }
    }

    /// `[r_from_v, g_from_u, g_from_v, b_from_u]` for centred chroma in
    /// `-0.5..=0.5` and luma in `0..=1`.
    pub fn coefficients(self) -> [f32; 4] {
        let [kr, kb] = self.luma_weights();
        let kg = 1.0 - kr - kb;
        [2.0 * (1.0 - kr), -2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg, 2.0 * (1.0 - kb)]
    }
}

/// Scale and offset bringing 8-bit code values (as `0..=1` floats) to luma in
/// `0..=1` and centred chroma: `[y_scale, y_offset, c_scale]`.
pub fn range_scale(full_range: bool) -> [f32; 3] {
    if full_range {
        [1.0, 0.0, 1.0]
    } else {
        // Video range: luma 16..=235, chroma 16..=240.
        [255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0]
    }
}

/// Convert one pixel from 8-bit Y'CbCr to RGB in `0..=1`.
pub fn yuv_to_rgb(y: u8, u: u8, v: u8, matrix: ColorMatrix, full_range: bool) -> [f32; 3] {
    let [y_scale, y_offset, c_scale] = range_scale(full_range);
    let luma = (f32::from(y) / 255.0 - y_offset) * y_scale;
    let cb = (f32::from(u) / 255.0 - 128.0 / 255.0) * c_scale;
    let cr = (f32::from(v) / 255.0 - 128.0 / 255.0) * c_scale;
    let [r_v, g_u, g_v, b_u] = matrix.coefficients();
    [luma + r_v * cr, luma + g_u * cb + g_v * cr, luma + b_u * cb].map(|channel| channel.clamp(0.0, 1.0))
}

/// Convert tightly packed RGBA to video-range planar Y'CbCr 4:2:0 (the
/// inverse of [`yuv_to_rgb`]); alpha is ignored. Returns the Y, U and V
/// planes, or `None` if the size is odd or does not match the data.
pub fn rgba_to_yuv420(rgba: &[u8], width: u32, height: u32, matrix: ColorMatrix) -> Option<[Vec<u8>; 3]> {
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 || rgba.len() != width * height * 4 {
        return None;
    }
    let [kr, kb] = matrix.luma_weights();
    let kg = 1.0 - kr - kb;
    let luma_of =
        |pixel: &[u8]| (kr * f32::from(pixel[0]) + kg * f32::from(pixel[1]) + kb * f32::from(pixel[2])) / 255.0;

    let mut y_plane = Vec::with_capacity(width * height);
    for pixel in rgba.as_chunks::<4>().0 {
        y_plane.push((16.0 + 219.0 * luma_of(pixel)).round() as u8);
    }
    let (mut u_plane, mut v_plane) = (Vec::with_capacity(width * height / 4), Vec::with_capacity(width * height / 4));
    for row in (0..height).step_by(2) {
        for column in (0..width).step_by(2) {
            // Chroma is shared by a block of four pixels: average them.
            let (mut red, mut blue, mut luma) = (0.0, 0.0, 0.0);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let pixel = &rgba[((row + dy) * width + column + dx) * 4..][..4];
                red += f32::from(pixel[0]) / 255.0;
                blue += f32::from(pixel[2]) / 255.0;
                luma += luma_of(pixel);
            }
            let (red, blue, luma) = (red / 4.0, blue / 4.0, luma / 4.0);
            let cb = (blue - luma) / (2.0 * (1.0 - kb));
            let cr = (red - luma) / (2.0 * (1.0 - kr));
            u_plane.push((128.0 + 224.0 * cb).round().clamp(0.0, 255.0) as u8);
            v_plane.push((128.0 + 224.0 * cr).round().clamp(0.0, 255.0) as u8);
        }
    }
    Some([y_plane, u_plane, v_plane])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: [f32; 3], expected: [f32; 3]) -> bool {
        actual.iter().zip(expected).all(|(a, e)| (a - e).abs() < 0.01)
    }

    #[test]
    fn video_range_black_white_and_grey() {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
            assert!(close(yuv_to_rgb(16, 128, 128, matrix, false), [0.0; 3]));
            assert!(close(yuv_to_rgb(235, 128, 128, matrix, false), [1.0; 3]));
            assert!(close(yuv_to_rgb(126, 128, 128, matrix, false), [0.502; 3]));
        }
        assert!(close(yuv_to_rgb(255, 128, 128, ColorMatrix::Bt709, true), [1.0; 3]));
        assert!(close(yuv_to_rgb(0, 128, 128, ColorMatrix::Bt709, true), [0.0; 3]));
    }

    #[test]
    fn primaries_match_the_standards() {
        // Standard video-range code values of pure red.
        assert!(close(yuv_to_rgb(63, 102, 240, ColorMatrix::Bt709, false), [1.0, 0.0, 0.0]));
        assert!(close(yuv_to_rgb(81, 90, 240, ColorMatrix::Bt601, false), [1.0, 0.0, 0.0]));
        // Pure blue in BT.709.
        assert!(close(yuv_to_rgb(32, 240, 118, ColorMatrix::Bt709, false), [0.0, 0.0, 1.0]));
    }

    #[test]
    fn rgb_survives_a_round_trip_through_yuv() {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
            for color in [[255_u8, 0, 0], [0, 255, 0], [0, 0, 255], [230, 120, 20], [12, 200, 180], [128, 128, 128]] {
                let rgba: Vec<u8> = [color[0], color[1], color[2], 255].repeat(4);
                let [y, u, v] = rgba_to_yuv420(&rgba, 2, 2, matrix).unwrap();
                assert_eq!((y.len(), u.len(), v.len()), (4, 1, 1));
                let back = yuv_to_rgb(y[0], u[0], v[0], matrix, false);
                assert!(close(back, color.map(|channel| f32::from(channel) / 255.0)), "{color:?} -> {back:?}");
            }
        }
        // Standard code values of pure red in BT.709.
        let red = rgba_to_yuv420(&[255, 0, 0, 255].repeat(4), 2, 2, ColorMatrix::Bt709).unwrap();
        assert_eq!((red[0][0], red[1][0], red[2][0]), (63, 102, 240));
    }

    #[test]
    fn conversion_rejects_sizes_that_do_not_fit() {
        assert!(rgba_to_yuv420(&[0; 16], 2, 2, ColorMatrix::Bt709).is_some());
        assert!(rgba_to_yuv420(&[0; 12], 3, 1, ColorMatrix::Bt709).is_none());
        assert!(rgba_to_yuv420(&[0; 15], 2, 2, ColorMatrix::Bt709).is_none());
    }

    #[test]
    fn matrix_defaults_to_the_frame_size() {
        assert_eq!(ColorMatrix::for_height(1080), ColorMatrix::Bt709);
        assert_eq!(ColorMatrix::for_height(480), ColorMatrix::Bt601);
    }
}
