//! Geometry of the level envelope drawn on each event: opacity for video
//! events, volume for audio events.

use egui::{pos2, Pos2, Rect};
use vegars_core::{Event, Time};

use super::layout::Layout;
use super::view::TimelineView;

/// Height of the title strip at the top of an event.
pub const TITLE_HEIGHT: f32 = 14.0;
/// How close to the line the pointer must be to grab it.
const LINE_REACH: f32 = 4.0;
/// How close to a keyframe the pointer must be to grab it.
const POINT_REACH: f32 = 7.0;

/// What part of an envelope is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvelopeHit {
    /// The keyframe at this index.
    Point(usize),
    Line,
}

/// Area of an event in which its level is plotted: the bottom is level 0,
/// the top is the maximum level.
pub fn area(event_rect: Rect) -> Rect {
    let top = (event_rect.top() + TITLE_HEIGHT + 4.0).min(event_rect.bottom());
    let bottom = (event_rect.bottom() - 4.0).max(top);
    Rect::from_min_max(pos2(event_rect.left(), top), pos2(event_rect.right(), bottom))
}

/// Whether an event has room for its envelopes: those that are not drawn cannot
/// be grabbed either.
pub fn is_drawn(event_rect: Rect) -> bool {
    event_rect.width() >= 4.0 && area(event_rect).height() >= 6.0
}

pub fn level_to_y(area: Rect, level: f32, max_level: f32) -> f32 {
    area.bottom() - area.height() * (level / max_level).clamp(0.0, 1.0)
}

pub fn y_to_level(area: Rect, y: f32, max_level: f32) -> f32 {
    unclamped_level(area, y, max_level).clamp(0.0, max_level)
}

/// The level at the height `y`, beyond the possible ones outside of the area.
pub fn unclamped_level(area: Rect, y: f32, max_level: f32) -> f32 {
    if area.height() <= 0.0 {
        return 0.0;
    }
    (area.bottom() - y) / area.height() * max_level
}

/// Screen position of each keyframe of `event`.
pub fn point_positions(layout: &Layout, view: &TimelineView, event: &Event, area: Rect, max_level: f32) -> Vec<Pos2> {
    event
        .envelope
        .iter()
        .map(|point| pos2(layout.time_to_x(view, event.start + point.time), level_to_y(area, point.value, max_level)))
        .collect()
}

/// Polyline of the level of `event` across its width.
pub fn line(layout: &Layout, view: &TimelineView, event: &Event, area: Rect, max_level: f32) -> Vec<Pos2> {
    let at = |time: Time| pos2(layout.time_to_x(view, time), level_to_y(area, event.level_at(time), max_level));
    let mut times = vec![event.start];
    for pair in event.envelope.windows(2) {
        // Sample inside each segment so that curved segments are drawn curved.
        const STEPS: i64 = 8;
        let (from, span) = (event.start + pair[0].time, pair[1].time - pair[0].time);
        times.extend((0..=STEPS).map(|step| from + Time::from_ticks(span.ticks() * step / STEPS)));
    }
    // Curves cut with the event keep an end outside of it.
    times.retain(|time| event.start <= *time && *time < event.end());
    times.push(event.end());
    times.sort();
    times.dedup();
    times.into_iter().map(at).collect()
}

/// The keyframe or line portion of the envelope of `event` under `pos`.
pub fn hit(
    layout: &Layout,
    view: &TimelineView,
    event: &Event,
    area: Rect,
    max_level: f32,
    pos: Pos2,
) -> Option<EnvelopeHit> {
    let points = point_positions(layout, view, event, area, max_level);
    let nearest = points
        .iter()
        .enumerate()
        // A curve that was cut keeps its end outside of the event, out of sight.
        .filter(|(index, _)| (Time::ZERO..=event.length).contains(&event.envelope[*index].time))
        .map(|(index, point)| (point.distance(pos), index))
        .filter(|(distance, _)| *distance <= POINT_REACH)
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, index)) = nearest {
        return Some(EnvelopeHit::Point(index));
    }
    let line_y = level_to_y(area, event.level_at(layout.x_to_time(view, pos.x)), max_level);
    ((pos.y - line_y).abs() <= LINE_REACH).then_some(EnvelopeHit::Line)
}

#[cfg(test)]
mod tests {
    use egui::vec2;
    use vegars_core::{EnvelopePoint, EventId, EventSpec};

    use super::*;

    /// An event from 10 s to 20 s at 10 px/s, with its plot area 100 px high.
    fn fixture() -> (Layout, TimelineView, Event, Rect) {
        let layout = Layout::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 400.0)), [122.0]);
        let view = TimelineView { pixels_per_second: 10.0, ..Default::default() };
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::from_secs(10),
            length: Time::from_secs(10),
            source_offset: Time::ZERO,
        };
        let event = Event::new(EventId(1), spec);
        let rect = layout.event_rect(&view, 0, &event);
        (layout, view, event, area(rect))
    }

    fn point(secs: i64, value: f32) -> EnvelopePoint {
        EnvelopePoint { time: Time::from_secs(secs), value, curve: Default::default() }
    }

    #[test]
    fn levels_map_to_the_plot_area() {
        let (_, _, _, area) = fixture();
        assert_eq!(area.height(), 98.0);
        assert_eq!(level_to_y(area, 0.0, 2.0), area.bottom());
        assert_eq!(level_to_y(area, 2.0, 2.0), area.top());
        assert_eq!(level_to_y(area, 1.0, 2.0), area.center().y);
        assert_eq!(y_to_level(area, area.center().y, 2.0), 1.0);
        assert_eq!(y_to_level(area, area.top() - 50.0, 1.0), 1.0);
    }

    #[test]
    fn a_flat_level_is_a_horizontal_line() {
        let (layout, view, mut event, area) = fixture();
        event.gain = 0.5;
        let points = line(&layout, &view, &event, area, 1.0);
        assert_eq!(points.len(), 2);
        assert_eq!(points[0], pos2(layout.tracks.left() + 100.0, area.center().y));
        assert_eq!(points[1], pos2(layout.tracks.left() + 200.0, area.center().y));
    }

    #[test]
    fn keyframes_and_line_are_hit_separately() {
        let (layout, view, mut event, area) = fixture();
        event.envelope = vec![point(0, 0.0), point(10, 1.0)];
        let left = layout.tracks.left();

        let on_point = pos2(left + 200.0, area.top() + 2.0);
        assert_eq!(hit(&layout, &view, &event, area, 1.0, on_point), Some(EnvelopeHit::Point(1)));
        // Half-way along the ramp, the line is at half height.
        let on_line = pos2(left + 150.0, area.center().y + 2.0);
        assert_eq!(hit(&layout, &view, &event, area, 1.0, on_line), Some(EnvelopeHit::Line));
        let away = pos2(left + 150.0, area.top() + 5.0);
        assert_eq!(hit(&layout, &view, &event, area, 1.0, away), None);
    }
}
