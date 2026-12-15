//! Titles: text rasterised on the CPU into a frame-sized RGBA picture, which
//! the compositor then treats like any other picture.

use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use vegars_media::RgbaImage;

/// What fully determines the picture of a title.
#[derive(Clone, Debug, PartialEq)]
pub struct TextSpec {
    pub text: String,
    /// Text height as a fraction of the frame height.
    pub size: f32,
    pub color: [u8; 4],
    /// Centre of the text, from `[0, 0]` (top left) to `[1, 1]`.
    pub position: [f32; 2],
    pub frame: (u32, u32),
}

/// Rasterise a title into a transparent picture of the frame size. Lines are
/// separated by `\n` and centred on the position.
pub fn rasterize(spec: &TextSpec) -> RgbaImage {
    let (width, height) = (spec.frame.0.max(1), spec.frame.1.max(1));
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    let Ok(font) = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT) else {
        // The bundled font always parses; without it the title stays empty.
        return RgbaImage { width, height, pixels };
    };
    let pixel_size = (spec.size * height as f32).clamp(4.0, 4096.0);
    let scaled = font.as_scaled(PxScale::from(pixel_size));
    let line_height = scaled.height() + scaled.line_gap();

    let lines: Vec<&str> = spec.text.split('\n').collect();
    let line_width = |line: &str| {
        let mut width = 0.0;
        let mut previous = None;
        for character in line.chars() {
            let glyph = scaled.glyph_id(character);
            width += previous.map_or(0.0, |previous| scaled.kern(previous, glyph)) + scaled.h_advance(glyph);
            previous = Some(glyph);
        }
        width
    };
    let block_height = line_height * lines.len() as f32;
    let centre = (spec.position[0] * width as f32, spec.position[1] * height as f32);
    let [red, green, blue, alpha] = spec.color;

    for (index, line) in lines.iter().enumerate() {
        let mut x = centre.0 - line_width(line) / 2.0;
        let baseline = centre.1 - block_height / 2.0 + line_height * index as f32 + scaled.ascent();
        let mut previous = None;
        for character in line.chars() {
            let id = scaled.glyph_id(character);
            x += previous.map_or(0.0, |previous| scaled.kern(previous, id));
            let glyph = id.with_scale_and_position(pixel_size, point(x, baseline));
            x += scaled.h_advance(id);
            previous = Some(id);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let bounds = outline.px_bounds();
            outline.draw(|dx, dy, coverage| {
                let (px, py) = (bounds.min.x as i64 + i64::from(dx), bounds.min.y as i64 + i64::from(dy));
                if px < 0 || py < 0 || px >= i64::from(width) || py >= i64::from(height) {
                    return;
                }
                let at = ((py as u32 * width + px as u32) * 4) as usize;
                let value = (coverage.clamp(0.0, 1.0) * f32::from(alpha)).round() as u8;
                // Glyphs of a line may touch: keep the strongest coverage.
                if value > pixels[at + 3] {
                    pixels[at..at + 4].copy_from_slice(&[red, green, blue, value]);
                }
            });
        }
    }
    RgbaImage { width, height, pixels }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str, position: [f32; 2]) -> TextSpec {
        TextSpec { text: text.into(), size: 0.2, color: [255, 200, 0, 255], position, frame: (320, 180) }
    }

    /// Bounding box `(left, top, right, bottom)` of the visible pixels.
    fn ink_bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in 0..image.height {
            for x in 0..image.width {
                if image.pixels[((y * image.width + x) * 4 + 3) as usize] > 32 {
                    let (l, t, r, b) = bounds.unwrap_or((x, y, x, y));
                    bounds = Some((l.min(x), t.min(y), r.max(x), b.max(y)));
                }
            }
        }
        bounds
    }

    #[test]
    fn text_is_drawn_centred_on_its_position_in_its_colour() {
        let image = rasterize(&spec("VegaRS", [0.5, 0.5]));
        assert_eq!((image.width, image.height), (320, 180));
        let (left, top, right, bottom) = ink_bounds(&image).unwrap();
        assert!(((left + right) as f32 / 2.0 - 160.0).abs() < 6.0);
        assert!(((top + bottom) as f32 / 2.0 - 90.0).abs() < 12.0);
        // 20 % of 180 px: capital letters are around 25 px tall.
        assert!((15..=40).contains(&(bottom - top)), "height {}", bottom - top);
        let inked = image.pixels.as_chunks::<4>().0.iter().find(|pixel| pixel[3] == 255).unwrap();
        assert_eq!(&inked[..3], &[255, 200, 0]);
    }

    #[test]
    fn position_moves_the_text_and_empty_text_draws_nothing() {
        let image = rasterize(&spec("Titre", [0.25, 0.8]));
        let (left, top, right, bottom) = ink_bounds(&image).unwrap();
        assert!(((left + right) as f32 / 2.0 - 80.0).abs() < 6.0);
        assert!((top + bottom) / 2 > 120);

        assert!(ink_bounds(&rasterize(&spec("", [0.5, 0.5]))).is_none());
        // Text pushed outside the frame is clipped, not a crash.
        assert!(ink_bounds(&rasterize(&spec("Hors champ", [3.0, 3.0]))).is_none());
    }

    #[test]
    fn several_lines_stack_vertically() {
        let one = ink_bounds(&rasterize(&spec("Ligne", [0.5, 0.5]))).unwrap();
        let two = ink_bounds(&rasterize(&spec("Ligne\nLigne", [0.5, 0.5]))).unwrap();
        assert!(two.3 - two.1 > (one.3 - one.1) * 2 - 4);
    }
}
