//! Preview monitor with transport controls and timecode.
//!
//! Until the GPU compositor exists (phase 4) the monitor shows a flat-colour
//! composite of the placeholder clips. It is computed the way the real one
//! will be: bottom track first, each track weighted by its events' fades,
//! crossfades and levels.

use std::time::Instant;

use egui::{pos2, vec2, Align, Align2, Color32, FontId, Rect, RichText, Ui, UiBuilder};
use vegars_core::{event_gain_at, EventContent, Project, Time, TrackKind};

use crate::editor::{active_tracks, Editor};
use crate::icons::{self, icon_button, icon_toggle, Icon};
use crate::placeholder;
use crate::theme;
use crate::transport::Direction;

const CONTROLS_HEIGHT: f32 = 38.0;

/// A title to draw over the composite.
#[derive(Clone, Debug, PartialEq)]
pub struct TextOverlay {
    pub text: String,
    /// Text height as a fraction of the frame height.
    pub size: f32,
    pub color: [u8; 4],
    /// Centre of the text, from `[0, 0]` (top left) to `[1, 1]`.
    pub position: [f32; 2],
    pub opacity: f32,
}

/// What the placeholder monitor shows at one instant.
#[derive(Clone, Debug, PartialEq)]
pub struct Composite {
    /// Linear RGB in 0..=1.
    pub color: [f32; 3],
    /// Names of the contributing events, top track first.
    pub names: Vec<String>,
    /// Titles, bottom track first.
    pub texts: Vec<TextOverlay>,
}

/// Composite the video tracks at `time`, from the bottom track up.
///
/// Media and solid colour events are graded by their own effects. An
/// adjustment event grades everything composited below it. Titles are
/// returned separately to be drawn on top.
pub fn composite(project: &Project, time: Time) -> Composite {
    let mut color = [0.0_f32; 3];
    let mut names = Vec::new();
    let mut texts = Vec::new();
    let tracks: Vec<_> = active_tracks(project, TrackKind::Video).collect();
    for track in tracks.into_iter().rev() {
        let track_level = track.level.clamp(0.0, 1.0);
        // Events of one track add up (a crossfade is a weighted sum)...
        let (mut layer, mut alpha) = ([0.0_f32; 3], 0.0_f32);
        for event in track.events_at(time) {
            let mut gain = event_gain_at(track, event.id, time).unwrap_or(0.0) * event.level_at(time);
            if gain <= 0.0 {
                continue;
            }
            names.insert(0, event.name.clone());
            let picture = match &event.content {
                EventContent::Adjustment => {
                    let amount = (gain * track_level).min(1.0);
                    let graded = event.fx.grade(color);
                    for (below, graded) in color.iter_mut().zip(graded) {
                        *below += (graded - *below) * amount;
                    }
                    continue;
                }
                EventContent::Text { text, size, color, position } => {
                    let opacity = (gain * track_level).min(1.0);
                    texts.push(TextOverlay {
                        text: text.clone(),
                        size: *size,
                        color: *color,
                        position: *position,
                        opacity,
                    });
                    continue;
                }
                EventContent::SolidColor { color: [r, g, b, a] } => {
                    gain *= f32::from(*a) / 255.0;
                    [*r, *g, *b]
                }
                EventContent::Media => {
                    let picture = placeholder::picture_color(placeholder::content_seed(event));
                    [picture.r(), picture.g(), picture.b()]
                }
            };
            let graded = event.fx.grade(picture.map(|channel| f32::from(channel) / 255.0));
            for (channel, value) in layer.iter_mut().zip(graded) {
                *channel += value * gain;
            }
            alpha += gain;
        }
        // ...and the track is then laid over the tracks below it.
        let coverage = alpha.min(1.0) * track_level;
        if alpha > 0.0 {
            for (below, layer) in color.iter_mut().zip(layer) {
                *below = *below * (1.0 - coverage) + (layer / alpha.max(1.0)) * track_level;
            }
        }
    }
    Composite { color: color.map(|channel| channel.clamp(0.0, 1.0)), names, texts }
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

    let clipped = painter.with_clip_rect(frame);
    for title in &composite.texts {
        let [r, g, b, a] = title.color;
        let alpha = (f32::from(a) * title.opacity).round() as u8;
        clipped.text(
            frame.min + vec2(frame.width() * title.position[0], frame.height() * title.position[1]),
            Align2::CENTER_CENTER,
            &title.text,
            FontId::proportional((frame.height() * title.size).max(4.0)),
            Color32::from_rgba_unmultiplied(r, g, b, alpha),
        );
    }
    let text = if composite.names.is_empty() { "—".to_owned() } else { composite.names.join("  +  ") };
    painter.text(
        frame.center_top() + vec2(0.0, 6.0),
        Align2::CENTER_TOP,
        text,
        FontId::proportional(11.0),
        Color32::from_white_alpha(170),
    );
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

    ui.separator();
    let loop_hint = "Lecture en boucle sur la sélection temporelle, Q";
    if icon_toggle(ui, Icon::Loop, size, editor.loop_playback).on_hover_text(loop_hint).clicked() {
        editor.toggle_loop();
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
        assert_eq!(composite(&project, secs(1.0)), Composite { color: [0.0; 3], names: vec![], texts: vec![] });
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
    fn generated_media_and_adjustment_events_take_part_in_the_composite() {
        use vegars_core::{ops, VideoFx};
        let mut project = Project::new("test");
        let upper = project.add_track(TrackKind::Video, "V1");
        let lower = project.add_track(TrackKind::Video, "V2");
        let red = EventContent::SolidColor { color: [255, 0, 0, 255] };
        ops::insert_generated(&mut project, lower, "rouge", secs(0.0), secs(10.0), red).unwrap();
        assert!(close(composite(&project, secs(1.0)).color, [1.0, 0.0, 0.0]));

        // An adjustment event above desaturates what is below it, for its duration only.
        let adjustment =
            ops::insert_generated(&mut project, upper, "nb", secs(2.0), secs(4.0), EventContent::Adjustment).unwrap();
        ops::set_event_fx(&mut project, &[adjustment], VideoFx { saturation: 0.0, ..Default::default() }).unwrap();
        assert!(close(composite(&project, secs(3.0)).color, [0.2126; 3]));
        assert!(close(composite(&project, secs(8.0)).color, [1.0, 0.0, 0.0]));

        // A title does not change the picture: it is returned as an overlay.
        ops::insert_generated(&mut project, upper, "titre", secs(7.0), secs(2.0), EventContent::default_text())
            .unwrap();
        let with_title = composite(&project, secs(8.0));
        assert!(close(with_title.color, [1.0, 0.0, 0.0]));
        assert_eq!(with_title.texts.len(), 1);
        assert_eq!(with_title.texts[0].text, "Titre");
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
