//! Colour tables: reading `.cube` files.

use std::path::Path;

/// What each colour becomes: `size` steps of red, green and blue from 0 to 1,
/// red changing fastest.
#[derive(Clone, Debug, PartialEq)]
pub struct Cube {
    pub size: usize,
    pub values: Vec<[f32; 3]>,
}

/// Steps of the tables made from a file with one curve per channel.
const CURVE_SIZE: usize = 64;
const SIZES: std::ops::RangeInclusive<usize> = 2..=129;

impl Cube {
    /// Read a `.cube` file. The error says what is wrong, for the user.
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        Self::parse(&String::from_utf8_lossy(&bytes))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let invalid = || "ce n'est pas une LUT .cube valide".to_owned();
        let (mut cube_size, mut curve_size) = (None, None);
        let (mut low, mut high) = ([0.0_f32; 3], [1.0_f32; 3]);
        let mut values: Vec<[f32; 3]> = Vec::new();
        // Some editors begin their files with a mark.
        let text = text.trim_start_matches('\u{FEFF}');
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            let triple = |words: &mut dyn Iterator<Item = &str>| -> Option<[f32; 3]> {
                let mut next = || words.next()?.parse().ok().filter(|value: &f32| value.is_finite());
                Some([next()?, next()?, next()?])
            };
            match first {
                "LUT_3D_SIZE" => cube_size = words.next().and_then(|size| size.parse::<usize>().ok()),
                "LUT_1D_SIZE" => curve_size = words.next().and_then(|size| size.parse::<usize>().ok()),
                "DOMAIN_MIN" => low = triple(&mut words).ok_or_else(invalid)?,
                "DOMAIN_MAX" => high = triple(&mut words).ok_or_else(invalid)?,
                "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                    let mut next = || words.next().and_then(|word| word.parse().ok()).ok_or_else(invalid);
                    (low, high) = ([next()?; 3], [next()?; 3]);
                }
                _ if first.starts_with(|c: char| c.is_ascii_alphabetic()) => {}
                _ => values.push(triple(&mut line.split_whitespace()).ok_or_else(invalid)?),
            }
        }
        if (0..3).any(|channel| high[channel] <= low[channel]) {
            return Err(invalid());
        }
        let place = |value: f32, channel: usize| (value - low[channel]) / (high[channel] - low[channel]);
        if let Some(size) = cube_size {
            if !SIZES.contains(&size) || values.len() != size * size * size {
                return Err(invalid());
            }
            let cube = Self { size, values };
            if (low, high) == ([0.0; 3], [1.0; 3]) {
                return Ok(cube);
            }
            return Ok(Self::sampled(size, |rgb| cube.apply([0, 1, 2].map(|channel| place(rgb[channel], channel)))));
        }
        if curve_size.is_none_or(|size| size < 2 || size != values.len()) {
            return Err(invalid());
        }
        let curve = |value: f32, channel: usize| {
            let position = place(value, channel).clamp(0.0, 1.0) * (values.len() - 1) as f32;
            let index = (position as usize).min(values.len() - 2);
            let (a, b) = (values[index][channel], values[index + 1][channel]);
            a + (b - a) * (position - index as f32)
        };
        Ok(Self::sampled(CURVE_SIZE, |rgb| [0, 1, 2].map(|channel| curve(rgb[channel], channel))))
    }

    /// The table of what `function` makes of each colour.
    fn sampled(size: usize, function: impl Fn([f32; 3]) -> [f32; 3]) -> Self {
        let step = |index: usize| index as f32 / (size - 1) as f32;
        let colors = (0..size * size * size).map(|n| [step(n % size), step(n / size % size), step(n / size / size)]);
        Self { size, values: colors.map(function).collect() }
    }

    /// What `rgb` becomes, interpolated between the steps: the reference of
    /// what the graphics card does.
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let position = rgb.map(|channel| channel.clamp(0.0, 1.0) * (self.size - 1) as f32);
        let base = position.map(|p| (p as usize).min(self.size - 2));
        let mut out = [0.0; 3];
        for corner in 0..8 {
            let (mut weight, mut index, mut stride) = (1.0, 0, 1);
            for channel in 0..3 {
                let far = corner >> channel & 1;
                let fraction = position[channel] - base[channel] as f32;
                weight *= if far == 1 { fraction } else { 1.0 - fraction };
                index += (base[channel] + far) * stride;
                stride *= self.size;
            }
            for (out, value) in out.iter_mut().zip(self.values[index]) {
                *out += value * weight;
            }
        }
        out
    }

    /// The texels of a 3D texture of 16-bit floats, opaque.
    pub(crate) fn texels(&self) -> Vec<u8> {
        let one = half(1.0);
        self.values
            .iter()
            .flat_map(|[r, g, b]| [half(*r), half(*g), half(*b), one])
            .flat_map(u16::to_ne_bytes)
            .collect()
    }
}

/// `value`, brought in `0..=1`, as a 16-bit float.
fn half(value: f32) -> u16 {
    let value = value.clamp(0.0, 1.0);
    // Below 2^-14, numbers are counted in steps of 2^-24.
    if value < 1.0 / 16_384.0 {
        return (value * 16_777_216.0).round() as u16;
    }
    // The exponent goes from a bias of 127 to one of 15, and the fraction from
    // 23 bits to 10; rounding up can carry to the exponent, as it should.
    let bits = value.to_bits();
    ((bits - (112 << 23) + (1 << 12)) >> 13) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Red and blue swapped, and green halved.
    const SWAP: &str = "TITLE \"essai\"\n# commentaire\nLUT_3D_SIZE 2\n0 0 0\n0 0 1\n0 .5 0\n0 .5 1\n1 0 0\n1 0 1\n1 .5 0\n1 0.5 1.0\n";

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    #[test]
    fn a_cube_is_read_and_interpolated() {
        let cube = Cube::parse(SWAP).unwrap();
        assert_eq!((cube.size, cube.values.len()), (2, 8));
        for rgb in [[0.0; 3], [1.0; 3], [0.2, 0.6, 0.9], [0.5, 0.1, 0.0]] {
            assert!(near(cube.apply(rgb), [rgb[2], rgb[1] / 2.0, rgb[0]]), "{rgb:?}: {:?}", cube.apply(rgb));
        }
        assert!(near(cube.apply([-1.0, 5.0, 0.5]), [0.5, 0.5, 0.0]));
        // Saved again by a text editor that marks its files.
        assert_eq!(Cube::parse(&format!("\u{FEFF}{SWAP}")), Ok(cube));
    }

    #[test]
    fn curves_and_other_input_ranges_are_understood() {
        // A curve per channel: red squared (roughly), green inverted, blue kept.
        let curves: String =
            (0..=10).map(|n| n as f32 / 10.0).map(|x| format!("{} {} {x}\n", x * x, 1.0 - x)).collect();
        let cube = Cube::parse(&format!("LUT_1D_SIZE 11\n{curves}")).unwrap();
        let [r, g, b] = cube.apply([0.5, 0.25, 0.7]);
        assert!((r - 0.25).abs() < 0.01 && (g - 0.75).abs() < 0.01 && (b - 0.7).abs() < 0.01, "{r} {g} {b}");
        // Half of the input range is out of 0..1: a colour is found further on.
        let wide = Cube::parse(&SWAP.replace("LUT_3D_SIZE 2", "LUT_3D_SIZE 2\nDOMAIN_MAX 2 2 2")).unwrap();
        assert!(near(wide.apply([1.0; 3]), [0.5, 0.25, 0.5]));
    }

    #[test]
    fn damaged_files_are_refused() {
        for text in ["", "LUT_3D_SIZE 2\n0 0 0\n", "LUT_3D_SIZE 9999\n", "0 0 0\n1 1 1\n", &SWAP.replace(".5", "x")] {
            assert!(Cube::parse(text).is_err(), "{text}");
        }
        assert!(Cube::read(Path::new("Z:/absente.cube")).is_err());
    }

    #[test]
    fn sixteen_bit_floats_are_the_closest_ones() {
        assert_eq!([0.0, 1.0, 0.5, 0.25, 2.0, -1.0].map(half), [0, 0x3C00, 0x3800, 0x3400, 0x3C00, 0]);
        // The smallest one, and one third.
        assert_eq!([5.960_464_5e-8, 1.0 / 3.0].map(half), [1, 0x3555]);
    }
}
