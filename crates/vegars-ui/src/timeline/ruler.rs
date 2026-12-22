//! Painting of everything that spans the time axis above and across the
//! lanes: ruler, markers, regions, time selection, cursor and playhead.

use egui::{pos2, Align2, Color32, FontId, Painter, Rect, Shape, Stroke};
use vegars_core::{FrameRate, Project, Time};

use super::layout::Layout;
use super::markers;
use super::view::TimelineView;
use crate::theme;

/// Minimum distance between two labelled ticks, in pixels.
const LABEL_SPACING: f32 = 96.0;

/// Durations (seconds) a labelled tick interval can take, besides one frame.
const STEPS: [f64; 17] =
    [0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0];

/// Interval between labelled ticks for a zoom level: the smallest "round"
/// duration that leaves room for the labels.
pub fn tick_step(pixels_per_second: f64, frame_rate: FrameRate) -> Time {
    let frame = frame_rate.frame_duration();
    let wide_enough = |step: Time| step.as_secs_f64() * pixels_per_second >= f64::from(LABEL_SPACING);
    if wide_enough(frame) {
        return frame;
    }
    STEPS
        .iter()
        .map(|secs| Time::from_secs_f64(*secs))
        .find(|step| *step > frame && wide_enough(*step))
        .unwrap_or_else(|| Time::from_secs_f64(STEPS[STEPS.len() - 1]))
}

pub fn paint_ruler(painter: &Painter, layout: &Layout, view: &TimelineView, frame_rate: FrameRate) {
    let ruler = layout.ruler;
    painter.rect_filled(ruler, 0.0, theme::RULER);
    painter.rect_filled(layout.marker_bar, 0.0, theme::shade(theme::RULER, 0.8));
    painter.hline(ruler.x_range(), ruler.bottom() - 0.5, Stroke::new(1.0, theme::BORDER));

    let painter = painter.with_clip_rect(ruler);
    let step = tick_step(view.pixels_per_second, frame_rate);
    let minor = Time::from_ticks(step.ticks() / 5);
    let minor_visible = view.duration_of(1.0).ticks() * 5 <= minor.ticks();
    let first = layout.x_to_time(view, ruler.left()).ticks() / step.ticks();
    let font = FontId::monospace(10.0);

    for index in first.. {
        let time = Time::from_ticks(index * step.ticks());
        let x = layout.time_to_x(view, time);
        if x > ruler.right() {
            break;
        }
        painter.vline(x, ruler.top() + 6.0..=ruler.bottom(), Stroke::new(1.0, theme::TEXT_DIM));
        painter.text(
            pos2(x + 4.0, ruler.top() + 2.0),
            Align2::LEFT_TOP,
            time.to_timecode(frame_rate),
            font.clone(),
            theme::TEXT_DIM,
        );
        if minor_visible {
            for sub in 1..5 {
                let x = layout.time_to_x(view, time + Time::from_ticks(minor.ticks() * sub));
                painter.vline(x, ruler.bottom() - 5.0..=ruler.bottom(), Stroke::new(1.0, theme::BORDER));
            }
        }
    }
}

/// Regions and markers, with their guide lines across the lanes.
pub fn paint_markers(painter: &Painter, layout: &Layout, view: &TimelineView, project: &Project) {
    let bar = layout.marker_bar;
    let area = layout.time_area();
    let painter = painter.with_clip_rect(area);
    let font = FontId::proportional(markers::FONT_SIZE);

    for region in &project.regions {
        let (left, right) = (layout.time_to_x(view, region.start), layout.time_to_x(view, region.end));
        if right < area.left() || left > area.right() {
            continue;
        }
        let rect = markers::region_rect(layout, view, region);
        painter.rect_filled(rect, 2.0, theme::REGION.gamma_multiply(0.45));
        for x in [left, right] {
            painter.vline(x, bar.top()..=area.bottom(), Stroke::new(1.0, theme::REGION.gamma_multiply(0.6)));
        }
        let label = match region.label.as_str() {
            "" => region.number.to_string(),
            text => format!("{} {text}", region.number),
        };
        painter.with_clip_rect(rect.intersect(area)).text(
            pos2(left + 4.0, bar.center().y),
            Align2::LEFT_CENTER,
            label,
            font.clone(),
            Color32::WHITE,
        );
    }

    for marker in &project.markers {
        let x = layout.time_to_x(view, marker.time);
        if x < area.left() - 20.0 || x > area.right() {
            continue;
        }
        painter.vline(x, bar.top()..=area.bottom(), Stroke::new(1.0, theme::MARKER.gamma_multiply(0.7)));
        let flag = markers::flag_rect(layout, view, marker);
        painter.rect_filled(flag, 2.0, theme::MARKER);
        painter.text(flag.center(), Align2::CENTER_CENTER, marker.number, font.clone(), Color32::BLACK);
        if !marker.label.is_empty() {
            painter.text(
                pos2(flag.right() + 3.0, flag.center().y),
                Align2::LEFT_CENTER,
                &marker.label,
                font.clone(),
                theme::MARKER,
            );
        }
    }
}

/// The stretches of time about to be cut out of the timeline.
pub fn paint_cuts(painter: &Painter, layout: &Layout, view: &TimelineView, cuts: &[(Time, Time)]) {
    let area = layout.tracks;
    for (start, end) in cuts {
        let (left, right) = (layout.time_to_x(view, *start), layout.time_to_x(view, *end));
        if left < area.right() && right > area.left() {
            let rect = Rect::from_min_max(pos2(left, area.top()), pos2(right.max(left + 1.0), area.bottom()));
            painter.rect_filled(rect.intersect(area), 0.0, theme::METER_HIGH.gamma_multiply(0.35));
        }
    }
}

pub fn paint_time_selection(
    painter: &Painter,
    layout: &Layout,
    view: &TimelineView,
    selection: (Time, Time),
    looped: bool,
) {
    let area = layout.time_area();
    let (left, right) = (layout.time_to_x(view, selection.0), layout.time_to_x(view, selection.1));
    let rect = Rect::from_min_max(pos2(left, layout.ruler.top()), pos2(right, area.bottom())).intersect(area);
    if !rect.is_positive() {
        return;
    }
    painter.rect_filled(rect, 0.0, theme::ACCENT.gamma_multiply(0.18));
    // The bar across the ruler is the loop region: thicker and green while looping.
    let (thickness, color) = if looped { (7.0, theme::LOOP) } else { (4.0, theme::ACCENT) };
    let bar = Rect::from_min_max(rect.min, pos2(rect.right(), layout.ruler.top() + thickness));
    painter.rect_filled(bar, 0.0, color);
    if looped {
        for x in [rect.left(), rect.right()] {
            painter.vline(x, layout.ruler.y_range(), Stroke::new(2.0, color));
        }
    }
}

/// A vertical time line with a triangular head in the ruler.
pub fn paint_time_line(painter: &Painter, layout: &Layout, view: &TimelineView, time: Time, color: Color32) {
    let area = layout.time_area();
    let x = layout.time_to_x(view, time);
    if x < area.left() - 1.0 || x > area.right() + 1.0 {
        return;
    }
    let painter = painter.with_clip_rect(area);
    painter.vline(x, layout.ruler.top()..=area.bottom(), Stroke::new(1.0, color));
    let top = layout.ruler.top();
    painter.add(Shape::convex_polygon(
        vec![pos2(x - 5.0, top), pos2(x + 5.0, top), pos2(x, top + 7.0)],
        color,
        Stroke::NONE,
    ));
}

/// Dashed-looking guide shown while an edit is magnetically snapped.
pub fn paint_snap_line(painter: &Painter, layout: &Layout, view: &TimelineView, time: Time) {
    let tracks = layout.tracks;
    let x = layout.time_to_x(view, time);
    if !tracks.x_range().contains(x) {
        return;
    }
    let mut y = tracks.top();
    while y < tracks.bottom() {
        painter.vline(x, y..=(y + 5.0).min(tracks.bottom()), Stroke::new(2.0, theme::SNAP));
        y += 9.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_step_grows_as_the_view_zooms_out() {
        let rate = FrameRate::FPS_25;
        assert_eq!(tick_step(4000.0, rate), rate.frame_duration());
        assert_eq!(tick_step(100.0, rate), Time::from_secs(1));
        assert_eq!(tick_step(40.0, rate), Time::from_secs(5));
        assert_eq!(tick_step(1.0, rate), Time::from_secs(120));
        assert_eq!(tick_step(0.001, rate), Time::from_secs(7200));
    }

    #[test]
    fn labels_never_get_closer_than_the_spacing() {
        let rate = FrameRate::NTSC_29_97;
        let mut pixels_per_second = 0.5;
        while pixels_per_second < 4000.0 {
            let step = tick_step(pixels_per_second, rate);
            assert!(step.as_secs_f64() * pixels_per_second >= f64::from(LABEL_SPACING));
            pixels_per_second *= 1.37;
        }
    }
}
