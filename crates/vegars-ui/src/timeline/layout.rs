//! Geometry of the timeline panel: where the headers, the ruler and each
//! track lane sit on screen.

use egui::{pos2, Rect};
use vegars_core::{Event, Project, Time};

use super::view::TimelineView;

pub const HEADER_WIDTH: f32 = 214.0;
/// Marker/region bar above the ruler.
pub const MARKER_BAR_HEIGHT: f32 = 16.0;
pub const RULER_HEIGHT: f32 = 24.0;
/// Bottom row: horizontal scrollbar and the selection time boxes.
pub const BOTTOM_ROW_HEIGHT: f32 = 18.0;
pub const TRACK_GAP: f32 = 2.0;
/// Width of the three selection time boxes (start, end, length).
pub const TIME_BOXES_WIDTH: f32 = 3.0 * 104.0;
/// Height of the strip at the bottom of a header that resizes the track.
pub const RESIZE_GRIP: f32 = 5.0;

#[derive(Clone, Debug)]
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
    /// Selection start, end and length boxes, bottom right.
    pub time_boxes: Rect,
    /// `(offset from the top of the first lane, height)` of each lane.
    lanes: Vec<(f32, f32)>,
}

impl Layout {
    /// Lay out a panel for tracks of the given lane heights, top to bottom.
    pub fn new(rect: Rect, heights: impl IntoIterator<Item = f32>) -> Self {
        let split_x = (rect.left() + HEADER_WIDTH).min(rect.right());
        let marker_bottom = (rect.top() + MARKER_BAR_HEIGHT).min(rect.bottom());
        let ruler_bottom = (marker_bottom + RULER_HEIGHT).min(rect.bottom());
        let bottom_row = (rect.bottom() - BOTTOM_ROW_HEIGHT).max(ruler_bottom);
        let boxes_left = (rect.right() - TIME_BOXES_WIDTH).max(split_x);

        let mut offset = 0.0;
        let lanes = heights
            .into_iter()
            .map(|height| {
                let lane = (offset, height);
                offset += height + TRACK_GAP;
                lane
            })
            .collect();

        Self {
            corner: Rect::from_min_max(rect.min, pos2(split_x, ruler_bottom)),
            marker_bar: Rect::from_min_max(pos2(split_x, rect.top()), pos2(rect.right(), marker_bottom)),
            ruler: Rect::from_min_max(pos2(split_x, marker_bottom), pos2(rect.right(), ruler_bottom)),
            headers: Rect::from_min_max(pos2(rect.left(), ruler_bottom), pos2(split_x, bottom_row)),
            tracks: Rect::from_min_max(pos2(split_x, ruler_bottom), pos2(rect.right(), bottom_row)),
            scrollbar: Rect::from_min_max(pos2(split_x, bottom_row), pos2(boxes_left, rect.bottom())),
            time_boxes: Rect::from_min_max(pos2(boxes_left, bottom_row), rect.max),
            lanes,
        }
    }

    pub fn for_project(rect: Rect, project: &Project) -> Self {
        Self::new(rect, project.tracks.iter().map(|track| track.height))
    }

    pub fn track_count(&self) -> usize {
        self.lanes.len()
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

    /// Screen `(top, bottom)` of the lane at `index`; an empty span below
    /// the last lane for an unknown index.
    fn lane_span(&self, view: &TimelineView, index: usize) -> (f32, f32) {
        let origin = self.tracks.top() - view.scroll_y;
        match self.lanes.get(index) {
            Some((offset, height)) => (origin + offset, origin + offset + height),
            None => {
                let end = origin + self.content_height();
                (end, end)
            }
        }
    }

    /// Lane of the track at `index` (may extend outside the visible area).
    pub fn lane(&self, view: &TimelineView, index: usize) -> Rect {
        let (top, bottom) = self.lane_span(view, index);
        Rect::from_min_max(pos2(self.tracks.left(), top), pos2(self.tracks.right(), bottom))
    }

    /// Header of the track at `index`.
    pub fn header(&self, view: &TimelineView, index: usize) -> Rect {
        let (top, bottom) = self.lane_span(view, index);
        Rect::from_min_max(pos2(self.headers.left(), top), pos2(self.headers.right(), bottom))
    }

    /// Strip at the bottom of a header that is dragged to resize the track.
    pub fn resize_grip(&self, view: &TimelineView, index: usize) -> Rect {
        let header = self.header(view, index);
        Rect::from_min_max(
            pos2(header.left(), header.bottom() - RESIZE_GRIP),
            pos2(header.right(), header.bottom() + TRACK_GAP),
        )
    }

    /// Index of the track whose lane contains the vertical position `y`. None
    /// outside of the lanes: those that are scrolled there are out of sight.
    pub fn track_at(&self, view: &TimelineView, y: f32) -> Option<usize> {
        if !self.tracks.y_range().contains(y) {
            return None;
        }
        (0..self.lanes.len()).find(|index| {
            let (top, bottom) = self.lane_span(view, *index);
            top <= y && y < bottom + TRACK_GAP
        })
    }

    /// Total height of the lanes.
    pub fn content_height(&self) -> f32 {
        self.lanes.last().map_or(0.0, |(offset, height)| offset + height + TRACK_GAP)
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

    fn layout(heights: &[f32]) -> Layout {
        Layout::new(Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 400.0)), heights.iter().copied())
    }

    #[test]
    fn areas_tile_the_panel() {
        let layout = layout(&[]);
        assert_eq!(layout.corner.right(), layout.ruler.left());
        assert_eq!(layout.marker_bar.bottom(), layout.ruler.top());
        assert_eq!(layout.ruler.bottom(), layout.tracks.top());
        assert_eq!(layout.headers.right(), layout.tracks.left());
        assert_eq!(layout.tracks.bottom(), layout.scrollbar.top());
        assert_eq!(layout.scrollbar.right(), layout.time_boxes.left());
        assert_eq!(layout.time_boxes.right(), 1010.0);
        assert_eq!(layout.tracks.left(), 10.0 + HEADER_WIDTH);
    }

    #[test]
    fn time_maps_from_the_left_of_the_lanes() {
        let layout = layout(&[]);
        let view = TimelineView { pixels_per_second: 10.0, scroll: 1.0, ..Default::default() };
        let x = layout.time_to_x(&view, Time::from_secs(3));
        assert_eq!(x, layout.tracks.left() + 20.0);
        assert_eq!(layout.x_to_time(&view, x), Time::from_secs(3));
    }

    #[test]
    fn lanes_stack_with_their_own_heights() {
        let layout = layout(&[50.0, 100.0, 30.0]);
        let view = TimelineView::default();
        let top = layout.tracks.top();

        assert_eq!(layout.lane(&view, 0).y_range(), (top..=top + 50.0));
        assert_eq!(layout.lane(&view, 1).y_range(), (top + 52.0..=top + 152.0));
        assert_eq!(layout.lane(&view, 2).top(), top + 154.0);
        assert_eq!(layout.content_height(), 186.0);
        assert_eq!(layout.header(&view, 1).y_range(), layout.lane(&view, 1).y_range());
        assert!(!layout.lane(&view, 9).is_positive());
    }

    #[test]
    fn tracks_are_found_by_vertical_position() {
        let layout = layout(&[50.0, 100.0, 30.0]);
        let view = TimelineView::default();
        let top = layout.tracks.top();
        assert_eq!(layout.track_at(&view, top + 10.0), Some(0));
        assert_eq!(layout.track_at(&view, top + 60.0), Some(1));
        assert_eq!(layout.track_at(&view, top + 160.0), Some(2));
        assert_eq!(layout.track_at(&view, top + 400.0), None);
        assert_eq!(layout.track_at(&view, top - 5.0), None);

        let scrolled = TimelineView { scroll_y: 52.0, ..view };
        assert_eq!(layout.track_at(&scrolled, top + 10.0), Some(1));
        // The first one is behind the ruler.
        assert_eq!(layout.track_at(&scrolled, top - 5.0), None);
        let long = self::layout(&[300.0, 300.0]);
        assert_eq!(long.track_at(&view, long.scrollbar.center().y), None);
    }
}
