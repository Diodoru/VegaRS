//! The row of controls of a list of keyframes: where they are along the event,
//! adding and removing them, and how to go from one to the next.

use std::time::Instant;

use egui::{pos2, vec2, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use vegars_core::{Event, Interpolation, Time};

use crate::editor::Editor;
use crate::icons;
use crate::theme;

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyAction {
    /// Add a keyframe at the cursor.
    Add,
    Remove(usize),
    /// Change how the value goes from this keyframe to the next.
    Interpolate(usize, Interpolation),
}

/// Keyframes as seen from the cursor.
pub struct Keys {
    /// The cursor, from the start of the event and inside of it.
    pub local: Time,
    /// The keyframe at the cursor, if there is one.
    pub here: Option<usize>,
    /// Where to put a keyframe set at the cursor, and how it is left: one that
    /// is already there is replaced.
    pub time: Time,
    pub interpolation: Interpolation,
}

/// Index of the keyframe at `local` (a time from the event start), within
/// `tolerance`.
pub fn key_at(keys: &[(Time, Interpolation)], local: Time, tolerance: Time) -> Option<usize> {
    keys.iter().position(|(time, _)| (*time - local).ticks().abs() <= tolerance.ticks())
}

/// Time of the closest keyframe after `local` (`forward`) or before it.
pub fn neighbour_key(keys: &[(Time, Interpolation)], local: Time, tolerance: Time, forward: bool) -> Option<Time> {
    if forward {
        keys.iter().map(|key| key.0).find(|time| *time > local + tolerance)
    } else {
        keys.iter().rev().map(|key| key.0).find(|time| *time < local - tolerance)
    }
}

/// Half a frame: closer than that, two instants are the same.
pub fn tolerance(editor: &Editor) -> Time {
    Time::from_frames(1, editor.project.settings.frame_rate).scale(0.5)
}

/// Where a keyframe goes: at the cursor or, while playing, on a frame. This is
/// where playback stops, and between two frames its value would not be seen.
pub fn playhead(editor: &Editor, now: Instant) -> Time {
    let playhead = editor.playhead(now);
    if editor.is_playing() {
        editor.quantize(playhead)
    } else {
        playhead
    }
}

impl Keys {
    pub fn at_cursor(editor: &Editor, event: &Event, keys: &[(Time, Interpolation)], now: Instant) -> Self {
        let local = playhead(editor, now).clamp(event.start, event.end()) - event.start;
        let here = key_at(keys, local, tolerance(editor));
        let (time, interpolation) = here.map_or((local, Interpolation::Linear), |index| keys[index]);
        Self { local, here, time, interpolation }
    }
}

const NAMES: [(Interpolation, &str); 5] = [
    (Interpolation::Linear, "Linéaire"),
    (Interpolation::Smooth, "Douce"),
    (Interpolation::EaseIn, "Départ progressif"),
    (Interpolation::EaseOut, "Arrivée progressive"),
    (Interpolation::Hold, "Maintenue"),
];

pub fn interpolation_name(interpolation: Interpolation) -> &'static str {
    NAMES.iter().find(|(other, _)| *other == interpolation).map_or("Personnalisée", |(_, name)| name)
}

/// Show the keyframes of `event` and their controls. `salt` tells the lists of
/// keyframes of the same event apart.
pub fn show(
    ui: &mut Ui,
    editor: &mut Editor,
    event: &Event,
    salt: &str,
    keys: &[(Time, Interpolation)],
    now: Instant,
) -> Option<KeyAction> {
    let mut action = None;
    let Keys { local, here, .. } = Keys::at_cursor(editor, event, keys, now);
    let tolerance = tolerance(editor);
    strip(ui, editor, event, keys, local, now);
    ui.horizontal_wrapped(|ui| {
        for (text, forward) in [("Précédent", false), ("Suivant", true)] {
            let target = neighbour_key(keys, local, tolerance, forward);
            if ui.add_enabled(target.is_some(), egui::Button::new(text).small()).clicked() {
                if let Some(time) = target {
                    editor.seek(now, event.start + time);
                }
            }
        }
        let add = ui.add_enabled(here.is_none(), egui::Button::new("Ajouter").small());
        if add.on_hover_text("Ajouter un point clé au curseur").clicked() {
            action = Some(KeyAction::Add);
        }
        if ui.add_enabled(here.is_some(), egui::Button::new("Supprimer").small()).clicked() {
            action = here.map(KeyAction::Remove);
        }
        let Some(index) = here else { return };
        let current = keys[index].1;
        let mut chosen = current;
        egui::ComboBox::from_id_salt((salt, "interpolation"))
            .selected_text(interpolation_name(current))
            .width(140.0)
            .show_ui(ui, |ui| {
                for (interpolation, name) in NAMES {
                    ui.selectable_value(&mut chosen, interpolation, name);
                }
                let custom = matches!(current, Interpolation::Bezier(_));
                if ui.selectable_label(custom, "Personnalisée").clicked() && !custom {
                    chosen = Interpolation::Bezier(Interpolation::DEFAULT_BEZIER);
                }
            })
            .response
            .on_hover_text("Comment aller de ce point clé au suivant");
        if chosen != current {
            action = Some(KeyAction::Interpolate(index, chosen));
        }
    });
    if let Some(index) = here {
        if let Interpolation::Bezier(controls) = keys[index].1 {
            if let Some(changed) = curve(ui, salt, controls) {
                action = Some(KeyAction::Interpolate(index, Interpolation::Bezier(changed)));
            }
        }
    }
    action
}

/// Diamonds along the length of the event, and the cursor. Clicking or dragging
/// moves the cursor of the timeline.
fn strip(ui: &mut Ui, editor: &mut Editor, event: &Event, keys: &[(Time, Interpolation)], local: Time, now: Instant) {
    let size = vec2(ui.available_width().min(420.0), 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let length = event.length.as_secs_f64().max(1e-9);
    let x_of =
        |time: Time| rect.left() + 6.0 + (time.as_secs_f64() / length).clamp(0.0, 1.0) as f32 * (rect.width() - 12.0);
    if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked() || response.dragged()) {
        let fraction = f64::from(((pos.x - rect.left() - 6.0) / (rect.width() - 12.0)).clamp(0.0, 1.0));
        let target = editor.quantize(event.start + Time::from_secs_f64(length * fraction));
        editor.seek(now, target);
    }
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, theme::TIMELINE_BG);
    painter.rect_stroke(rect, 3.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
    // Those cut off with the ends of the event still count, but are not in it.
    for (time, _) in keys.iter().filter(|(time, _)| Time::ZERO <= *time && *time <= event.length) {
        let current = (*time - local).ticks().abs() <= tolerance(editor).ticks();
        let color = if current { theme::SNAP } else { theme::ENVELOPE };
        icons::paint_diamond(painter, pos2(x_of(*time), rect.center().y), 5.0, color);
    }
    painter.vline(x_of(local), rect.y_range(), Stroke::new(1.0, theme::CURSOR));
}

/// A Bezier curve whose two control points can be dragged. Returns the new ones.
fn curve(ui: &mut Ui, salt: &str, controls: [f32; 4]) -> Option<[f32; 4]> {
    let mut changed = None;
    ui.horizontal(|ui| {
        let (outer, response) = ui.allocate_exact_size(vec2(180.0, 150.0), Sense::click_and_drag());
        let area = outer.shrink2(vec2(10.0, 6.0));
        let (low, high) = Interpolation::BEZIER_RANGE;
        let to_screen = |x: f32, y: f32| {
            pos2(area.left() + x * area.width(), area.bottom() - (y - low) / (high - low) * area.height())
        };
        let points = [to_screen(controls[0], controls[1]), to_screen(controls[2], controls[3])];

        // The point grabbed is the closest to where the drag began.
        let grabbed_id = egui::Id::unique((salt, "bezier_grab"));
        if response.drag_started() {
            let origin = ui.input(|input| input.pointer.press_origin()).unwrap_or(outer.center());
            let second = points[1].distance(origin) < points[0].distance(origin);
            ui.data_mut(|data| data.insert_temp(grabbed_id, usize::from(second)));
        }
        // The mouse can still move in the frame of the release.
        let dragged = response.dragged() || response.drag_stopped();
        if let Some(pos) = response.interact_pointer_pos().filter(|_| dragged) {
            let index: usize = ui.data(|data| data.get_temp(grabbed_id)).unwrap_or(0);
            let round = |value: f32| (value * 100.0).round() / 100.0;
            let mut moved = controls;
            moved[index * 2] = round(((pos.x - area.left()) / area.width()).clamp(0.0, 1.0));
            moved[index * 2 + 1] =
                round((low + (area.bottom() - pos.y) / area.height() * (high - low)).clamp(low, high));
            changed = Some(moved).filter(|moved| *moved != controls);
        }

        let painter = ui.painter();
        painter.rect_filled(outer, 3.0, theme::TIMELINE_BG);
        let unit = Rect::from_two_pos(to_screen(0.0, 0.0), to_screen(1.0, 1.0));
        painter.rect_stroke(unit, 0.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Middle);
        let shape = Interpolation::Bezier(controls);
        let line = (0..=48).map(|step| step as f32 / 48.0).map(|x| to_screen(x, shape.ease(x))).collect();
        painter.line(line, Stroke::new(2.0, theme::ENVELOPE));
        for (end, point) in [(to_screen(0.0, 0.0), points[0]), (to_screen(1.0, 1.0), points[1])] {
            painter.line_segment([end, point], Stroke::new(1.0, theme::TEXT_DIM));
            painter.circle_filled(point, 5.0, theme::SNAP);
        }
        ui.vertical(|ui| {
            let hint = "Glissez les deux points.\nAu-delà du cadre, le mouvement dépasse son but puis revient.";
            ui.label(RichText::new(hint).color(theme::TEXT_DIM).small());
            if ui.small_button("Rebond léger").clicked() {
                changed = Some([0.34, 1.56, 0.64, 1.0]);
            }
            if ui.small_button("Prise d'élan").clicked() {
                changed = Some([0.36, 0.0, 0.66, -0.56]);
            }
        });
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_are_found_at_the_cursor_and_around_it() {
        let keys = [1, 4, 9].map(|secs| (Time::from_secs(secs), Interpolation::Linear));
        let tolerance = Time::from_millis(20);
        assert_eq!(key_at(&keys, Time::from_millis(4015), tolerance), Some(1));
        assert_eq!(key_at(&keys, Time::from_millis(4025), tolerance), None);
        assert_eq!(neighbour_key(&keys, Time::from_secs(4), tolerance, true), Some(Time::from_secs(9)));
        assert_eq!(neighbour_key(&keys, Time::from_secs(4), tolerance, false), Some(Time::from_secs(1)));
        assert_eq!(neighbour_key(&keys, Time::from_secs(9), tolerance, true), None);
        assert_eq!(neighbour_key(&keys, Time::ZERO, tolerance, false), None);
    }

    #[test]
    fn a_curve_follows_the_mouse_until_it_is_let_go() {
        use egui::{Event as Input, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut controls = [0.25, 0.1, 0.75, 0.9];
        let mut frame = |events| {
            let screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 300.0)));
            let output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                controls = curve(ui, "test", controls).unwrap_or(controls);
            });
            output.drop_without_applying_deltas();
            controls
        };
        let button = |pos, pressed| {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            vec![Input::PointerMoved(pos), Input::PointerButton { pos, button, pressed, modifiers }]
        };
        frame(vec![]);
        frame(button(pos2(50.0, 120.0), true));
        let halfway = frame(vec![Input::PointerMoved(pos2(70.0, 90.0))]);
        let end = frame(button(pos2(90.0, 60.0), false));
        assert!(end[0] > halfway[0] && end[1] > halfway[1], "{halfway:?}, then {end:?}");
    }

    #[test]
    fn every_interpolation_has_a_name() {
        let mut names: Vec<&str> = NAMES.iter().map(|(interpolation, _)| interpolation_name(*interpolation)).collect();
        names.push(interpolation_name(Interpolation::Bezier(Interpolation::DEFAULT_BEZIER)));
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 6);
    }
}
