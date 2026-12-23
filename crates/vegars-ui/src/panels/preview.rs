//! Preview monitor with transport controls and timecode.
//!
//! The picture is composited on the GPU by [`PreviewRenderer`] and drawn
//! straight from its texture.

use std::time::Instant;

use egui::{pos2, vec2, Align, Align2, Color32, FontId, Rect, RichText, Ui, UiBuilder};
use vegars_core::Time;
use vegars_media::ProxyLibrary;

use crate::editor::Editor;
use crate::icons::{self, icon_button, icon_toggle, Icon};
use crate::panels::overlay;
use crate::preview_gpu::PreviewRenderer;
use crate::shortcuts::Action;
use crate::snapshot;
use crate::theme;
use crate::thumbs::fit_rect;
use crate::transport::Direction;

const CONTROLS_HEIGHT: f32 = 38.0;

pub fn show(ui: &mut Ui, editor: &mut Editor, now: Instant, renderer: Option<&mut PreviewRenderer>) {
    let available = ui.available_rect_before_wrap();
    ui.allocate_rect(available, egui::Sense::hover());
    let controls = Rect::from_min_max(
        pos2(available.left(), (available.bottom() - CONTROLS_HEIGHT).max(available.top())),
        available.max,
    );
    let monitor_area = Rect::from_min_max(available.min, pos2(available.right(), controls.top()));

    let mut renderer = renderer;
    let frame = paint_monitor(ui, editor, editor.active_proxies(), monitor_area, now, renderer.as_deref_mut());
    if let Some(frame) = frame.filter(|_| editor.peek.is_none()) {
        overlay::show(ui, editor, frame, now, renderer.as_deref());
    }
    ui.scope_builder(
        UiBuilder::new().max_rect(controls.shrink2(vec2(8.0, 4.0))).layout(egui::Layout::left_to_right(Align::Center)),
        |ui| transport_controls(ui, editor, now, renderer.as_deref()),
    );
}

/// The picture of the project of `editor` at its playhead. Videos are read
/// from their proxy when `proxies` has it. While an edge is dragged, it is the
/// picture that edge falls on. Returns where the picture is.
pub fn paint_monitor(
    ui: &Ui,
    editor: &Editor,
    proxies: Option<&ProxyLibrary>,
    area: Rect,
    now: Instant,
    renderer: Option<&mut PreviewRenderer>,
) -> Option<Rect> {
    let painter = ui.painter().with_clip_rect(area);
    painter.rect_filled(area, 0.0, theme::TIMELINE_BG);
    let settings = editor.project.settings;
    let padded = area.shrink(8.0);
    if !padded.is_positive() {
        return None;
    }
    let frame = fit_rect(padded, settings.width as f32 / settings.height.max(1) as f32);
    painter.rect_filled(frame, 0.0, Color32::BLACK);

    let scale = ui.ctx().pixels_per_point();
    let pixels = (frame.width() * scale, frame.height() * scale);
    let reverse = editor.playback_rate() < 0.0;
    let mut decoders = Vec::new();
    let texture = renderer.and_then(|renderer| {
        renderer.without_effects = editor.without_effects;
        let playhead = editor.playhead(now);
        let (project, time) =
            editor.peek.as_ref().map_or((&editor.project, playhead), |peek| (&peek.project, peek.time));
        let texture = renderer.render(project, proxies, time, reverse, pixels);
        decoders = renderer.decoders(project);
        texture
    });
    match texture {
        Some(texture) => {
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(texture, frame, whole, Color32::WHITE);
        }
        None => {
            let message = "Rendu GPU indisponible";
            painter.text(frame.center(), Align2::CENTER_CENTER, message, FontId::proportional(13.0), theme::TEXT_DIM);
        }
    }
    painter.rect_stroke(frame, 0.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Outside);
    painter.text(
        pos2(area.left() + 6.0, area.bottom() - 4.0),
        Align2::LEFT_BOTTOM,
        format!(
            "{}×{} · {:.2} i/s{}{}",
            settings.width,
            settings.height,
            settings.frame_rate.as_f64(),
            if decoders.is_empty() { String::new() } else { format!(" · décodage GPU ({})", decoders.join(", ")) },
            editor.proxy_summary().map(|summary| format!(" · {summary}")).unwrap_or_default(),
        ),
        FontId::proportional(10.0),
        theme::TEXT_DIM,
    );
    Some(frame)
}

fn transport_controls(ui: &mut Ui, editor: &mut Editor, now: Instant, renderer: Option<&PreviewRenderer>) {
    let size = icons::transport_size();
    let keymap = editor.keymap.clone();
    let hint = |text: &str, action: Action| keymap.hint(text, action);
    if icon_button(ui, Icon::ToStart, size).on_hover_text(hint("Aller au début", Action::GoToStart)).clicked() {
        editor.seek(now, Time::ZERO);
    }
    if icon_button(ui, Icon::Rewind, size).on_hover_text(hint("Lecture arrière", Action::ShuttleReverse)).clicked() {
        editor.shuttle(now, Direction::Reverse);
    }
    let (icon, text) = if editor.is_playing() { (Icon::Pause, "Pause") } else { (Icon::Play, "Lecture") };
    if icon_button(ui, icon, size).on_hover_text(hint(text, Action::PlayStay)).clicked() {
        editor.toggle_play_stay(now);
    }
    let stop = ui.add_enabled_ui(editor.is_playing(), |ui| icon_button(ui, Icon::Stop, size)).inner;
    if stop.on_hover_text(hint("Arrêt et retour au curseur", Action::PlayReturn)).clicked() {
        editor.toggle_play_return(now);
    }
    if icon_button(ui, Icon::FastForward, size).on_hover_text(hint("Lecture avant", Action::ShuttleForward)).clicked() {
        editor.shuttle(now, Direction::Forward);
    }
    if icon_button(ui, Icon::ToEnd, size).on_hover_text(hint("Aller à la fin", Action::GoToEnd)).clicked() {
        let end = editor.project.duration();
        editor.seek(now, end);
    }

    ui.separator();
    let loop_hint = hint("Lecture en boucle sur la sélection temporelle", Action::ToggleLoop);
    if icon_toggle(ui, Icon::Loop, size, editor.loop_playback).on_hover_text(loop_hint).clicked() {
        editor.toggle_loop();
    }
    let proxy_hint = "Lire des copies légères des vidéos lourdes, créées en arrière-plan.\n\
                      Le rendu utilise toujours les originaux.";
    let toggle = egui::Button::new("Proxy").selected(editor.use_proxies);
    if ui.add_enabled(editor.proxies.is_some(), toggle).on_hover_text(proxy_hint).clicked() {
        editor.toggle_proxies();
    }
    let compare_hint = "Maintenir pour voir l'image sans étalonnage, LUT, flou ni événements de réglage";
    let held = ui.add(egui::Button::new("Avant").selected(editor.without_effects)).on_hover_text(compare_hint);
    let held = held.is_pointer_button_down_on();
    if held != editor.without_effects {
        editor.without_effects = held;
        // The picture was drawn before the button.
        ui.ctx().request_repaint();
    }
    snapshot::button(ui, editor, size, now, renderer);

    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        let timecode = editor.playhead(now).to_timecode(editor.project.settings.frame_rate);
        ui.label(RichText::new(timecode).monospace().size(20.0).color(Color32::WHITE));
        let rate = editor.playback_rate();
        if rate != 0.0 && rate != 1.0 {
            ui.label(RichText::new(format!("{rate:+.0}x")).monospace().color(theme::PLAYHEAD));
        }
    });
}
