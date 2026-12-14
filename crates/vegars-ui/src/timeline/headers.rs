//! Track headers: colour, name, mute/solo, level slider, and the buttons to
//! add and remove tracks.

use egui::{pos2, Align, Button, Color32, Rect, RichText, Slider, Stroke, Ui, UiBuilder};
use vegars_core::{Edit, Track, TrackId, TrackKind};

use super::layout::Layout;
use crate::editor::Editor;
use crate::icons::{icon_button, Icon};
use crate::theme;

const COLOR_STRIP: f32 = 6.0;

/// A level slider being dragged: the track and its level before the drag.
/// The level changes live while dragging and becomes one undo step on release.
#[derive(Default)]
pub struct LevelDrag(Option<(TrackId, f32)>);

/// Buttons adding tracks, in the corner above the headers.
pub fn show_corner(ui: &mut Ui, editor: &mut Editor, layout: &Layout) {
    ui.painter().rect_filled(layout.corner, 0.0, theme::PANEL);
    let inner = layout.corner.shrink2(egui::vec2(6.0, 4.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
        ui.label(RichText::new("Pistes").color(theme::TEXT_DIM).small());
        if ui.small_button("+ Vidéo").on_hover_text("Ajouter une piste vidéo").clicked() {
            editor.add_track(TrackKind::Video);
        }
        if ui.small_button("+ Audio").on_hover_text("Ajouter une piste audio").clicked() {
            editor.add_track(TrackKind::Audio);
        }
    });
}

pub fn show(ui: &mut Ui, editor: &mut Editor, layout: &Layout, level_drag: &mut LevelDrag) {
    ui.painter().rect_filled(layout.headers, 0.0, theme::TIMELINE_BG);
    // Cheap: tracks are reference-counted. Lets the loop mutate the editor.
    let tracks = editor.project.tracks.clone();
    for (index, track) in tracks.iter().enumerate() {
        let rect = layout.header(&editor.view, index);
        let visible = rect.intersect(layout.headers);
        if !visible.is_positive() {
            continue;
        }
        let painter = ui.painter().with_clip_rect(visible);
        painter.rect_filled(rect, 0.0, theme::PANEL);
        let strip = Rect::from_min_max(rect.min, pos2(rect.left() + COLOR_STRIP, rect.bottom()));
        let [r, g, b] = track.color;
        painter.rect_filled(strip, 0.0, Color32::from_rgb(r, g, b));
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);

        let inner = Rect::from_min_max(
            pos2(strip.right() + 6.0, rect.top() + 4.0),
            pos2(rect.right() - 6.0, rect.bottom() - 4.0),
        );
        let builder = UiBuilder::new().id_salt(("track_header", track.id.0)).max_rect(inner);
        ui.scope_builder(builder, |ui| {
            ui.set_clip_rect(visible.intersect(inner));
            header_contents(ui, editor, track, index, level_drag);
        });
    }
    resize_grips(ui, editor, layout);
}

/// Dragging the bottom edge of a header changes the height of its track.
/// Like scrolling and zooming, this is a view setting and not an undoable edit.
fn resize_grips(ui: &mut Ui, editor: &mut Editor, layout: &Layout) {
    for index in 0..editor.project.tracks.len().min(layout.track_count()) {
        let grip = layout.resize_grip(&editor.view, index).intersect(layout.headers);
        if !grip.is_positive() {
            continue;
        }
        let id = editor.project.tracks[index].id;
        let response = ui.interact(grip, ui.scope_id().with(("track_resize", id.0)), egui::Sense::drag());
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            ui.painter().rect_filled(grip, 0.0, theme::ACCENT.gamma_multiply(0.6));
        }
        if response.dragged() {
            if let Ok(track) = editor.project.track_mut(id) {
                track.set_height(track.height + response.drag_delta().y);
            }
        }
    }
}

fn header_contents(ui: &mut Ui, editor: &mut Editor, track: &Track, index: usize, level_drag: &mut LevelDrag) {
    ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{}", index + 1)).color(theme::TEXT_DIM).monospace());
        ui.label(RichText::new(&track.name).strong());
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, Icon::Close, egui::vec2(18.0, 16.0)).on_hover_text("Supprimer la piste").clicked() {
                editor.remove_track(track.id);
            }
        });
    });

    ui.horizontal(|ui| {
        let mute = Button::new(RichText::new("M").strong()).small().selected(track.mute);
        if ui.add(mute).on_hover_text("Muet").clicked() {
            editor.apply(Edit::SetTrackMute { track: track.id, mute: !track.mute });
        }
        let solo = Button::new(RichText::new("S").strong()).small().selected(track.solo);
        if ui.add(solo).on_hover_text("Solo").clicked() {
            editor.apply(Edit::SetTrackSolo { track: track.id, solo: !track.solo });
        }
        ui.label(RichText::new(level_text(track)).color(theme::TEXT_DIM).small());
    });

    let (range, hint) = match track.kind {
        TrackKind::Video => (0.0..=1.0, "Opacité de la piste"),
        TrackKind::Audio => (0.0..=2.0, "Volume de la piste"),
    };
    let mut level = track.level;
    ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(40.0);
    let response = ui.add(Slider::new(&mut level, range).show_value(false)).on_hover_text(hint);
    if response.drag_started() {
        level_drag.0 = Some((track.id, track.level));
    }
    if response.changed() {
        match level_drag.0 {
            // Live feedback during the drag, outside the undo history.
            Some((dragged, _)) if dragged == track.id => {
                if let Ok(track) = editor.project.track_mut(track.id) {
                    track.level = level;
                }
            }
            _ => {
                editor.apply(Edit::SetTrackLevel { track: track.id, level });
            }
        }
    }
    if response.drag_stopped() {
        if let Some((dragged, original)) = level_drag.0.take() {
            // Rewind the live changes, then record the whole drag as one edit.
            let released = editor.project.track(dragged).map(|track| track.level);
            if let (Some(released), Ok(track)) = (released, editor.project.track_mut(dragged)) {
                track.level = original;
                if (released - original).abs() > f32::EPSILON {
                    editor.apply(Edit::SetTrackLevel { track: dragged, level: released });
                }
            }
        }
    }
}

/// Level read-out: percentage for video opacity, decibels for audio volume.
pub fn level_text(track: &Track) -> String {
    match track.kind {
        TrackKind::Video => format!("{:.0} %", track.level * 100.0),
        TrackKind::Audio if track.level <= 0.0 => "-inf dB".to_owned(),
        TrackKind::Audio => format!("{:+.1} dB", 20.0 * track.level.log10()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_read_as_percent_or_decibels() {
        let mut video = Track::new(TrackId(1), TrackKind::Video, "V");
        video.level = 0.5;
        assert_eq!(level_text(&video), "50 %");

        let mut audio = Track::new(TrackId(2), TrackKind::Audio, "A");
        assert_eq!(level_text(&audio), "+0.0 dB");
        audio.level = 0.5;
        assert_eq!(level_text(&audio), "-6.0 dB");
        audio.level = 0.0;
        assert_eq!(level_text(&audio), "-inf dB");
    }
}
