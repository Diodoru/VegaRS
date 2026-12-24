//! Moving and resizing the selected picture or title right on the preview. A
//! click selects what is under the pointer.

use std::time::Instant;

use egui::{pos2, CursorIcon, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use vegars_core::{Edit, Event, EventContent, EventId, Interpolation, Project, Time, TrackKind, Transform2D};
use vegars_core::{TextAlign, TransformKey};
use vegars_render::text::{title_box, TextSpec};

use super::keys::Keys;
use super::looks::gesture_key;
use super::overlay::Placed;
use super::video_fx::selected_video_events;
use crate::editor::{active_tracks, Editor};
use crate::theme;

/// How far from a handle it can be grabbed, in points.
const GRAB: f32 = 9.0;
/// How far from the middle of the frame a picture sticks to it, in points.
const STICKY: f32 = 7.0;
/// Sizes a title can be given, as in its properties.
const TITLE_SIZES: (f32, f32) = (0.02, 0.6);
/// Smallest side of a monitor there is something to grab on, in points.
const SMALLEST: f32 = 40.0;

/// An event as it is on the monitor.
struct Shown {
    event: Event,
    placed: Placed,
    /// Its corners in its picture: left, top, right, bottom.
    bounds: [f32; 4],
}

impl Shown {
    fn new(project: &Project, event: &Event, time: Time, frame: Rect) -> Self {
        let bounds = match &event.content {
            EventContent::Text { text, size, color, position, style } => title_box(&TextSpec {
                text: text.clone(),
                size: *size,
                color: *color,
                position: *position,
                style: style.clone(),
                frame: (project.settings.width, project.settings.height),
            }),
            _ => [0.0, 0.0, 1.0, 1.0],
        };
        Self { event: event.clone(), placed: Placed::new(project, event, time, frame), bounds }
    }

    /// The outline on the screen, clockwise from the top left corner.
    fn corners(&self) -> [Pos2; 4] {
        let [left, top, right, bottom] = self.bounds;
        [[left, top], [right, top], [right, bottom], [left, bottom]].map(|uv| self.placed.to_screen(uv))
    }

    /// Where the corners are grabbed: inside the frame, even for a picture that
    /// is larger.
    fn handles(&self) -> [Pos2; 4] {
        let inside = self.placed.frame.shrink(5.0);
        self.corners().map(|corner| corner.clamp(inside.min, inside.max))
    }

    fn holds(&self, pos: Pos2) -> bool {
        let [u, v] = self.placed.to_picture(pos);
        let [left, top, right, bottom] = self.bounds;
        self.placed.frame.contains(pos) && (left..=right).contains(&u) && (top..=bottom).contains(&v)
    }

    /// The point that stays in place when it is resized.
    fn anchor(&self) -> Pos2 {
        self.placed.to_screen(match &self.event.content {
            EventContent::Text { position, .. } => *position,
            _ => [0.5, 0.5],
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    Move,
    Resize,
}

/// A drag under way: what was grabbed, where, and the event as it was then.
#[derive(Clone)]
struct Drag {
    grab: Grab,
    from: Pos2,
    id: EventId,
    transform: Transform2D,
    content: EventContent,
}

/// The topmost picture or title under the pointer.
fn topmost_at(project: &Project, time: Time, frame: Rect, pos: Pos2) -> Option<EventId> {
    active_tracks(project, TrackKind::Video).find_map(|track| {
        // On a track, what starts last is on top.
        let mut events: Vec<&Event> = track.events_at(time).collect();
        events.reverse();
        let pictures = events.into_iter().filter(|event| event.content != EventContent::Adjustment);
        let mut shown = pictures.map(|event| Shown::new(project, event, time, frame));
        shown.find(|shown| shown.holds(pos)).map(|shown| shown.event.id)
    })
}

/// `value` brought to zero when that is less than `reach` away.
fn stick(value: f32, reach: f32) -> f32 {
    if value.abs() <= reach {
        0.0
    } else {
        value
    }
}

/// The transform after dragging a picture by `delta`, a fraction of the frame.
fn moved(start: Transform2D, delta: [f32; 2], reach: [f32; 2]) -> Transform2D {
    let position = [0, 1].map(|axis| stick(start.position[axis] + delta[axis], reach[axis]));
    Transform2D { position, ..start }.clamped()
}

/// The transform of a picture made `factor` times as large. It keeps its
/// proportions, even at the end of the range.
fn resized(start: Transform2D, factor: f32) -> Transform2D {
    let (low, high) = Transform2D::SCALE_RANGE;
    let [x, y] = start.scale;
    let factor = factor.clamp(low / x.min(y), high / x.max(y));
    Transform2D { scale: [x * factor, y * factor], ..start }.clamped()
}

/// The title `start` after a drag that moves it by `delta`, a fraction of its
/// picture, and makes it `factor` times as large.
fn title_after(start: &EventContent, delta: [f32; 2], factor: f32, reach: [f32; 2]) -> EventContent {
    let mut content = start.clone();
    if let EventContent::Text { position, size, style, .. } = &mut content {
        let centred = style.align == TextAlign::Center;
        for axis in 0..2 {
            // A title aligned on a side has no middle to put in the middle.
            let reach = if axis == 0 && !centred { 0.0 } else { reach[axis] };
            let offset = position[axis] + delta[axis] - 0.5;
            position[axis] =
                if delta == [0.0; 2] { position[axis] } else { (stick(offset, reach) + 0.5).clamp(0.0, 1.0) };
        }
        *size = (*size * factor).clamp(TITLE_SIZES.0, TITLE_SIZES.1);
    }
    content
}

/// Give an event the transform `to`. An animated event is edited through its
/// keyframes: one is set at the cursor.
fn set_transform(editor: &mut Editor, event: &Event, to: Transform2D, now: Instant) {
    let time = editor.playhead(now).clamp(event.start, event.end());
    let from = event.transform_at(time);
    if from == to {
        return;
    }
    let edit = if event.transform_keys.is_empty() {
        Edit::ChangeEventTransform { ids: vec![event.id], from, to }
    } else {
        let keys: Vec<(Time, Interpolation)> =
            event.transform_keys.iter().map(|key| (key.time, key.interpolation)).collect();
        let cursor = Keys::at_cursor(editor, event, &keys, now);
        let key = TransformKey { time: cursor.time, transform: to, interpolation: cursor.interpolation };
        Edit::SetTransformKey { id: event.id, key }
    };
    editor.apply_live(edit, gesture_key("preview_drag", event.id));
}

/// Give up a drag, if there is one: the next one is another undo step.
fn drop_drag(ui: &Ui, editor: &mut Editor, id: egui::Id) {
    if ui.data(|data| data.get_temp::<Drag>(id)).is_some() {
        ui.data_mut(|data| data.remove::<Drag>(id));
        editor.end_live();
    }
}

/// Edit on the monitor, whose picture is in `frame`.
pub fn show(ui: &Ui, editor: &mut Editor, frame: Rect, now: Instant) {
    let id = ui.scope_id().with("handles");
    if editor.is_playing() || frame.size().min_elem() < SMALLEST {
        drop_drag(ui, editor, id);
        return;
    }
    let time = editor.playhead(now);
    let response = ui.interact(frame, id, Sense::click_and_drag());
    if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked()) {
        if let Some(found) = topmost_at(&editor.project, time, frame, pos) {
            editor.select_only(found);
        }
    }
    let selected = selected_video_events(editor).first().and_then(|id| editor.project.event(*id)).cloned();
    let selected = selected.filter(|event| event.contains(time) && event.content != EventContent::Adjustment);
    let Some(event) = selected else {
        drop_drag(ui, editor, id);
        return;
    };
    let shown = Shown::new(&editor.project, &event, time, frame);
    let grab_at = |pos: Pos2| {
        let on_handle = shown.handles().iter().any(|handle| handle.distance(pos) <= GRAB);
        // Only what is selected: the footage must not slip by accident.
        on_handle.then_some(Grab::Resize).or(shown.holds(pos).then_some(Grab::Move))
    };
    if response.drag_started_by(egui::PointerButton::Primary) {
        let origin = ui.input(|input| input.pointer.press_origin());
        if let Some((from, grab)) = origin.and_then(|pos| Some((pos, grab_at(pos)?))) {
            let (transform, content) = (event.transform_at(time), event.content.clone());
            ui.data_mut(|data| data.insert_temp(id, Drag { grab, from, id: event.id, transform, content }));
        }
    }
    let drag: Option<Drag> = ui.data(|data| data.get_temp(id)).filter(|drag: &Drag| drag.id == event.id);
    // The mouse can still move in the frame of the release.
    let dragged = response.dragged() || response.drag_stopped();
    if let (Some(drag), Some(pos), true) = (&drag, response.interact_pointer_pos(), dragged) {
        follow(editor, &event, &shown, drag, pos, now);
    }
    if response.drag_stopped() {
        ui.data_mut(|data| data.remove::<Drag>(id));
        editor.end_live();
    }
    let grab = drag.map(|drag| drag.grab).or_else(|| response.hover_pos().and_then(grab_at));
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(match grab {
            Some(Grab::Resize) => CursorIcon::ResizeNwSe,
            Some(Grab::Move) => CursorIcon::Move,
            None => CursorIcon::Default,
        });
    }
    // Where it is now, after what was just done.
    let Some(event) = editor.project.event(event.id) else { return };
    paint(ui, &Shown::new(&editor.project, event, time, frame));
}

/// Have the event follow the pointer.
fn follow(editor: &mut Editor, event: &Event, shown: &Shown, drag: &Drag, pos: Pos2, now: Instant) {
    let frame = shown.placed.frame;
    // As the picture was when it was grabbed: nothing adds up along the way.
    let start = Event { content: drag.content.clone(), transform: drag.transform, ..event.clone() };
    let start = Event { transform_keys: Vec::new(), ..start };
    let time = editor.playhead(now);
    let before = Shown::new(&editor.project, &start, time, frame);
    let factor = match drag.grab {
        Grab::Move => 1.0,
        Grab::Resize => before.anchor().distance(pos) / before.anchor().distance(drag.from).max(1.0),
    };
    let reach = if editor.snapping { STICKY } else { 0.0 };
    let reach = [reach / frame.width(), reach / frame.height()];
    if let EventContent::Text { .. } = drag.content {
        let [to, from] = [pos, drag.from].map(|pos| before.placed.to_picture(pos));
        let delta = if drag.grab == Grab::Move { [to[0] - from[0], to[1] - from[1]] } else { [0.0; 2] };
        let to = title_after(&drag.content, delta, factor, reach);
        if to != event.content {
            let from = event.content.clone();
            let edit = Edit::ChangeTitleLook { ids: vec![event.id], from, to };
            editor.apply_live(edit, gesture_key("preview_drag", event.id));
        }
        return;
    }
    let to = match drag.grab {
        Grab::Move => {
            let delta = (pos - drag.from) / frame.size();
            moved(drag.transform, [delta.x, delta.y], reach)
        }
        Grab::Resize => resized(drag.transform, factor),
    };
    set_transform(editor, event, to, now);
}

fn paint(ui: &Ui, shown: &Shown) {
    let frame = shown.placed.frame;
    let painter = ui.painter().with_clip_rect(frame.expand(1.0));
    let line = shown.corners().to_vec();
    painter.add(egui::Shape::closed_line(line.clone(), Stroke::new(3.0, egui::Color32::from_black_alpha(120))));
    painter.add(egui::Shape::closed_line(line, Stroke::new(1.0, theme::SNAP)));
    for handle in shown.handles() {
        let square = Rect::from_center_size(handle, Vec2::splat(8.0));
        painter.rect(square, 1.0, theme::SNAP, Stroke::new(1.0, egui::Color32::BLACK), egui::StrokeKind::Outside);
    }
    // The middle of the frame, when the picture is right on it.
    let middle = match &shown.event.content {
        EventContent::Text { .. } => shown.anchor(),
        _ => shown.placed.to_screen([0.5, 0.5]),
    };
    if ui.input(|input| input.pointer.primary_down()) {
        let guide = Stroke::new(1.0, theme::ACCENT);
        if (middle.x - frame.center().x).abs() < 0.5 {
            painter.line_segment([pos2(frame.center().x, frame.top()), pos2(frame.center().x, frame.bottom())], guide);
        }
        if (middle.y - frame.center().y).abs() < 0.5 {
            painter.line_segment([pos2(frame.left(), frame.center().y), pos2(frame.right(), frame.center().y)], guide);
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Modifiers, PointerButton};

    use super::*;

    /// The monitor alone in a window, 1280 by 720 points for a project of
    /// 1920 by 1080, driven by real input events.
    struct Monitor {
        ctx: egui::Context,
        editor: Editor,
        time: f64,
    }

    impl Monitor {
        fn new() -> Self {
            let mut editor = Editor::default();
            editor.generate_test_clips();
            editor.insert_generated(EventContent::default_text(), None, Some(Time::ZERO));
            Self { ctx: egui::Context::default(), editor, time: 0.0 }
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.frame_of(egui::vec2(1280.0, 720.0), events);
        }

        fn frame_of(&mut self, size: Vec2, events: Vec<egui::Event>) {
            self.time += 0.02;
            let frame = Rect::from_min_size(Pos2::ZERO, size);
            let input =
                egui::RawInput { screen_rect: Some(frame), time: Some(self.time), events, ..Default::default() };
            let editor = &mut self.editor;
            let output = self.ctx.run_ui(input, |ui| show(ui, editor, frame, Instant::now()));
            output.drop_without_applying_deltas();
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            let event =
                egui::Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![egui::Event::PointerMoved(pos), event]);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.button(from, true);
            // The last quarter comes in the frame of the release.
            for step in 1..=3 {
                self.frame(vec![egui::Event::PointerMoved(from + (to - from) * (step as f32 / 4.0))]);
            }
            self.button(to, false);
            self.frame(vec![]);
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.button(pos, true);
            self.button(pos, false);
            self.frame(vec![]);
        }

        fn selected(&self) -> Event {
            self.editor.project.event(self.editor.selection()[0]).unwrap().clone()
        }
    }

    #[test]
    fn a_picture_is_selected_moved_and_resized_with_the_mouse() {
        let mut monitor = Monitor::new();
        // Nothing is selected: a drag must not move the footage.
        let before = monitor.editor.project.clone();
        monitor.drag(pos2(200.0, 200.0), pos2(500.0, 300.0));
        assert!(monitor.editor.project == before);

        monitor.click(pos2(200.0, 200.0));
        assert_eq!(monitor.selected().content, EventContent::Media);
        monitor.drag(pos2(200.0, 200.0), pos2(328.0, 272.0));
        let position = monitor.selected().transform.position;
        assert!((position[0] - 0.1).abs() < 1e-3 && (position[1] - 0.1).abs() < 1e-3, "{position:?}");
        // Back near the middle, it sticks to it.
        monitor.drag(pos2(700.0, 400.0), pos2(576.0, 325.0));
        assert_eq!(monitor.selected().transform.position, [0.0; 2]);
        // From a corner, half as far from the centre.
        monitor.drag(pos2(5.0, 5.0), pos2(322.5, 182.5));
        let scale = monitor.selected().transform.scale;
        assert!((scale[0] - 0.5).abs() < 0.01 && scale[0] == scale[1], "{scale:?}");
        // Each drag is one step.
        for _ in 0..3 {
            monitor.editor.undo();
        }
        assert!(monitor.editor.project == before);
    }

    #[test]
    fn a_title_is_picked_over_the_picture_and_keeps_its_transform() {
        let mut monitor = Monitor::new();
        monitor.click(pos2(640.0, 360.0));
        let EventContent::Text { position, size, .. } = monitor.selected().content else { panic!("not the title") };
        monitor.drag(pos2(640.0, 360.0), pos2(384.0, 576.0));
        let moved = monitor.selected();
        let EventContent::Text { position: to, .. } = moved.content.clone() else { panic!() };
        assert!((to[0] - position[0] + 0.2).abs() < 1e-3 && (to[1] - position[1] - 0.3).abs() < 1e-3, "{to:?}");
        assert!(moved.transform.is_identity());
        let shown = Shown::new(
            &monitor.editor.project,
            &moved,
            Time::ZERO,
            Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0)),
        );
        let (corner, anchor) = (shown.corners()[2], shown.anchor());
        monitor.drag(corner, anchor + (corner - anchor) * 1.5);
        let EventContent::Text { size: larger, position: same, .. } = monitor.selected().content else { panic!() };
        assert!((larger / size - 1.5).abs() < 0.01 && same == to, "{size} then {larger}");
    }

    #[test]
    fn an_animated_picture_gets_a_keyframe_and_proportions_are_kept() {
        let mut monitor = Monitor::new();
        monitor.click(pos2(200.0, 200.0));
        let id = monitor.selected().id;
        let key = |time, x| TransformKey {
            time: Time::from_secs(time),
            transform: Transform2D { position: [x, 0.0], ..Default::default() },
            interpolation: Interpolation::Linear,
        };
        for key in [key(1, 0.2), key(3, 0.4)] {
            monitor.editor.apply(Edit::SetTransformKey { id, key });
        }
        monitor.editor.cursor = Time::from_secs(2);
        monitor.drag(pos2(900.0, 200.0), pos2(1028.0, 200.0));
        let keys = monitor.selected().transform_keys;
        assert_eq!(keys.len(), 3);
        assert!((keys[1].transform.position[0] - 0.4).abs() < 1e-3, "{:?}", keys[1]);

        let wide = Transform2D { scale: [4.0, 2.0], ..Default::default() };
        assert_eq!(resized(wide, 100.0).scale, [10.0, 5.0]);
        assert_eq!(resized(wide, 0.0001).scale, [0.1, 0.05]);
    }

    #[test]
    fn a_monitor_reduced_to_nothing_is_no_trouble() {
        let mut monitor = Monitor::new();
        monitor.click(pos2(200.0, 200.0));
        for size in [egui::vec2(8.0, 4.5), egui::vec2(1.0, 1.0), egui::vec2(41.0, 40.0)] {
            monitor.frame_of(size, vec![]);
        }
    }

    #[test]
    fn a_drag_that_playback_interrupts_is_a_step_of_its_own() {
        let mut monitor = Monitor::new();
        monitor.click(pos2(200.0, 200.0));
        let place = |monitor: &Monitor| monitor.selected().transform.position[0];
        monitor.button(pos2(200.0, 200.0), true);
        monitor.frame(vec![egui::Event::PointerMoved(pos2(500.0, 200.0))]);
        let first = place(&monitor);
        assert!(first > 0.2);
        monitor.editor.toggle_play_stay(Instant::now());
        monitor.frame(vec![]);
        monitor.button(pos2(500.0, 200.0), false);
        monitor.editor.pause(Instant::now());
        monitor.editor.cursor = Time::ZERO;
        monitor.drag(pos2(700.0, 200.0), pos2(900.0, 200.0));
        assert!(place(&monitor) > first + 0.1);
        monitor.editor.undo();
        assert_eq!(place(&monitor), first);
    }
}
