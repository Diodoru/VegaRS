//! "Event FX / Color Grading" tab: effects of the selected video events
//! (clips, generated media and adjustment events), plus the properties of
//! generated media.
//!
//! The values are stored on the events ([`vegars_core::VideoFx`]). The
//! placeholder preview already applies the colour grade; the GPU shaders will
//! read the same parameters.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use egui::{Grid, RichText, Slider, TextEdit, Ui};
use std::time::Instant;

use vegars_core::{
    ops, Edit, Event, EventContent, EventId, Interpolation, TextAlign, Time, TrackKind, Transform2D, TransformKey,
    VideoFx,
};
use vegars_render::FontEntry;

use crate::icons;

use crate::editor::Editor;
use crate::theme;

/// One slider of the grading panel.
struct Control {
    label: &'static str,
    range: (f32, f32),
    neutral: f32,
    suffix: &'static str,
    get: fn(&VideoFx) -> f32,
    set: fn(&mut VideoFx, f32),
}

const CONTROLS: [Control; 6] = [
    Control {
        label: "Exposition",
        range: VideoFx::EXPOSURE_RANGE,
        neutral: 0.0,
        suffix: " EV",
        get: |fx| fx.exposure,
        set: |fx, value| fx.exposure = value,
    },
    Control {
        label: "Contraste",
        range: VideoFx::CONTRAST_RANGE,
        neutral: 0.0,
        suffix: "",
        get: |fx| fx.contrast,
        set: |fx, value| fx.contrast = value,
    },
    Control {
        label: "Saturation",
        range: VideoFx::SATURATION_RANGE,
        neutral: 1.0,
        suffix: "",
        get: |fx| fx.saturation,
        set: |fx, value| fx.saturation = value,
    },
    Control {
        label: "Température",
        range: VideoFx::TEMPERATURE_RANGE,
        neutral: 0.0,
        suffix: "",
        get: |fx| fx.temperature,
        set: |fx, value| fx.temperature = value,
    },
    Control {
        label: "Teinte",
        range: VideoFx::TINT_RANGE,
        neutral: 0.0,
        suffix: "",
        get: |fx| fx.tint,
        set: |fx, value| fx.tint = value,
    },
    Control {
        label: "Flou gaussien",
        range: VideoFx::BLUR_RANGE,
        neutral: 0.0,
        suffix: " px",
        get: |fx| fx.blur,
        set: |fx, value| fx.blur = value,
    },
];

/// One slider of the pan/crop section.
struct PanCropControl {
    label: &'static str,
    range: (f32, f32),
    neutral: f32,
    suffix: &'static str,
    logarithmic: bool,
    get: fn(&Transform2D) -> f32,
    set: fn(&mut Transform2D, f32),
}

/// Position is shown in percent of the frame and rotation in degrees.
const PAN_CROP_CONTROLS: [PanCropControl; 5] = [
    PanCropControl {
        label: "Position X",
        range: (-100.0, 100.0),
        neutral: 0.0,
        suffix: " %",
        logarithmic: false,
        get: |transform| transform.position[0] * 100.0,
        set: |transform, value| transform.position[0] = value / 100.0,
    },
    PanCropControl {
        label: "Position Y",
        range: (-100.0, 100.0),
        neutral: 0.0,
        suffix: " %",
        logarithmic: false,
        get: |transform| transform.position[1] * 100.0,
        set: |transform, value| transform.position[1] = value / 100.0,
    },
    PanCropControl {
        label: "Échelle X",
        range: (10.0, 500.0),
        neutral: 100.0,
        suffix: " %",
        logarithmic: true,
        get: |transform| transform.scale[0] * 100.0,
        set: |transform, value| transform.scale[0] = value / 100.0,
    },
    PanCropControl {
        label: "Échelle Y",
        range: (10.0, 500.0),
        neutral: 100.0,
        suffix: " %",
        logarithmic: true,
        get: |transform| transform.scale[1] * 100.0,
        set: |transform, value| transform.scale[1] = value / 100.0,
    },
    PanCropControl {
        label: "Rotation",
        range: (-180.0, 180.0),
        neutral: 0.0,
        suffix: "°",
        logarithmic: false,
        get: |transform| transform.rotation,
        set: |transform, value| transform.rotation = value,
    },
];

/// Whether a slider showing `shown` was really moved to `value`. The slider
/// rounds what it shows to one decimal and reports that as a change: an
/// interpolated value would otherwise become a keyframe just by being displayed.
pub fn is_real_change(shown: f32, value: f32) -> bool {
    (value - shown).abs() > 0.0501
}

/// Index of the keyframe at `local` (a time from the event start), within
/// `tolerance`.
pub fn key_at(keys: &[TransformKey], local: Time, tolerance: Time) -> Option<usize> {
    keys.iter().position(|key| (key.time - local).ticks().abs() <= tolerance.ticks())
}

/// Time of the closest keyframe after `local` (`forward`) or before it.
pub fn neighbour_key(keys: &[TransformKey], local: Time, tolerance: Time, forward: bool) -> Option<Time> {
    if forward {
        keys.iter().map(|key| key.time).find(|time| *time > local + tolerance)
    } else {
        keys.iter().rev().map(|key| key.time).find(|time| *time < local - tolerance)
    }
}

/// Keyframe strip of an event: diamonds along its length and the cursor.
/// Clicking or dragging in it moves the main cursor. Returns the strip.
fn key_strip(ui: &mut Ui, editor: &mut Editor, event: &Event, local: Time, now: Instant) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width().min(420.0), 22.0), egui::Sense::click_and_drag());
    let length = event.length.as_secs_f64().max(1e-9);
    let x_of =
        |time: Time| rect.left() + 6.0 + (time.as_secs_f64() / length).clamp(0.0, 1.0) as f32 * (rect.width() - 12.0);
    if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked() || response.dragged()) {
        let fraction = f64::from(((pos.x - rect.left() - 6.0) / (rect.width() - 12.0)).clamp(0.0, 1.0));
        let target = editor.quantize(event.start + Time::from_secs_f64(length * fraction));
        editor.seek(now, target);
    }
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, theme::TIMELINE_BG);
    painter.rect_stroke(rect, 3.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
    let tolerance = Time::from_frames(1, editor.project.settings.frame_rate).scale(0.5);
    for key in &event.transform_keys {
        let current = (key.time - local).ticks().abs() <= tolerance.ticks();
        let color = if current { theme::SNAP } else { theme::ENVELOPE };
        icons::paint_diamond(painter, egui::pos2(x_of(key.time), rect.center().y), 5.0, color);
    }
    painter.vline(x_of(local), rect.y_range(), egui::Stroke::new(1.0, theme::CURSOR));
}

/// Pan/crop of the selected events: position, zoom and rotation of the
/// picture, fixed or animated by keyframes. Keyframes belong to the first
/// selected event and are edited at the main cursor.
fn pan_crop(ui: &mut Ui, editor: &mut Editor, ids: &[EventId], event: &Event, now: Instant) {
    let first_id = event.id;
    let playhead = editor.playhead(now).clamp(event.start, event.end());
    let local = playhead - event.start;
    let current = event.transform_at(playhead);
    let keys = &event.transform_keys;
    let tolerance = Time::from_frames(1, editor.project.settings.frame_rate).scale(0.5);
    let here = key_at(keys, local, tolerance);
    let interpolation = here.map_or(Interpolation::Linear, |index| keys[index].interpolation);
    // A keyframe edited "here" keeps its exact time, so that it is replaced.
    let key_time = here.map_or(local, |index| keys[index].time);
    let key = |transform: Transform2D, interpolation: Interpolation| TransformKey {
        time: key_time,
        transform,
        interpolation,
    };

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Recadrage (Pan/Crop)").strong());
        let changed = !current.is_identity() || !keys.is_empty();
        if ui.add_enabled(changed, egui::Button::new("Réinitialiser").small()).clicked() {
            let ids = ids.to_vec();
            editor.apply_with("Réinitialiser le recadrage", move |project| {
                for id in &ids {
                    let event = project.event_mut(*id)?;
                    event.transform = Transform2D::default();
                    event.transform_keys.clear();
                }
                Ok(())
            });
        }
    });
    if event.content == EventContent::Media {
        ui.horizontal(|ui| {
            let hint = "Montrer l'image entière, avec des bandes noires si elle n'a pas la forme du projet";
            if ui.button("Ajuster au cadre").on_hover_text(hint).clicked() {
                frame_pictures(editor, ids, false, now);
            }
            let hint = "Agrandir l'image jusqu'à couvrir le cadre : ce qui dépasse est coupé.\n\
                        Utile pour une vidéo 16:9 dans un projet vertical.";
            if ui.button("Remplir le cadre").on_hover_text(hint).clicked() {
                frame_pictures(editor, ids, true, now);
            }
        });
    }

    ui.label(RichText::new("Points clés (au curseur de la timeline)").color(theme::TEXT_DIM).small());
    key_strip(ui, editor, event, local, now);
    ui.horizontal(|ui| {
        if ui.add_enabled(!keys.is_empty(), egui::Button::new("Précédent").small()).clicked() {
            if let Some(time) = neighbour_key(keys, local, tolerance, false) {
                editor.seek(now, event.start + time);
            }
        }
        if ui
            .add_enabled(here.is_none(), egui::Button::new("Ajouter").small())
            .on_hover_text("Ajouter un point clé au curseur")
            .clicked()
        {
            editor.apply(Edit::SetTransformKey { id: first_id, key: key(current, interpolation) });
        }
        if ui.add_enabled(here.is_some(), egui::Button::new("Supprimer").small()).clicked() {
            if let Some(index) = here {
                editor.apply(Edit::RemoveTransformKey { id: first_id, index });
            }
        }
        if ui.add_enabled(!keys.is_empty(), egui::Button::new("Suivant").small()).clicked() {
            if let Some(time) = neighbour_key(keys, local, tolerance, true) {
                editor.seek(now, event.start + time);
            }
        }
        if let Some(index) = here {
            let mut chosen = keys[index].interpolation;
            egui::ComboBox::from_id_salt("pan_crop_interpolation")
                .selected_text(match chosen {
                    Interpolation::Linear => "Linéaire",
                    Interpolation::Smooth => "Douce",
                })
                .width(90.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut chosen, Interpolation::Linear, "Linéaire");
                    ui.selectable_value(&mut chosen, Interpolation::Smooth, "Douce");
                });
            if chosen != keys[index].interpolation {
                editor.apply(Edit::SetTransformKey { id: first_id, key: key(keys[index].transform, chosen) });
            }
        }
    });

    let link_id = egui::Id::unique("pan_crop_link_scale");
    let mut linked = ui.data(|data| data.get_temp(link_id)).unwrap_or(true);
    if ui.checkbox(&mut linked, "Conserver les proportions (échelle X = Y)").changed() {
        ui.data_mut(|data| data.insert_temp(link_id, linked));
    }
    Grid::new("pan_crop_controls").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
        for control in &PAN_CROP_CONTROLS {
            ui.label(control.label);
            let shown = (control.get)(&current);
            let mut value = shown;
            let slider = Slider::new(&mut value, control.range.0..=control.range.1)
                .suffix(control.suffix)
                .max_decimals(1)
                .logarithmic(control.logarithmic);
            let response = ui.add(slider).on_hover_text("Double-clic pour revenir à la valeur neutre");
            if response.double_clicked() {
                value = control.neutral;
            }
            if is_real_change(shown, value) {
                let mut transform = current;
                (control.set)(&mut transform, value);
                if linked && control.label.starts_with("Échelle") {
                    // Proportions locked: both factors follow the one being dragged.
                    transform.scale = [value / 100.0; 2];
                }
                // An animated event is edited through its keyframes: changing
                // a value sets one at the cursor.
                let edit = if keys.is_empty() {
                    Edit::SetEventTransform { ids: ids.to_vec(), transform }
                } else {
                    Edit::SetTransformKey { id: first_id, key: key(transform, interpolation) }
                };
                editor.apply_live(edit, gesture_key(control.label, first_id));
            }
            if response.drag_stopped() || response.lost_focus() {
                editor.end_live();
            }
            ui.end_row();
        }
    });
}

/// Centre the pictures of `ids` in the frame of the project and either show
/// them whole or have them cover it. An animated event changes at the cursor.
pub fn frame_pictures(editor: &mut Editor, ids: &[EventId], fill: bool, now: Instant) {
    let playhead = editor.playhead(now);
    let settings = editor.project.settings;
    let frame = settings.width as f32 / settings.height as f32;
    let framed = |id: &EventId| {
        let event = editor.project.event(*id).filter(|event| event.content == EventContent::Media)?;
        let video = editor.project.media(event.media?)?.video?;
        let time = playhead.clamp(event.start, event.end());
        let rotation = event.transform_at(time).rotation;
        let content = video.width as f32 / video.height.max(1) as f32;
        let transform =
            if fill { Transform2D::filling(rotation, content, frame) } else { Transform2D::fitting(rotation) };
        Some((*id, time - event.start, transform))
    };
    let changes: Vec<_> = ids.iter().filter_map(framed).collect();
    let tolerance = Time::from_frames(1, settings.frame_rate).scale(0.5);
    let label = if fill { "Remplir le cadre" } else { "Ajuster au cadre" };
    if changes.is_empty() {
        editor.status = format!("{label} : sélectionnez un clip vidéo ou une image");
        return;
    }
    editor.apply_with(label, move |project| {
        for (id, local, transform) in changes {
            let event = project.event_mut(id)?;
            if event.transform_keys.is_empty() {
                event.transform = transform;
                continue;
            }
            let here = key_at(&event.transform_keys, local, tolerance).map(|index| event.transform_keys[index]);
            let interpolation = here.map_or(Interpolation::Linear, |key| key.interpolation);
            let time = here.map_or(local, |key| key.time);
            ops::set_transform_key(project, id, TransformKey { time, transform, interpolation })?;
        }
        Ok(())
    });
}

/// Properties of the selected audio events: their speed and whether they
/// keep their pitch when stretched.
fn audio_properties(ui: &mut Ui, editor: &mut Editor) {
    let sounds = editor.selected_of_kind(TrackKind::Audio);
    let Some(first) = sounds.first().and_then(|id| editor.project.event(*id)).cloned() else { return };
    ui.horizontal(|ui| {
        ui.label(RichText::new(&first.name).strong());
        ui.label(RichText::new("Événement audio").color(theme::TEXT_DIM));
        if sounds.len() > 1 {
            ui.label(RichText::new(format!("+ {} autre(s)", sounds.len() - 1)).color(theme::TEXT_DIM));
        }
    });
    ui.label(RichText::new(format!("Vitesse : {:.2}x", first.rate)).color(theme::TEXT_DIM).small());
    let mut kept = sounds.iter().all(|id| editor.project.event(*id).is_some_and(|event| event.preserve_pitch));
    let hint = "Quand l'événement est étiré (Ctrl + glisser un bord), le son garde sa hauteur au lieu de monter ou descendre avec la vitesse";
    if ui.checkbox(&mut kept, "Conserver la hauteur (Pitch)").on_hover_text(hint).changed() {
        editor.toggle_preserve_pitch();
    }
    ui.separator();
}

/// The selected events that live on video tracks, in selection order.
pub fn selected_video_events(editor: &Editor) -> Vec<EventId> {
    editor
        .selection()
        .iter()
        .copied()
        .filter(|id| editor.project.find_event(*id).is_some_and(|(track, _)| track.kind == TrackKind::Video))
        .collect()
}

/// Key identifying one continuous gesture on one control, for undo merging.
fn gesture_key(control: &str, id: EventId) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (control, id).hash(&mut hasher);
    hasher.finish()
}

pub fn show(ui: &mut Ui, editor: &mut Editor, now: Instant) {
    let ids = selected_video_events(editor);
    audio_properties(ui, editor);
    let Some(first) = ids.first().and_then(|id| editor.project.event(*id)).cloned() else {
        if !editor.selected_of_kind(TrackKind::Audio).is_empty() {
            return;
        }
        ui.weak("Sélectionnez un clip vidéo, un média généré ou un événement de réglage.");
        ui.weak("Ses effets (étalonnage, flou) s'affichent ici.");
        return;
    };

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let kind = match first.content {
            EventContent::Media => "Clip",
            EventContent::Adjustment => "Événement de réglage",
            EventContent::SolidColor { .. } => "Couleur unie",
            EventContent::Text { .. } => "Texte / titre",
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(&first.name).strong());
            ui.label(RichText::new(kind).color(theme::TEXT_DIM));
            if ids.len() > 1 {
                ui.label(RichText::new(format!("+ {} autre(s)", ids.len() - 1)).color(theme::TEXT_DIM));
            }
        });
        if first.content == EventContent::Adjustment {
            ui.label(
                RichText::new("S'applique à toutes les pistes situées en dessous, pendant sa durée.")
                    .color(theme::TEXT_DIM)
                    .small(),
            );
        }

        generated_properties(ui, editor, &ids, &first.content);
        if first.content != EventContent::Adjustment {
            pan_crop(ui, editor, &ids, &first, now);
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Étalonnage").strong());
            let reset = ui.add_enabled(!first.fx.is_neutral(), egui::Button::new("Réinitialiser").small());
            if reset.clicked() {
                editor.apply(Edit::SetEventFx { ids: ids.clone(), fx: VideoFx::default() });
            }
        });
        Grid::new("event_fx_controls").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            for control in &CONTROLS {
                ui.label(control.label);
                let mut value = (control.get)(&first.fx);
                let slider = Slider::new(&mut value, control.range.0..=control.range.1)
                    .suffix(control.suffix)
                    .max_decimals(2)
                    .trailing_fill(true);
                let response = ui.add(slider).on_hover_text("Double-clic pour revenir à la valeur neutre");
                if response.double_clicked() {
                    value = control.neutral;
                }
                if response.changed() || response.double_clicked() {
                    let mut fx = first.fx;
                    (control.set)(&mut fx, value);
                    editor.apply_live(Edit::SetEventFx { ids: ids.clone(), fx }, gesture_key(control.label, first.id));
                }
                if response.drag_stopped() || response.lost_focus() {
                    editor.end_live();
                }
                ui.end_row();
            }
        });
    });
}

/// Alignments offered for titles, with their French names.
const ALIGNMENTS: [(TextAlign, &str); 3] =
    [(TextAlign::Left, "Gauche"), (TextAlign::Center, "Centre"), (TextAlign::Right, "Droite")];

/// The fonts installed on the system, listed once on a background thread.
/// `None` until the list is ready.
fn system_fonts() -> Option<&'static [FontEntry]> {
    static FONTS: OnceLock<Vec<FontEntry>> = OnceLock::new();
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            // Set once, by this thread only.
            let _ = FONTS.set(vegars_render::system_fonts());
        });
    });
    FONTS.get().map(Vec::as_slice)
}

/// Name shown for a title font: the file name without its extension.
pub fn font_label(font: Option<&Path>) -> String {
    match font {
        None => "Par défaut (Ubuntu Light)".to_owned(),
        Some(path) => {
            path.file_stem().map_or_else(|| path.display().to_string(), |stem| stem.to_string_lossy().into_owned())
        }
    }
}

/// Drop-down listing the bundled font and the fonts of the system.
fn font_picker(ui: &mut Ui, font: &mut Option<PathBuf>) {
    egui::ComboBox::from_id_salt("title_font").selected_text(font_label(font.as_deref())).width(220.0).show_ui(
        ui,
        |ui| {
            ui.selectable_value(font, None, font_label(None));
            match system_fonts() {
                Some(fonts) => {
                    for entry in fonts {
                        ui.selectable_value(font, Some(entry.path.clone()), &entry.name);
                    }
                }
                None => {
                    ui.weak("Recherche des polices du système...");
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
        },
    );
}

/// Colour and text properties of generated media.
///
/// They are those of the first event of `ids`. The look of a title, but not its
/// text, also goes to the other titles selected.
fn generated_properties(ui: &mut Ui, editor: &mut Editor, ids: &[EventId], content: &EventContent) {
    let id = ids[0];
    let mut edited = content.clone();
    let mut finished = false;
    let key = match &mut edited {
        EventContent::Media | EventContent::Adjustment => return,
        EventContent::SolidColor { color } => {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Couleur");
                ui.color_edit_button_srgba_unmultiplied(color);
            });
            "solid"
        }
        EventContent::Text { text, size, color, position, style } => {
            ui.separator();
            Grid::new("title_properties").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Texte");
                finished |= ui.add(TextEdit::multiline(text).desired_rows(2)).lost_focus();
                ui.end_row();
                ui.label("Police");
                font_picker(ui, &mut style.font);
                ui.end_row();
                ui.label("Taille");
                finished |= ui.add(Slider::new(size, 0.02..=0.6).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Couleur");
                ui.color_edit_button_srgba_unmultiplied(color);
                ui.end_row();
                ui.label("Alignement");
                ui.horizontal(|ui| {
                    for (align, label) in ALIGNMENTS {
                        ui.selectable_value(&mut style.align, align, label);
                    }
                });
                ui.end_row();
                ui.label("Position X");
                finished |= ui.add(Slider::new(&mut position[0], 0.0..=1.0).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Position Y");
                finished |= ui.add(Slider::new(&mut position[1], 0.0..=1.0).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Contour");
                ui.horizontal(|ui| {
                    let width = Slider::new(&mut style.outline_width, 0.0..=0.25).max_decimals(3);
                    finished |=
                        ui.add(width).on_hover_text("Épaisseur, en fraction de la hauteur du texte").drag_stopped();
                    ui.color_edit_button_srgba_unmultiplied(&mut style.outline_color);
                });
                ui.end_row();
                ui.label("Ombre portée");
                let opacity = Slider::new(&mut style.shadow_opacity, 0.0..=1.0).max_decimals(2);
                finished |= ui.add(opacity).on_hover_text("Opacité ; 0 pour aucune ombre").drag_stopped();
                ui.end_row();
                ui.label("Décalage X");
                finished |= ui.add(Slider::new(&mut style.shadow_offset[0], -0.5..=0.5).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Décalage Y");
                finished |= ui.add(Slider::new(&mut style.shadow_offset[1], -0.5..=0.5).max_decimals(2)).drag_stopped();
                ui.end_row();
            });
            let everywhere = "Appliquer cette apparence à tous les titres de la piste";
            if ui.button(everywhere).on_hover_text("Chacun garde son texte").clicked() {
                let track = editor.project.find_event(id).map(|(track, _)| track);
                let ids = track.map_or_else(Vec::new, |track| track.events.iter().map(|event| event.id).collect());
                editor.apply(Edit::SetTitleLook { ids, look: content.clone() });
                return;
            }
            "title"
        }
    };
    if edited != *content {
        // Typing changes one title; anything else, all of those selected.
        let same_text = matches!((&edited, content),
            (EventContent::Text { text, .. }, EventContent::Text { text: before, .. }) if text == before);
        let edit = if same_text {
            Edit::SetTitleLook { ids: ids.to_vec(), look: edited }
        } else {
            Edit::SetEventContent { id, content: edited }
        };
        editor.apply_live(edit, gesture_key(key, id));
    }
    if finished {
        editor.end_live();
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{EventSpec, Time};

    use super::*;

    #[test]
    fn pictures_fit_or_fill_the_frame_at_the_cursor() {
        let mut editor = Editor::default();
        (editor.project.settings.width, editor.project.settings.height) = (1080, 1920);
        let video =
            vegars_core::VideoStreamInfo { width: 1920, height: 1080, frame_rate: vegars_core::FrameRate::FPS_25 };
        let media = editor.project.add_media("a.mp4", Time::from_secs(10), Some(video), []);
        let track = editor.project.tracks[0].id;
        let ids = [0, 20].map(|start| {
            let spec = vegars_core::EventSpec {
                name: "a".into(),
                media: Some(media),
                start: Time::from_secs(start),
                length: Time::from_secs(10),
                source_offset: Time::ZERO,
            };
            editor.project.add_event(track, spec).unwrap()
        });
        let key = |secs, scale| TransformKey {
            time: Time::from_secs(secs),
            transform: Transform2D { scale: [scale; 2], ..Transform2D::default() },
            interpolation: Interpolation::Smooth,
        };
        editor.project.event_mut(ids[1]).unwrap().transform_keys = vec![key(0, 1.0), key(4, 2.0)];
        editor.cursor = Time::from_secs(24);

        let now = Instant::now();
        frame_pictures(&mut editor, &ids, true, now);
        let filled = 256.0 / 81.0;
        let scale = |editor: &Editor, id| editor.project.event(id).unwrap().transform_at(editor.cursor).scale[0];
        assert!(ids.iter().all(|id| (scale(&editor, *id) - filled).abs() < 1e-3));
        let keys = &editor.project.event(ids[1]).unwrap().transform_keys;
        assert_eq!((keys.len(), keys[0].transform.scale[0], keys[1].interpolation), (2, 1.0, Interpolation::Smooth));

        frame_pictures(&mut editor, &ids[..1], false, now);
        assert!(editor.project.event(ids[0]).unwrap().transform.is_identity());
        assert_eq!(editor.undo_label().as_deref(), Some("Ajuster au cadre"));
        frame_pictures(&mut editor, &[], true, now);
        assert!(editor.status.contains("sélectionnez"));
    }

    #[test]
    fn controls_cover_every_parameter_and_start_neutral() {
        let neutral = VideoFx::default();
        for control in &CONTROLS {
            assert_eq!((control.get)(&neutral), control.neutral, "{}", control.label);
            assert!(control.range.0 <= control.neutral && control.neutral <= control.range.1);
        }
        // Each control drives a distinct parameter.
        let mut fx = VideoFx::default();
        for (index, control) in CONTROLS.iter().enumerate() {
            (control.set)(&mut fx, control.range.1);
            let changed = CONTROLS.iter().filter(|c| (c.get)(&fx) != c.neutral).count();
            assert_eq!(changed, index + 1);
        }
        assert_eq!(fx, fx.clamped());
    }

    #[test]
    fn pan_crop_controls_cover_the_transform_and_start_neutral() {
        let identity = Transform2D::default();
        for control in &PAN_CROP_CONTROLS {
            assert_eq!((control.get)(&identity), control.neutral, "{}", control.label);
            assert!(control.range.0 <= control.neutral && control.neutral <= control.range.1);
        }
        let mut transform = identity;
        for control in &PAN_CROP_CONTROLS {
            (control.set)(&mut transform, control.range.1);
        }
        assert_eq!(transform, Transform2D { position: [1.0, 1.0], scale: [5.0, 5.0], rotation: 180.0 });
        assert_eq!(transform, transform.clamped());
    }

    #[test]
    fn fonts_are_named_after_their_file_and_every_alignment_is_offered() {
        assert_eq!(font_label(None), "Par défaut (Ubuntu Light)");
        assert_eq!(font_label(Some(Path::new("C:/Windows/Fonts/Bahnschrift.ttf"))), "Bahnschrift");
        for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            assert_eq!(ALIGNMENTS.iter().filter(|(offered, _)| *offered == align).count(), 1);
        }
    }

    #[test]
    fn displaying_an_interpolated_value_is_not_an_edit() {
        // -14.4321 shown as -14.4: rounding, not a change.
        assert!(!is_real_change(-14.4321, -14.4));
        assert!(!is_real_change(71.849, 71.8));
        assert!(is_real_change(-14.4321, -14.3));
        assert!(is_real_change(100.0, 0.0));
    }

    #[test]
    fn keyframes_are_found_at_the_cursor_and_around_it() {
        let key = |secs: i64| TransformKey {
            time: Time::from_secs(secs),
            transform: Transform2D::default(),
            interpolation: Interpolation::Linear,
        };
        let keys = [key(1), key(4), key(9)];
        let tolerance = Time::from_millis(20);

        assert_eq!(key_at(&keys, Time::from_millis(4010), tolerance), Some(1));
        assert_eq!(key_at(&keys, Time::from_millis(4500), tolerance), None);
        assert_eq!(neighbour_key(&keys, Time::from_secs(4), tolerance, true), Some(Time::from_secs(9)));
        assert_eq!(neighbour_key(&keys, Time::from_secs(4), tolerance, false), Some(Time::from_secs(1)));
        assert_eq!(neighbour_key(&keys, Time::from_secs(9), tolerance, true), None);
        assert_eq!(neighbour_key(&keys, Time::ZERO, tolerance, false), None);
    }

    #[test]
    fn only_video_events_are_graded() {
        let mut editor = Editor::default();
        let spec = |name: &str| EventSpec {
            name: name.into(),
            media: None,
            start: Time::ZERO,
            length: Time::from_secs(5),
            source_offset: Time::ZERO,
        };
        let (video, audio) = (editor.project.tracks[0].id, editor.project.tracks[1].id);
        let picture = editor.project.add_event(video, spec("v")).unwrap();
        let sound = editor.project.add_event(audio, spec("a")).unwrap();
        editor.set_selection(vec![sound, picture]);

        assert_eq!(selected_video_events(&editor), vec![picture]);
    }

    #[test]
    fn dragging_a_control_is_one_undo_step() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let id = editor.project.tracks[0].events[0].id;
        let key = gesture_key("Exposition", id);

        for exposure in [0.2, 0.6, 1.0] {
            let fx = VideoFx { exposure, ..Default::default() };
            editor.apply_live(Edit::SetEventFx { ids: vec![id], fx }, key);
        }
        editor.end_live();
        assert_eq!(editor.project.event(id).unwrap().fx.exposure, 1.0);

        editor.undo();
        assert!(editor.project.event(id).unwrap().fx.is_neutral());
        assert_eq!(editor.undo_label().as_deref(), Some("Générer des clips de test"));
    }
}
