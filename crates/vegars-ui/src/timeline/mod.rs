//! The timeline panel: track headers on the left, ruler on top, and the
//! custom-painted lanes with their events.

pub mod envelope;
pub mod events;
pub mod headers;
pub mod hit;
pub mod interaction;
pub mod layout;
pub mod menus;
pub mod pan;
pub mod ruler;
pub mod view;

use std::time::Instant;

use egui::{pos2, PointerButton, Rect, Sense, Ui};

use self::headers::HeaderState;
use self::hit::{hit_test_with, Zone};
use self::interaction::Interaction;
use self::layout::Layout;
use self::menus::ContextTarget;
use crate::editor::Editor;
use crate::import::{MediaDrag, Placement};
use crate::theme;

/// Mouse-wheel zoom speed: zoom factor per scrolled point, as an exponent.
const ZOOM_SPEED: f32 = 0.004;

#[derive(Default)]
pub struct TimelinePanel {
    interaction: Interaction,
    headers: HeaderState,
    /// What the open context menu is about.
    context: Option<ContextTarget>,
    /// Where a media file being dragged over the timeline would land.
    drop_line: Option<vegars_core::Time>,
}

impl TimelinePanel {
    pub fn show(&mut self, ui: &mut Ui, editor: &mut Editor, now: Instant) {
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, Sense::hover());
        let layout = Layout::for_project(rect, &editor.project);

        if editor.is_playing() && !self.interaction.is_dragging() {
            editor.view.follow(editor.playhead(now), layout.tracks.width());
        }
        let overflow = (layout.content_height() - layout.tracks.height()).max(0.0);
        editor.view.scroll_y = editor.view.scroll_y.clamp(0.0, overflow);

        let hover = self.handle_pointer(ui, editor, &layout, now);
        self.paint(ui, editor, &layout, now, hover);
        headers::show(ui, editor, &layout, &mut self.headers);
        headers::show_corner(ui, editor, &layout);
        show_scrollbar(ui, editor, &layout);
        show_time_boxes(ui, editor, &layout);
    }

    /// Mouse input over the time area. Returns the hovered event zone.
    fn handle_pointer(&mut self, ui: &mut Ui, editor: &mut Editor, layout: &Layout, now: Instant) -> Option<hit::Hit> {
        let response = ui.interact(layout.time_area(), ui.scope_id().with("time_area"), Sense::click_and_drag());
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
                double_click(editor, layout, pos);
            }
        }

        // Media dragged from the explorer or the project media.
        self.drop_line = None;
        let hovering = response.dnd_hover_payload::<MediaDrag>().is_some();
        let dropped = response.dnd_release_payload::<MediaDrag>();
        if hovering || dropped.is_some() {
            if let Some(pos) = ui.input(|input| input.pointer.latest_pos()) {
                let targets = editor.snap_targets(&Default::default(), true);
                let (time, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
                self.drop_line = hovering.then_some(time);
                if let Some(drag) = dropped {
                    let placement = Placement { at: time, track_index: layout.track_at(&editor.view, pos.y) };
                    editor.import_media(drag.0.clone(), Some(placement));
                }
            }
        }

        if response.secondary_clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                self.context = Some(self.context_target(editor, layout, pos));
            }
        }
        if let Some(target) = self.context {
            response.context_menu(|ui| menus::show(ui, editor, target, now));
        }

        let hover = if self.interaction.is_dragging() {
            None
        } else {
            response.hover_pos().and_then(|pos| hit_at(editor, layout, pos))
        };
        if self.interaction.is_slipping() {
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
        let display = events::EventsDisplay {
            is_selected: &|id| editor.is_selected(id),
            hover,
            envelopes: editor.show_envelopes,
            peaks_for: &|event| editor.peaks_for(event),
            thumbnail_for: &|event, source| editor.event_thumbnail(ui.ctx(), event, source),
            is_offline: &|event| event.media.and_then(|id| project.media(id)).is_some_and(|m| editor.is_offline(m)),
        };
        events::paint_events(painter, layout, view, project, display);
        if let Some(marquee) = self.interaction.marquee.filter(|rect| rect.is_positive()) {
            painter.rect_filled(marquee, 0.0, theme::ACCENT.gamma_multiply(0.18));
            painter.rect_stroke(marquee, 0.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
        }
        ruler::paint_ruler(painter, layout, view, project.settings.frame_rate);
        if let Some(selection) = editor.time_selection {
            ruler::paint_time_selection(painter, layout, view, selection, editor.loop_playback);
        }
        ruler::paint_markers(painter, layout, view, project);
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
        let hovered = hover.and_then(|hit| {
            let track = editor.project.tracks.get(hit.track_index)?;
            let event = track.event(hit.event)?;
            let level = match hit.zone {
                Zone::EnvelopePoint(index) => event.envelope.get(index)?.value,
                Zone::EnvelopeLine => event.level_at(layout.x_to_time(&editor.view, pos.x)),
                _ => return None,
            };
            Some((level, track.kind))
        });
        let Some((level, kind)) = self.interaction.level_readout.or(hovered) else { return };
        let text = headers::format_level(kind, level);
        let font = egui::FontId::monospace(11.0);
        let galley = ui.painter().layout_no_wrap(text, font, egui::Color32::WHITE);
        let rect = Rect::from_min_size(pos + egui::vec2(12.0, -22.0), galley.size()).expand(3.0);
        ui.painter().rect_filled(rect, 3.0, egui::Color32::from_black_alpha(220));
        ui.painter().galley(rect.min + egui::vec2(3.0, 3.0), galley, egui::Color32::WHITE);
    }
}

fn hit_at(editor: &Editor, layout: &Layout, pos: egui::Pos2) -> Option<hit::Hit> {
    hit_test_with(&editor.project, layout, &editor.view, pos, editor.show_envelopes)
}

/// Double-click on a level line adds a keyframe; on a keyframe, removes it.
fn double_click(editor: &mut Editor, layout: &Layout, pos: egui::Pos2) {
    let Some(hit) = hit_at(editor, layout, pos) else { return };
    match hit.zone {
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
