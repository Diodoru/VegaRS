//! Horizontal zoom and scroll of the timeline: the mapping between time and
//! pixels. Pure arithmetic, independent of egui.

use vegars_core::Time;

/// Five hours in the width of a screen.
pub const MIN_PIXELS_PER_SECOND: f64 = 0.1;
pub const MAX_PIXELS_PER_SECOND: f64 = 4000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineView {
    /// Horizontal zoom.
    pub pixels_per_second: f64,
    /// Time shown at the left edge of the track area, in seconds.
    pub scroll: f64,
    /// Vertical scroll of the track list, in pixels.
    pub scroll_y: f32,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self { pixels_per_second: 40.0, scroll: 0.0, scroll_y: 0.0 }
    }
}

impl TimelineView {
    /// Horizontal offset of `time` from the left edge of the track area.
    pub fn time_to_x(&self, time: Time) -> f32 {
        ((time.as_secs_f64() - self.scroll) * self.pixels_per_second) as f32
    }

    /// Time under the horizontal offset `x`, never negative.
    pub fn x_to_time(&self, x: f32) -> Time {
        Time::from_secs_f64((self.scroll + f64::from(x) / self.pixels_per_second).max(0.0))
    }

    /// Duration covered by `pixels`.
    pub fn duration_of(&self, pixels: f32) -> Time {
        Time::from_secs_f64(f64::from(pixels) / self.pixels_per_second)
    }

    /// Zoom by `factor`, keeping the time under the offset `x` in place
    /// (mouse-wheel zoom centred on the pointer).
    pub fn zoom_around(&mut self, x: f32, factor: f64) {
        let anchor = self.scroll + f64::from(x) / self.pixels_per_second;
        self.pixels_per_second = (self.pixels_per_second * factor).clamp(MIN_PIXELS_PER_SECOND, MAX_PIXELS_PER_SECOND);
        self.scroll = (anchor - f64::from(x) / self.pixels_per_second).max(0.0);
    }

    /// Show everything up to `end`, and a little more, in `width` pixels.
    pub fn fit(&mut self, end: Time, width: f32) {
        self.scroll = 0.0;
        if end > Time::ZERO {
            let scale = f64::from(width) * 0.95 / end.as_secs_f64();
            // A very short project does not need to fill the screen.
            self.pixels_per_second = scale.clamp(MIN_PIXELS_PER_SECOND, 200.0);
        }
    }

    pub fn scroll_by_pixels(&mut self, pixels: f32) {
        self.scroll = (self.scroll + f64::from(pixels) / self.pixels_per_second).max(0.0);
    }

    /// Scroll so that `time` is visible in a track area `width` pixels wide
    /// (used to follow the playhead). Returns whether the view moved.
    pub fn follow(&mut self, time: Time, width: f32) -> bool {
        let x = self.time_to_x(time);
        if (0.0..=width).contains(&x) {
            return false;
        }
        // Page: put the time a tenth of the way in when playing forward,
        // nine tenths when it left by the left edge.
        let fraction = if x > width { 0.1 } else { 0.9 };
        let offset = f64::from(width * fraction) / self.pixels_per_second;
        self.scroll = (time.as_secs_f64() - offset).max(0.0);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    #[test]
    fn time_and_pixels_round_trip() {
        let view = TimelineView { pixels_per_second: 50.0, scroll: 2.0, ..Default::default() };
        assert_eq!(view.time_to_x(secs(2.0)), 0.0);
        assert_eq!(view.time_to_x(secs(4.0)), 100.0);
        assert_eq!(view.x_to_time(100.0), secs(4.0));
        assert_eq!(view.x_to_time(-1000.0), Time::ZERO);
        assert_eq!(view.duration_of(25.0), secs(0.5));
    }

    #[test]
    fn zoom_keeps_the_time_under_the_pointer() {
        let mut view = TimelineView { pixels_per_second: 50.0, scroll: 2.0, ..Default::default() };
        let under_pointer = view.x_to_time(300.0);

        view.zoom_around(300.0, 2.0);

        assert_eq!(view.pixels_per_second, 100.0);
        assert_eq!(view.x_to_time(300.0), under_pointer);
        assert!((view.time_to_x(under_pointer) - 300.0).abs() < 1e-3);
    }

    #[test]
    fn zoom_is_clamped() {
        let mut view = TimelineView::default();
        view.zoom_around(0.0, 1e9);
        assert_eq!(view.pixels_per_second, MAX_PIXELS_PER_SECOND);
        view.zoom_around(0.0, 1e-12);
        assert_eq!(view.pixels_per_second, MIN_PIXELS_PER_SECOND);
    }

    #[test]
    fn zooming_out_never_scrolls_before_zero() {
        let mut view = TimelineView { pixels_per_second: 100.0, scroll: 0.5, ..Default::default() };
        view.zoom_around(800.0, 0.1);
        assert_eq!(view.scroll, 0.0);
        view.scroll_by_pixels(-500.0);
        assert_eq!(view.scroll, 0.0);
    }

    #[test]
    fn follow_pages_when_the_time_leaves_the_view() {
        let mut view = TimelineView { pixels_per_second: 10.0, scroll: 0.0, ..Default::default() };
        assert!(!view.follow(secs(50.0), 1000.0));

        assert!(view.follow(secs(120.0), 1000.0));
        assert_eq!(view.scroll, 110.0);

        assert!(view.follow(secs(100.0), 1000.0));
        assert_eq!(view.scroll, 10.0);
    }
}
