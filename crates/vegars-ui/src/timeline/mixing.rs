//! How pictures mix, on the timeline: where a transition can be dropped, what
//! a crossfade that has one looks like, and the blend mode of a video track.

use egui::{pos2, Align2, Color32, FontId, Painter, Pos2, Rect, Ui};
use vegars_core::{BlendMode, Edit, EventId, Overlap, OverlapKind, Track, TrackKind};

use super::layout::Layout;
use super::view::TimelineView;
use crate::editor::Editor;
use crate::panels::transitions::{transition_name, TransitionDrag};
use crate::theme;

/// How far from a crossfade a transition can be dropped, in points.
const REACH: f32 = 10.0;

/// The part of a lane covered by a crossfade.
fn zone(layout: &Layout, view: &TimelineView, track_index: usize, overlap: &Overlap) -> Rect {
    let lane = layout.lane(view, track_index);
    let (left, right) = (layout.time_to_x(view, overlap.start), layout.time_to_x(view, overlap.end));
    Rect::from_min_max(pos2(left, lane.top() + 1.0), pos2(right, lane.bottom() - 1.0))
}

/// The crossfade a transition dropped at `pos` goes to: the event that comes
/// in, and the zone to highlight.
pub fn target(editor: &Editor, layout: &Layout, pos: Pos2) -> Option<(EventId, Rect)> {
    let index = layout.track_at(&editor.view, pos.y).filter(|_| layout.tracks.contains(pos))?;
    let track = editor.project.tracks.get(index).filter(|track| track.kind == TrackKind::Video)?;
    let crossfades = track.overlaps().into_iter().filter(|overlap| overlap.kind == OverlapKind::Crossfade);
    crossfades
        .map(|overlap| (overlap.incoming, zone(layout, &editor.view, index, &overlap)))
        .filter(|(_, zone)| zone.expand(REACH).contains(pos))
        .min_by(|(_, a), (_, b)| a.distance_to_pos(pos).total_cmp(&b.distance_to_pos(pos)))
}

/// Drop a transition at `pos`.
pub fn drop_at(editor: &mut Editor, layout: &Layout, pos: Pos2, drag: TransitionDrag) {
    match target(editor, layout, pos) {
        Some((event, _)) => {
            editor.apply(Edit::SetTransition { ids: vec![event], transition: Some(drag.0) });
        }
        None => {
            editor.status = "Transition : déposez-la là où deux événements d'une piste vidéo se chevauchent".to_owned();
        }
    }
}

/// Name of the transition of a crossfade, over it.
pub fn paint_name(painter: &Painter, zone: Rect, track: &Track, incoming: EventId) {
    let Some(transition) = track.event(incoming).and_then(|event| event.transition) else { return };
    let galley =
        painter.layout_no_wrap(transition_name(transition.kind).to_owned(), FontId::proportional(10.0), Color32::WHITE);
    let label = Align2::CENTER_CENTER.anchor_size(zone.center(), galley.size() + egui::vec2(8.0, 4.0));
    // Too narrow for the text: a mark tells there is something.
    if label.width() > zone.width() {
        painter.rect_filled(Rect::from_center_size(zone.center(), egui::vec2(6.0, 6.0)), 1.0, theme::ACCENT);
        return;
    }
    painter.rect_filled(label, 3.0, theme::ACCENT);
    painter.galley(label.min + egui::vec2(4.0, 2.0), galley, Color32::WHITE);
}

pub fn blend_name(blend: BlendMode) -> &'static str {
    match blend {
        BlendMode::Normal => "Normal",
        BlendMode::Add => "Addition",
        BlendMode::Screen => "Écran (Screen)",
        BlendMode::Multiply => "Produit (Multiply)",
        BlendMode::Overlay => "Incrustation (Overlay)",
        BlendMode::Difference => "Différence",
    }
}

/// Choice of the blend mode of a video track, in the menu of its header.
pub fn blend_menu(ui: &mut Ui, editor: &mut Editor, track: &Track) {
    if track.kind != TrackKind::Video {
        return;
    }
    ui.menu_button("Mode de fusion", |ui| {
        for blend in BlendMode::ALL {
            if ui.radio(track.blend == blend, blend_name(blend)).clicked() {
                if track.blend != blend {
                    editor.apply(Edit::SetTrackBlend { track: track.id, blend });
                }
                ui.close();
            }
        }
    })
    .response
    .on_hover_text("Comment l'image de la piste se mélange à celles des pistes du dessous");
}

#[cfg(test)]
mod tests {
    use egui::vec2;
    use vegars_core::{EventSpec, Time, Transition, TransitionKind};

    use super::*;

    #[test]
    fn a_transition_lands_on_the_crossfade_under_the_pointer() {
        let mut editor = Editor::default();
        editor.view.pixels_per_second = 10.0;
        let layout = Layout::for_project(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 600.0)), &editor.project);
        let track = editor.project.tracks[0].id;
        let mut add = |start: i64, length: i64| {
            let spec = EventSpec {
                name: "clip".into(),
                media: None,
                start: Time::from_secs(start),
                length: Time::from_secs(length),
                source_offset: Time::ZERO,
            };
            editor.project.add_event(track, spec).unwrap()
        };
        add(0, 10);
        let second = add(8, 10);
        let at = |seconds: i64, index: usize| {
            let lane = layout.lane(&editor.view, index);
            pos2(layout.time_to_x(&editor.view, Time::from_secs(seconds)), lane.center().y)
        };
        let (inside, outside, below) = (at(9, 0), at(14, 0), at(9, 1));
        let zoom = Transition { kind: TransitionKind::Zoom, direction: Default::default() };
        for pos in [outside, below] {
            drop_at(&mut editor, &layout, pos, TransitionDrag(zoom));
            assert!(editor.project.event(second).unwrap().transition.is_none());
            assert!(editor.status.starts_with("Transition :"), "{}", editor.status);
        }
        assert_eq!(target(&editor, &layout, inside).map(|(event, _)| event), Some(second));
        drop_at(&mut editor, &layout, inside, TransitionDrag(zoom));
        assert_eq!(editor.project.event(second).unwrap().transition, Some(zoom));
        editor.undo();
        assert_eq!(editor.project.event(second).unwrap().transition, None);
    }
}
