//! Track headers: colour, name, mute/solo, level slider, resize grip and the
//! context menu to insert, duplicate, rename, recolour and delete tracks.

use egui::{pos2, Align, Button, Color32, Rect, RichText, Sense, Slider, Stroke, Ui, UiBuilder};
use vegars_core::{Edit, Track, TrackId, TrackKind};

use super::audio_fx;
use super::layout::Layout;
use super::pan;
use super::track_envelope;
use crate::editor::Editor;
use crate::icons::{icon_button, Icon};
use crate::theme;

const COLOR_STRIP: f32 = 6.0;

/// Colours offered by "Couleur de la piste".
pub const TRACK_COLORS: [[u8; 3]; 10] = [
    [0x5B, 0x8F, 0xC7],
    [0x5F, 0xA8, 0x7A],
    [0xC7, 0x5B, 0x5B],
    [0xD0, 0x8A, 0x3C],
    [0xC9, 0xB8, 0x45],
    [0x8E, 0x6B, 0xC2],
    [0xC2, 0x6B, 0xA6],
    [0x4F, 0xB0, 0xB5],
    [0x8A, 0x8A, 0x8A],
    [0x6E, 0x7F, 0x4A],
];

struct Rename {
    track: TrackId,
    text: String,
    focused: bool,
}

/// Interaction state of the headers that outlives a frame.
#[derive(Default)]
pub struct HeaderState {
    /// A level slider being dragged: the track and its level before the
    /// drag. The level changes live and becomes one undo step on release.
    level_drag: Option<(TrackId, f32)>,
    /// The track being dragged to another place of the list.
    moved: Option<TrackId>,
    /// Inline rename in progress.
    renaming: Option<Rename>,
    /// The track whose audio effects are shown.
    fx_track: Option<TrackId>,
}

impl HeaderState {
    fn start_rename(&mut self, track: &Track) {
        self.renaming = Some(Rename { track: track.id, text: track.name.clone(), focused: false });
    }
}

/// Buttons adding tracks, in the corner above the headers.
pub fn show_corner(ui: &mut Ui, editor: &mut Editor, layout: &Layout) {
    ui.painter().rect_filled(layout.corner, 0.0, theme::PANEL);
    let inner = layout.corner.shrink2(egui::vec2(6.0, 4.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
        ui.label(RichText::new("Pistes").color(theme::TEXT_DIM).small());
        if ui.small_button("+ Vidéo").on_hover_text("Ajouter une piste vidéo au-dessus des autres").clicked() {
            editor.add_track(TrackKind::Video);
        }
        if ui.small_button("+ Audio").on_hover_text("Ajouter une piste audio").clicked() {
            editor.add_track(TrackKind::Audio);
        }
    });
}

pub fn show(ui: &mut Ui, editor: &mut Editor, layout: &Layout, state: &mut HeaderState) {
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

        // Declared before the widgets so that they stay on top of it.
        let background =
            ui.interact(visible, ui.scope_id().with(("track_header_bg", track.id.0)), Sense::click_and_drag());
        if background.drag_started_by(egui::PointerButton::Primary) {
            state.moved = Some(track.id);
        }

        let inner = Rect::from_min_max(
            pos2(strip.right() + 6.0, rect.top() + 4.0),
            pos2(rect.right() - 6.0, rect.bottom() - 4.0),
        );
        let builder = UiBuilder::new().id_salt(("track_header", track.id.0)).max_rect(inner);
        ui.scope_builder(builder, |ui| {
            ui.set_clip_rect(visible.intersect(inner));
            header_contents(ui, editor, track, index, state);
        });
        background.context_menu(|ui| header_menu(ui, editor, track, state));
    }
    move_track(ui, editor, layout, state);
    resize_grips(ui, editor, layout);
    audio_fx::window(ui.ctx(), editor, &mut state.fx_track);
}

/// Position in the list a track gets when it goes from `from` to the gap above
/// the track `gap` (the number of tracks for the gap below the last one).
fn moved_to(from: usize, gap: usize) -> usize {
    if gap > from {
        gap - 1
    } else {
        gap
    }
}

/// Dragging a header moves its track: a line shows where it goes.
fn move_track(ui: &mut Ui, editor: &mut Editor, layout: &Layout, state: &mut HeaderState) {
    let Some((track, from)) = state.moved.and_then(|id| Some((id, editor.project.track_index(id)?))) else {
        state.moved = None;
        return;
    };
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        state.moved = None;
        return;
    }
    let Some(pointer) = ui.input(|input| input.pointer.latest_pos()) else { return };
    let count = editor.project.tracks.len().min(layout.track_count());
    let gap = (0..count).filter(|index| layout.header(&editor.view, *index).center().y < pointer.y).count();
    let to = moved_to(from, gap);
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    if to != from {
        let y = if gap < count {
            layout.header(&editor.view, gap).top()
        } else {
            layout.header(&editor.view, count - 1).bottom()
        };
        let across = layout.headers.left()..=layout.tracks.right();
        ui.painter().hline(across, y, Stroke::new(3.0, theme::ACCENT));
    }
    if !ui.input(|input| input.pointer.primary_down()) {
        state.moved = None;
        if to != from {
            editor.move_track(track, to);
        }
    }
}

/// Right-click menu of a track header.
fn header_menu(ui: &mut Ui, editor: &mut Editor, track: &Track, state: &mut HeaderState) {
    if ui.button("Insérer une piste vidéo").clicked() {
        editor.add_track(TrackKind::Video);
        ui.close();
    }
    if ui.button("Insérer une piste audio").clicked() {
        editor.add_track(TrackKind::Audio);
        ui.close();
    }
    ui.separator();
    if let Some(index) = editor.project.track_index(track.id) {
        let last = editor.project.tracks.len() - 1;
        if ui.add_enabled(index > 0, Button::new("Monter la piste")).clicked() {
            editor.move_track(track.id, index - 1);
            ui.close();
        }
        if ui.add_enabled(index < last, Button::new("Descendre la piste")).clicked() {
            editor.move_track(track.id, index + 1);
            ui.close();
        }
    }
    if ui.button("Dupliquer la piste").clicked() {
        editor.apply(Edit::DuplicateTrack { track: track.id });
        ui.close();
    }
    if ui.button("Renommer la piste").clicked() {
        state.start_rename(track);
        ui.close();
    }
    super::mixing::blend_menu(ui, editor, track);
    ui.menu_button("Couleur de la piste", |ui| {
        ui.horizontal(|ui| {
            for [r, g, b] in TRACK_COLORS {
                let swatch = Button::new("").fill(Color32::from_rgb(r, g, b)).min_size(egui::vec2(18.0, 18.0));
                if ui.add(swatch).clicked() {
                    editor.apply(Edit::SetTrackColor { track: track.id, color: [r, g, b] });
                    ui.close();
                }
            }
        });
    });
    track_envelope::menu(ui, editor, track.id);
    ui.separator();
    if ui.button("Supprimer la piste").clicked() {
        editor.remove_track(track.id);
        ui.close();
    }
}

/// The track name: a label, or a text field while it is being renamed.
fn name_field(ui: &mut Ui, editor: &mut Editor, track: &Track, state: &mut HeaderState) {
    let Some(rename) = state.renaming.as_mut().filter(|rename| rename.track == track.id) else {
        let label = egui::Label::new(RichText::new(&track.name).strong()).sense(Sense::click()).truncate();
        let response =
            ui.add(label).on_hover_text("Double-clic pour renommer, glisser l'en-tête pour déplacer la piste");
        if response.double_clicked() {
            state.start_rename(track);
        }
        response.context_menu(|ui| header_menu(ui, editor, track, state));
        return;
    };

    let response = ui.add(egui::TextEdit::singleline(&mut rename.text).id_salt(rename.track).desired_width(118.0));
    if !rename.focused {
        response.request_focus();
        rename.focused = true;
        return;
    }
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        state.renaming = None;
    } else if response.lost_focus() {
        // Enter, or a click elsewhere, validates the new name.
        let name = rename.text.trim().to_owned();
        state.renaming = None;
        if !name.is_empty() && name != track.name {
            editor.apply(Edit::RenameTrack { track: track.id, name });
        }
    }
}

fn header_contents(ui: &mut Ui, editor: &mut Editor, track: &Track, index: usize, state: &mut HeaderState) {
    ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{}", index + 1)).color(theme::TEXT_DIM).monospace());
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, Icon::Close, egui::vec2(18.0, 16.0)).on_hover_text("Supprimer la piste").clicked() {
                editor.remove_track(track.id);
            }
            if track.kind == TrackKind::Audio {
                let active = track.audio_fx.is_active();
                let button = Button::new(RichText::new("FX").small()).small().selected(active);
                if ui.add(button).on_hover_text("Effets audio de la piste").clicked() {
                    state.fx_track = (state.fx_track != Some(track.id)).then_some(track.id);
                }
            }
            ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| name_field(ui, editor, track, state));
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
        if track.blend != vegars_core::BlendMode::Normal {
            let name = RichText::new(super::mixing::blend_name(track.blend)).color(theme::ACCENT).small();
            ui.add(egui::Label::new(name).truncate()).on_hover_text("Mode de fusion de la piste");
        }
        if track.kind == TrackKind::Audio {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| pan::show(ui, editor, track));
        }
    });

    let (range, hint) = match track.kind {
        TrackKind::Video => (0.0..=1.0, "Opacité de la piste"),
        TrackKind::Audio => (0.0..=2.0, "Volume de la piste"),
    };
    let mut level = track.level;
    ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(40.0);
    let response = ui.add(Slider::new(&mut level, range).show_value(false)).on_hover_text(hint);
    if response.drag_started() {
        state.level_drag = Some((track.id, track.level));
    }
    if response.changed() {
        match state.level_drag {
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
        if let Some((dragged, original)) = state.level_drag.take() {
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

/// Dragging the bottom edge of a header changes the height of its track.
/// Like scrolling and zooming, this is a view setting and not an undoable edit.
fn resize_grips(ui: &mut Ui, editor: &mut Editor, layout: &Layout) {
    for index in 0..editor.project.tracks.len().min(layout.track_count()) {
        let grip = layout.resize_grip(&editor.view, index).intersect(layout.headers);
        if !grip.is_positive() {
            continue;
        }
        let id = editor.project.tracks[index].id;
        let response = ui.interact(grip, ui.scope_id().with(("track_resize", id.0)), Sense::drag());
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

/// Level read-out: percentage for video opacity, decibels for audio volume.
pub fn level_text(track: &Track) -> String {
    format_level(track.kind, track.level)
}

/// A level as text: percentage for video opacity, decibels for audio volume.
pub fn format_level(kind: TrackKind, level: f32) -> String {
    match kind {
        TrackKind::Video => format!("{:.0} %", level * 100.0),
        TrackKind::Audio if level <= 0.0 => "-inf dB".to_owned(),
        TrackKind::Audio => format!("{:+.1} dB", 20.0 * level.log10()),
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

    #[test]
    fn track_colours_are_distinct() {
        for (index, a) in TRACK_COLORS.iter().enumerate() {
            assert!(!TRACK_COLORS[index + 1..].contains(a));
        }
    }

    #[test]
    fn a_dragged_track_lands_where_the_line_shows() {
        // Dropped just above or just below itself, it stays.
        assert_eq!([0, 1, 2, 3, 4].map(|gap| moved_to(2, gap)), [0, 1, 2, 2, 3]);
    }
}
