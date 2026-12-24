//! "Trimmer" tab: a media on its own, with in and out points. What is between
//! them goes to the timeline with a button, a key, or by dragging the picture.

use std::time::Instant;

use egui::{pos2, vec2, Align, Color32, PointerButton, Rect, RichText, Sense, Stroke, Ui, UiBuilder};
use vegars_core::{Time, TrackKind};

use crate::editor::Editor;
use crate::icons::{self, icon_button, icon_toggle, Icon};
use crate::import::MediaDrag;
use crate::panels::preview::paint_monitor;
use crate::preview_gpu::PreviewRenderer;
use crate::shortcuts::{self, Action};
use crate::theme;
use crate::timeline::events::waveform_column;
use crate::timeline::view::MAX_PIXELS_PER_SECOND;
use crate::trimmer::{Grab, TrimRequest, Trimmer};

const ROW: f32 = 30.0;
const STRIP: f32 = 48.0;
/// How far from an in or out point it can be grabbed, in points.
const GRAB: f32 = 6.0;
const ZOOM_SPEED: f32 = 0.004;

pub fn show(ui: &mut Ui, trimmer: &mut Trimmer, preview: Option<&PreviewRenderer>, main: &mut Editor, now: Instant) {
    trimmer.shown = true;
    let area = ui.available_rect_before_wrap();
    let zone = ui.allocate_rect(area, Sense::hover());
    // The last click tells whom the keyboard is for.
    if let Some(pos) = ui.input(|input| input.pointer.any_pressed().then(|| input.pointer.interact_pos())).flatten() {
        trimmer.active = zone.contains_pointer() && area.contains(pos);
    }
    if let Some(drag) = zone.dnd_release_payload::<MediaDrag>() {
        main.trim_request = Some(TrimRequest::whole(drag.0.clone()));
    }
    if trimmer.path().is_none() {
        let text = if trimmer.is_opening() {
            "Lecture du fichier..."
        } else {
            "Déposez un média ici, ou clic droit sur un média ou un événement > Ouvrir dans le Trimmer."
        };
        ui.scope_builder(UiBuilder::new().max_rect(area.shrink(8.0)), |ui| ui.weak(text));
        return;
    }
    if trimmer.renderer.is_none() {
        trimmer.renderer = preview.map(|preview| {
            let (renderer, ctx) = (preview.another(), ui.ctx().clone());
            renderer.set_waker(move || ctx.request_repaint());
            renderer
        });
    }

    let row = |bottom: f32, height: f32| {
        Rect::from_min_max(pos2(area.left(), (bottom - height).max(area.top())), pos2(area.right(), bottom))
    };
    let choices = row(area.bottom(), ROW);
    let controls = row(choices.top(), ROW);
    let strip = row(controls.top(), STRIP).shrink2(vec2(8.0, 2.0));
    let monitor = Rect::from_min_max(area.min, pos2(area.right(), strip.top()));

    paint_monitor(ui, &trimmer.editor, main.active_proxies(), monitor, now, trimmer.renderer.as_mut());
    drag_picture(ui, trimmer, monitor);
    show_strip(ui, trimmer, strip, now);
    let line = |rect: Rect| {
        UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 3.0))).layout(egui::Layout::left_to_right(Align::Center))
    };
    ui.scope_builder(line(controls), |ui| show_controls(ui, trimmer, main, now));
    ui.scope_builder(line(choices), |ui| show_choices(ui, trimmer, main, now));
    if trimmer.active {
        let stroke = Stroke::new(1.0, theme::ACCENT);
        ui.painter().rect_stroke(area.shrink(0.5), 0.0, stroke, egui::StrokeKind::Inside);
    }
}

/// The picture is what is dragged to the timeline.
fn drag_picture(ui: &Ui, trimmer: &Trimmer, monitor: Rect) {
    let response = ui.interact(monitor, ui.scope_id().with("trimmer_picture"), Sense::click_and_drag());
    if response.drag_started_by(PointerButton::Primary) {
        if let Some(part) = trimmer.part() {
            egui::DragAndDrop::set_payload(ui.ctx(), part);
        }
    }
    response.on_hover_text("Glissez l'image vers la timeline pour y placer la sélection");
}

/// The media from end to end, or the part of it the user zoomed on: its
/// waveform, the in and out points and the cursor.
fn show_strip(ui: &mut Ui, trimmer: &mut Trimmer, rect: Rect, now: Instant) {
    // Too narrow, there is no place for the lines of the in and out points.
    if rect.width() < 4.0 || rect.height() <= 0.0 {
        return;
    }
    let duration = trimmer.editor.project.duration();
    let whole = f64::from(rect.width()) / duration.as_secs_f64().max(1e-3);
    let response = ui.interact(rect, ui.scope_id().with("trimmer_strip"), Sense::click_and_drag());
    let view = &mut trimmer.editor.view;
    if std::mem::take(&mut trimmer.fit_view) || view.pixels_per_second < whole {
        (view.pixels_per_second, view.scroll) = (whole, 0.0);
    }
    if let Some(pos) = response.hover_pos() {
        let scroll = ui.input(|input| input.smooth_scroll_delta);
        if scroll.x != 0.0 {
            view.scroll_by_pixels(-scroll.x);
        } else if scroll.y != 0.0 {
            let x = f64::from(pos.x - rect.left());
            let anchor = view.scroll + x / view.pixels_per_second;
            let zoomed = view.pixels_per_second * f64::from((scroll.y * ZOOM_SPEED).exp());
            view.pixels_per_second = zoomed.clamp(whole, MAX_PIXELS_PER_SECOND.max(whole));
            view.scroll = anchor - x / view.pixels_per_second;
        }
    }
    if trimmer.editor.is_playing() && trimmer.grab.is_none() {
        let playhead = trimmer.editor.playhead(now);
        trimmer.editor.view.follow(playhead, rect.width());
    }
    let view = &mut trimmer.editor.view;
    let hidden = duration.as_secs_f64() - f64::from(rect.width()) / view.pixels_per_second;
    view.scroll = view.scroll.clamp(0.0, hidden.max(0.0));
    let view = *view;
    let x_of = |time: Time| rect.left() + view.time_to_x(time);
    let time_at = |x: f32| view.x_to_time(x - rect.left()).min(duration);

    let near = |x: f32| {
        let (start, end) = trimmer.editor.time_selection?;
        let distance = |time| (x_of(time) - x).abs();
        let (closest, mark) =
            if distance(start) <= distance(end) { (distance(start), Grab::In) } else { (distance(end), Grab::Out) };
        (closest <= GRAB).then_some(mark)
    };
    if response.hover_pos().is_some_and(|pos| near(pos.x).is_some()) || trimmer.grab.is_some_and(|g| g != Grab::Cursor)
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if response.drag_started_by(PointerButton::Primary) {
        let origin = ui.input(|input| input.pointer.press_origin());
        trimmer.grab = Some(origin.and_then(|pos| near(pos.x)).unwrap_or(Grab::Cursor));
    }
    if let Some(pos) = response.interact_pointer_pos() {
        match trimmer.grab {
            Some(Grab::Cursor) => trimmer.editor.seek(now, trimmer.editor.quantize(time_at(pos.x))),
            Some(mark) => {
                trimmer.drag_mark(mark, time_at(pos.x));
                // Show the picture at the point being moved.
                if let Some((start, end)) = trimmer.editor.time_selection {
                    trimmer.editor.pause(now);
                    trimmer.editor.cursor = if mark == Grab::In { start } else { end };
                }
            }
            None if response.clicked() => trimmer.editor.seek(now, trimmer.editor.quantize(time_at(pos.x))),
            None => {}
        }
    }
    if response.drag_stopped() {
        trimmer.grab = None;
    }

    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 2.0, theme::LANE);
    let editor = &trimmer.editor;
    let sound = editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio && !track.events.is_empty());
    if let Some(event) = sound.map(|track| &track.events[0]) {
        if let Some(peaks) = editor.peaks_for(event) {
            let peaks = peaks.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            let half = rect.height() / 2.0 - 3.0;
            let centre = rect.center().y;
            for column in 0..rect.width() as usize {
                let x = rect.left() + column as f32;
                if let Some((min, max)) = waveform_column(&peaks, event, time_at(x), time_at(x + 1.0)) {
                    let (top, bottom) = (centre - max * half, centre - min * half);
                    painter.vline(x + 0.5, top..=bottom.max(top + 1.0), Stroke::new(1.0, theme::AUDIO_EVENT));
                }
            }
        }
    }
    if let Some((start, end)) = editor.time_selection {
        let (left, right) = (x_of(start), x_of(end));
        let outside = Color32::from_black_alpha(150);
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(left, rect.bottom())), 0.0, outside);
        painter.rect_filled(Rect::from_min_max(pos2(right, rect.top()), rect.max), 0.0, outside);
        for (x, inwards) in [(left, 6.0), (right, -6.0)] {
            // The points at both ends of the media stay visible.
            let x = x.clamp(rect.left() + 1.0, rect.right() - 1.0);
            painter.vline(x, rect.y_range(), Stroke::new(2.0, theme::LOOP));
            painter.hline(egui::Rangef::new(x, x + inwards).as_positive(), rect.top() + 1.0, (2.0, theme::LOOP));
            painter.hline(egui::Rangef::new(x, x + inwards).as_positive(), rect.bottom() - 1.0, (2.0, theme::LOOP));
        }
    }
    let color = if editor.is_playing() { theme::PLAYHEAD } else { theme::CURSOR };
    painter.vline(x_of(editor.playhead(now)), rect.y_range(), Stroke::new(1.0, color));
}

/// Playback, in and out points, and the timecode.
fn show_controls(ui: &mut Ui, trimmer: &mut Trimmer, main: &Editor, now: Instant) {
    let size = icons::transport_size();
    let hint = |text: &str, action: Action| main.keymap.hint(text, action);
    let mut picked = None;
    let (icon, text) = if trimmer.editor.is_playing() { (Icon::Pause, "Pause") } else { (Icon::Play, "Lecture") };
    for (icon, text, action) in [
        (Icon::ToStart, "Aller au début", Action::GoToStart),
        (icon, text, Action::PlayStay),
        (Icon::ToEnd, "Aller à la fin", Action::GoToEnd),
    ] {
        if icon_button(ui, icon, size).on_hover_text(hint(text, action)).clicked() {
            picked = Some(action);
        }
    }
    let loop_hint = hint("Lecture en boucle entre l'entrée et la sortie", Action::ToggleLoop);
    if icon_toggle(ui, Icon::Loop, size, trimmer.editor.loop_playback).on_hover_text(loop_hint).clicked() {
        picked = Some(Action::ToggleLoop);
    }
    ui.separator();
    if ui.button("Entrée").on_hover_text(hint("Commencer la sélection au curseur", Action::MarkIn)).clicked() {
        picked = Some(Action::MarkIn);
    }
    if ui.button("Sortie").on_hover_text(hint("Finir la sélection au curseur", Action::MarkOut)).clicked() {
        picked = Some(Action::MarkOut);
    }
    if let Some(action) = picked {
        shortcuts::run(&mut trimmer.editor, action, now);
    }
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        let timecode = trimmer.editor.playhead(now).to_timecode(trimmer.editor.project.settings.frame_rate);
        ui.label(RichText::new(timecode).monospace().size(15.0).color(Color32::WHITE));
    });
}

/// What to place on the timeline.
fn show_choices(ui: &mut Ui, trimmer: &mut Trimmer, main: &mut Editor, now: Instant) {
    let has = |kind| trimmer.editor.project.tracks.iter().any(|track| track.kind == kind && !track.events.is_empty());
    let (picture, sound) = (has(TrackKind::Video), has(TrackKind::Audio));
    // A media with only one of them has nothing to choose.
    if picture && sound {
        ui.checkbox(&mut trimmer.picture, "Image");
        ui.checkbox(&mut trimmer.sound, "Son");
    } else {
        (trimmer.picture, trimmer.sound) = (true, true);
    }
    let insert = egui::Button::new(RichText::new("Insérer au curseur").strong());
    let hint = main.keymap.hint("Placer la sélection au curseur de la timeline", Action::InsertFromTrimmer);
    if ui.add_enabled(trimmer.picture || trimmer.sound, insert).on_hover_text(hint).clicked() {
        trimmer.insert(main, now);
    }
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        if let Some((start, end)) = trimmer.editor.time_selection {
            let length = (end - start).to_timecode(trimmer.editor.project.settings.frame_rate);
            ui.label(RichText::new(length).monospace()).on_hover_text("Durée de la sélection");
        }
        if let Some(name) = trimmer.path().and_then(|path| path.file_name()) {
            let text = RichText::new(name.to_string_lossy()).color(theme::TEXT_DIM).small();
            ui.add(egui::Label::new(text).truncate());
        }
    });
}
