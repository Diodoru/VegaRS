//! The timeline panel: track headers on the left, ruler on top, and the
//! custom-painted lanes with their events.

pub mod audio_fx;
pub mod curves;
pub mod envelope;
pub mod events;
pub mod follow;
pub mod headers;
pub mod hit;
pub mod interaction;
pub mod layout;
pub mod markers;
pub mod menus;
pub mod mixing;
pub mod pan;
pub mod ruler;
pub mod track_envelope;
pub mod velocity;
pub mod view;

use std::collections::HashSet;
use std::time::Instant;

use egui::{pos2, PointerButton, Rect, Sense, Ui};
use vegars_core::EventId;

use self::curves::{EnvelopeRef, PointRef};
use self::headers::HeaderState;
use self::hit::{hit_test_with, Zone};
use self::interaction::Interaction;
use self::layout::Layout;
use self::markers::{Mark, Rename};
use self::menus::ContextTarget;
use crate::editor::Editor;
use crate::import::{MediaDrag, Part, Placement};
use crate::panels::transitions::TransitionDrag;
use crate::theme;

/// Mouse-wheel zoom speed: zoom factor per scrolled point, as an exponent.
const ZOOM_SPEED: f32 = 0.004;

#[derive(Default)]
pub struct TimelinePanel {
    interaction: Interaction,
    headers: HeaderState,
    follow: follow::Follow,
    /// What the open context menu is about.
    context: Option<ContextTarget>,
    /// The marker or region being renamed.
    renaming: Option<Rename>,
    /// The part of a track envelope under the pointer.
    hovered_envelope: Option<track_envelope::Hit>,
    /// Where a media file being dragged over the timeline would land.
    drop_line: Option<vegars_core::Time>,
    /// The crossfade a transition being dragged would land on.
    drop_zone: Option<Rect>,
}

impl TimelinePanel {
    pub fn show(&mut self, ui: &mut Ui, editor: &mut Editor, now: Instant) {
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, Sense::hover());
        let layout = Layout::for_project(rect, &editor.project);

        let width = layout.tracks.width();
        if std::mem::take(&mut editor.fit_timeline) {
            editor.view.fit(editor.project.duration(), width);
        }
        let playhead = editor.is_playing().then(|| editor.playhead(now));
        // From the press on: a drag only begins a few pixels further, and a click
        // when the button is released.
        let area = ui.ctx().read_response(time_area_id(ui));
        let pressed = area.is_some_and(|area| area.interact_pointer_pos().is_some());
        let held = pressed || self.interaction.is_dragging();
        self.follow.update(&mut editor.view, width, editor.cursor, playhead, held);
        let overflow = (layout.content_height() - layout.tracks.height()).max(0.0);
        editor.view.scroll_y = editor.view.scroll_y.clamp(0.0, overflow);

        let hover = self.handle_pointer(ui, editor, &layout, now);
        let peek = self.interaction.peek();
        if peek != editor.peek {
            editor.peek = peek;
            // The preview may have been drawn before the timeline.
            ui.ctx().request_repaint();
        }
        self.paint(ui, editor, &layout, now, hover);
        if let Some(mut rename) = self.renaming.take() {
            if rename.show(ui, editor, &layout) {
                self.renaming = Some(rename);
            }
        }
        headers::show(ui, editor, &layout, &mut self.headers);
        headers::show_corner(ui, editor, &layout);
        show_scrollbar(ui, editor, &layout);
        show_time_boxes(ui, editor, &layout);
    }

    /// Mouse input over the time area. Returns the hovered event zone.
    fn handle_pointer(&mut self, ui: &mut Ui, editor: &mut Editor, layout: &Layout, now: Instant) -> Option<hit::Hit> {
        let response = ui.interact(layout.time_area(), time_area_id(ui), Sense::click_and_drag());
        let modifiers = ui.input(|input| input.modifiers);

        if let Some(pos) = response.hover_pos() {
            let (scroll, zoom) = ui.input(|input| (input.smooth_scroll_delta, input.zoom_delta()));
            if scroll.x != 0.0 {
                // Shift + wheel (or a horizontal wheel): scroll along the timeline.
                editor.view.scroll_by_pixels(-scroll.x);
            } else if scroll.y != 0.0 {
                // Wheel: zoom centred on the pointer.
                editor.view.zoom_around(pos.x - layout.tracks.left(), f64::from((scroll.y * ZOOM_SPEED).exp()));
            }
            if zoom != 1.0 {
                // Ctrl + wheel: scroll through the tracks.
                editor.view.scroll_y -= zoom.ln() * 600.0;
            }
        }

        if response.drag_started_by(PointerButton::Primary) {
            let origin = ui.input(|input| input.pointer.press_origin()).or(response.interact_pointer_pos());
            if let Some(pos) = origin {
                self.interaction.begin(editor, layout, pos, modifiers);
            }
        }
        if self.interaction.is_dragging() {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.interaction.cancel();
            } else if let Some(pos) = response.interact_pointer_pos() {
                self.interaction.update(editor, layout, pos, modifiers);
            }
        }
        if response.drag_stopped() {
            self.interaction.finish(editor);
        }

        if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                self.click(editor, layout, pos, modifiers, now);
            }
        }
        if response.double_clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                match markers::hit(&editor.project, layout, &editor.view, pos) {
                    Some(hit) => self.renaming = Rename::new(&editor.project, hit.mark),
                    None => double_click(editor, layout, pos),
                }
            }
        }

        // Media dragged from the explorer or the project media, and parts of
        // media dragged from the Trimmer.
        self.drop_line = None;
        let hovering =
            response.dnd_hover_payload::<MediaDrag>().is_some() || response.dnd_hover_payload::<Part>().is_some();
        let dropped = released::<MediaDrag>(&response);
        let part = released::<Part>(&response);
        if hovering || dropped.is_some() || part.is_some() {
            if let Some(pos) = ui.input(|input| input.pointer.latest_pos()) {
                let targets = editor.snap_targets(&Default::default(), true);
                let (time, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
                self.drop_line = hovering.then_some(time);
                let placement = Placement { at: time, track_index: layout.track_at(&editor.view, pos.y) };
                if let Some(drag) = dropped {
                    editor.import_media(drag.0.clone(), Some(placement));
                }
                if let Some(part) = part {
                    editor.insert_part(&part, placement);
                }
            }
        }

        // Transitions dragged from their tab.
        self.drop_zone = None;
        let hovering = response.dnd_hover_payload::<TransitionDrag>().is_some();
        let dropped = released::<TransitionDrag>(&response);
        if let Some(pos) = ui.input(|input| input.pointer.latest_pos()) {
            if let Some(drag) = dropped {
                mixing::drop_at(editor, layout, pos, *drag);
            } else if hovering {
                self.drop_zone = mixing::target(editor, layout, pos).map(|(_, zone)| zone);
            }
        }

        if response.secondary_clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                self.context = Some(self.context_target(editor, layout, pos));
            }
        }
        if let Some(target) = self.context {
            response.context_menu(|ui| {
                if let Some(mark) = menus::show(ui, editor, target, now) {
                    self.renaming = Rename::new(&editor.project, mark);
                }
            });
        }

        self.hovered_envelope = response
            .hover_pos()
            .filter(|_| editor.show_envelopes && !self.interaction.is_dragging())
            .and_then(|pos| track_envelope::hit(&editor.project, layout, &editor.view, pos));
        let hover = if self.interaction.is_dragging() || self.hovered_envelope.is_some() {
            None
        } else {
            response.hover_pos().and_then(|pos| hit_at(editor, layout, pos))
        };
        let hovered_mark = response
            .hover_pos()
            .filter(|_| !self.interaction.is_dragging())
            .and_then(|pos| markers::hit(&editor.project, layout, &editor.view, pos));
        if let Some(part) = self.interaction.dragged_mark() {
            ui.ctx().set_cursor_icon(markers::cursor_for(part, true));
        } else if let Some(hit) = hovered_mark {
            ui.ctx().set_cursor_icon(markers::cursor_for(hit.part, false));
        } else if let Some(hit) = self.hovered_envelope {
            ui.ctx().set_cursor_icon(match hit.part {
                envelope::EnvelopeHit::Point(_) => egui::CursorIcon::Move,
                envelope::EnvelopeHit::Line => egui::CursorIcon::ResizeVertical,
            });
        } else if self.interaction.is_slipping() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::AllScroll);
        } else if self.interaction.is_moving_events() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if response.hovered() && !self.interaction.is_dragging() {
            let slip = modifiers.alt && hover.is_some_and(|hit| hit.zone == Zone::Body);
            let icon = if slip { egui::CursorIcon::AllScroll } else { interaction::cursor_for(hover) };
            ui.ctx().set_cursor_icon(icon);
        }
        hover
    }

    /// What a right-click at `pos` is about. Right-clicking an event that is
    /// not selected selects it, so that the menu acts on what was clicked.
    fn context_target(&self, editor: &mut Editor, layout: &Layout, pos: egui::Pos2) -> ContextTarget {
        if let Some(hit) = markers::hit(&editor.project, layout, &editor.view, pos) {
            return ContextTarget::Mark(hit.mark);
        }
        if let Some(point) = envelope_point(editor, layout, pos) {
            return ContextTarget::Point(point);
        }
        match hit_at(editor, layout, pos) {
            Some(hit) => {
                if !editor.is_selected(hit.event) {
                    editor.select_only(hit.event);
                }
                ContextTarget::Event(hit.event)
            }
            None => {
                let targets = editor.snap_targets(&Default::default(), true);
                let (time, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
                ContextTarget::Lane { track_index: layout.track_at(&editor.view, pos.y), time }
            }
        }
    }

    /// A click positions the cursor; on an event it also selects it.
    fn click(
        &mut self,
        editor: &mut Editor,
        layout: &Layout,
        pos: egui::Pos2,
        modifiers: egui::Modifiers,
        now: Instant,
    ) {
        // On a marker, the cursor goes right to it and the selection is kept.
        if let Some(mark @ Mark::Marker(_)) =
            markers::hit(&editor.project, layout, &editor.view, pos).map(|hit| hit.mark)
        {
            if let Some((time, _)) = mark.span(&editor.project) {
                editor.seek(now, time);
            }
            return;
        }
        // The pan/crop button of a video event opens its controls.
        if let Some(hit) = hit_at(editor, layout, pos) {
            let track = &editor.project.tracks[hit.track_index];
            let on_button = track.kind == vegars_core::TrackKind::Video
                && track.event(hit.event).is_some_and(|event| {
                    let rect = layout.event_rect(&editor.view, hit.track_index, event);
                    events::pan_crop_button(rect).is_some_and(|button| button.expand(2.0).contains(pos))
                });
            if on_button {
                editor.select_only(hit.event);
                editor.focus_fx = true;
                return;
            }
        }
        match hit_at(editor, layout, pos) {
            Some(hit) if modifiers.command => editor.toggle_selected(hit.event),
            Some(hit) if modifiers.shift => editor.add_to_selection(hit.event),
            Some(hit) => editor.select_only(hit.event),
            None => {
                editor.clear_selection();
                editor.time_selection = None;
            }
        }
        let targets = editor.snap_targets(&Default::default(), false);
        let (time, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
        editor.seek(now, time);
    }

    fn paint(&self, ui: &Ui, editor: &Editor, layout: &Layout, now: Instant, hover: Option<hit::Hit>) {
        let painter = ui.painter();
        let view = &editor.view;
        let project = self.interaction.project(editor);

        events::paint_lanes(painter, layout, view, project);
        let selected: HashSet<EventId> = editor.selection().iter().copied().collect();
        let display = events::EventsDisplay {
            is_selected: &|id| selected.contains(&id),
            hover,
            envelopes: editor.show_envelopes,
            peaks_for: &|event| editor.peaks_for(event),
            thumbnail_for: &|event, source| editor.event_thumbnail(ui.ctx(), event, source),
            is_offline: &|event| event.media.and_then(|id| project.media(id)).is_some_and(|m| editor.is_offline(m)),
        };
        events::paint_events(painter, layout, view, project, display);
        if editor.show_envelopes {
            track_envelope::paint(painter, layout, view, project, self.hovered_envelope);
        }
        ruler::paint_cuts(painter, layout, view, &editor.silences);
        if let Some(marquee) = self.interaction.marquee.filter(|rect| rect.is_positive()) {
            painter.rect_filled(marquee, 0.0, theme::ACCENT.gamma_multiply(0.18));
            painter.rect_stroke(marquee, 0.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
        }
        ruler::paint_ruler(painter, layout, view, project.settings.frame_rate);
        if let Some(selection) = editor.time_selection {
            ruler::paint_time_selection(painter, layout, view, selection, editor.loop_playback);
        }
        ruler::paint_markers(painter, layout, view, project);
        if let Some(zone) = self.drop_zone {
            painter.rect_filled(zone, 2.0, theme::ACCENT.gamma_multiply(0.45));
            painter.rect_stroke(zone, 2.0, egui::Stroke::new(2.0, theme::SNAP), egui::StrokeKind::Outside);
        }
        if let Some(time) = self.drop_line {
            ruler::paint_snap_line(painter, layout, view, time);
        }
        if let Some(time) = self.interaction.snap_line {
            ruler::paint_snap_line(painter, layout, view, time);
        }
        ruler::paint_time_line(painter, layout, view, editor.cursor, theme::CURSOR);
        if editor.is_playing() {
            ruler::paint_time_line(painter, layout, view, editor.playhead(now), theme::PLAYHEAD);
        }
        self.paint_level_readout(ui, editor, layout, hover);
    }

    /// Level next to the pointer while hovering or dragging an envelope.
    fn paint_level_readout(&self, ui: &Ui, editor: &Editor, layout: &Layout, hover: Option<hit::Hit>) {
        let Some(pos) = ui.input(|input| input.pointer.latest_pos()) else { return };
        let time = layout.x_to_time(&editor.view, pos.x);
        let on_track = self.hovered_envelope.and_then(|hit| {
            track_envelope::value_at(&editor.project, hit, time)
                .map(|value| track_envelope::value_text(hit.kind, value))
        });
        let on_event = hover.and_then(|hit| {
            let track = editor.project.tracks.get(hit.track_index)?;
            let event = track.event(hit.event)?;
            if let Zone::Velocity(part) = hit.zone {
                let value = match part {
                    envelope::EnvelopeHit::Point(index) => event.velocity.get(index)?.value,
                    envelope::EnvelopeHit::Line => event.velocity_at(time),
                };
                return Some(velocity::value_text(value));
            }
            let level = match hit.zone {
                Zone::EnvelopePoint(index) => event.envelope.get(index)?.value,
                Zone::EnvelopeLine => event.level_at(time),
                _ => return None,
            };
            Some(headers::format_level(track.kind, level))
        });
        let Some(text) = self.interaction.level_readout.clone().or(on_track).or(on_event) else { return };
        let font = egui::FontId::monospace(11.0);
        let galley = ui.painter().layout_no_wrap(text, font, egui::Color32::WHITE);
        let rect = Rect::from_min_size(pos + egui::vec2(12.0, -22.0), galley.size()).expand(3.0);
        ui.painter().rect_filled(rect, 3.0, egui::Color32::from_black_alpha(220));
        ui.painter().galley(rect.min + egui::vec2(3.0, 3.0), galley, egui::Color32::WHITE);
    }
}

fn time_area_id(ui: &Ui) -> egui::Id {
    ui.scope_id().with("time_area")
}

/// What was just dropped on `response`, if it is a `Payload`. Asking egui for
/// the wrong type would lose what is being dropped.
fn released<Payload: std::any::Any + Send + Sync>(response: &egui::Response) -> Option<std::sync::Arc<Payload>> {
    egui::DragAndDrop::has_payload_of_type::<Payload>(&response.ctx).then(|| response.dnd_release_payload())?
}

fn hit_at(editor: &Editor, layout: &Layout, pos: egui::Pos2) -> Option<hit::Hit> {
    hit_test_with(&editor.project, layout, &editor.view, pos, editor.show_envelopes)
}

/// The point of an envelope under `pos`, or the one the line there leaves.
fn envelope_point(editor: &Editor, layout: &Layout, pos: egui::Pos2) -> Option<PointRef> {
    if !editor.show_envelopes {
        return None;
    }
    let time = layout.x_to_time(&editor.view, pos.x);
    if let Some(hit) = track_envelope::hit(&editor.project, layout, &editor.view, pos) {
        return EnvelopeRef::Track(hit.track, hit.kind).point(editor, hit.part, time);
    }
    let hit = hit_at(editor, layout, pos)?;
    match hit.zone {
        Zone::Velocity(part) => EnvelopeRef::Velocity(hit.event).point(editor, part, time),
        Zone::EnvelopePoint(index) => {
            EnvelopeRef::Level(hit.event).point(editor, envelope::EnvelopeHit::Point(index), time)
        }
        Zone::EnvelopeLine => EnvelopeRef::Level(hit.event).point(editor, envelope::EnvelopeHit::Line, time),
        _ => None,
    }
}

/// Double-click on a level line adds a keyframe; on a keyframe, removes it.
fn double_click(editor: &mut Editor, layout: &Layout, pos: egui::Pos2) {
    let envelope = track_envelope::hit(&editor.project, layout, &editor.view, pos);
    if let Some(hit) = envelope.filter(|_| editor.show_envelopes) {
        track_envelope::double_click(editor, hit, layout.x_to_time(&editor.view, pos.x));
        return;
    }
    let Some(hit) = hit_at(editor, layout, pos) else { return };
    match hit.zone {
        Zone::Velocity(part) => {
            velocity::double_click(editor, hit.event, part, layout.x_to_time(&editor.view, pos.x));
        }
        Zone::EnvelopePoint(index) => {
            editor.apply(vegars_core::Edit::RemoveEnvelopePoint { id: hit.event, index });
        }
        Zone::EnvelopeLine => {
            let Some(event) = editor.project.event(hit.event) else { return };
            let time = editor.quantize(layout.x_to_time(&editor.view, pos.x)).clamp(event.start, event.end());
            let point = vegars_core::EnvelopePoint {
                time: time - event.start,
                value: event.level_at(time),
                curve: Default::default(),
            };
            editor.apply(vegars_core::Edit::SetEnvelopePoint { id: hit.event, index: None, point });
        }
        _ => {}
    }
}

/// The three Vegas time boxes at the bottom right: selection start, end and length.
fn show_time_boxes(ui: &mut Ui, editor: &Editor, layout: &Layout) {
    let area = layout.time_boxes;
    if !area.is_positive() {
        return;
    }
    const HINTS: [&str; 3] = ["Début de la sélection", "Fin de la sélection", "Longueur de la sélection"];
    let rate = editor.project.settings.frame_rate;
    let width = area.width() / 3.0;
    ui.painter().rect_filled(area, 0.0, theme::PANEL);
    for (index, (time, hint)) in editor.selection_times().into_iter().zip(HINTS).enumerate() {
        let left = area.left() + index as f32 * width;
        let cell =
            Rect::from_min_max(pos2(left + 2.0, area.top() + 1.0), pos2(left + width - 2.0, area.bottom() - 1.0));
        ui.painter().rect_filled(cell, 2.0, theme::TIMELINE_BG);
        ui.painter().rect_stroke(cell, 2.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
        let color = if editor.time_selection.is_some() { theme::TEXT } else { theme::TEXT_DIM };
        ui.painter().text(
            cell.center(),
            egui::Align2::CENTER_CENTER,
            time.to_timecode(rate),
            egui::FontId::monospace(10.5),
            color,
        );
        ui.interact(cell, ui.scope_id().with(("time_box", index)), Sense::hover()).on_hover_text(hint);
    }
}

/// Horizontal scrollbar under the lanes.
fn show_scrollbar(ui: &mut Ui, editor: &mut Editor, layout: &Layout) {
    let bar = layout.scrollbar;
    if !bar.is_positive() {
        return;
    }
    let view = &mut editor.view;
    let visible = f64::from(bar.width()) / view.pixels_per_second;
    // Always leave some room after the last event, and never less than what is on screen.
    let total = (editor.project.duration().as_secs_f64() + visible * 0.5).max(view.scroll + visible);
    let to_x = |seconds: f64| bar.left() + (seconds / total) as f32 * bar.width();
    let thumb = Rect::from_min_max(
        pos2(to_x(view.scroll), bar.top() + 2.0),
        pos2(to_x(view.scroll + visible), bar.bottom() - 2.0),
    );

    let response = ui.interact(bar, ui.scope_id().with("time_scrollbar"), Sense::click_and_drag());
    if response.dragged() {
        view.scroll_by_pixels(response.drag_delta().x / bar.width() * (total * view.pixels_per_second) as f32);
    } else if response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let target = f64::from((pos.x - bar.left()) / bar.width()) * total - visible / 2.0;
            view.scroll = target.max(0.0);
        }
    }
    let color = if response.hovered() || response.dragged() { theme::TEXT_DIM } else { theme::BORDER };
    ui.painter().rect_filled(bar, 0.0, theme::PANEL);
    ui.painter().rect_filled(thumb, 3.0, color);
}

#[cfg(test)]
mod tests {
    use egui::{Event, Key, Modifiers, Pos2};
    use vegars_core::{ops, Time};

    use super::*;

    /// The timeline panel alone in a window, driven by real input events.
    struct Window {
        ctx: egui::Context,
        panel: TimelinePanel,
        editor: Editor,
        time: f64,
    }

    impl Window {
        fn new() -> Self {
            let mut editor = Editor::default();
            editor.view.pixels_per_second = 10.0;
            Self { ctx: egui::Context::default(), panel: TimelinePanel::default(), editor, time: 0.0 }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1214.0, 600.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (panel, editor) = (&mut self.panel, &mut self.editor);
            let output = self.ctx.run_ui(input, |ui| panel.show(ui, editor, Instant::now()));
            output.drop_without_applying_deltas();
        }

        fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
            let modifiers = Modifiers::NONE;
            self.frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }]);
        }

        fn click(&mut self, pos: Pos2, button: PointerButton) {
            self.button(pos, button, true);
            self.button(pos, button, false);
        }

        fn key(&mut self, key: Key) {
            let modifiers = Modifiers::NONE;
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        }

        /// A point of the marker bar.
        fn on_bar(&self, seconds: f32) -> Pos2 {
            pos2(layout::HEADER_WIDTH + seconds * 10.0, 8.0)
        }

        fn label(&self) -> &str {
            &self.editor.project.markers[0].label
        }
    }

    /// A clip on the track at `index`, in seconds.
    fn add_clip(window: &mut Window, index: usize, start: i64, length: i64) -> EventId {
        let track = window.editor.project.tracks[index].id;
        let spec = vegars_core::EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::from_secs(start),
            length: Time::from_secs(length),
            source_offset: Time::ZERO,
        };
        window.editor.project.add_event(track, spec).unwrap()
    }

    #[test]
    fn what_is_dropped_reaches_the_timeline_whatever_its_kind() {
        use vegars_core::{EventSpec, Transition, TransitionKind};
        let mut window = Window::new();
        let track = window.editor.project.tracks[0].id;
        for start in [0, 8] {
            let spec = EventSpec {
                name: "clip".into(),
                media: None,
                start: Time::from_secs(start),
                length: Time::from_secs(10),
                source_offset: Time::ZERO,
            };
            window.editor.project.add_event(track, spec).unwrap();
        }
        let crossfade = pos2(layout::HEADER_WIDTH + 90.0, 80.0);
        let mut drop = |payload: &dyn Fn(&egui::Context)| {
            window.frame(vec![Event::PointerMoved(pos2(5.0, 595.0))]);
            window.button(pos2(5.0, 595.0), PointerButton::Primary, true);
            payload(&window.ctx);
            window.frame(vec![Event::PointerMoved(crossfade)]);
            window.button(crossfade, PointerButton::Primary, false);
            window.frame(vec![]);
            let incoming = window.editor.project.tracks[0].events[1].transition;
            (incoming, window.editor.status.clone())
        };
        let zoom = Transition { kind: TransitionKind::Zoom, direction: Default::default() };
        let (transition, _) = drop(&|ctx| egui::DragAndDrop::set_payload(ctx, TransitionDrag(zoom)));
        assert_eq!(transition, Some(zoom));
        let file = std::path::PathBuf::from("Z:/vegars/gone/clip.mp4");
        let (_, status) = drop(&|ctx| egui::DragAndDrop::set_payload(ctx, MediaDrag(file.clone())));
        assert!(status.contains("clip.mp4"), "{status}");
    }

    #[test]
    fn a_marker_is_renamed_by_double_clicking_it() {
        let mut window = Window::new();
        ops::add_marker(&mut window.editor.project, Time::from_secs(20), "").unwrap();
        window.frame(vec![]);
        let flag = window.on_bar(20.5);

        window.click(flag, PointerButton::Primary);
        assert_eq!(window.editor.cursor, Time::from_secs(20));
        window.click(flag, PointerButton::Primary);
        window.frame(vec![Event::Text("refrain".to_owned())]);
        assert_eq!(window.label(), "");
        window.key(Key::Enter);
        window.frame(vec![]);
        assert_eq!(window.label(), "refrain");
        assert!(window.panel.renaming.is_none());

        // Escape gives up. The pause keeps this from being a triple click.
        window.time += 2.0;
        window.click(flag, PointerButton::Primary);
        window.click(flag, PointerButton::Primary);
        window.frame(vec![Event::Text("x".to_owned())]);
        window.key(Key::Escape);
        window.frame(vec![]);
        assert!(window.panel.renaming.is_none());
        assert_eq!(window.label(), "refrain");

        // The old label is selected: typing replaces it.
        window.time += 2.0;
        window.click(flag, PointerButton::Primary);
        window.click(flag, PointerButton::Primary);
        window.frame(vec![Event::Text("couplet".to_owned())]);
        window.key(Key::Enter);
        assert_eq!(window.label(), "couplet");
        window.editor.undo();
        assert_eq!(window.label(), "refrain");
        window.editor.undo();
        assert_eq!((window.label(), window.editor.undo_label()), ("", None));
    }

    #[test]
    fn a_marker_is_dragged_with_the_mouse_and_a_drag_elsewhere_selects_time() {
        let mut window = Window::new();
        ops::add_marker(&mut window.editor.project, Time::from_secs(20), "").unwrap();
        window.frame(vec![]);

        let drag = |window: &mut Window, from: f32, to: f32| {
            window.button(window.on_bar(from), PointerButton::Primary, true);
            window.frame(vec![Event::PointerMoved(window.on_bar((from + to) / 2.0))]);
            window.frame(vec![Event::PointerMoved(window.on_bar(to))]);
            window.button(window.on_bar(to), PointerButton::Primary, false);
        };
        drag(&mut window, 20.5, 40.5);
        assert_eq!(window.editor.project.markers[0].time, Time::from_secs(40));
        assert_eq!(window.editor.time_selection, None);
        drag(&mut window, 50.0, 60.0);
        assert_eq!(window.editor.project.markers[0].time, Time::from_secs(40));
        assert_eq!(window.editor.time_selection, Some((Time::from_secs(50), Time::from_secs(60))));
    }

    #[test]
    fn a_track_level_is_undone_whatever_was_done_meanwhile() {
        let mut window = Window::new();
        window.frame(vec![]);
        let before = window.editor.project.clone();
        // The header of the first track goes from y = 40 to y = 116.
        let slider = |x: f32| pos2(x, 90.0);
        let undo_all = |window: &mut Window| {
            let mut undone = 0;
            while window.editor.undo_label().is_some() {
                window.editor.undo();
                undone += 1;
            }
            assert!(window.editor.project == before, "level {}", window.editor.project.tracks[0].level);
            undone
        };

        // A drag is one step, up to where the button is released.
        window.button(slider(180.0), PointerButton::Primary, true);
        window.frame(vec![Event::PointerMoved(slider(140.0))]);
        let half_way = window.editor.project.tracks[0].level;
        window.button(slider(100.0), PointerButton::Primary, false);
        assert!(window.editor.project.tracks[0].level < half_way);
        assert_eq!(undo_all(&mut window), 1);

        // A marker is added while the slider is held.
        window.button(slider(180.0), PointerButton::Primary, true);
        window.frame(vec![Event::PointerMoved(slider(140.0))]);
        window.editor.add_marker(Instant::now());
        window.button(slider(100.0), PointerButton::Primary, false);
        assert_eq!(undo_all(&mut window), 3);

        // From the name being typed straight to the slider, without Enter.
        window.time += 2.0;
        for _ in 0..2 {
            window.click(pos2(40.0, 52.0), PointerButton::Primary);
        }
        window.frame(vec![]);
        window.frame(vec![Event::Text("Titres".to_owned())]);
        window.time += 2.0;
        window.click(slider(100.0), PointerButton::Primary);
        window.frame(vec![]);
        assert!(window.editor.project.tracks[0].name.ends_with("Titres"));
        assert_eq!(undo_all(&mut window), 2);
    }

    #[test]
    fn a_page_turned_while_playing_does_not_change_what_was_pressed() {
        let mut window = Window::new();
        window.editor.view.pixels_per_second = 40.0;
        window.editor.snapping = false;
        let ids = [10, 32].map(|start| add_clip(&mut window, 0, start, 5));
        window.frame(vec![]);
        // The view is 25 s wide: the playhead is about to leave it.
        window.editor.cursor = Time::from_millis(24_990);
        window.frame(vec![]);
        let on_first = pos2(layout::HEADER_WIDTH + 12.0 * 40.0, 100.0);
        window.button(on_first, PointerButton::Primary, true);
        window.editor.toggle_play_return(Instant::now());
        // The clock of the editor is the real one.
        std::thread::sleep(std::time::Duration::from_millis(30));
        window.frame(vec![]);
        window.frame(vec![Event::PointerMoved(on_first + egui::vec2(40.0, 0.0))]);
        window.button(on_first + egui::vec2(80.0, 0.0), PointerButton::Primary, false);
        let starts = ids.map(|id| window.editor.project.event(id).unwrap().start);
        assert_eq!(starts, [12, 32].map(Time::from_secs));
        // Then the view goes on with the playhead.
        window.frame(vec![]);
        assert!(window.editor.view.scroll > 20.0);
    }

    #[test]
    fn a_right_click_on_a_region_is_about_the_region() {
        let mut window = Window::new();
        let region = ops::add_region(&mut window.editor.project, Time::from_secs(10), Time::from_secs(20), "").unwrap();
        window.frame(vec![]);

        window.click(window.on_bar(15.0), PointerButton::Secondary);
        assert_eq!(window.panel.context, Some(ContextTarget::Mark(Mark::Region(region))));
        window.click(window.on_bar(30.0), PointerButton::Secondary);
        assert!(matches!(window.panel.context, Some(ContextTarget::Lane { track_index: None, .. })));
    }
}
