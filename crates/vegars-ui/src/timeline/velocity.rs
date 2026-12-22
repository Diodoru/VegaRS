//! The velocity envelope of a video event: its speed, from -100 % to 300 %,
//! drawn over the event.

use egui::{pos2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind};
use vegars_core::velocity::{MAX_VELOCITY, MIN_VELOCITY};
use vegars_core::{Edit, EnvelopePoint, Event, EventId, Time};

use super::envelope::{self, EnvelopeHit};
use super::hit::Zone;
use super::layout::Layout;
use super::view::TimelineView;
use crate::editor::Editor;
use crate::theme;

const LINE_REACH: f32 = 4.0;
const POINT_REACH: f32 = 7.0;
/// Remarkable speeds that values close to them stick to: backwards, frozen
/// and normal. A freeze that is not quite one would drift.
const STICKY: [f32; 3] = [-1.0, 0.0, 1.0];
const STICKY_REACH: f32 = 0.07;

/// A velocity as text.
pub fn value_text(value: f32) -> String {
    match (value * 100.0).round() as i32 {
        0 => "0 % (image figée)".to_owned(),
        percent => format!("{percent} %"),
    }
}

fn value_to_y(area: Rect, value: f32) -> f32 {
    let fraction = (value - MIN_VELOCITY) / (MAX_VELOCITY - MIN_VELOCITY);
    area.bottom() - area.height() * fraction.clamp(0.0, 1.0)
}

/// The velocity at the height `y`, in whole percents.
pub fn y_to_value(area: Rect, y: f32) -> f32 {
    let fraction = ((area.bottom() - y) / area.height().max(1.0)).clamp(0.0, 1.0);
    let value = MIN_VELOCITY + (MAX_VELOCITY - MIN_VELOCITY) * fraction;
    let sticky = STICKY.into_iter().find(|sticky| (sticky - value).abs() <= STICKY_REACH);
    sticky.unwrap_or((value * 100.0).round() / 100.0)
}

/// The keyframes inside the event, with their index and position on screen.
fn points<'a>(
    layout: &'a Layout,
    view: &'a TimelineView,
    event: &'a Event,
    area: Rect,
) -> impl Iterator<Item = (usize, Pos2)> + 'a {
    let inside = |point: &EnvelopePoint| Time::ZERO <= point.time && point.time <= event.length;
    event.velocity.iter().enumerate().filter(move |(_, point)| inside(point)).map(move |(index, point)| {
        (index, pos2(layout.time_to_x(view, event.start + point.time), value_to_y(area, point.value)))
    })
}

/// The part of the envelope of `event` under `pos`.
pub fn hit(layout: &Layout, view: &TimelineView, event: &Event, rect: Rect, pos: Pos2) -> Option<EnvelopeHit> {
    if event.velocity.is_empty() {
        return None;
    }
    let area = envelope::area(rect);
    let near = points(layout, view, event, area).map(|(index, at)| (at.distance(pos), index));
    let closest = near.filter(|(distance, _)| *distance <= POINT_REACH).min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, index)) = closest {
        return Some(EnvelopeHit::Point(index));
    }
    let line = value_to_y(area, event.velocity_at(layout.x_to_time(view, pos.x)));
    ((line - pos.y).abs() <= LINE_REACH).then_some(EnvelopeHit::Line)
}

/// A double-click adds a keyframe to the line, or removes the one it is on.
pub fn double_click(editor: &mut Editor, id: EventId, part: EnvelopeHit, time: Time) {
    match part {
        EnvelopeHit::Point(index) => {
            editor.apply(Edit::RemoveVelocityPoint { id, index });
        }
        EnvelopeHit::Line => {
            let Some(event) = editor.project.event(id) else { return };
            let time = editor.quantize(time).clamp(event.start, event.end());
            let point =
                EnvelopePoint { time: time - event.start, value: event.velocity_at(time), curve: Default::default() };
            editor.apply(Edit::SetVelocityPoint { id, index: None, point });
        }
    }
}

pub fn paint(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    event: &Event,
    rect: Rect,
    hovered: Option<Zone>,
) {
    let area = envelope::area(rect);
    if event.velocity.is_empty() || area.height() < 6.0 || rect.width() < 4.0 {
        return;
    }
    let visible = rect.intersect(layout.tracks);
    let painter = painter.with_clip_rect(visible);
    // Below this line the picture goes backwards.
    let frozen = value_to_y(area, 0.0);
    painter.hline(visible.x_range(), frozen, Stroke::new(1.0, theme::VELOCITY.gamma_multiply(0.35)));

    let mut line = Vec::new();
    let mut x = visible.left();
    while x < visible.right() {
        line.push(pos2(x, value_to_y(area, event.velocity_at(layout.x_to_time(view, x)))));
        x += 3.0;
    }
    line.push(pos2(visible.right(), value_to_y(area, event.velocity_at(layout.x_to_time(view, visible.right())))));
    let width = if hovered == Some(Zone::Velocity(EnvelopeHit::Line)) { 3.0 } else { 2.0 };
    painter.line(line, Stroke::new(width, theme::VELOCITY));
    for (index, at) in points(layout, view, event, area) {
        let hot = hovered == Some(Zone::Velocity(EnvelopeHit::Point(index)));
        let half = if hot { 5.0 } else { 3.5 };
        let square = Rect::from_center_size(at, egui::vec2(half * 2.0, half * 2.0));
        painter.rect_filled(square, 1.0, if hot { theme::SNAP } else { theme::VELOCITY });
        painter.rect_stroke(square, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_and_speeds_match_and_stick_to_the_remarkable_ones() {
        let area = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 400.0));
        assert_eq!((value_to_y(area, 3.0), value_to_y(area, 1.0), value_to_y(area, -1.0)), (0.0, 200.0, 400.0));
        assert_eq!((y_to_value(area, 0.0), y_to_value(area, 400.0)), (3.0, -1.0));
        // Within a few pixels of a freeze, it is one.
        assert_eq!((y_to_value(area, 296.0), y_to_value(area, 305.0)), (0.0, 0.0));
        assert_eq!(y_to_value(area, 250.0), 0.5);
        assert_eq!(
            (value_text(0.0), value_text(-0.5), value_text(3.0)),
            ("0 % (image figée)".into(), "-50 %".into(), "300 %".into())
        );
    }
}
