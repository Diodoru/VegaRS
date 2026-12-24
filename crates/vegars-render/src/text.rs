//! Titles: text rasterised on the CPU into an RGBA picture of the size of the
//! frame, or larger for what a pan/crop brings into it, which the compositor
//! then treats like any other picture.
//!
//! A title is drawn in three layers, bottom to top: its drop shadow, its
//! outline and its fill. The outline comes from an exact distance transform
//! of the glyphs, so it stays round and even at any thickness.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use ab_glyph::{point, Font, FontArc, GlyphId, PxScale, ScaleFont};
use vegars_core::{TextAlign, TextStyle};
use vegars_media::RgbaImage;

/// What fully determines the picture of a title.
#[derive(Clone, Debug, PartialEq)]
pub struct TextSpec {
    pub text: String,
    /// Text height as a fraction of the frame height.
    pub size: f32,
    pub color: [u8; 4],
    /// Anchor of the text, from `[0, 0]` (top left) to `[1, 1]`: its centre,
    /// or its left or right edge depending on the alignment.
    pub position: [f32; 2],
    pub style: TextStyle,
    pub frame: (u32, u32),
}

/// The font bundled with the application.
fn default_font() -> Option<FontArc> {
    FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).ok()
}

/// The fonts read so far; `None` for the files that cannot be read as one.
fn font_files() -> MutexGuard<'static, HashMap<PathBuf, Option<FontArc>>> {
    static FONTS: OnceLock<Mutex<HashMap<PathBuf, Option<FontArc>>>> = OnceLock::new();
    FONTS.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The font in the file at `path`, read once and kept. `None` if the file
/// cannot be read as a font.
fn font_file(path: &Path) -> Option<FontArc> {
    font_files()
        .entry(path.to_owned())
        .or_insert_with(|| std::fs::read(path).ok().and_then(|bytes| FontArc::try_from_vec(bytes).ok()))
        .clone()
}

/// Whether the font chosen for a title cannot be read: another stands in for it.
pub(crate) fn lacks_font(spec: &TextSpec) -> bool {
    spec.style.font.as_deref().is_some_and(|path| font_file(path).is_none())
}

/// Forget the fonts that could not be read, for them to be tried again.
pub(crate) fn retry_failed_fonts() {
    font_files().retain(|_, font| font.is_some());
}

/// A rectangle of pixels, `left..right` by `top..bottom`.
#[derive(Clone, Copy)]
struct Region {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Region {
    fn width(&self) -> usize {
        self.right - self.left
    }

    fn height(&self) -> usize {
        self.bottom - self.top
    }
}

/// One pass of the squared Euclidean distance transform (Felzenszwalb and
/// Huttenlocher): `values` holds squared distances along the other axis.
fn distance_pass(values: &mut [f32], hull: &mut Vec<usize>, bounds: &mut Vec<f32>) {
    let n = values.len();
    let source = values.to_vec();
    hull.clear();
    bounds.clear();
    hull.push(0);
    bounds.extend([f32::NEG_INFINITY, f32::INFINITY]);
    for q in 1..n {
        loop {
            let p = hull[hull.len() - 1];
            // Without the squares of `q` and `p`: in a long picture, they would
            // leave no room for the fractions.
            let meet = (source[q] - source[p]) / (2.0 * (q - p) as f32) + (q + p) as f32 / 2.0;
            if meet <= bounds[hull.len() - 1] && hull.len() > 1 {
                hull.pop();
                bounds.pop();
                continue;
            }
            let last = bounds.len() - 1;
            bounds[last] = meet;
            bounds.push(f32::INFINITY);
            hull.push(q);
            break;
        }
    }
    let mut k = 0;
    for (q, value) in values.iter_mut().enumerate() {
        while bounds[k + 1] < q as f32 {
            k += 1;
        }
        let p = hull[k];
        let distance = q as f32 - p as f32;
        *value = distance * distance + source[p];
    }
}

/// Distance of every pixel of `region` to the nearest glyph pixel (zero
/// inside the glyphs).
fn distances(coverage: &[f32], width: usize, region: Region) -> Vec<f32> {
    /// Larger than any squared distance in a frame, small enough to add up.
    const FAR: f32 = 1e12;
    let (w, h) = (region.width(), region.height());
    let mut field = vec![FAR; w * h];
    for y in 0..h {
        for x in 0..w {
            // The edge crosses a pixel partly covered: it is that much closer.
            // Strokes thinner than a pixel have nothing but such pixels. The
            // rasteriser leaves traces of its roundings between the strokes:
            // what is too little to be seen is not covered.
            let covered = coverage[(region.top + y) * width + region.left + x];
            if covered >= 0.5 {
                field[y * w + x] = 0.0;
            } else if covered > 1.0 / 255.0 {
                field[y * w + x] = (1.0 - covered) * (1.0 - covered);
            }
        }
    }
    let (mut hull, mut bounds) = (Vec::new(), Vec::new());
    let mut column = vec![0.0; h];
    for x in 0..w {
        for y in 0..h {
            column[y] = field[y * w + x];
        }
        distance_pass(&mut column, &mut hull, &mut bounds);
        for y in 0..h {
            field[y * w + x] = column[y];
        }
    }
    for row in field.chunks_mut(w) {
        distance_pass(row, &mut hull, &mut bounds);
    }
    field.iter().map(|squared| squared.sqrt()).collect()
}

/// The glyphs of a line of text. Characters that are never seen have none, and
/// the spaces that the font lacks are plain ones: its box for what is missing
/// is kept for the others.
fn glyphs<'a, F: Font>(font: &'a impl ScaleFont<F>, line: &'a str) -> impl Iterator<Item = GlyphId> + 'a {
    line.chars().filter_map(|character| match character {
        '\r' | '\u{AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' => None,
        '\u{2060}'..='\u{206F}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' => None,
        _ => match font.glyph_id(character) {
            GlyphId(0) if character.is_whitespace() => Some(font.glyph_id(' ')),
            glyph => Some(glyph),
        },
    })
}

/// Width of a line of text.
fn line_width<F: Font>(font: &impl ScaleFont<F>, line: &str) -> f32 {
    let mut width = 0.0;
    let mut previous = None;
    for glyph in glyphs(font, line) {
        width += previous.map_or(0.0, |previous| font.kern(previous, glyph)) + font.h_advance(glyph);
        previous = Some(glyph);
    }
    width
}

/// The font of a title, and the height of its text in pixels.
fn font_of(spec: &TextSpec) -> Option<(FontArc, f32)> {
    // A font that cannot be read (file moved, project opened elsewhere)
    // falls back to the bundled one; that one always parses.
    let chosen = spec.style.font.as_deref().and_then(font_file);
    let height = spec.frame.1.max(1) as f32;
    Some((chosen.or_else(default_font)?, (spec.size * height).clamp(4.0, 4096.0)))
}

/// The box around the lines of a title: its left, top, right and bottom edges,
/// as fractions of the frame.
pub fn title_box(spec: &TextSpec) -> [f32; 4] {
    let (width, height) = (spec.frame.0.max(1) as f32, spec.frame.1.max(1) as f32);
    let [x, y] = spec.position;
    let Some((font, pixel_size)) = font_of(spec) else { return [x, y, x, y] };
    let font = font.as_scaled(PxScale::from(pixel_size));
    let widest = spec.text.split('\n').map(|line| line_width(&font, line)).fold(0.0, f32::max) / width;
    let tall = (font.height() + font.line_gap()) * spec.text.split('\n').count() as f32 / height;
    let left = match spec.style.align {
        TextAlign::Left => x,
        TextAlign::Center => x - widest / 2.0,
        TextAlign::Right => x - widest,
    };
    [left, y - tall / 2.0, left + widest, y + tall / 2.0]
}

/// The same title in a picture that holds all of it, even what is out of the
/// frame, for its pan/crop to bring it in. Also gives how many times wider and
/// higher than the frame that picture is; the frame is in the middle of it.
pub(crate) fn whole_title(spec: TextSpec) -> (TextSpec, [f32; 2]) {
    /// Longest side of a picture, and most pixels of all of it. A larger title
    /// is drawn with fewer pixels rather than cut.
    const LONGEST: f32 = 8192.0;
    const PIXELS: f32 = 33_554_432.0;
    let (width, height) = (spec.frame.0.max(1) as f32, spec.frame.1.max(1) as f32);
    let [left, top, right, bottom] = title_box(&spec);
    // With the outline and the shadow, which follow the height of the text.
    let around = |axis: usize| (spec.style.outline_width + spec.style.shadow_offset[axis].abs()) * spec.size;
    let times =
        |before: f32, after: f32, around: f32| (((0.5 - before).max(after - 0.5) + around) * 2.0).ceil().max(1.0);
    let grown = [times(left, right, around(0) * height / width), times(top, bottom, around(1))];
    if grown == [1.0; 2] {
        return (spec, grown);
    }
    let (wide, high) = (width * grown[0], height * grown[1]);
    let scale = (LONGEST / wide.max(high)).min((PIXELS / wide / high).sqrt()).min(1.0);
    let frame = ((wide * scale).round() as u32, (high * scale).round() as u32);
    let position = [0, 1].map(|axis| 0.5 + (spec.position[axis] - 0.5) / grown[axis]);
    (TextSpec { size: spec.size / grown[1], position, frame, ..spec }, grown)
}

/// Rasterise a title into a transparent picture of the size `spec` gives to
/// the frame. Lines are separated by `\n`.
pub fn rasterize(spec: &TextSpec) -> RgbaImage {
    let (width, height) = (spec.frame.0.max(1) as usize, spec.frame.1.max(1) as usize);
    let mut pixels = vec![0_u8; width * height * 4];
    let image = |pixels| RgbaImage { width: width as u32, height: height as u32, pixels };
    let Some((font, pixel_size)) = font_of(spec) else { return image(pixels) };
    let scaled = font.as_scaled(PxScale::from(pixel_size));
    let line_height = scaled.height() + scaled.line_gap();

    let lines: Vec<&str> = spec.text.split('\n').collect();
    let block_height = line_height * lines.len() as f32;
    let anchor = (spec.position[0] * width as f32, spec.position[1] * height as f32);

    // Coverage of the glyphs, and the box that holds them.
    let mut coverage = vec![0.0_f32; width * height];
    let mut ink: Option<Region> = None;
    for (index, line) in lines.iter().enumerate() {
        let mut x = match spec.style.align {
            TextAlign::Left => anchor.0,
            TextAlign::Center => anchor.0 - line_width(&scaled, line) / 2.0,
            TextAlign::Right => anchor.0 - line_width(&scaled, line),
        };
        let baseline = anchor.1 - block_height / 2.0 + line_height * index as f32 + scaled.ascent();
        let mut previous = None;
        for id in glyphs(&scaled, line) {
            x += previous.map_or(0.0, |previous| scaled.kern(previous, id));
            let glyph = id.with_scale_and_position(pixel_size, point(x, baseline));
            x += scaled.h_advance(id);
            previous = Some(id);
            let Some(outline) = font.outline_glyph(glyph) else { continue };
            let bounds = outline.px_bounds();
            outline.draw(|dx, dy, value| {
                let (px, py) = (bounds.min.x as i64 + i64::from(dx), bounds.min.y as i64 + i64::from(dy));
                if px < 0 || py < 0 || px >= width as i64 || py >= height as i64 {
                    return;
                }
                let (px, py) = (px as usize, py as usize);
                // Glyphs of a line may touch: keep the strongest coverage.
                let cell = &mut coverage[py * width + px];
                *cell = cell.max(value.clamp(0.0, 1.0));
                let region = ink.get_or_insert(Region { left: px, top: py, right: px + 1, bottom: py + 1 });
                *region = Region {
                    left: region.left.min(px),
                    top: region.top.min(py),
                    right: region.right.max(px + 1),
                    bottom: region.bottom.max(py + 1),
                };
            });
        }
    }
    let Some(ink) = ink else { return image(pixels) };

    // Outline and shadow sizes follow the text size.
    let style = &spec.style;
    let outline_radius = (style.outline_width.clamp(0.0, 0.5) * pixel_size).max(0.0);
    let has_outline = outline_radius >= 0.25 && style.outline_color[3] > 0;
    let shadow_opacity = style.shadow_opacity.clamp(0.0, 1.0);
    let shadow =
        ((style.shadow_offset[0] * pixel_size).round() as i64, (style.shadow_offset[1] * pixel_size).round() as i64);
    let has_shadow = shadow_opacity > 0.0;

    // The shape (glyphs and outline) is computed on the ink box grown by the outline.
    let grow = if has_outline { outline_radius.ceil() as usize + 2 } else { 0 };
    let shape_region = Region {
        left: ink.left.saturating_sub(grow),
        top: ink.top.saturating_sub(grow),
        right: (ink.right + grow).min(width),
        bottom: (ink.bottom + grow).min(height),
    };
    let outline_alpha: Vec<f32> = if has_outline {
        distances(&coverage, width, shape_region)
            .into_iter()
            // Distances are measured from the centre of the outermost glyph
            // pixels, half a pixel inside the true edge.
            .map(|distance| (outline_radius + 1.0 - distance).clamp(0.0, 1.0))
            .collect()
    } else {
        Vec::new()
    };
    // Coverage of the outline at a frame pixel, zero outside its region.
    let outline_at = |x: i64, y: i64| -> f32 {
        let inside = x >= shape_region.left as i64
            && y >= shape_region.top as i64
            && x < shape_region.right as i64
            && y < shape_region.bottom as i64;
        if !has_outline || !inside {
            return 0.0;
        }
        outline_alpha[(y as usize - shape_region.top) * shape_region.width() + (x as usize - shape_region.left)]
    };
    let fill_at = |x: i64, y: i64| -> f32 {
        if x < 0 || y < 0 || x >= width as i64 || y >= height as i64 {
            return 0.0;
        }
        coverage[y as usize * width + x as usize]
    };

    // Everything drawn lies in the shape region and its shifted copy, the shadow.
    let reach = |low: usize, high: usize, offset: i64, limit: usize| {
        let (low, high) = (low as i64, high as i64);
        let (from, to) = if has_shadow { (low.min(low + offset), high.max(high + offset)) } else { (low, high) };
        (from.clamp(0, limit as i64) as usize, to.clamp(0, limit as i64) as usize)
    };
    let (left, right) = reach(shape_region.left, shape_region.right, shadow.0, width);
    let (top, bottom) = reach(shape_region.top, shape_region.bottom, shadow.1, height);

    let channel = |color: [u8; 4], index: usize| f32::from(color[index]) / 255.0;
    for y in top..bottom {
        for x in left..right {
            let (xi, yi) = (x as i64, y as i64);
            // Premultiplied "over", from the bottom layer up.
            let mut rgba = [0.0_f32; 4];
            let mut over = |color: [f32; 3], alpha: f32| {
                for (index, value) in color.iter().enumerate() {
                    rgba[index] = value * alpha + rgba[index] * (1.0 - alpha);
                }
                rgba[3] = alpha + rgba[3] * (1.0 - alpha);
            };
            if has_shadow {
                let (sx, sy) = (xi - shadow.0, yi - shadow.1);
                let shape = fill_at(sx, sy).max(outline_at(sx, sy));
                over([0.0; 3], shape * shadow_opacity * channel(spec.color, 3));
            }
            if has_outline {
                let color = [0, 1, 2].map(|index| channel(style.outline_color, index));
                over(color, outline_at(xi, yi) * channel(style.outline_color, 3));
            }
            over([0, 1, 2].map(|index| channel(spec.color, index)), fill_at(xi, yi) * channel(spec.color, 3));
            if rgba[3] > 0.0 {
                // The picture holds straight alpha.
                let at = (y * width + x) * 4;
                for index in 0..3 {
                    pixels[at + index] = (rgba[index] / rgba[3] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                pixels[at + 3] = (rgba[3] * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    image(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str, position: [f32; 2]) -> TextSpec {
        TextSpec {
            text: text.into(),
            size: 0.2,
            color: [255, 200, 0, 255],
            position,
            style: TextStyle::default(),
            frame: (320, 180),
        }
    }

    fn pixel(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * image.width + x) * 4) as usize;
        [image.pixels[at], image.pixels[at + 1], image.pixels[at + 2], image.pixels[at + 3]]
    }

    /// Bounding box `(left, top, right, bottom)` of the pixels `keep` accepts.
    fn bounds_of(image: &RgbaImage, keep: impl Fn([u8; 4]) -> bool) -> Option<(u32, u32, u32, u32)> {
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in 0..image.height {
            for x in 0..image.width {
                if keep(pixel(image, x, y)) {
                    let (l, t, r, b) = bounds.unwrap_or((x, y, x, y));
                    bounds = Some((l.min(x), t.min(y), r.max(x), b.max(y)));
                }
            }
        }
        bounds
    }

    fn ink_bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
        bounds_of(image, |pixel| pixel[3] > 32)
    }

    #[test]
    fn thin_strokes_have_an_outline_wherever_they_fall() {
        // A stroke of about a pixel, on one column of pixels or across two.
        let ink = |offset: f32| -> f32 {
            let spec = TextSpec {
                text: "l".into(),
                size: 0.1,
                color: [255; 4],
                position: [(50.0 + offset) / 100.0, 0.5],
                style: TextStyle { outline_width: 0.08, ..TextStyle::default() },
                frame: (100, 100),
            };
            rasterize(&spec).pixels.as_chunks::<4>().0.iter().map(|pixel| f32::from(pixel[3]) / 255.0).sum()
        };
        let inks: Vec<f32> = (0..10).map(|step| ink(step as f32 / 10.0)).collect();
        let (least, most) =
            inks.iter().fold((f32::MAX, 0.0_f32), |(least, most), ink| (least.min(*ink), most.max(*ink)));
        assert!(least > most * 0.7, "{inks:?}");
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
    fn spaces_and_invisible_characters_are_not_drawn_as_boxes() {
        let drawn = |text: &str| rasterize(&spec(text, [0.5, 0.5]));
        // The narrow space of French punctuation, and a thin one.
        for space in ['\u{202F}', '\u{2009}', '\t'] {
            assert!(drawn(&format!("va{space}?")) == drawn("va ?"), "{space:?}");
        }
        for unseen in ['\u{200B}', '\u{200E}', '\u{2060}', '\u{FE0F}', '\u{FEFF}', '\u{AD}', '\r'] {
            assert!(drawn(&format!("va{unseen}?")) == drawn("va?"), "{unseen:?}");
        }
        // What is really missing still shows.
        assert!(drawn("va\u{4E00}?") != drawn("va?"));
    }

    #[test]
    fn several_lines_stack_vertically() {
        let one = ink_bounds(&rasterize(&spec("Ligne", [0.5, 0.5]))).unwrap();
        let two = ink_bounds(&rasterize(&spec("Ligne\nLigne", [0.5, 0.5]))).unwrap();
        assert!(two.3 - two.1 > (one.3 - one.1) * 2 - 4);
    }

    #[test]
    fn alignment_anchors_the_text_by_its_left_centre_or_right() {
        let aligned = |align| {
            let mut spec = spec("Titre", [0.5, 0.5]);
            spec.style.align = align;
            ink_bounds(&rasterize(&spec)).unwrap()
        };
        let (left, centre, right) = (aligned(TextAlign::Left), aligned(TextAlign::Center), aligned(TextAlign::Right));
        // Left aligned text starts at the anchor, right aligned text ends there.
        assert!((left.0 as i32 - 160).abs() <= 4, "left starts at {}", left.0);
        assert!((right.2 as i32 - 160).abs() <= 4, "right ends at {}", right.2);
        assert!(((centre.0 + centre.2) as i32 / 2 - 160).abs() <= 4);
        // The same letters, give or take the rounding of their position.
        assert!((left.2 - left.0).abs_diff(right.2 - right.0) <= 1);
    }

    #[test]
    fn the_outline_surrounds_the_glyphs_evenly_in_its_colour() {
        let plain = rasterize(&spec("O", [0.5, 0.5]));
        let mut outlined = spec("O", [0.5, 0.5]);
        // A tenth of 36 px: 3.6 px of red around the letter.
        outlined.style.outline_width = 0.1;
        outlined.style.outline_color = [255, 0, 0, 255];
        let outlined = rasterize(&outlined);

        let (a, b) = (ink_bounds(&plain).unwrap(), ink_bounds(&outlined).unwrap());
        let growth = [a.0 - b.0, a.1 - b.1, b.2 - a.2, b.3 - a.3];
        assert!(growth.iter().all(|side| (3..=5).contains(side)), "grew by {growth:?}");
        // Just outside the letter the outline colour shows; inside, the fill.
        assert_eq!(pixel(&outlined, b.0 + 1, (b.1 + b.3) / 2), [255, 0, 0, 255]);
        let filled = bounds_of(&outlined, |pixel| pixel == [255, 200, 0, 255]).unwrap();
        assert!(filled.0 > b.0 + 2 && filled.2 < b.2 - 2);
        // The fill itself has not moved.
        assert_eq!(bounds_of(&plain, |pixel| pixel == [255, 200, 0, 255]), Some(filled));
    }

    #[test]
    fn the_outline_leaves_the_inside_of_the_letters_empty() {
        // How much is drawn, in pixels, with an outline of so many pixels.
        let surface = |pixels: f32| -> f32 {
            let mut spec = TextSpec { size: 0.5, ..spec("Bonjour", [0.5, 0.5]) };
            spec.style.outline_width = pixels / 90.0;
            rasterize(&spec).pixels.as_chunks::<4>().0.iter().map(|pixel| f32::from(pixel[3]) / 255.0).sum()
        };
        // Each pixel more goes around the letters: it adds about as much as the one before.
        let (first, second) = (surface(1.0) - surface(0.0), surface(2.0) - surface(1.0));
        assert!(first < second * 1.5, "{first} then {second}");
    }

    #[test]
    fn outlines_are_as_exact_far_down_a_long_title_as_at_the_top() {
        // The same soft disc at both ends of a long picture.
        let (width, height, down) = (24, 8192, 8000);
        let mut coverage = vec![0.0; width * height];
        for (x, y) in (0..width).flat_map(|x| (0..24).map(move |y| (x, y))) {
            let covered = (5.3 - (x as f32 - 11.6).hypot(y as f32 - 11.8)).clamp(0.0, 1.0);
            coverage[y * width + x] = covered;
            coverage[(y + down) * width + x] = covered;
        }
        let far = distances(&coverage, width, Region { left: 0, top: 0, right: width, bottom: height });
        let apart = (0..24 * width).map(|at| (far[at] - far[at + down * width]).abs()).fold(0.0, f32::max);
        assert!(apart < 0.01, "{apart} pixels");
    }

    #[test]
    fn the_shadow_is_a_dark_offset_copy_under_the_text() {
        let plain = ink_bounds(&rasterize(&spec("T", [0.5, 0.5]))).unwrap();
        let mut shadowed = spec("T", [0.5, 0.5]);
        // A quarter of 36 px: 9 px right and down, at 50 %.
        shadowed.style.shadow_offset = [0.25, 0.25];
        shadowed.style.shadow_opacity = 0.5;
        let shadowed = rasterize(&shadowed);

        // Half as opaque as the text: the same edge pixels count at half the alpha.
        let dark = bounds_of(&shadowed, |pixel| pixel[..3] == [0, 0, 0] && pixel[3] > 16).unwrap();
        assert_eq!((dark.2, dark.3), (plain.2 + 9, plain.3 + 9));
        let darkest = shadowed
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[..3] == [0, 0, 0])
            .map(|pixel| pixel[3])
            .max();
        assert_eq!(darkest, Some(128));
        // The text still covers its shadow.
        let all = ink_bounds(&shadowed).unwrap();
        assert_eq!((all.0, all.1), (plain.0, plain.1));
        assert_eq!(pixel(&shadowed, plain.0 + 2, plain.1 + 1), [255, 200, 0, 255]);

        // Without opacity there is no shadow, whatever the offset.
        let mut hidden = spec("T", [0.5, 0.5]);
        hidden.style.shadow_offset = [0.25, 0.25];
        assert_eq!(ink_bounds(&rasterize(&hidden)), Some(plain));
    }

    #[test]
    fn a_font_file_changes_the_letters_and_a_missing_one_falls_back() {
        let reference = rasterize(&spec("Wagon", [0.5, 0.5]));
        let mut missing = spec("Wagon", [0.5, 0.5]);
        missing.style.font = Some(PathBuf::from("Z:/vegars/no-such-font.ttf"));
        assert_eq!(rasterize(&missing), reference);

        // Any font of the system will do; skipped where none is installed.
        let Some(font) = crate::fonts::system_fonts().into_iter().next() else {
            eprintln!("no system font found: skipped");
            return;
        };
        let mut other = spec("Wagon", [0.5, 0.5]);
        other.style.font = Some(font.path.clone());
        let drawn = rasterize(&other);
        assert!(ink_bounds(&drawn).is_some(), "{} drew nothing", font.path.display());

        // A missing one that is back is used, once told to look for it again.
        let path = std::env::temp_dir().join(format!("vegars-font-{}.ttf", std::process::id()));
        missing.style.font = Some(path.clone());
        assert!(rasterize(&missing) == reference);
        std::fs::copy(&font.path, &path).unwrap();
        retry_failed_fonts();
        let back = rasterize(&missing);
        std::fs::remove_file(&path).unwrap();
        assert!(back == drawn);
    }

    #[test]
    fn a_title_out_of_the_frame_is_drawn_whole_in_a_larger_picture() {
        let style = TextStyle { outline_width: 0.1, shadow_offset: [0.0, 0.5], ..Default::default() };
        let credits = |lines: usize, size: f32| {
            let text = vec!["Montage et musique"; lines].join("\n");
            TextSpec { text, size, position: [0.5, 0.7], style: style.clone(), ..spec("", [0.0; 2]) }
        };
        let fits = credits(3, 0.05);
        assert_eq!(whole_title(fits.clone()), (fits, [1.0; 2]));

        // The last one is so long that it takes a picture with fewer pixels.
        for (spec, grown) in
            [(credits(1, 0.25), [2.0, 1.0]), (credits(20, 0.05), [1.0, 2.0]), (credits(1000, 0.05), [1.0, 52.0])]
        {
            let pixels = spec.size * spec.frame.1 as f32;
            let (whole, times) = whole_title(spec.clone());
            assert_eq!(times, grown);
            let [left, top, right, bottom] = title_box(&whole);
            assert!(left >= 0.0 && top >= 0.0 && right <= 1.0 && bottom <= 1.0, "{:?}", title_box(&whole));
            let (wide, high) = (spec.frame.0 as f32 * times[0], spec.frame.1 as f32 * times[1]);
            let scale = whole.frame.1 as f32 / high;
            assert!(scale == 1.0 || whole.frame.1 == 8192, "{:?}", whole.frame);
            assert!((whole.frame.0 as f32 / wide - scale).abs() < 0.01);
            // The letters are as large, and at the same place from the middle.
            assert!((whole.size * whole.frame.1 as f32 / scale - pixels).abs() < 0.01);
            assert!(((whole.position[1] - 0.5) * times[1] - 0.2).abs() < 1e-4);
        }
    }

    #[test]
    fn distances_are_exact() {
        // One glyph pixel in the middle of a 7x5 field.
        let mut coverage = vec![0.0; 35];
        coverage[2 * 7 + 3] = 1.0;
        let field = distances(&coverage, 7, Region { left: 0, top: 0, right: 7, bottom: 5 });
        assert_eq!(field[2 * 7 + 3], 0.0);
        assert_eq!(field[2 * 7], 3.0);
        assert_eq!(field[3], 2.0);
        assert!((field[0] - 13.0_f32.sqrt()).abs() < 1e-5);
        assert!((field[4 * 7 + 6] - 13.0_f32.sqrt()).abs() < 1e-5);
    }

    #[test]
    fn the_box_of_a_title_holds_its_letters() {
        for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            let spec = TextSpec {
                text: "Deux\nlignes AV".to_owned(),
                size: 0.15,
                color: [255; 4],
                position: [0.5, 0.4],
                style: TextStyle { align, shadow_opacity: 0.0, ..Default::default() },
                frame: (640, 360),
            };
            let image = rasterize(&spec);
            let inked = |x: u32, y: u32| image.pixels[((y * 640 + x) * 4 + 3) as usize] > 0;
            let all = (0..360).flat_map(|y| (0..640).map(move |x| (x, y))).filter(|(x, y)| inked(*x, *y));
            let (mut from, mut to) = ([1.0_f32; 2], [0.0_f32; 2]);
            for (x, y) in all {
                let point = [x as f32 / 640.0, y as f32 / 360.0];
                from = [from[0].min(point[0]), from[1].min(point[1])];
                to = [to[0].max(point[0]), to[1].max(point[1])];
            }
            let [left, top, right, bottom] = title_box(&spec);
            assert!(left <= from[0] + 0.01 && to[0] <= right + 0.01, "{align:?}: {left}..{right}, {from:?} {to:?}");
            assert!(top <= from[1] && to[1] <= bottom, "{align:?}: {top}..{bottom}");
            // And not much more.
            assert!(from[0] - left < 0.02 && right - to[0] < 0.02, "{align:?}");
        }
    }
}
