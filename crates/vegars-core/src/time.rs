//! Exact timeline time base.
//!
//! Time is stored as an integer number of ticks so that edits never drift.
//! One second is [`TICKS_PER_SECOND`] ticks ("flicks"), a value divisible by
//! every common frame rate (24, 25, 30, 50, 60, and the NTSC x/1001 rates) and
//! audio sample rate (44.1 kHz, 48 kHz, 96 kHz), so frame and sample
//! boundaries are represented without rounding.

use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// Number of ticks in one second.
pub const TICKS_PER_SECOND: i64 = 705_600_000;

/// A rational frame rate (`num / den` frames per second).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

impl FrameRate {
    pub const FPS_24: Self = Self::new(24, 1);
    pub const FPS_25: Self = Self::new(25, 1);
    pub const FPS_30: Self = Self::new(30, 1);
    pub const FPS_50: Self = Self::new(50, 1);
    pub const FPS_60: Self = Self::new(60, 1);
    pub const NTSC_23_976: Self = Self::new(24_000, 1001);
    pub const NTSC_29_97: Self = Self::new(30_000, 1001);
    pub const NTSC_59_94: Self = Self::new(60_000, 1001);

    /// The usual frame rates, slowest first.
    pub const STANDARD: [Self; 8] = [
        Self::NTSC_23_976,
        Self::FPS_24,
        Self::FPS_25,
        Self::NTSC_29_97,
        Self::FPS_30,
        Self::FPS_50,
        Self::NTSC_59_94,
        Self::FPS_60,
    ];

    pub const fn new(num: u32, den: u32) -> Self {
        assert!(num > 0 && den > 0, "frame rate terms must be non-zero");
        Self { num, den }
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }

    /// Duration of a single frame.
    pub fn frame_duration(self) -> Time {
        Time::from_frames(1, self)
    }

    /// Ticks per frame denominator: `ticks = frames * TPS * den / num`.
    fn ticks_per_frame_terms(self) -> (i128, i128) {
        (i128::from(TICKS_PER_SECOND) * i128::from(self.den), i128::from(self.num))
    }
}

/// A position or duration on the timeline, in ticks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Time(i64);

impl Time {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(i64::MAX);

    pub const fn from_ticks(ticks: i64) -> Self {
        Self(ticks)
    }

    pub const fn ticks(self) -> i64 {
        self.0
    }

    pub const fn from_secs(secs: i64) -> Self {
        Self(secs * TICKS_PER_SECOND)
    }

    pub const fn from_millis(millis: i64) -> Self {
        Self(millis * (TICKS_PER_SECOND / 1000))
    }

    pub fn from_secs_f64(secs: f64) -> Self {
        Self((secs * TICKS_PER_SECOND as f64).round() as i64)
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / TICKS_PER_SECOND as f64
    }

    /// Start time of frame number `frames` at `rate`: the first tick that is in
    /// this frame, at the rates whose frames are not a whole number of ticks.
    pub fn from_frames(frames: i64, rate: FrameRate) -> Self {
        let (mul, div) = rate.ticks_per_frame_terms();
        Self(-(i128::from(-frames) * mul).div_euclid(div) as i64)
    }

    /// Index of the frame containing this time (floor).
    pub fn to_frames(self, rate: FrameRate) -> i64 {
        let (mul, div) = rate.ticks_per_frame_terms();
        (i128::from(self.0) * div).div_euclid(mul) as i64
    }

    /// Nearest frame boundary at `rate`.
    pub fn snap_to_frame(self, rate: FrameRate) -> Self {
        let (mul, div) = rate.ticks_per_frame_terms();
        let frames = (i128::from(self.0) * div + mul / 2).div_euclid(mul) as i64;
        Self::from_frames(frames, rate)
    }

    pub fn from_samples(samples: i64, sample_rate: u32) -> Self {
        let ticks = i128::from(samples) * i128::from(TICKS_PER_SECOND);
        Self(ticks.div_euclid(i128::from(sample_rate)) as i64)
    }

    pub fn to_samples(self, sample_rate: u32) -> i64 {
        let samples = i128::from(self.0) * i128::from(sample_rate);
        samples.div_euclid(i128::from(TICKS_PER_SECOND)) as i64
    }

    /// Multiply by a real factor (used for playback-rate conversions).
    pub fn scale(self, factor: f64) -> Self {
        Self((self.0 as f64 * factor).round() as i64)
    }

    /// Ratio `self / other` as a real number.
    pub fn ratio(self, other: Time) -> f64 {
        self.0 as f64 / other.0 as f64
    }

    /// Non-drop timecode `HH:MM:SS:FF` at `rate`.
    pub fn to_timecode(self, rate: FrameRate) -> String {
        let fps = rate.as_f64().round().max(1.0) as i64;
        let negative = self.0 < 0;
        let total = Time(self.0.abs()).to_frames(rate);
        let (frames, secs) = (total % fps, total / fps);
        format!(
            "{}{:02}:{:02}:{:02}:{:02}",
            if negative { "-" } else { "" },
            secs / 3600,
            (secs / 60) % 60,
            secs % 60,
            frames
        )
    }
}

impl Add for Time {
    type Output = Time;
    fn add(self, rhs: Time) -> Time {
        Time(self.0 + rhs.0)
    }
}

impl Sub for Time {
    type Output = Time;
    fn sub(self, rhs: Time) -> Time {
        Time(self.0 - rhs.0)
    }
}

impl AddAssign for Time {
    fn add_assign(&mut self, rhs: Time) {
        self.0 += rhs.0;
    }
}

impl SubAssign for Time {
    fn sub_assign(&mut self, rhs: Time) {
        self.0 -= rhs.0;
    }
}

impl Neg for Time {
    type Output = Time;
    fn neg(self) -> Time {
        Time(-self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_boundaries_are_exact_for_ntsc_rates() {
        let rate = FrameRate::NTSC_29_97;
        for frame in [0, 1, 2, 1000, 107_892] {
            let t = Time::from_frames(frame, rate);
            assert_eq!(t.to_frames(rate), frame);
        }
        // 30000 frames at 29.97 fps last exactly 1001 seconds.
        assert_eq!(Time::from_frames(30_000, rate), Time::from_secs(1001));
    }

    #[test]
    fn a_frame_starts_inside_itself_at_any_rate() {
        for (num, den) in [(283, 10), (45_123, 1000), (27, 1), (165, 1), (2997, 100), (25, 1), (60_000, 1001)] {
            let rate = FrameRate::new(num, den);
            for frame in -200..2000 {
                let time = Time::from_frames(frame, rate);
                assert_eq!(time.to_frames(rate), frame, "at {rate:?}");
                assert_eq!((time - Time::from_ticks(1)).to_frames(rate), frame - 1, "at {rate:?}");
                assert_eq!(time.snap_to_frame(rate), time, "at {rate:?}");
                // The frames of a range, counted from its start.
                for start in [1000, 1001, 1234] {
                    let inside = Time::from_frames(start, rate) + time;
                    assert_eq!(inside.to_frames(rate), start + frame, "from {start} at {rate:?}");
                }
            }
        }
    }

    #[test]
    fn sample_boundaries_are_exact() {
        for rate in [44_100, 48_000, 96_000] {
            assert_eq!(Time::from_samples(i64::from(rate), rate), Time::from_secs(1));
            assert_eq!(Time::from_secs(3).to_samples(rate), 3 * i64::from(rate));
        }
    }

    #[test]
    fn snapping_rounds_to_nearest_frame() {
        let rate = FrameRate::FPS_25;
        assert_eq!(Time::from_millis(59).snap_to_frame(rate), Time::from_millis(40));
        assert_eq!(Time::from_millis(61).snap_to_frame(rate), Time::from_millis(80));
    }

    #[test]
    fn timecode_formatting() {
        let t = Time::from_secs(3723) + Time::from_frames(7, FrameRate::FPS_25);
        assert_eq!(t.to_timecode(FrameRate::FPS_25), "01:02:03:07");
    }

    #[test]
    fn arithmetic_and_scaling() {
        let mut t = Time::from_secs(2);
        t += Time::from_millis(500);
        t -= Time::from_secs(1);
        assert_eq!(t, Time::from_millis(1500));
        assert_eq!(t.scale(2.0), Time::from_secs(3));
        assert_eq!(-t + t, Time::ZERO);
        assert!((Time::from_secs_f64(0.25).as_secs_f64() - 0.25).abs() < 1e-9);
    }
}
