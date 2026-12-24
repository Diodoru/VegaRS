//! The envelopes of the tracks: lines drawn across the lanes, over the
//! events, that automate the volume, the pan or the opacity of a whole track.

use egui::{pos2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind};
use vegars_core::{Edit, Envelope, EnvelopeKind, EnvelopePoint, Project, Time, TrackId, TrackKind};

use super::envelope::EnvelopeHit;
use super::headers::format_level;
use super::layout::Layout;
use super::pan::pan_text;
use super::view::TimelineView;
use crate::editor::Editor;
use crate::theme;

/// Room left above and below the line in a lane.
const MARGIN: f32 = 5.0;
const LINE_REACH: f32 = 4.0;
const POINT_REACH: f32 = 7.0;

/// The part of a track envelope under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub track: TrackId,
    pub kind: EnvelopeKind,
    pub part: EnvelopeHit,
}

/// Name of an envelope for the user.
pub fn name(kind: EnvelopeKind) -> &'static str {
    match kind {
        EnvelopeKind::Volume => "Volume",
        EnvelopeKind::Pan => "Panoramique",
        EnvelopeKind::Opacity => "Opacité",
    }
}

fn color(kind: EnvelopeKind) -> Color32 {
    match kind {
        EnvelopeKind::Volume | EnvelopeKind::Opacity => theme::TRACK_ENVELOPE,
        EnvelopeKind::Pan => theme::PAN_ENVELOPE,
    }
}

/// A value of an envelope as text.
pub fn value_text(kind: EnvelopeKind, value: f32) -> String {
    match kind {
        EnvelopeKind::Volume => format_level(TrackKind::Audio, value),
        EnvelopeKind::Opacity => format_level(TrackKind::Video, value),
        EnvelopeKind::Pan => pan_text(value),
    }
}

/// Where the envelopes of a lane are plotted.
fn area(layout: &Layout, view: &TimelineView, track_index: usize) -> Rect {
    layout.lane(view, track_index).shrink2(egui::vec2(0.0, MARGIN))
}

fn value_to_y(area: Rect, kind: EnvelopeKind, value: f32) -> f32 {
    let (low, high) = kind.range();
    let fraction = ((value - low) / (high - low)).clamp(0.0, 1.0);
    match kind {
        // Left at the top, as in Vegas.
        EnvelopeKind::Pan => area.top() + area.height() * fraction,
        _ => area.bottom() - area.height() * fraction,
    }
}

/// The value at the height `y`.
fn y_to_value(area: Rect, kind: EnvelopeKind, y: f32) -> f32 {
    let (low, high) = kind.range();
    let fraction = ((y - area.top()) / area.height().max(1.0)).clamp(0.0, 1.0);
    match kind {
        EnvelopeKind::Pan => low + (high - low) * fraction,
        _ => high - (high - low) * fraction,
    }
}

/// The envelopes to show, with the index of their track.
fn shown(project: &Project) -> impl Iterator<Item = (usize, TrackId, &Envelope)> {
    project.tracks.iter().enumerate().flat_map(|(index, track)| {
        let drawn = track
            .envelopes
            .iter()
            .filter(|envelope| !envelope.points().is_empty() && track.envelope_kinds().contains(&envelope.kind));
        drawn.map(move |envelope| (index, track.id, envelope))
    })
}

/// What is under `pos`: a point first, then a line.
pub fn hit(project: &Project, layout: &Layout, view: &TimelineView, pos: Pos2) -> Option<Hit> {
    let lane = layout.track_at(view, pos.y).filter(|_| layout.tracks.contains(pos))?;
    let here = || shown(project).filter(|(index, ..)| *index == lane);
    let area = area(layout, view, lane);
    let points = here().flat_map(|(_, track, envelope)| {
        envelope.points().iter().enumerate().map(move |(index, point)| {
            let at = pos2(layout.time_to_x(view, point.time), value_to_y(area, envelope.kind, point.value));
            (at.distance(pos), Hit { track, kind: envelope.kind, part: EnvelopeHit::Point(index) })
        })
    });
    let lines = here().filter_map(|(_, track, envelope)| {
        let value = envelope.value_at(layout.x_to_time(view, pos.x))?;
        let distance = (value_to_y(area, envelope.kind, value) - pos.y).abs();
        Some((distance, Hit { track, kind: envelope.kind, part: EnvelopeHit::Line }))
    });
    let closest = |candidates: Vec<(f32, Hit)>, reach: f32| {
        let near = candidates.into_iter().filter(|(distance, _)| *distance <= reach);
        near.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, hit)| hit)
    };
    closest(points.collect(), POINT_REACH).or_else(|| closest(lines.collect(), LINE_REACH))
}

/// The value of `envelope` under the pointer, for what `hit` designates.
pub fn value_at(project: &Project, hit: Hit, time: Time) -> Option<f32> {
    let envelope = project.track(hit.track)?.envelope(hit.kind)?;
    match hit.part {
        EnvelopeHit::Point(index) => envelope.points().get(index).map(|point| point.value),
        EnvelopeHit::Line => envelope.value_at(time),
    }
}

/// The value at the height of the pointer on the lane of `track`.
pub fn value_under(editor: &Editor, layout: &Layout, track: TrackId, kind: EnvelopeKind, y: f32) -> Option<f32> {
    let index = editor.project.track_index(track)?;
    Some(y_to_value(area(layout, &editor.view, index), kind, y))
}

/// Where the point that `hit` designates is on screen.
pub fn point_position(editor: &Editor, layout: &Layout, hit: Hit) -> Option<Pos2> {
    let EnvelopeHit::Point(index) = hit.part else { return None };
    let point = editor.project.track(hit.track)?.envelope(hit.kind)?.points().get(index)?;
    let area = area(layout, &editor.view, editor.project.track_index(hit.track)?);
    Some(pos2(layout.time_to_x(&editor.view, point.time), value_to_y(area, hit.kind, point.value)))
}

/// A double-click adds a point to the line, or removes the point it is on.
pub fn double_click(editor: &mut Editor, hit: Hit, time: Time) {
    let Hit { track, kind, part } = hit;
    match part {
        EnvelopeHit::Point(index) => {
            editor.apply(Edit::RemoveTrackEnvelopePoint { track, kind, index });
        }
        EnvelopeHit::Line => {
            let time = editor.quantize(time).max(Time::ZERO);
            let Some(value) = value_at(&editor.project, hit, time) else { return };
            let point = EnvelopePoint { time, value, curve: Default::default() };
            editor.apply(Edit::SetTrackEnvelopePoint { track, kind, index: None, point });
        }
    }
}

pub fn paint(painter: &Painter, layout: &Layout, view: &TimelineView, project: &Project, hovered: Option<Hit>) {
    for (index, track, envelope) in shown(project) {
        let lane = layout.lane(view, index);
        let visible = lane.intersect(layout.tracks);
        if !visible.is_positive() {
            continue;
        }
        let painter = painter.with_clip_rect(visible);
        let area = area(layout, view, index);
        let hot = hovered.filter(|hit| hit.track == track && hit.kind == envelope.kind).map(|hit| hit.part);
        let at = |time: Time, value: f32| pos2(layout.time_to_x(view, time), value_to_y(area, envelope.kind, value));

        // The line goes on before the first point and after the last one.
        let points = envelope.points();
        let mut line = vec![pos2(visible.left(), value_to_y(area, envelope.kind, points[0].value))];
        for pair in points.windows(2) {
            // Sampled inside each segment, so that curves are drawn as curves.
            const STEPS: i64 = 8;
            let span = pair[1].time - pair[0].time;
            for step in 0..STEPS {
                let time = pair[0].time + Time::from_ticks(span.ticks() / STEPS * step);
                line.extend(envelope.value_at(time).map(|value| at(time, value)));
            }
        }
        let last = points[points.len() - 1];
        line.push(at(last.time, last.value));
        line.push(pos2(visible.right(), value_to_y(area, envelope.kind, last.value)));
        line.dedup_by(|a, b| a.x < b.x);
        let color = color(envelope.kind);
        painter.line(line, Stroke::new(if hot == Some(EnvelopeHit::Line) { 3.0 } else { 2.0 }, color));

        for (index, point) in points.iter().enumerate() {
            let hot = hot == Some(EnvelopeHit::Point(index));
            let half = if hot { 5.5 } else { 4.0 };
            let square = Rect::from_center_size(at(point.time, point.value), egui::vec2(half * 2.0, half * 2.0));
            painter.rect_filled(square, 4.0, if hot { theme::SNAP } else { color });
            painter.rect_stroke(square, 4.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
        }
    }
}

/// Entries of the menu of a track that show or remove its envelopes.
pub fn menu(ui: &mut egui::Ui, editor: &mut Editor, track: TrackId) {
    let Some(kinds) = editor.project.track(track).map(|track| track.envelope_kinds()) else { return };
    ui.menu_button("Automation de la piste", |ui| {
        for kind in kinds.iter().copied() {
            let present = editor.project.track(track).is_some_and(|track| track.envelope(kind).is_some());
            let mut wanted = present;
            if ui.checkbox(&mut wanted, name(kind)).clicked() {
                if present {
                    editor.apply(Edit::RemoveTrackEnvelope { track, kind });
                } else {
                    editor.apply(Edit::AddTrackEnvelope { track, kind });
                    // It would be confusing not to see what was just added.
                    editor.show_envelopes = true;
                }
                ui.close();
            }
        }
    })
    .response
    .on_hover_text("Une ligne sur toute la piste. Double-clic : ajouter ou retirer un point");
}

#[cfg(test)]
mod tests {
    use egui::vec2;

    use super::*;

    fn fixture() -> (Editor, Layout, TrackId) {
        let mut editor = Editor::default();
        editor.view.pixels_per_second = 10.0;
        let layout = Layout::for_project(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 600.0)), &editor.project);
        let track = editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().id;
        (editor, layout, track)
    }

    fn spot(editor: &Editor, layout: &Layout, track: TrackId, kind: EnvelopeKind, time: f64, value: f32) -> Pos2 {
        let area = area(layout, &editor.view, editor.project.track_index(track).unwrap());
        pos2(layout.time_to_x(&editor.view, Time::from_secs_f64(time)), value_to_y(area, kind, value))
    }

    #[test]
    fn values_and_heights_match_both_ways() {
        let area = Rect::from_min_max(pos2(0.0, 10.0), pos2(100.0, 70.0));
        for kind in [EnvelopeKind::Volume, EnvelopeKind::Pan, EnvelopeKind::Opacity] {
            let (low, high) = kind.range();
            for value in [low, kind.neutral(), high] {
                assert!((y_to_value(area, kind, value_to_y(area, kind, value)) - value).abs() < 1e-5);
            }
        }
        assert!(value_to_y(area, EnvelopeKind::Volume, 2.0) < value_to_y(area, EnvelopeKind::Volume, 0.0));
        assert!(value_to_y(area, EnvelopeKind::Pan, -1.0) < value_to_y(area, EnvelopeKind::Pan, 1.0));
    }

    #[test]
    fn double_clicks_add_and_remove_points() {
        let (mut editor, layout, track) = fixture();
        let kind = EnvelopeKind::Volume;
        let line = spot(&editor, &layout, track, kind, 5.0, 1.0);
        assert_eq!(hit(&editor.project, &layout, &editor.view, line), None);
        editor.apply(Edit::AddTrackEnvelope { track, kind });

        let on_line = hit(&editor.project, &layout, &editor.view, line).unwrap();
        assert_eq!(on_line, Hit { track, kind, part: EnvelopeHit::Line });
        double_click(&mut editor, on_line, Time::from_secs(5));
        let points = |editor: &Editor| editor.project.track(track).unwrap().envelope(kind).unwrap().points().len();
        assert_eq!(points(&editor), 2);

        let on_point = hit(&editor.project, &layout, &editor.view, line).unwrap();
        assert_eq!(on_point.part, EnvelopeHit::Point(1));
        double_click(&mut editor, on_point, Time::from_secs(5));
        assert_eq!(points(&editor), 1);
        // Out of reach.
        let above = line - vec2(0.0, 12.0);
        assert_eq!(hit(&editor.project, &layout, &editor.view, above), None);
    }
}
