//! "Event FX / Color Grading" tab: effects of the selected video events
//! (clips, generated media and adjustment events), plus the properties of
//! generated media.
//!
//! The values are stored on the events ([`vegars_core::VideoFx`]). The
//! placeholder preview already applies the colour grade; the GPU shaders will
//! read the same parameters.

use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use egui::{Grid, RichText, TextEdit, Ui};
use std::time::Instant;

use vegars_core::{
    ops, Edit, Event, EventContent, EventId, FxKey, Interpolation, TextAlign, Time, TrackKind, Transform2D,
    TransformKey, VideoFx,
};
use vegars_render::FontEntry;

use crate::editor::Editor;
use crate::panels::keys::{self, KeyAction, Keys};
use crate::panels::looks::{self, gesture_key, Grading};
use crate::panels::{add_slider, edit_slider, is_reset};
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

/// Pan/crop of the selected events: position, zoom and rotation of the
/// picture, fixed or animated by keyframes. Keyframes belong to the first
/// selected event and are edited at the main cursor.
fn pan_crop(ui: &mut Ui, editor: &mut Editor, ids: &[EventId], event: &Event, now: Instant) {
    let first_id = event.id;
    let keys: Vec<(Time, Interpolation)> =
        event.transform_keys.iter().map(|key| (key.time, key.interpolation)).collect();
    let cursor = Keys::at_cursor(editor, event, &keys, now);
    let current = event.transform_at(event.start + cursor.local);
    let key = |transform, interpolation| TransformKey { time: cursor.time, transform, interpolation };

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
    let edit = match keys::show(ui, editor, event, "pan_crop", &keys, now) {
        Some(KeyAction::Add) => Some(Edit::SetTransformKey { id: first_id, key: key(current, cursor.interpolation) }),
        Some(KeyAction::Remove(index)) => Some(Edit::RemoveTransformKey { id: first_id, index }),
        Some(KeyAction::Interpolate(index, chosen)) => {
            let key = TransformKey { interpolation: chosen, ..event.transform_keys[index] };
            Some(Edit::SetTransformKey { id: first_id, key })
        }
        None => None,
    };
    apply_key_edit(ui, editor, edit, gesture_key("pan_crop_curve", first_id));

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
            let slider = edit_slider(&mut value, control.range.0..=control.range.1, 1)
                .suffix(control.suffix)
                .logarithmic(control.logarithmic);
            if is_reset(&add_slider(ui, editor, slider)) {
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
                    Edit::ChangeEventTransform { ids: ids.to_vec(), from: current, to: transform }
                } else {
                    editor.hold_still();
                    Edit::SetTransformKey { id: first_id, key: key(transform, cursor.interpolation) }
                };
                editor.apply_live(edit, gesture_key(control.label, first_id));
            }
            ui.end_row();
        }
    });
}

/// Centre the pictures of `ids` in the frame of the project and either show
/// them whole or have them cover it. An animated event changes at the cursor.
pub fn frame_pictures(editor: &mut Editor, ids: &[EventId], fill: bool, now: Instant) {
    let playhead = keys::playhead(editor, now);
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
    let tolerance = keys::tolerance(editor);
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
            let keys: Vec<_> = event.transform_keys.iter().map(|key| (key.time, key.interpolation)).collect();
            let here = keys::key_at(&keys, local, tolerance).map(|index| event.transform_keys[index]);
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

        if let Some(current) = Grading::new(editor, ids, now) {
            grading(ui, editor, &current, now);
        }
    });
}

/// Apply what was asked for in a row of keyframes. Drawing a curve is a single
/// gesture.
fn apply_key_edit(ui: &Ui, editor: &mut Editor, edit: Option<Edit>, gesture: u64) {
    let Some(edit) = edit else { return };
    editor.apply_live(edit, gesture);
    if !ui.input(|input| input.pointer.any_down()) {
        editor.end_live();
    }
}

/// Effects of the selected events, fixed or animated by keyframes. Keyframes
/// belong to the first selected event and are edited at the main cursor.
fn grading(ui: &mut Ui, editor: &mut Editor, grading: &Grading, now: Instant) {
    let Grading { ids, event, current, keys, .. } = grading;
    let id = event.id;

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Étalonnage").strong());
        let changed = !event.fx.is_neutral() || !keys.is_empty();
        if ui.add_enabled(changed, egui::Button::new("Réinitialiser").small()).clicked() {
            let ids = ids.clone();
            editor.apply_with("Réinitialiser les effets", move |project| {
                for id in &ids {
                    let event = project.event_mut(*id)?;
                    event.fx = VideoFx::default();
                    event.fx_keys.clear();
                }
                Ok(())
            });
        }
    });
    ui.label(RichText::new("Points clés (au curseur de la timeline)").color(theme::TEXT_DIM).small());
    let edit = match keys::show(ui, editor, event, "fx", keys, now) {
        Some(KeyAction::Add) => Some(Edit::SetFxKey { id, key: grading.key(*current) }),
        Some(KeyAction::Remove(index)) => Some(Edit::RemoveFxKey { id, index }),
        Some(KeyAction::Interpolate(index, chosen)) => {
            Some(Edit::SetFxKey { id, key: FxKey { interpolation: chosen, ..event.fx_keys[index] } })
        }
        None => None,
    };
    apply_key_edit(ui, editor, edit, gesture_key("fx_curve", id));
    Grid::new("event_fx_controls").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
        for control in &CONTROLS {
            ui.label(control.label);
            let shown = (control.get)(current);
            let mut value = shown;
            let slider = edit_slider(&mut value, control.range.0..=control.range.1, 2)
                .suffix(control.suffix)
                .trailing_fill(true);
            if is_reset(&add_slider(ui, editor, slider)) {
                value = control.neutral;
            }
            // The slider rounds what it shows, which is not a change.
            if (value - shown).abs() > 0.00501 {
                let mut fx = *current;
                (control.set)(&mut fx, value);
                grading.change(editor, fx, control.label);
            }
            ui.end_row();
        }
    });
    looks::wheels(ui, editor, grading);
    looks::lut(ui, editor, grading);
    looks::chroma_key(ui, editor, grading);
    looks::mask(ui, editor, grading);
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
                finished |= ui.add(TextEdit::multiline(text).id_salt(("title", id)).desired_rows(2)).lost_focus();
                ui.end_row();
                ui.label("Police");
                font_picker(ui, &mut style.font);
                ui.end_row();
                ui.label("Taille");
                finished |= ui.add(edit_slider(size, 0.02..=0.6, 2)).drag_stopped();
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
                finished |= ui.add(edit_slider(&mut position[0], 0.0..=1.0, 2)).drag_stopped();
                ui.end_row();
                ui.label("Position Y");
                finished |= ui.add(edit_slider(&mut position[1], 0.0..=1.0, 2)).drag_stopped();
                ui.end_row();
                ui.label("Contour");
                ui.horizontal(|ui| {
                    let width = edit_slider(&mut style.outline_width, 0.0..=0.25, 3);
                    finished |=
                        ui.add(width).on_hover_text("Épaisseur, en fraction de la hauteur du texte").drag_stopped();
                    ui.color_edit_button_srgba_unmultiplied(&mut style.outline_color);
                });
                ui.end_row();
                ui.label("Ombre portée");
                let opacity = edit_slider(&mut style.shadow_opacity, 0.0..=1.0, 2);
                finished |= ui.add(opacity).on_hover_text("Opacité ; 0 pour aucune ombre").drag_stopped();
                ui.end_row();
                ui.label("Décalage X");
                finished |= ui.add(edit_slider(&mut style.shadow_offset[0], -0.5..=0.5, 2)).drag_stopped();
                ui.end_row();
                ui.label("Décalage Y");
                finished |= ui.add(edit_slider(&mut style.shadow_offset[1], -0.5..=0.5, 2)).drag_stopped();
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
            Edit::ChangeTitleLook { ids: ids.to_vec(), from: content.clone(), to: edited }
        } else {
            Edit::SetEventContent { id, content: edited }
        };
        editor.apply_live(edit, gesture_key(key, id));
    }
    // A press that takes the keyboard away from the text has begun something else.
    if finished && !ui.input(|input| input.pointer.any_down()) {
        editor.end_live();
    }
}

#[cfg(test)]
mod tests {
    use egui::{pos2, vec2, Event as Input, Key, Modifiers, PointerButton, Pos2, Rect};
    use vegars_core::{EventSpec, Time};

    use super::*;
    use crate::dock;

    #[test]
    fn pictures_fit_or_fill_the_frame_at_the_cursor() {
        let mut editor = Editor::default();
        (editor.project.settings.width, editor.project.settings.height) = (1080, 1920);
        let video = vegars_core::VideoStreamInfo {
            turns: 0,
            width: 1920,
            height: 1080,
            frame_rate: vegars_core::FrameRate::FPS_25,
        };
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

        // While playing, on a frame.
        let mut clock = crate::transport::PlaybackClock::default();
        clock.start(now, Time::from_millis(26_013), 1.0);
        editor.set_clock(Box::new(clock));
        frame_pictures(&mut editor, &ids, false, now);
        let keys = &editor.project.event(ids[1]).unwrap().transform_keys;
        assert_eq!(keys.last().unwrap().time, Time::from_secs(6));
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
            let from = Box::default();
            editor.apply_live(Edit::ChangeEventFx { ids: vec![id], from, to: Box::new(fx) }, key);
        }
        editor.end_live();
        assert_eq!(editor.project.event(id).unwrap().fx.exposure, 1.0);

        editor.undo();
        assert!(editor.project.event(id).unwrap().fx.is_neutral());
        assert_eq!(editor.undo_label().as_deref(), Some("Générer des clips de test"));
    }

    /// Draw the panel a few times, without touching it.
    fn look_at(editor: &mut Editor) {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 2000.0)));
            let input = egui::RawInput { screen_rect, ..Default::default() };
            let shown = ctx.run_ui(input, |ui| show(ui, editor, Instant::now()));
            shown.drop_without_applying_deltas();
        }
    }

    #[test]
    fn looking_at_the_effects_changes_nothing() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.insert_generated(EventContent::default_text(), None, None);
        let ids: Vec<EventId> = [0, 1].map(|track| editor.project.tracks[track].events[0].id).into();
        // Values between two steps of the sliders, or beyond their ends.
        let event = editor.project.event_mut(ids[0]).unwrap();
        if let EventContent::Text { size, position, style, .. } = &mut event.content {
            (*size, *position) = (0.0553, [0.3333, 0.8777]);
            (style.outline_width, style.shadow_opacity, style.shadow_offset) = (0.0123, 0.777, [0.0678, -0.0678]);
        }
        let lut = editor.project.add_lut("a.cube".into());
        for id in &ids {
            let event = editor.project.event_mut(*id).unwrap();
            event.transform = Transform2D { position: [1.5, -0.12345], scale: [7.7777, 0.0777], rotation: 200.123 };
            event.fx = VideoFx {
                exposure: 0.12345,
                blur: 1.23456,
                lut: Some(vegars_core::LutUse { id: lut, amount: 0.12345 }),
                ..Default::default()
            };
            event.fx.wheels.gamma = [1.12345, 1.0, 0.98765];
            event.fx.key.enabled = true;
            event.fx.key.tolerance = 0.12345;
            event.fx.mask =
                vegars_core::Mask { shape: vegars_core::MaskShape::Ellipse, feather: 0.01234, ..event.fx.mask };
        }
        editor.apply_with("before", |_| Ok(()));
        let before = editor.project.clone();
        for id in ids {
            editor.select_only(id);
            look_at(&mut editor);
            assert!(editor.project == before);
            assert_eq!(editor.undo_label().as_deref(), Some("before"));
        }
    }

    /// A slider in a window, driven with the mouse and the keyboard.
    fn drive(value: &mut f32, frames: Vec<Vec<egui::Event>>) {
        let ctx = egui::Context::default();
        for (index, events) in frames.into_iter().enumerate() {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 100.0)));
            let input = egui::RawInput { screen_rect, events, time: Some(index as f64 * 0.05), ..Default::default() };
            let shown = ctx.run_ui(input, |ui| {
                ui.add(edit_slider(value, 0.02..=0.6, 2));
            });
            shown.drop_without_applying_deltas();
        }
    }

    #[test]
    fn a_slider_changes_what_is_typed_or_dragged_and_nothing_else() {
        let button = |pos, pressed| {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            vec![Input::PointerMoved(pos), Input::PointerButton { pos, button, pressed, modifiers }]
        };
        let key = |key| {
            let modifiers = Modifiers::NONE;
            vec![Input::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]
        };
        // The number is at the right of the rail.
        let (rail, number) = (pos2(60.0, 18.0), pos2(130.0, 18.0));
        let click = [vec![], button(number, true), button(number, false), vec![]];

        let mut value = 0.0553;
        drive(&mut value, [click.to_vec(), vec![key(Key::Tab), vec![], vec![]]].concat());
        assert_eq!(value, 0.0553, "clicked and left");
        let typed = vec![vec![Input::Text("0.25".to_owned())], key(Key::Enter), vec![]];
        drive(&mut value, [click.to_vec(), typed].concat());
        assert_eq!(value, 0.25, "typed");
        // As people type it in French, one key after the other.
        let letters = ["0", ",", "3", "1"].map(|letter| vec![Input::Text(letter.to_owned())]);
        drive(&mut value, [click.to_vec(), letters.to_vec(), vec![key(Key::Enter), vec![]]].concat());
        assert_eq!(value, 0.31, "typed with a comma");
        let drag = vec![
            vec![],
            button(rail, true),
            vec![Input::PointerMoved(pos2(90.0, 18.0))],
            button(pos2(90.0, 18.0), false),
        ];
        drive(&mut value, drag);
        assert!(value > 0.4 && value <= 0.6, "dragged: {value}");
    }

    type Get = fn(&Event) -> f32;

    /// The sliders of the tab for a clip, from top to bottom and from left to right.
    const SLIDERS: [(&str, Get); 23] = [
        ("Position X", |event| event.transform.position[0] * 100.0),
        ("Position Y", |event| event.transform.position[1] * 100.0),
        ("Échelle X", |event| event.transform.scale[0] * 100.0),
        ("Échelle Y", |event| event.transform.scale[1] * 100.0),
        ("Rotation", |event| event.transform.rotation),
        ("Exposition", |event| event.fx.exposure),
        ("Contraste", |event| event.fx.contrast),
        ("Saturation", |event| event.fx.saturation),
        ("Température", |event| event.fx.temperature),
        ("Teinte", |event| event.fx.tint),
        ("Flou", |event| event.fx.blur),
        ("Ombres", |event| event.fx.wheels.lift.iter().sum::<f32>() / 3.0),
        ("Tons moyens", |event| event.fx.wheels.gamma.iter().sum::<f32>() / 3.0),
        ("Lumières", |event| event.fx.wheels.gain.iter().sum::<f32>() / 3.0),
        ("Tolérance", |event| event.fx.key.tolerance),
        ("Douceur du bord", |event| event.fx.key.softness),
        ("Retrait du reflet", |event| event.fx.key.spill),
        ("Centre X", |event| event.fx.mask.center[0] * 100.0),
        ("Centre Y", |event| event.fx.mask.center[1] * 100.0),
        ("Largeur", |event| event.fx.mask.size[0] * 100.0),
        ("Hauteur", |event| event.fx.mask.size[1] * 100.0),
        ("Rotation du masque", |event| event.fx.mask.rotation),
        ("Contour progressif", |event| event.fx.mask.feather * 100.0),
    ];

    /// The tab in its dock, for a clip whose effects are all used, driven with the
    /// mouse and the keyboard.
    struct Driven {
        ctx: egui::Context,
        dock: egui_dock::DockState<dock::Tab>,
        panels: dock::Panels,
        editor: Editor,
        id: EventId,
        /// The track whose sound effects are shown, in their window.
        sound: Option<vegars_core::TrackId>,
        time: f64,
        /// The rails and the numbers on the screen, in the order of [`SLIDERS`].
        rails: Vec<Rect>,
        numbers: Vec<Rect>,
    }

    impl Driven {
        fn new(prepare: impl FnOnce(&mut Event)) -> Self {
            let mut editor = Editor::default();
            editor.generate_test_clips();
            let id = editor.project.tracks[0].events[0].id;
            let event = editor.project.event_mut(id).unwrap();
            (event.fx.wheels.lift, event.fx.key.enabled) = ([0.01; 3], true);
            event.fx.mask.shape = vegars_core::MaskShape::Ellipse;
            prepare(event);
            editor.select_only(id);
            let driven = Self::showing(editor);
            assert_eq!((driven.rails.len(), driven.numbers.len()), (SLIDERS.len(), SLIDERS.len()));
            driven
        }

        /// What is selected in `editor`.
        fn showing(mut editor: Editor) -> Self {
            let id = editor.selection()[0];
            editor.apply_with("before", |_| Ok(()));
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx);
            ctx.enable_accesskit();
            let dock = egui_dock::DockState::new(vec![dock::Tab::VideoFx]);
            let (panels, rails, numbers) = (dock::Panels::default(), Vec::new(), Vec::new());
            let mut driven = Self { ctx, dock, panels, editor, id, sound: None, time: 0.0, rails, numbers };
            (0..3).for_each(|_| driven.frame(vec![]));
            driven
        }

        /// Open the window of the sound effects of a track that has a noise gate:
        /// its rails and its numbers.
        fn noise_gate(&mut self) -> [Vec<Rect>; 2] {
            let before = [self.rails.clone(), self.numbers.clone()];
            let track = self.editor.project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().id;
            self.editor.project.track_mut(track).unwrap().audio_fx.gate.enabled = true;
            self.sound = Some(track);
            (0..3).for_each(|_| self.frame(vec![]));
            let mut now = [self.rails.clone(), self.numbers.clone()];
            now.iter_mut().zip(before).for_each(|(now, before)| now.retain(|place| !before.contains(place)));
            now
        }

        fn frame(&mut self, events: Vec<Input>) {
            self.time += 0.02;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 1400.0)));
            let input = egui::RawInput { screen_rect, time: Some(self.time), events, ..Default::default() };
            let output = self.ctx.run_ui(input, |ui| {
                dock::show(ui, &mut self.dock, &mut self.editor, &mut self.panels, Instant::now());
                crate::timeline::audio_fx::window(ui.ctx(), &mut self.editor, &mut self.sound);
            });
            let nodes: Vec<_> =
                output.platform_output.accesskit_update.iter().flat_map(|update| &update.nodes).collect();
            let placed = |role: &str| {
                let nodes = nodes.iter().filter(|(_, node)| format!("{:?}", node.role()) == role);
                let mut rects: Vec<Rect> = nodes
                    .filter_map(|(_, node)| node.bounds())
                    .map(|at| Rect::from_min_max(pos2(at.x0 as f32, at.y0 as f32), pos2(at.x1 as f32, at.y1 as f32)))
                    .collect();
                rects.sort_by(|a, b| (a.top(), a.left()).partial_cmp(&(b.top(), b.left())).unwrap());
                rects
            };
            (self.rails, self.numbers) = (placed("Slider"), placed("SpinButton"));
            output.drop_without_applying_deltas();
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
            self.frame(vec![Input::PointerMoved(pos), Input::PointerButton { pos, button, pressed, modifiers }]);
        }

        /// Press at `from` and let go at `to`, with a hand that stops first or
        /// whose last movement comes in the frame of the release.
        fn drag(&mut self, from: Pos2, to: Pos2, stops: bool) {
            self.time += 1.0;
            self.button(from, true);
            self.frame(vec![Input::PointerMoved(from.lerp(to, 0.9))]);
            if stops {
                self.frame(vec![Input::PointerMoved(to)]);
            }
            self.button(to, false);
            self.frame(vec![]);
        }

        fn click(&mut self, pos: Pos2) {
            self.time += 1.0;
            [true, false].into_iter().for_each(|pressed| self.button(pos, pressed));
            self.frame(vec![]);
        }

        fn double_click(&mut self, pos: Pos2) {
            self.click(pos);
            [true, false].into_iter().for_each(|pressed| self.button(pos, pressed));
            self.frame(vec![]);
        }

        /// Type a number, one key after the other.
        fn write(&mut self, number: Pos2, text: &str) {
            self.click(number);
            text.chars().for_each(|letter| self.frame(vec![Input::Text(letter.to_string())]));
            let (key, modifiers) = (Key::Enter, Modifiers::NONE);
            self.frame(vec![Input::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.frame(vec![]);
        }

        /// Type in a field, without Enter, and drag a rail.
        fn type_and_drag(&mut self, field: Pos2, rail: Rect) {
            self.click(field);
            self.frame(vec![Input::Text("0.3".to_owned())]);
            self.drag(rail.lerp_inside(vec2(0.2, 0.5)), rail.lerp_inside(vec2(0.8, 0.5)), true);
        }

        fn event(&self) -> &Event {
            self.editor.project.event(self.id).unwrap()
        }

        /// Undo everything; returns how many steps there were.
        fn steps(&mut self) -> usize {
            let mut steps = 0;
            while self.editor.undo_label().is_some_and(|label| label != "before") {
                self.editor.undo();
                steps += 1;
            }
            self.frame(vec![]);
            steps
        }
    }

    #[test]
    fn a_drag_is_one_undo_step_and_ends_where_the_mouse_does() {
        let mut tab = Driven::new(|_| {});
        for (index, (name, get)) in SLIDERS.iter().enumerate() {
            let mut drag = |stops| {
                let [from, to] = [0.4, 0.7].map(|x| tab.rails[index].lerp_inside(vec2(x, 0.5)));
                tab.drag(to, from, stops);
                tab.drag(from, to, stops);
                (get(tab.event()), tab.steps())
            };
            let (stops, moves) = (drag(true), drag(false));
            assert_eq!((moves, moves.1), (stops, 2), "{name}");
        }
        // A wheel is above its level.
        let mut drag = |stops| {
            let centre = tab.rails[13].left_top() + vec2(44.0, -50.0);
            tab.drag(centre, centre + vec2(20.0, 10.0), stops);
            (tab.event().fx.wheels.gain, tab.steps())
        };
        let (stops, moves) = (drag(true), drag(false));
        assert!(moves == stops && moves.1 == 1 && moves.0[0] > 1.2, "{moves:?} instead of {stops:?}");
        // Nor does the tab cut what is done in a window.
        let threshold = tab.noise_gate()[0][0];
        tab.drag(threshold.lerp_inside(vec2(0.2, 0.5)), threshold.lerp_inside(vec2(0.8, 0.5)), false);
        assert_eq!(tab.steps(), 1);
    }

    #[test]
    fn a_double_click_on_the_rail_or_the_number_resets_a_slider() {
        let mut tab = Driven::new(|_| {});
        for (index, (name, get)) in SLIDERS.iter().enumerate() {
            let neutral = if *name == "Ombres" { 0.0 } else { get(tab.event()) };
            for on_the_rail in [true, false] {
                let slider = if on_the_rail { tab.rails[index] } else { tab.numbers[index] };
                tab.double_click(slider.lerp_inside(vec2(0.8, 0.5)));
                assert!((get(tab.event()) - neutral).abs() < 1e-3, "{name}, on the rail: {on_the_rail}");
                tab.steps();
            }
        }
        // What is greyed out stays as it is.
        let key = &mut tab.editor.project.event_mut(tab.id).unwrap().fx.key;
        (key.enabled, key.spill) = (false, 0.2);
        tab.frame(vec![]);
        tab.double_click(tab.rails[16].center());
        assert_eq!((tab.event().fx.key.spill, tab.steps()), (0.2, 0));
    }

    #[test]
    fn the_level_of_the_highlights_is_set_with_its_slider() {
        let mut tab = Driven::new(|_| {});
        let rail = tab.rails[13];
        // From 0 to 4, along the rail.
        for (x, wanted) in [(0.25, 1.0), (0.5, 2.0), (0.75, 3.0)] {
            tab.click(rail.lerp_inside(vec2(x, 0.5)));
            let level = tab.event().fx.wheels.gain[0];
            assert!((level - wanted).abs() < 0.4, "{level} instead of {wanted}");
        }
    }

    #[test]
    fn a_keyframe_set_while_playing_is_where_the_cursor_stops() {
        let (before, at) = (Time::from_millis(1800), Time::from_secs(2));
        let mut tab = Driven::new(|event| {
            let (time, interpolation) = (before, Interpolation::Linear);
            event.transform_keys = vec![TransformKey { time, transform: event.transform, interpolation }];
            event.fx_keys = vec![FxKey { time, fx: event.fx, interpolation }];
        });
        // The horizontal position, then the exposure.
        for index in [0, 5] {
            // Almost still, between two of the 25 frames of a second.
            let mut clock = crate::transport::PlaybackClock::default();
            clock.start(Instant::now(), Time::from_millis(2013), 0.001);
            tab.editor.set_clock(Box::new(clock));
            let [from, to] = [0.7, 0.9].map(|x| tab.rails[index].lerp_inside(vec2(x, 0.5)));
            tab.drag(from, to, true);
            assert_eq!((tab.editor.is_playing(), tab.editor.cursor), (false, at));
        }
        assert_eq!(tab.event().transform_keys.iter().map(|key| key.time).collect::<Vec<_>>(), [before, at]);
        assert_eq!(tab.event().fx_keys.iter().map(|key| key.time).collect::<Vec<_>>(), [before, at]);
    }

    #[test]
    fn a_drag_is_one_undo_step_after_something_was_typed() {
        let mut tab = Driven::new(|_| {});
        for (number, rail) in [(5, 0), (5, 6), (15, 16), (19, 18), (13, 11)] {
            tab.type_and_drag(tab.numbers[number].center(), tab.rails[rail]);
            assert_eq!(tab.steps(), 2, "{}, then {}", SLIDERS[number].0, SLIDERS[rail].0);
        }
        // The ceiling of the limiter, in a tab on the right.
        tab.editor.project.master.limiter.enabled = true;
        let root = egui_dock::NodeIndex::root();
        tab.dock.main_surface_mut().split_right(root, 0.8, vec![dock::Tab::MasterBus]);
        (0..3).for_each(|_| tab.frame(vec![]));
        let ceiling = *tab.numbers.iter().find(|number| number.left() > 560.0).unwrap();
        tab.type_and_drag(ceiling.center(), tab.rails[5]);
        assert_eq!(tab.steps(), 2, "master bus");

        let [rails, numbers] = tab.noise_gate();
        tab.type_and_drag(numbers[0].center(), rails[1]);
        assert_eq!(tab.steps(), 2, "noise gate");

        // The text of a title is above its font and its size.
        let mut editor = Editor::default();
        editor.insert_generated(EventContent::default_text(), None, None);
        let title = editor.project.all_events().next().unwrap().id;
        editor.select_only(title);
        let mut tab = Driven::showing(editor);
        tab.type_and_drag(tab.rails[0].left_top() + vec2(20.0, -50.0), tab.rails[0]);
        let is_typed = matches!(&tab.event().content, EventContent::Text { text, .. } if text.contains("0.3"));
        assert!(is_typed && tab.steps() == 2);
    }

    #[test]
    fn a_level_of_a_wheel_keeps_its_tint() {
        let mut tab = Driven::new(|event| event.fx.wheels.gain = [1.2, 1.1, 1.0]);
        let is_tinted = |tab: &Driven| {
            let [red, green, blue] = tab.event().fx.wheels.gain;
            (red - green - 0.1).abs() < 1e-3 && (green - blue - 0.1).abs() < 1e-3
        };
        // Each key counts, without Enter: a click elsewhere may show another clip first.
        tab.click(tab.numbers[13].center());
        "0,95".chars().for_each(|letter| tab.frame(vec![Input::Text(letter.to_string())]));
        assert!(is_tinted(&tab) && (tab.event().fx.wheels.gain[1] - 0.95).abs() < 1e-3);
        // To the end and back.
        let [start, middle] = [0.0, 0.5].map(|x| tab.rails[13].lerp_inside(vec2(x, 0.5)));
        tab.button(middle, true);
        tab.frame(vec![Input::PointerMoved(start)]);
        assert!(!is_tinted(&tab));
        tab.button(middle, false);
        assert!(is_tinted(&tab));
        assert_eq!(tab.steps(), 2);
        // The first click of the two sends the level near the end.
        tab.double_click(tab.rails[13].lerp_inside(vec2(0.05, 0.5)));
        assert!(is_tinted(&tab) && (tab.event().fx.wheels.gain[1] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_number_is_an_undo_step_once_it_is_typed() {
        // Balances whose level is not exactly the number shown.
        let mut tab = Driven::new(|event| event.fx.wheels.gain = [1.2, 1.1, 1.0]);
        for (index, (name, get)) in SLIDERS.iter().enumerate() {
            let before = tab.editor.project.clone();
            tab.click(tab.numbers[index].center());
            tab.click(pos2(650.0, 1350.0));
            assert!(tab.editor.project == before, "{name}");
            assert_eq!(tab.steps(), 0, "{name}");

            // Sizes do not go down to 1 %.
            let is_size = ["Échelle X", "Échelle Y", "Largeur", "Hauteur"].contains(name);
            let numbers = if is_size { ["30", "40"] } else { ["0.3", "0.4"] };
            numbers.iter().for_each(|number| tab.write(tab.numbers[index].center(), number));
            let typed: f32 = numbers[1].parse().unwrap();
            assert!((get(tab.event()) - typed).abs() < 1e-3, "{name}: {}", get(tab.event()));
            assert_eq!(tab.steps(), 2, "{name}");
        }
    }
}
