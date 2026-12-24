//! The stereo pan slider of the audio track headers.

use egui::{pos2, vec2, Align2, FontId, Rect, Sense, Stroke, Ui};
use vegars_core::{Edit, Track};

use crate::editor::Editor;
use crate::theme;

const SLIDER_WIDTH: f32 = 46.0;
const TEXT_WIDTH: f32 = 28.0;
const HEIGHT: f32 = 16.0;
/// Pans closer to the centre than this are taken for the centre, so that it
/// is easy to come back to by hand.
const CENTRE_SNAP: f32 = 0.05;
/// Kind of gesture, for merging the edits of a drag into one undo step.
const GESTURE: u64 = 0x5041_4E00_0000_0000;

/// A pan as text: `C`, `L 30`, `R 100`.
pub fn pan_text(pan: f32) -> String {
    match (pan * 100.0).round() as i32 {
        0 => "C".to_owned(),
        left if left < 0 => format!("L {}", -left),
        right => format!("R {right}"),
    }
}

/// The pan for a pointer at `x` over a slider going from `left` to `right`.
fn pan_at(x: f32, left: f32, right: f32) -> f32 {
    let pan = ((x - left) / (right - left) * 2.0 - 1.0).clamp(-1.0, 1.0);
    if pan.abs() < CENTRE_SNAP {
        0.0
    } else {
        // Whole percents: what is shown is what is heard.
        (pan * 100.0).round() / 100.0
    }
}

/// Draw the slider of `track` and its value, and apply what the user does.
pub fn show(ui: &mut Ui, editor: &mut Editor, track: &Track) {
    let (rect, response) = ui.allocate_exact_size(vec2(SLIDER_WIDTH + TEXT_WIDTH, HEIGHT), Sense::click_and_drag());
    let handle = 4.0;
    let rail = Rect::from_center_size(
        pos2(rect.left() + SLIDER_WIDTH / 2.0, rect.center().y),
        vec2(SLIDER_WIDTH - 2.0 * handle, 4.0),
    );
    let key = GESTURE ^ track.id.0;
    if response.double_clicked() {
        editor.end_live();
        if track.pan != 0.0 {
            editor.apply(Edit::SetTrackPan { track: track.id, pan: 0.0 });
        }
    } else if response.dragged() || response.drag_stopped() {
        // The mouse can still move in the frame of the release.
        if let Some(pointer) = response.interact_pointer_pos() {
            let pan = pan_at(pointer.x, rail.left(), rail.right());
            if pan != track.pan {
                editor.apply_live(Edit::SetTrackPan { track: track.id, pan }, key);
            }
        }
    }
    if response.drag_stopped() {
        editor.end_live();
    }

    let pan = editor.project.track(track.id).map_or(track.pan, |track| track.pan);
    let painter = ui.painter();
    let x = rail.center().x + pan.clamp(-1.0, 1.0) * rail.width() / 2.0;
    painter.rect_filled(rail, 2.0, theme::BORDER);
    let filled = Rect::from_x_y_ranges(rail.center().x.min(x)..=rail.center().x.max(x), rail.y_range());
    painter.rect_filled(filled, 2.0, theme::ACCENT);
    painter.vline(rail.center().x, rect.shrink(3.0).y_range(), Stroke::new(1.0, theme::TEXT_DIM));
    let active = response.hovered() || response.dragged();
    painter.circle(
        pos2(x, rail.center().y),
        handle,
        theme::PANEL,
        Stroke::new(1.5, if active { theme::ACCENT } else { theme::TEXT }),
    );
    painter.text(
        pos2(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        pan_text(pan),
        FontId::proportional(10.0),
        theme::TEXT_DIM,
    );
    response.on_hover_text("Panoramique gauche / droite\nDouble-clic : recentrer");
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};
    use vegars_core::TrackKind;

    use super::*;

    #[test]
    fn pans_read_as_left_centre_and_right() {
        assert_eq!(pan_text(0.0), "C");
        assert_eq!(pan_text(0.004), "C");
        assert_eq!(pan_text(-0.3), "L 30");
        assert_eq!(pan_text(1.0), "R 100");
    }

    #[test]
    fn the_pointer_position_gives_the_pan() {
        assert_eq!(pan_at(0.0, 10.0, 50.0), -1.0);
        assert_eq!(pan_at(10.0, 10.0, 50.0), -1.0);
        assert_eq!(pan_at(20.0, 10.0, 50.0), -0.5);
        assert_eq!(pan_at(30.9, 10.0, 50.0), 0.0);
        assert_eq!(pan_at(99.0, 10.0, 50.0), 1.0);
    }

    /// The slider alone in a window, driven with the mouse.
    struct Bench {
        ctx: egui::Context,
        editor: Editor,
        time: f64,
        rect: Rect,
    }

    impl Bench {
        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.02;
            let track = self.editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().clone();
            let input = RawInput { events, time: Some(self.time), ..Default::default() };
            let output = self.ctx.run_ui(input, |ui| {
                let from = ui.cursor().min;
                show(ui, &mut self.editor, &track);
                self.rect = Rect::from_min_size(from, vec2(SLIDER_WIDTH, HEIGHT));
            });
            output.drop_without_applying_deltas();
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            let button = PointerButton::Primary;
            self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
        }

        fn pan(&self) -> f32 {
            self.editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().pan
        }
    }

    #[test]
    fn dragging_pans_as_one_undo_step_and_a_double_click_recentres() {
        let mut bench =
            Bench { ctx: egui::Context::default(), editor: Editor::default(), time: 0.0, rect: Rect::NOTHING };
        bench.frame(vec![]);
        let centre = bench.rect.center();

        bench.frame(vec![Event::PointerMoved(centre)]);
        bench.button(centre, true);
        for step in 1..=3 {
            bench.frame(vec![Event::PointerMoved(centre - vec2(step as f32 * 5.0, 0.0))]);
        }
        // The last movement comes in the frame of the release.
        assert!(bench.pan() < 0.0 && bench.pan() > -1.0);
        bench.button(centre - vec2(30.0, 0.0), false);
        assert_eq!(bench.pan(), -1.0);
        bench.editor.undo();
        assert_eq!(bench.pan(), 0.0);
        assert!(bench.editor.undo_label().is_none());
        bench.editor.redo();
        assert_eq!(bench.pan(), -1.0);

        // Away from the previous click, or it would make a triple one.
        bench.time += 5.0;
        bench.frame(vec![Event::PointerMoved(centre)]);
        for _ in 0..2 {
            bench.button(centre, true);
            bench.button(centre, false);
        }
        assert_eq!(bench.pan(), 0.0);
        bench.editor.undo();
        assert_eq!(bench.pan(), -1.0);
    }
}
