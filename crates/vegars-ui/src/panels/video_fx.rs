//! "Event FX / Color Grading" tab: effects of the selected video events
//! (clips, generated media and adjustment events), plus the properties of
//! generated media.
//!
//! The values are stored on the events ([`vegars_core::VideoFx`]). The
//! placeholder preview already applies the colour grade; the GPU shaders will
//! read the same parameters.

use std::hash::{Hash, Hasher};

use egui::{Grid, RichText, Slider, Ui};
use vegars_core::{Edit, EventContent, EventId, TrackKind, Transform2D, VideoFx};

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
const PAN_CROP_CONTROLS: [PanCropControl; 4] = [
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
        label: "Échelle",
        range: (10.0, 500.0),
        neutral: 100.0,
        suffix: " %",
        logarithmic: true,
        get: |transform| transform.scale * 100.0,
        set: |transform, value| transform.scale = value / 100.0,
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

/// Pan/crop of the selected events: position, zoom and rotation of the picture.
fn pan_crop(ui: &mut Ui, editor: &mut Editor, ids: &[EventId], first_id: EventId, current: Transform2D) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Recadrage (Pan/Crop)").strong());
        let reset = ui.add_enabled(!current.is_identity(), egui::Button::new("Réinitialiser").small());
        if reset.clicked() {
            editor.apply(Edit::SetEventTransform { ids: ids.to_vec(), transform: Transform2D::default() });
        }
    });
    Grid::new("pan_crop_controls").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
        for control in &PAN_CROP_CONTROLS {
            ui.label(control.label);
            let mut value = (control.get)(&current);
            let slider = Slider::new(&mut value, control.range.0..=control.range.1)
                .suffix(control.suffix)
                .max_decimals(1)
                .logarithmic(control.logarithmic);
            let response = ui.add(slider).on_hover_text("Double-clic pour revenir à la valeur neutre");
            if response.double_clicked() {
                value = control.neutral;
            }
            if response.changed() || response.double_clicked() {
                let mut transform = current;
                (control.set)(&mut transform, value);
                editor.apply_live(
                    Edit::SetEventTransform { ids: ids.to_vec(), transform },
                    gesture_key(control.label, first_id),
                );
            }
            if response.drag_stopped() || response.lost_focus() {
                editor.end_live();
            }
            ui.end_row();
        }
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

pub fn show(ui: &mut Ui, editor: &mut Editor) {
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

        generated_properties(ui, editor, first.id, &first.content);
        if first.content != EventContent::Adjustment {
            pan_crop(ui, editor, &ids, first.id, first.transform);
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

/// Colour and text properties of generated media.
fn generated_properties(ui: &mut Ui, editor: &mut Editor, id: EventId, content: &EventContent) {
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
        EventContent::Text { text, size, color, position } => {
            ui.separator();
            Grid::new("title_properties").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Texte");
                finished |= ui.text_edit_singleline(text).lost_focus();
                ui.end_row();
                ui.label("Taille");
                finished |= ui.add(Slider::new(size, 0.02..=0.6).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Couleur");
                ui.color_edit_button_srgba_unmultiplied(color);
                ui.end_row();
                ui.label("Position X");
                finished |= ui.add(Slider::new(&mut position[0], 0.0..=1.0).max_decimals(2)).drag_stopped();
                ui.end_row();
                ui.label("Position Y");
                finished |= ui.add(Slider::new(&mut position[1], 0.0..=1.0).max_decimals(2)).drag_stopped();
                ui.end_row();
            });
            "title"
        }
    };
    if edited != *content {
        editor.apply_live(Edit::SetEventContent { id, content: edited }, gesture_key(key, id));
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
        assert_eq!(transform, Transform2D { position: [1.0, 1.0], scale: 5.0, rotation: 180.0 });
        assert_eq!(transform, transform.clamped());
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
