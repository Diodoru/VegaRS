//! Preview monitor with transport controls and timecode.
//!
//! Until the GPU compositor exists (phase 4) the monitor shows a flat-colour
//! composite of the placeholder clips. It is computed the way the real one
//! will be: bottom track first, each track weighted by its events' fades,
//! crossfades and levels.

use std::time::Instant;

use egui::{pos2, vec2, Align, Align2, Color32, FontId, Rect, RichText, Ui, UiBuilder};
use vegars_core::{event_gain_at, Project, Time, TrackKind};

use crate::editor::{active_tracks, Editor};
use crate::icons::{self, icon_button, Icon};
use crate::placeholder;
use crate::theme;
use crate::transport::Direction;

const CONTROLS_HEIGHT: f32 = 38.0;

/// What the placeholder monitor shows at one instant.
#[derive(Clone, Debug, PartialEq)]
pub struct Composite {
    /// Linear RGB in 0..=1.
    pub color: [f32; 3],
    /// Names of the contributing events, top track first.
    pub names: Vec<String>,
}

/// Composite the video tracks at `time`, from the bottom track up.
pub fn composite(project: &Project, time: Time) -> Composite {
    let mut color = [0.0_f32; 3];
    let mut names = Vec::new();
    let tracks: Vec<_> = active_tracks(project, TrackKind::Video).collect();
    for track in tracks.into_iter().rev() {
        // Events of one track add up (a crossfade is a weighted sum)...
        let (mut layer, mut alpha) = ([0.0_f32; 3], 0.0_f32);
        for event in track.events_at(time) {
            let gain = event_gain_at(track, event.id, time).unwrap_or(0.0) * event.level_at(time);
            if gain <= 0.0 {
                continue;
            }
            let picture = placeholder::picture_color(placeholder::content_seed(event));
            for (channel, value) in layer.iter_mut().zip([picture.r(), picture.g(), picture.b()]) {
                *channel += f32::from(value) / 255.0 * gain;
            }
            alpha += gain;
            names.insert(0, event.name.clone());
        }
        // ...and the track is then laid over the tracks below it.
        let coverage = alpha.min(1.0) * track.level.clamp(0.0, 1.0);
        if alpha > 0.0 {
            for (below, layer) in color.iter_mut().zip(layer) {
                *below = *below * (1.0 - coverage) + (layer / alpha.max(1.0)) * track.level.clamp(0.0, 1.0);
            }
        }
    }
    Composite { color: color.map(|channel| channel.clamp(0.0, 1.0)), names }
}

pub fn show(ui: &mut Ui, editor: &mut Editor, now: Instant) {
    let available = ui.available_rect_before_wrap();
    ui.allocate_rect(available, egui::Sense::hover());
    let controls = Rect::from_min_max(
        pos2(available.left(), (available.bottom() - CONTROLS_HEIGHT).max(available.top())),
        available.max,
    );
    let monitor_area = Rect::from_min_max(available.min, pos2(available.right(), controls.top()));

    paint_monitor(ui, editor, monitor_area, now);
    ui.scope_builder(
        UiBuilder::new().max_rect(controls.shrink2(vec2(8.0, 4.0))).layout(egui::Layout::left_to_right(Align::Center)),
        |ui| transport_controls(ui, editor, now),
    );
}

fn paint_monitor(ui: &Ui, editor: &Editor, area: Rect, now: Instant) {
    let painter = ui.painter().with_clip_rect(area);
    painter.rect_filled(area, 0.0, theme::TIMELINE_BG);

    let settings = editor.project.settings;
    let aspect = settings.width as f32 / settings.height.max(1) as f32;
    let padded = area.shrink(8.0);
    if !padded.is_positive() {
        return;
    }
    let size = if padded.width() / padded.height() > aspect {
        vec2(padded.height() * aspect, padded.height())
    } else {
        vec2(padded.width(), padded.width() / aspect)
    };
    let frame = Rect::from_center_size(padded.center(), size);

    let composite = composite(&editor.project, editor.playhead(now));
    let [r, g, b] = composite.color.map(|channel| (channel * 255.0).round() as u8);
    painter.rect_filled(frame, 0.0, Color32::from_rgb(r, g, b));
    painter.rect_stroke(frame, 0.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Outside);

    let text = if composite.names.is_empty() { "—".to_owned() } else { composite.names.join("  +  ") };
    painter.text(frame.center(), Align2::CENTER_CENTER, text, FontId::proportional(16.0), Color32::WHITE);
    painter.text(
        frame.left_bottom() + vec2(6.0, -6.0),
        Align2::LEFT_BOTTOM,
        format!("Aperçu factice · {}×{} · {:.2} i/s", settings.width, settings.height, settings.frame_rate.as_f64()),
        FontId::proportional(10.0),
        Color32::from_white_alpha(170),
    );
}

fn transport_controls(ui: &mut Ui, editor: &mut Editor, now: Instant) {
    let size = icons::transport_size();
    if icon_button(ui, Icon::ToStart, size).on_hover_text("Aller au début, Début").clicked() {
        editor.seek(now, Time::ZERO);
    }
    if icon_button(ui, Icon::Rewind, size).on_hover_text("Lecture arrière, J").clicked() {
        editor.shuttle(now, Direction::Reverse);
    }
    let (icon, hint) =
        if editor.is_playing() { (Icon::Pause, "Pause, Entrée ou K") } else { (Icon::Play, "Lecture, Entrée") };
    if icon_button(ui, icon, size).on_hover_text(hint).clicked() {
        editor.toggle_play_stay(now);
    }
    let stop = ui.add_enabled_ui(editor.is_playing(), |ui| icon_button(ui, Icon::Stop, size)).inner;
    if stop.on_hover_text("Arrêt et retour au curseur, Espace").clicked() {
        editor.toggle_play_return(now);
    }
    if icon_button(ui, Icon::FastForward, size).on_hover_text("Lecture avant, L").clicked() {
        editor.shuttle(now, Direction::Forward);
    }
    if icon_button(ui, Icon::ToEnd, size).on_hover_text("Aller à la fin, Fin").clicked() {
        let end = editor.project.duration();
        editor.seek(now, end);
    }

    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        let timecode = editor.playhead(now).to_timecode(editor.project.settings.frame_rate);
        ui.label(RichText::new(timecode).monospace().size(20.0).color(Color32::WHITE));
        let rate = editor.playback_rate();
        if rate != 0.0 && rate != 1.0 {
            ui.label(RichText::new(format!("{rate:+.0}x")).monospace().color(theme::PLAYHEAD));
        }
    });
}

#[cfg(test)]
mod tests {
    use vegars_core::EventSpec;

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn add(project: &mut Project, track_index: usize, name: &str, start: f64, length: f64) {
        let track = project.tracks[track_index].id;
        let spec = EventSpec {
            name: name.into(),
            media: None,
            start: secs(start),
            length: secs(length),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap();
    }

    fn picture(name: &str) -> [f32; 3] {
        let mut project = Project::new("probe");
        project.add_track(TrackKind::Video, "V");
        add(&mut project, 0, name, 0.0, 1.0);
        composite(&project, Time::ZERO).color
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    #[test]
    fn nothing_under_the_cursor_is_black() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "V");
        add(&mut project, 0, "a", 5.0, 5.0);
        assert_eq!(composite(&project, secs(1.0)), Composite { color: [0.0; 3], names: vec![] });
    }

    #[test]
    fn a_crossfade_blends_both_events() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "V");
        add(&mut project, 0, "a", 0.0, 10.0);
        add(&mut project, 0, "b", 8.0, 10.0);
        let (a, b) = (picture("a"), picture("b"));

        assert!(close(composite(&project, secs(4.0)).color, a));
        assert!(close(composite(&project, secs(12.0)).color, b));
        let middle = composite(&project, secs(9.0));
        let expected = [0, 1, 2].map(|i| (a[i] + b[i]) / 2.0);
        assert!(close(middle.color, expected));
        assert_eq!(middle.names.len(), 2);
    }

    #[test]
    fn upper_tracks_cover_lower_ones_according_to_their_level() {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "V1");
        project.add_track(TrackKind::Video, "V2");
        add(&mut project, 0, "top", 0.0, 10.0);
        add(&mut project, 1, "bottom", 0.0, 10.0);
        let (top, bottom) = (picture("top"), picture("bottom"));

        assert!(close(composite(&project, secs(1.0)).color, top));

        let upper = project.tracks[0].id;
        project.track_mut(upper).unwrap().level = 0.25;
        let expected = [0, 1, 2].map(|i| top[i] * 0.25 + bottom[i] * 0.75);
        assert!(close(composite(&project, secs(1.0)).color, expected));

        project.track_mut(upper).unwrap().mute = true;
        assert!(close(composite(&project, secs(1.0)).color, bottom));
    }
}
