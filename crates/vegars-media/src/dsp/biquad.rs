//! Second-order filters, the building blocks of equalisers.

use std::f64::consts::TAU;

/// Coefficients of a filter, normalised.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Biquad {
    pub b: [f64; 3],
    pub a: [f64; 2],
}

impl Biquad {
    /// From the usual design formulas (R. Bristow-Johnson's cookbook).
    fn normalised(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { b: b.map(|b| b / a[0]), a: [a[1] / a[0], a[2] / a[0]] }
    }

    /// `(amplitude, cosine, alpha)` of a filter at `frequency`.
    fn terms(rate: f64, frequency: f64, gain_db: f64, q: f64) -> (f64, f64, f64) {
        // A band at the edge of what the rate can carry would be unstable.
        let angle = TAU * (frequency / rate).min(0.49);
        (10.0_f64.powf(gain_db / 40.0), angle.cos(), angle.sin() / (2.0 * q))
    }

    /// Raise or lower a band around `frequency`.
    pub fn bell(rate: f64, frequency: f64, gain_db: f64, q: f64) -> Self {
        let (amplitude, cos, alpha) = Self::terms(rate, frequency, gain_db, q);
        Self::normalised(
            [1.0 + alpha * amplitude, -2.0 * cos, 1.0 - alpha * amplitude],
            [1.0 + alpha / amplitude, -2.0 * cos, 1.0 - alpha / amplitude],
        )
    }

    /// Raise or lower everything below `frequency`.
    pub fn low_shelf(rate: f64, frequency: f64, gain_db: f64, q: f64) -> Self {
        let (a, cos, alpha) = Self::terms(rate, frequency, gain_db, q);
        let slope = 2.0 * a.sqrt() * alpha;
        Self::normalised(
            [
                a * ((a + 1.0) - (a - 1.0) * cos + slope),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - slope),
            ],
            [
                (a + 1.0) + (a - 1.0) * cos + slope,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - slope,
            ],
        )
    }

    /// Raise or lower everything above `frequency`.
    pub fn high_shelf(rate: f64, frequency: f64, gain_db: f64, q: f64) -> Self {
        let (a, cos, alpha) = Self::terms(rate, frequency, gain_db, q);
        let slope = 2.0 * a.sqrt() * alpha;
        Self::normalised(
            [
                a * ((a + 1.0) + (a - 1.0) * cos + slope),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - slope),
            ],
            [
                (a + 1.0) - (a - 1.0) * cos + slope,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - slope,
            ],
        )
    }
}

/// What a filter remembers of one channel.
#[derive(Clone, Copy, Debug, Default)]
pub struct State([f64; 2]);

impl State {
    pub fn process(&mut self, filter: &Biquad, input: f64) -> f64 {
        let output = filter.b[0] * input + self.0[0];
        self.0[0] = filter.b[1] * input - filter.a[0] * output + self.0[1];
        self.0[1] = filter.b[2] * input - filter.a[1] * output;
        output
    }
}
