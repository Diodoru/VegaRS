//! What is edited right on the preview: the mask of the selected event, the
//! colour to key, picked in its picture, or else its place ([`handles`]).

use std::time::Instant;

use egui::{pos2, CursorIcon, Pos2, Rect, Sense, Stroke, Ui};
use vegars_core::{Event, EventContent, Mask, MaskShape, Project, Time, Transform2D, VideoFx};

use super::handles;
use super::looks::Grading;
use super::video_fx::selected_video_events;
use crate::editor::Editor;
use crate::preview_gpu::PreviewRenderer;
use crate::theme;

/// How far from its handle the corner of a mask can be grabbed, in points.
const GRAB: f32 = 9.0;

/// Where the picture of an event is on the monitor.
pub(super) struct Placed {
    /// The frame of the project on the screen.
    pub frame: Rect,
    /// From the picture to the frame, both `-1..=1` (see [`Transform2D::matrix`]).
    matrix: [[f32; 3]; 2],
    /// Aspect ratio of the picture.
    aspect: f32,
}

impl Placed {
    pub fn new(project: &Project, event: &Event, time: Time, frame: Rect) -> Self {
        let frame_aspect = project.settings.width as f32 / project.settings.height.max(1) as f32;
        let video = event.media.and_then(|id| project.media(id)).and_then(|media| media.video);
        let aspect = video.map_or(frame_aspect, |video| video.width as f32 / video.height.max(1) as f32);
        if event.content == EventContent::Adjustment {
            return Self { frame, matrix: Transform2D::default().matrix(1.0, 1.0), aspect: frame_aspect };
        }
        Self { frame, matrix: event.transform_at(time).matrix(aspect, frame_aspect), aspect }
    }

    /// `uv` goes from `[0, 0]`, the top left corner of the picture, to `[1, 1]`.
    pub fn to_screen(&self, uv: [f32; 2]) -> Pos2 {
        let [x, y] = uv.map(|value| value * 2.0 - 1.0);
        let [fx, fy] = self.matrix.map(|[a, b, t]| a * x + b * y + t);
        pos2(
            self.frame.center().x + fx * self.frame.width() / 2.0,
            self.frame.center().y + fy * self.frame.height() / 2.0,
        )
    }

    pub fn to_picture(&self, pos: Pos2) -> [f32; 2] {
        let offset = pos - self.frame.center();
        let [[a, b, tx], [c, d, ty]] = self.matrix;
        let (x, y) = (offset.x / self.frame.width() * 2.0 - tx, offset.y / self.frame.height() * 2.0 - ty);
        let determinant = a * d - b * c;
        if determinant.abs() < 1e-9 {
            return [0.5; 2];
        }
        [(d * x - b * y) / determinant, (a * y - c * x) / determinant].map(|value| value * 0.5 + 0.5)
    }
}

/// A point given along the axes of the mask, in units of the height of the
/// picture from its centre, as a position in the picture.
fn from_axes(mask: &Mask, aspect: f32, [x, y]: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = mask.rotation.to_radians().sin_cos();
    [mask.center[0] + (x * cos - y * sin) / aspect, mask.center[1] + x * sin + y * cos]
}

fn to_axes(mask: &Mask, aspect: f32, [u, v]: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = mask.rotation.to_radians().sin_cos();
    let (dx, dy) = ((u - mask.center[0]) * aspect, v - mask.center[1]);
    [dx * cos + dy * sin, dy * cos - dx * sin]
}

fn half_size(mask: &Mask, aspect: f32) -> [f32; 2] {
    [mask.size[0] * aspect / 2.0, mask.size[1] / 2.0]
}

/// The outline of a mask in its picture.
fn outline(mask: &Mask, aspect: f32) -> Vec<[f32; 2]> {
    let [w, h] = half_size(mask, aspect);
    let points: Vec<[f32; 2]> = match mask.shape {
        MaskShape::None => Vec::new(),
        MaskShape::Rectangle => vec![[-w, -h], [w, -h], [w, h], [-w, h]],
        MaskShape::Ellipse => (0..64)
            .map(|step| step as f32 / 64.0 * std::f32::consts::TAU)
            .map(|angle| [w * angle.cos(), h * angle.sin()])
            .collect(),
    };
    points.into_iter().map(|point| from_axes(mask, aspect, point)).collect()
}

/// What is being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    /// The mask, by a point this far from its centre.
    Move([f32; 2]),
    Resize,
}

fn dragged(mask: Mask, grab: Grab, aspect: f32, to: [f32; 2]) -> Mask {
    match grab {
        Grab::Move(offset) => Mask { center: [to[0] - offset[0], to[1] - offset[1]], ..mask },
        Grab::Resize => {
            let [x, y] = to_axes(&mask, aspect, to);
            Mask { size: [x.abs() * 2.0 / aspect, y.abs() * 2.0], ..mask }
        }
    }
    .clamped()
}

/// Edit on the monitor, whose picture is in `frame`. To be called after it was painted.
pub fn show(ui: &Ui, editor: &mut Editor, frame: Rect, now: Instant, renderer: Option<&PreviewRenderer>) {
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        editor.picking_color = None;
    }
    let playhead = editor.playhead(now);
    let grading = Grading::new(editor, selected_video_events(editor), now);
    if grading.is_none() {
        editor.picking_color = None;
    }
    let Some(grading) = grading.filter(|grading| grading.event.contains(playhead)) else {
        handles::show(ui, editor, frame, now);
        return;
    };
    let placed = Placed::new(&editor.project, &grading.event, playhead, frame);
    if editor.picking_color == Some(grading.event.id) {
        pick_color(ui, editor, &grading, &placed, playhead, renderer);
    } else if grading.current.mask.shape != MaskShape::None {
        edit_mask(ui, editor, &grading, &placed);
    } else {
        handles::show(ui, editor, frame, now);
    }
}

fn pick_color(
    ui: &Ui,
    editor: &mut Editor,
    grading: &Grading,
    placed: &Placed,
    time: Time,
    renderer: Option<&PreviewRenderer>,
) {
    let response = ui.interact(placed.frame, ui.scope_id().with("pick_color"), Sense::click());
    response.clone().on_hover_cursor(CursorIcon::Crosshair);
    let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked()) else { return };
    let color = renderer.and_then(|renderer| {
        let uv = placed.to_picture(pos);
        renderer.color_at(&editor.project, editor.active_proxies(), &grading.event, time, uv)
    });
    match color {
        Some(color) => {
            grading.change_throughout(editor, "Fond vert", move |fx| (fx.key.enabled, fx.key.color) = (true, color));
            editor.picking_color = None;
        }
        None => editor.status = "Pipette : cliquez sur l'image de l'événement sélectionné".to_owned(),
    }
}

fn edit_mask(ui: &Ui, editor: &mut Editor, grading: &Grading, placed: &Placed) {
    let mask = grading.current.mask;
    let handle = placed.to_screen(from_axes(&mask, placed.aspect, half_size(&mask, placed.aspect)));
    let id = ui.scope_id().with("mask");
    let response = ui.interact(placed.frame, id, Sense::drag());
    let grab_at = |pos: Pos2| {
        if handle.distance(pos) <= GRAB {
            return Some(Grab::Resize);
        }
        let uv = placed.to_picture(pos);
        let solid = Mask { inverted: false, feather: 0.0, ..mask };
        let offset = [uv[0] - mask.center[0], uv[1] - mask.center[1]];
        (solid.coverage(uv, placed.aspect) > 0.5).then_some(Grab::Move(offset))
    };
    if response.drag_started() {
        let grab = ui.input(|input| input.pointer.press_origin()).and_then(grab_at);
        ui.data_mut(|data| data.insert_temp(id, grab));
    }
    let grab: Option<Grab> = ui.data(|data| data.get_temp(id)).flatten();
    // The mouse can still move in the frame of the release.
    let moved = response.dragged() || response.drag_stopped();
    if let (Some(grab), Some(pos), true) = (grab, response.interact_pointer_pos(), moved) {
        let changed = dragged(mask, grab, placed.aspect, placed.to_picture(pos));
        if changed != mask {
            grading.change(editor, VideoFx { mask: changed, ..grading.current }, "mask_drag");
        }
    }
    if response.drag_stopped() {
        editor.end_live();
    }
    if let Some(pos) = response.hover_pos() {
        let icon = match grab_at(pos) {
            Some(Grab::Resize) => CursorIcon::ResizeNwSe,
            Some(Grab::Move(_)) => CursorIcon::Move,
            None => CursorIcon::Default,
        };
        ui.ctx().set_cursor_icon(icon);
    }

    let painter = ui.painter().with_clip_rect(placed.frame);
    let line: Vec<Pos2> = outline(&mask, placed.aspect).into_iter().map(|uv| placed.to_screen(uv)).collect();
    painter.add(egui::Shape::closed_line(line.clone(), Stroke::new(3.0, egui::Color32::from_black_alpha(120))));
    painter.add(egui::Shape::closed_line(line, Stroke::new(1.5, theme::SNAP)));
    painter.circle_filled(placed.to_screen(mask.center), 3.0, theme::SNAP);
    let square = Rect::from_center_size(handle, egui::Vec2::splat(9.0));
    painter.rect(square, 1.0, theme::SNAP, Stroke::new(1.0, egui::Color32::BLACK), egui::StrokeKind::Outside);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4
    }

    #[test]
    fn the_pointer_is_found_in_a_picture_that_was_moved() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let mut event = editor.project.tracks[0].events[0].clone();
        event.transform = Transform2D { position: [0.1, -0.2], scale: [1.5, 0.8], rotation: 30.0 };
        let frame = Rect::from_min_size(pos2(100.0, 50.0), egui::vec2(640.0, 360.0));
        let placed = Placed::new(&editor.project, &event, Time::ZERO, frame);
        for uv in [[0.5, 0.5], [0.0, 0.0], [0.9, 0.2]] {
            assert!(near(placed.to_picture(placed.to_screen(uv)), uv));
        }
        event.transform = Transform2D::default();
        let placed = Placed::new(&editor.project, &event, Time::ZERO, frame);
        assert_eq!(placed.to_screen([0.0, 0.0]), frame.min);
    }

    #[test]
    fn a_mask_follows_the_mouse_until_it_is_let_go() {
        use egui::{Event as Input, Modifiers, PointerButton};
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let id = editor.project.tracks[0].events[0].id;
        editor.project.event_mut(id).unwrap().fx.mask.shape = MaskShape::Ellipse;
        editor.select_only(id);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut frame = |events| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let output = ctx.run_ui(input, |ui| show(ui, &mut editor, screen, Instant::now(), None));
            output.drop_without_applying_deltas();
            editor.project.event(id).unwrap().fx.mask.center
        };
        let button = |pos, pressed| {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            vec![Input::PointerMoved(pos), Input::PointerButton { pos, button, pressed, modifiers }]
        };
        frame(vec![]);
        frame(button(pos2(640.0, 360.0), true));
        frame(vec![Input::PointerMoved(pos2(700.0, 380.0))]);
        let center = frame(button(pos2(768.0, 432.0), false));
        assert!(near(center, [0.6, 0.6]), "{center:?}");
    }

    #[test]
    fn a_mask_is_moved_and_resized() {
        let mask = Mask { shape: MaskShape::Rectangle, rotation: 90.0, ..Default::default() };
        let aspect = 16.0 / 9.0;
        let moved = dragged(mask, Grab::Move([0.1, 0.0]), aspect, [0.4, 0.7]);
        assert!(near(moved.center, [0.3, 0.7]) && moved.size == mask.size);
        // The corner follows the pointer, whatever the rotation.
        let resized = dragged(mask, Grab::Resize, aspect, [0.35, 0.8]);
        let corner = from_axes(&resized, aspect, half_size(&resized, aspect));
        assert!(near(corner, [0.35, 0.8]), "{corner:?}");
        // The outline is where the mask ends.
        let ellipse = Mask { shape: MaskShape::Ellipse, rotation: 20.0, feather: 0.1, ..Default::default() };
        for uv in outline(&ellipse, aspect) {
            assert!((ellipse.coverage(uv, aspect) - 0.5).abs() < 1e-2);
        }
    }
}
