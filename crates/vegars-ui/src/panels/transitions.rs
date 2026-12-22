//! "Transitions" tab: the transitions, to drag onto a crossfade, and the fade
//! curves, applied to the selected events. The curves shape the fade handles,
//! the automatic crossfades and the pace of the transitions.

use egui::{vec2, Color32, Painter, Rect, RichText, Sense, Stroke, Ui};
use vegars_core::{Direction, Edit, FadeCurve, OverlapKind, TrackKind, Transition, TransitionKind};

use crate::editor::Editor;
use crate::theme;
use crate::timeline::events::curve_points;

pub fn curve_name(curve: FadeCurve) -> &'static str {
    match curve {
        FadeCurve::Linear => "Linéaire",
        FadeCurve::Fast => "Rapide",
        FadeCurve::Slow => "Lent",
        FadeCurve::Smooth => "Doux",
        FadeCurve::Sharp => "Net",
        FadeCurve::Hold => "Maintenu",
    }
}

/// Drag-and-drop payload: a transition on its way to a crossfade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionDrag(pub Transition);

pub fn transition_name(kind: TransitionKind) -> &'static str {
    match kind {
        TransitionKind::DipToBlack => "Fondu au noir",
        TransitionKind::DipToWhite => "Fondu au blanc",
        TransitionKind::Wipe => "Volet",
        TransitionKind::Push => "Poussée",
        TransitionKind::Slide => "Glissement",
        TransitionKind::Zoom => "Zoom",
        TransitionKind::Flash => "Flash",
        TransitionKind::WhipPan => "Filé",
    }
}

/// What a transition does, with the name other editors give it.
fn hint(kind: TransitionKind) -> &'static str {
    match kind {
        TransitionKind::DipToBlack => "Dip to Black : passe par le noir",
        TransitionKind::DipToWhite => "Dip to White : passe par le blanc",
        TransitionKind::Wipe => "Wipe : un bord traverse l'image et découvre la suivante",
        TransitionKind::Push => "Push : la nouvelle image pousse l'ancienne",
        TransitionKind::Slide => "Slide : la nouvelle image glisse par-dessus l'ancienne",
        TransitionKind::Zoom => "Zoom : on plonge dans l'image jusqu'à la suivante",
        TransitionKind::Flash => "Flash : un éclat de lumière cache la coupe",
        TransitionKind::WhipPan => "Whip Pan : la caméra pivote d'un coup, avec un flou de mouvement",
    }
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Left => "Gauche",
        Direction::Right => "Droite",
        Direction::Up => "Haut",
        Direction::Down => "Bas",
    }
}

/// A sketch of a transition at some progress, in two flat colours.
fn sketch(painter: &Painter, rect: Rect, transition: Transition, progress: f32) {
    let painter = painter.with_clip_rect(rect);
    let (old, new) = (theme::MARKER, theme::ACCENT);
    let [x, y] = transition.direction.vector();
    let direction = vec2(x * rect.width(), y * rect.height());
    let cut = if progress < 0.5 { old } else { new };
    let half_way = 1.0 - (2.0 * progress - 1.0).abs();
    let fill = |rect: Rect, color: Color32| {
        painter.rect_filled(rect, 0.0, color);
    };
    match transition.kind {
        TransitionKind::DipToBlack => fill(rect, theme::mix(cut, Color32::BLACK, half_way)),
        TransitionKind::DipToWhite | TransitionKind::Flash => fill(rect, theme::mix(cut, Color32::WHITE, half_way)),
        TransitionKind::Wipe | TransitionKind::Slide => {
            fill(rect, old);
            fill(rect.translate(-direction * (1.0 - progress)), new)
        }
        TransitionKind::Push => {
            fill(rect.translate(direction * progress), old);
            fill(rect.translate(-direction * (1.0 - progress)), new)
        }
        TransitionKind::Zoom => {
            fill(rect, old);
            fill(Rect::from_center_size(rect.center(), rect.size() * progress), new)
        }
        TransitionKind::WhipPan => {
            fill(rect, theme::mix(old, new, progress));
            // Streaks along the movement.
            for (index, light) in [0.25, 0.6, 0.4, 0.75].into_iter().enumerate() {
                let offset = (index as f32 + 1.0) / 5.0 - 0.5;
                let across =
                    vec2(direction.y / rect.height() * rect.width(), direction.x / rect.width() * rect.height());
                let middle = rect.center() + across * offset;
                let streak = [middle - direction * 0.35, middle + direction * 0.35];
                painter.line_segment(streak, Stroke::new(3.0, theme::mix(old, Color32::WHITE, light * half_way)));
            }
        }
    };
}

/// Whether one of the selected pictures already overlaps another at its start.
fn can_be_seen(editor: &Editor) -> bool {
    editor.project.tracks.iter().filter(|track| track.kind == TrackKind::Video).any(|track| {
        let crossfades = track.overlaps().into_iter().filter(|overlap| overlap.kind == OverlapKind::Crossfade);
        crossfades.into_iter().any(|overlap| editor.is_selected(overlap.incoming))
    })
}

fn apply_to_selection(editor: &mut Editor, transition: Option<Transition>) {
    if editor.selection().is_empty() {
        editor.status = "Transition : glissez-la sur un fondu enchaîné, ou sélectionnez un événement".to_owned();
        return;
    }
    let applied = editor.apply(Edit::SetTransition { ids: editor.selection().to_vec(), transition });
    if applied && transition.is_some() && !can_be_seen(editor) {
        editor.status = "Transition prête : elle se verra quand l'événement en chevauchera un autre".to_owned();
    }
}

/// The transitions, as tiles to drag or to click.
fn transitions(ui: &mut Ui, editor: &mut Editor) {
    ui.label(RichText::new("Transitions").color(theme::TEXT_DIM));
    ui.label(
        RichText::new("Glissez-les sur un fondu enchaîné, ou cliquez pour l'événement sélectionné.")
            .color(theme::TEXT_DIM)
            .small(),
    );
    let id = ui.scope_id().with("transition_direction");
    let mut direction = ui.data(|data| data.get_temp::<Direction>(id)).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Mouvement vers").small());
        for choice in Direction::ALL {
            ui.selectable_value(&mut direction, choice, RichText::new(direction_name(choice)).small());
        }
    });
    ui.data_mut(|data| data.insert_temp(id, direction));

    ui.horizontal_wrapped(|ui| {
        for kind in TransitionKind::ALL {
            let transition = Transition { kind, direction };
            let (rect, response) = ui.allocate_exact_size(vec2(92.0, 74.0), Sense::click_and_drag());
            let fill = if response.hovered() { theme::BORDER } else { theme::TIMELINE_BG };
            ui.painter().rect_filled(rect, 4.0, fill);
            let picture = Rect::from_min_max(rect.min + vec2(8.0, 8.0), rect.max - vec2(8.0, 22.0));
            // It plays under the pointer.
            let progress = if response.hovered() {
                ui.ctx().request_repaint();
                (ui.input(|input| input.time) % 1.4 / 1.0).min(1.0) as f32
            } else {
                0.45
            };
            sketch(ui.painter(), picture, transition, progress);
            ui.painter().text(
                egui::pos2(rect.center().x, rect.bottom() - 5.0),
                egui::Align2::CENTER_BOTTOM,
                transition_name(kind),
                egui::FontId::proportional(11.0),
                theme::TEXT,
            );
            if response.drag_started() {
                egui::DragAndDrop::set_payload(ui.ctx(), TransitionDrag(transition));
            }
            if response.on_hover_text(hint(kind)).clicked() {
                apply_to_selection(editor, Some(transition));
            }
        }
    });
    if ui.button("Retirer la transition").on_hover_text("Revenir au fondu enchaîné simple").clicked() {
        apply_to_selection(editor, None);
    }
}

pub fn show(ui: &mut Ui, editor: &mut Editor) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        transitions(ui, editor);
        ui.separator();
        curves(ui, editor);
    });
}

fn curves(ui: &mut Ui, editor: &mut Editor) {
    ui.label(RichText::new("Courbes de fondu et de crossfade").color(theme::TEXT_DIM));
    ui.label(RichText::new("Cliquez pour appliquer aux événements sélectionnés.").color(theme::TEXT_DIM).small());
    ui.separator();

    ui.horizontal_wrapped(|ui| {
        for curve in FadeCurve::ALL {
            let (rect, response) = ui.allocate_exact_size(vec2(92.0, 74.0), Sense::click());
            let painter = ui.painter();
            let fill = if response.hovered() { theme::BORDER } else { theme::TIMELINE_BG };
            painter.rect_filled(rect, 4.0, fill);

            // Draw the crossfade this curve produces: one event out, one in.
            let graph = egui::Rect::from_min_max(rect.min + vec2(8.0, 8.0), rect.max - vec2(8.0, 22.0));
            painter.line(curve_points(graph, curve, false), Stroke::new(1.5, theme::MARKER));
            painter.line(curve_points(graph, curve, true), Stroke::new(1.5, theme::ACCENT));
            painter.text(
                egui::pos2(rect.center().x, rect.bottom() - 5.0),
                egui::Align2::CENTER_BOTTOM,
                curve_name(curve),
                egui::FontId::proportional(11.0),
                theme::TEXT,
            );

            if response.on_hover_text("Appliquer à la sélection").clicked() {
                if editor.selection().is_empty() {
                    editor.status = "Courbe de fondu : sélectionnez d'abord un événement".to_owned();
                } else {
                    editor.apply(Edit::SetFadeCurves { ids: editor.selection().to_vec(), curve });
                }
            }
        }
    });
}
