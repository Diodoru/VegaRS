//! Dark palette inspired by Vegas Pro 16.

use egui::Color32;

/// Timeline background.
pub const TIMELINE_BG: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1E);
/// Panels and track headers.
pub const PANEL: Color32 = Color32::from_rgb(0x2D, 0x2D, 0x2D);
/// Borders and separators.
pub const BORDER: Color32 = Color32::from_rgb(0x3C, 0x3C, 0x3C);
/// Selection accent (steel blue).
pub const ACCENT: Color32 = Color32::from_rgb(0x4A, 0x90, 0xE2);
pub const TEXT: Color32 = Color32::from_rgb(0xD6, 0xD6, 0xD6);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x8C, 0x8C, 0x8C);
/// Alternate track lane, slightly lighter than the timeline background.
pub const LANE: Color32 = Color32::from_rgb(0x24, 0x24, 0x24);
pub const RULER: Color32 = Color32::from_rgb(0x27, 0x27, 0x27);
/// Soft blue of video events.
pub const VIDEO_EVENT: Color32 = Color32::from_rgb(0x4B, 0x74, 0xA6);
/// Soft green of audio events.
pub const AUDIO_EVENT: Color32 = Color32::from_rgb(0x4C, 0x8E, 0x69);
pub const CURSOR: Color32 = Color32::from_rgb(0xF2, 0xF2, 0xF2);
pub const PLAYHEAD: Color32 = Color32::from_rgb(0xFF, 0xD2, 0x4A);
pub const MARKER: Color32 = Color32::from_rgb(0xE8, 0x8A, 0x2E);
pub const REGION: Color32 = Color32::from_rgb(0x3F, 0xB5, 0x78);
/// Loop bar in the ruler while loop playback is on.
pub const LOOP: Color32 = Color32::from_rgb(0x45, 0xD0, 0x8C);
/// Adjustment events.
pub const ADJUSTMENT: Color32 = Color32::from_rgb(0x8E, 0x6B, 0xC2);
/// Level envelope line and keyframes.
pub const ENVELOPE: Color32 = Color32::from_rgb(0x8F, 0xD3, 0xFF);
/// Velocity envelope of the video events.
pub const VELOCITY: Color32 = Color32::from_rgb(0x7C, 0xE3, 0x8B);
/// Envelopes of whole tracks: volume or opacity, and pan.
pub const TRACK_ENVELOPE: Color32 = Color32::from_rgb(0xFF, 0x9F, 0x5A);
pub const PAN_ENVELOPE: Color32 = Color32::from_rgb(0xD7, 0x8C, 0xFF);
pub const SNAP: Color32 = Color32::from_rgb(0xFF, 0xE0, 0x66);
pub const METER_LOW: Color32 = Color32::from_rgb(0x3F, 0xC4, 0x6B);
pub const METER_MID: Color32 = Color32::from_rgb(0xE6, 0xC9, 0x3A);
pub const METER_HIGH: Color32 = Color32::from_rgb(0xE5, 0x4B, 0x3C);

/// Install the palette on an egui context.
pub fn apply(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = TIMELINE_BG;
    visuals.faint_bg_color = LANE;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke.color = Color32::WHITE;
    visuals.hyperlink_color = ACCENT;
    visuals.window_stroke.color = BORDER;
    visuals.widgets.noninteractive.bg_stroke.color = BORDER;
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.inactive.bg_fill = BORDER;
    visuals.widgets.inactive.weak_bg_fill = BORDER;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x4A, 0x4A, 0x4A);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x4A, 0x4A, 0x4A);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.weak_bg_fill = ACCENT;
    // Whatever the mode of Windows, which is only known with the first frame.
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(visuals);
    // Dragging something takes the keyboard away from a text, as a click does:
    // the shortcuts that follow would be typed in it.
    ctx.options_mut(|options| options.input_options.surrender_focus_on = egui::SurrenderFocusOn::Presses);
}

/// `color` scaled towards black (`factor` < 1) or white (`factor` > 1).
pub fn shade(color: Color32, factor: f32) -> Color32 {
    let scale = |channel: u8| {
        let value = f32::from(channel);
        let shaded = if factor <= 1.0 { value * factor } else { value + (255.0 - value) * (factor - 1.0) };
        shaded.round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(scale(color.r()), scale(color.g()), scale(color.b()))
}

/// Linear blend from `a` to `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_is_dark_whatever_the_mode_of_windows() {
        for system_theme in [egui::Theme::Dark, egui::Theme::Light].map(Some) {
            let ctx = egui::Context::default();
            apply(&ctx);
            let output = ctx.run_ui(egui::RawInput { system_theme, ..Default::default() }, |ui| {
                assert_eq!((ui.visuals().panel_fill, ui.visuals().text_color()), (PANEL, TEXT), "{system_theme:?}");
            });
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn a_drag_takes_the_keyboard_away_from_a_text() {
        use egui::{pos2, Event, PointerButton, Rect};
        let ctx = egui::Context::default();
        apply(&ctx);
        let mut text = String::new();
        let mut frame = |events| {
            let screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0)));
            let output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                ui.text_edit_singleline(&mut text);
            });
            output.drop_without_applying_deltas();
            ctx.egui_wants_keyboard_input()
        };
        let button = |pos, pressed| {
            let (button, modifiers) = (PointerButton::Primary, egui::Modifiers::NONE);
            vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }]
        };
        frame(vec![]);
        // The second click is in the text that already has the keyboard.
        for _ in 0..2 {
            frame(button(pos2(50.0, 20.0), true));
            assert!(frame(button(pos2(50.0, 20.0), false)));
        }
        frame(button(pos2(100.0, 200.0), true));
        frame(vec![Event::PointerMoved(pos2(200.0, 200.0))]);
        assert!(!frame(button(pos2(300.0, 200.0), false)));
    }

    #[test]
    fn shade_darkens_and_lightens() {
        let grey = Color32::from_rgb(100, 100, 100);
        assert_eq!(shade(grey, 0.5), Color32::from_rgb(50, 50, 50));
        assert_eq!(shade(grey, 1.0), grey);
        assert_eq!(shade(grey, 2.0), Color32::WHITE);
    }

    #[test]
    fn mix_interpolates() {
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 0.0), Color32::BLACK);
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 1.0), Color32::WHITE);
        assert_eq!(mix(Color32::BLACK, Color32::from_rgb(200, 100, 0), 0.5), Color32::from_rgb(100, 50, 0));
    }
}
