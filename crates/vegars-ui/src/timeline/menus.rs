//! Right-click menus of the time area: on an event, or on an empty spot.

use std::time::Instant;

use egui::{Button, Ui};
use vegars_core::{Channels, Edit, Event, EventContent, EventId, FadeCurve, Time};

use super::curves::{self, PointRef};
use super::markers::{self, Mark};
use crate::editor::Editor;
use crate::panels::video_fx;
use crate::shortcuts::{self, Action};
use crate::trimmer::TrimRequest;

/// What was under the pointer when the context menu was opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContextTarget {
    Event(EventId),
    /// An empty spot: the track under the pointer, if any, and the time.
    Lane {
        track_index: Option<usize>,
        time: Time,
    },
    /// A marker or a region (see [`super::markers::menu`]).
    Mark(Mark),
    /// A point of an envelope (see [`super::curves::menu`]).
    Point(PointRef),
}

/// Fade curves offered by the event menu, with their French names.
pub const CURVE_CHOICES: [(FadeCurve, &str); 5] = [
    (FadeCurve::Linear, "Linéaire"),
    (FadeCurve::Smooth, "Douce"),
    (FadeCurve::Fast, "Rapide"),
    (FadeCurve::Slow, "Lente"),
    (FadeCurve::Sharp, "Nette"),
];

/// Show the menu of `target`. Returns the marker or region to rename, if asked for.
pub fn show(ui: &mut Ui, editor: &mut Editor, target: ContextTarget, now: Instant) -> Option<Mark> {
    match target {
        ContextTarget::Event(_) => event_menu(ui, editor, now),
        ContextTarget::Lane { track_index, time } => lane_menu(ui, editor, track_index, time),
        ContextTarget::Point(point) => curves::menu(ui, editor, point),
        ContextTarget::Mark(mark) => return markers::menu(ui, editor, mark, now).then_some(mark),
    }
    None
}

/// A menu entry with its keyboard shortcut on the right.
pub(super) fn entry(ui: &mut Ui, text: &str, shortcut: &str) -> bool {
    let clicked = ui.add(Button::new(text).shortcut_text(shortcut)).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// Menu of an event. It acts on the selection, which contains the event
/// that was right-clicked.
fn event_menu(ui: &mut Ui, editor: &mut Editor, now: Instant) {
    for (text, action) in [
        ("Couper", Action::Cut),
        ("Copier", Action::Copy),
        ("Coller au curseur", Action::Paste),
        ("Coller les attributs...", Action::PasteAttributes),
        ("Dupliquer", Action::Duplicate),
    ] {
        if entry(ui, text, &editor.keymap.text(action)) {
            shortcuts::run(editor, action, now);
        }
    }
    ui.separator();
    if entry(ui, "Découper au curseur", &editor.keymap.text(Action::Split)) {
        shortcuts::run(editor, Action::Split, now);
    }
    if entry(ui, "Rogner le début au curseur", &editor.keymap.text(Action::TrimStart)) {
        editor.trim_to_cursor(now, true);
    }
    if entry(ui, "Rogner la fin au curseur", &editor.keymap.text(Action::TrimEnd)) {
        editor.trim_to_cursor(now, false);
    }
    if entry(ui, "Supprimer", &editor.keymap.text(Action::Delete)) {
        editor.delete_selection();
    }
    ui.separator();
    if entry(ui, "Grouper", &editor.keymap.text(Action::Group)) {
        editor.group_selection();
    }
    if entry(ui, "Dégrouper", &editor.keymap.text(Action::Ungroup)) {
        editor.ungroup_selection();
    }
    let hint = "Rend ces événements dans un fichier qui prend leur place, pour alléger la lecture.\n\
                Le fichier est opaque : ce qui est transparent devient noir.";
    let button = Button::new("Précomposer la sélection...").shortcut_text(editor.keymap.text(Action::Precompose));
    if ui.add(button).on_hover_text(hint).clicked() {
        shortcuts::run(editor, Action::Precompose, now);
        ui.close();
    }
    ui.separator();
    if entry(ui, "Inverser le sens de lecture", "") {
        editor.apply(Edit::ReverseEvents { ids: editor.selection().to_vec() });
    }
    let sounds = editor.selected_of_kind(vegars_core::TrackKind::Audio);
    if !sounds.is_empty() {
        let mut kept = sounds.iter().all(|id| editor.project.event(*id).is_some_and(|event| event.preserve_pitch));
        let hint = "Quand l'événement est étiré (Ctrl + glisser un bord), le son garde sa hauteur";
        if ui.checkbox(&mut kept, "Conserver la hauteur (Pitch)").on_hover_text(hint).changed() {
            editor.toggle_preserve_pitch();
            ui.close();
        }
    }
    sound_menu(ui, editor);
    let pictures: Vec<_> = editor
        .selected_of_kind(vegars_core::TrackKind::Video)
        .into_iter()
        .filter(|id| editor.project.event(*id).is_some_and(|event| event.content == EventContent::Media))
        .collect();
    if !pictures.is_empty() {
        let hint = "L'image sous le curseur reste affichée jusqu'à la fin de l'événement.\nLe son continue.";
        let button = Button::new("Figer l'image au curseur").shortcut_text(editor.keymap.text(Action::FreezeFrame));
        if ui.add(button).on_hover_text(hint).clicked() {
            editor.freeze_frame(now);
            ui.close();
        }
        for (text, fill) in [("Ajuster au cadre", false), ("Remplir le cadre", true)] {
            if entry(ui, text, "") {
                video_fx::frame_pictures(editor, &pictures, fill, now);
            }
        }
        let mut animated =
            pictures.iter().all(|id| editor.project.event(*id).is_some_and(|event| !event.velocity.is_empty()));
        let hint = "Fait varier la vitesse de l'image, de -100 % à 300 % ; 0 % fige l'image.\n\
                    Glissez la ligne verte, double-cliquez pour ajouter un point.\n\
                    Le son garde sa vitesse.";
        if ui.checkbox(&mut animated, "Enveloppe de vélocité").on_hover_text(hint).changed() {
            if animated {
                editor.apply(Edit::AddVelocity { ids: pictures });
                // It would be confusing not to see what was just added.
                editor.show_envelopes = true;
            } else {
                editor.apply(Edit::ClearVelocity { ids: pictures });
            }
            ui.close();
        }
    }
    if entry(ui, "Réinitialiser la vitesse (1.0x)", "") {
        editor.apply(Edit::ResetRate { ids: editor.selection().to_vec() });
    }
    if entry(ui, "Réinitialiser le niveau et l'enveloppe", "") {
        editor.apply(Edit::ResetLevel { ids: editor.selection().to_vec() });
    }
    ui.menu_button("Courbe de fondu", |ui| {
        for (curve, name) in CURVE_CHOICES {
            if entry(ui, name, "") {
                editor.apply(Edit::SetFadeCurves { ids: editor.selection().to_vec(), curve });
            }
        }
    });
    if let Some(media) = editor.selected_media() {
        ui.separator();
        if entry(ui, "Ouvrir dans le Trimmer", "") {
            let event = editor.selection().first().and_then(|id| editor.project.event(*id));
            editor.trim_request = event.and_then(|event| TrimRequest::of_event(editor, event));
        }
        if entry(ui, "Relocaliser le média...", "") {
            editor.relinks.requested = Some(media);
        }
    }
}

/// Channels offered by the event menu, with their French names.
pub const CHANNEL_CHOICES: [(Channels, &str); 3] = [
    (Channels::Both, "Stéréo, comme dans le fichier"),
    (Channels::Left, "Gauche, des deux côtés"),
    (Channels::Right, "Droit, des deux côtés"),
];

/// What is heard of the sounds of the selection.
fn sound_menu(ui: &mut Ui, editor: &mut Editor) {
    let sounds = editor.target_sounds();
    if sounds.is_empty() {
        return;
    }
    let all = |editor: &Editor, wanted: &dyn Fn(&Event) -> bool| {
        sounds.iter().all(|id| editor.project.event(*id).is_some_and(wanted))
    };
    let mut muted = all(editor, &|event| event.muted);
    let hint = "Pour ce clip seulement : la piste et les autres clips continuent";
    if ui.checkbox(&mut muted, "Couper le son du clip").on_hover_text(hint).changed() {
        editor.apply(Edit::SetMuted { ids: sounds.clone(), muted });
        ui.close();
    }
    ui.menu_button("Canal", |ui| {
        for (channels, name) in CHANNEL_CHOICES {
            let current = all(editor, &|event| event.channels == channels);
            if ui.radio(current, name).clicked() {
                if !current {
                    editor.apply(Edit::SetChannels { ids: sounds.clone(), channels });
                }
                ui.close();
            }
        }
    });
}

/// Menu of an empty spot of the timeline.
fn lane_menu(ui: &mut Ui, editor: &mut Editor, track_index: Option<usize>, time: Time) {
    if entry(ui, "Coller ici", "") {
        let onto = track_index.and_then(|index| editor.project.tracks.get(index)).map(|track| track.id);
        editor.paste(time, onto);
    }
    ui.separator();
    if entry(ui, "Insérer un événement de réglage", "") {
        editor.insert_generated(EventContent::Adjustment, track_index, Some(time));
    }
    if entry(ui, "Insérer une couleur unie", "") {
        editor.insert_generated(EventContent::default_solid_color(), track_index, Some(time));
    }
    if entry(ui, "Insérer un texte / titre", "") {
        editor.insert_generated(EventContent::default_text(), track_index, Some(time));
    }
    ui.separator();
    if entry(ui, "Insérer un marqueur ici", &editor.keymap.text(Action::Marker)) {
        editor.apply(Edit::AddMarker { time, label: String::new() });
    }
    if entry(ui, "Tout sélectionner", &editor.keymap.text(Action::SelectAll)) {
        editor.select_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fade_curve_is_offered_once() {
        for curve in FadeCurve::ALL {
            assert_eq!(CURVE_CHOICES.iter().filter(|(choice, _)| *choice == curve).count(), 1);
        }
    }
}
