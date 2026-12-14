//! Geometry of the timeline panel: where the headers, the ruler and each
//! track lane sit on screen.

use egui::{pos2, Rect};
use vegars_core::{Event, Time};

use super::view::TimelineView;

pub const HEADER_WIDTH: f32 = 214.0;
/// Marker/region bar above the ruler.
pub const MARKER_BAR_HEIGHT: f32 = 16.0;
pub const RULER_HEIGHT: f32 = 24.0;
pub const SCROLLBAR_HEIGHT: f32 = 12.0;
pub const TRACK_GAP: f32 = 2.0;

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// Top-left corner above the headers (add-track buttons).
    pub corner: Rect,
    pub marker_bar: Rect,
    pub ruler: Rect,
    /// Track header column.
    pub headers: Rect,
    /// Track lanes.
    pub tracks: Rect,
    pub scrollbar: Rect,
}

impl Layout {
    pub fn new(rect: Rect) -> Self {
        let split_x = (rect.left() + HEADER_WIDTH).min(rect.right());
        let marker_bottom = (rect.top() + MARKER_BAR_HEIGHT).min(rect.bottom());
        let ruler_bottom = (marker_bottom + RULER_HEIGHT).min(rect.bottom());
        let scrollbar_top = (rect.bottom() - SCROLLBAR_HEIGHT).max(ruler_bottom);
        Self {
            corner: Rect::from_min_max(rect.min, pos2(split_x, ruler_bottom)),
            marker_bar: Rect::from_min_max(pos2(split_x, rect.top()), pos2(rect.right(), marker_bottom)),
            ruler: Rect::from_min_max(pos2(split_x, marker_bottom), pos2(rect.right(), ruler_bottom)),
            headers: Rect::from_min_max(pos2(rect.left(), ruler_bottom), pos2(split_x, scrollbar_top)),
            tracks: Rect::from_min_max(pos2(split_x, ruler_bottom), pos2(rect.right(), scrollbar_top)),
            scrollbar: Rect::from_min_max(pos2(split_x, scrollbar_top), rect.max),
        }
    }

    /// Marker bar, ruler and lanes together: everything with a time axis.
    pub fn time_area(&self) -> Rect {
        Rect::from_min_max(self.marker_bar.min, self.tracks.max)
    }

    pub fn time_to_x(&self, view: &TimelineView, time: Time) -> f32 {
        self.tracks.left() + view.time_to_x(time)
    }

    pub fn x_to_time(&self, view: &TimelineView, x: f32) -> Time {
        view.x_to_time(x - self.tracks.left())
    }

    fn track_top(&self, view: &TimelineView, index: usize) -> f32 {
        self.tracks.top() + index as f32 * (view.track_height + TRACK_GAP) - view.scroll_y
    }

    /// Lane of the track at `index` (may extend outside the visible area).
    pub fn lane(&self, view: &TimelineView, index: usize) -> Rect {
        let top = self.track_top(view, index);
        Rect::from_min_max(pos2(self.tracks.left(), top), pos2(self.tracks.right(), top + view.track_height))
    }

    /// Header of the track at `index`.
    pub fn header(&self, view: &TimelineView, index: usize) -> Rect {
        let top = self.track_top(view, index);
        Rect::from_min_max(pos2(self.headers.left(), top), pos2(self.headers.right(), top + view.track_height))
    }

    /// Index of the track whose lane contains the vertical position `y`.
    pub fn track_at(&self, view: &TimelineView, y: f32, track_count: usize) -> Option<usize> {
        let offset = y - self.tracks.top() + view.scroll_y;
        if offset < 0.0 {
            return None;
        }
        let index = (offset / (view.track_height + TRACK_GAP)) as usize;
        (index < track_count).then_some(index)
    }

    /// Total height of `track_count` lanes.
    pub fn content_height(view: &TimelineView, track_count: usize) -> f32 {
        track_count as f32 * (view.track_height + TRACK_GAP)
    }

    /// Screen rectangle of an event on the track at `track_index`.
    pub fn event_rect(&self, view: &TimelineView, track_index: usize, event: &Event) -> Rect {
        let lane = self.lane(view, track_index);
        Rect::from_min_max(
            pos2(self.time_to_x(view, event.start), lane.top() + 1.0),
            pos2(self.time_to_x(view, event.end()), lane.bottom() - 1.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use egui::vec2;

    use super::*;

    fn layout() -> Layout {
        Layout::new(Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 400.0)))
    }

    #[test]
    fn areas_tile_the_panel() {
        let layout = layout();
        assert_eq!(layout.corner.right(), layout.ruler.left());
        assert_eq!(layout.marker_bar.bottom(), layout.ruler.top());
        assert_eq!(layout.ruler.bottom(), layout.tracks.top());
        assert_eq!(layout.headers.right(), layout.tracks.left());
        assert_eq!(layout.tracks.bottom(), layout.scrollbar.top());
        assert_eq!(layout.tracks.left(), 10.0 + HEADER_WIDTH);
    }

    #[test]
    fn time_maps_from_the_left_of_the_lanes() {
        let layout = layout();
        let view = TimelineView { pixels_per_second: 10.0, scroll: 1.0, ..Default::default() };
        let x = layout.time_to_x(&view, Time::from_secs(3));
        assert_eq!(x, layout.tracks.left() + 20.0);
        assert_eq!(layout.x_to_time(&view, x), Time::from_secs(3));
    }

    #[test]
    fn tracks_are_found_by_vertical_position() {
        let layout = layout();
        let view = TimelineView { track_height: 50.0, ..Default::default() };
        let top = layout.tracks.top();
        assert_eq!(layout.track_at(&view, top + 10.0, 3), Some(0));
        assert_eq!(layout.track_at(&view, top + 60.0, 3), Some(1));
        assert_eq!(layout.track_at(&view, top + 400.0, 3), None);
        assert_eq!(layout.track_at(&view, top - 5.0, 3), None);
        assert_eq!(layout.lane(&view, 1).top(), top + 52.0);

        let scrolled = TimelineView { scroll_y: 52.0, ..view };
        assert_eq!(layout.track_at(&scrolled, top + 10.0, 3), Some(1));
    }
}
