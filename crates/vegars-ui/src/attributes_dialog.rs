//! "Coller les attributs" window: choose which attributes of the copied
//! events the selected ones take.

use egui::RichText;
use vegars_core::ops::AttributeSet;
use vegars_core::TrackKind;

use crate::editor::Editor;
use crate::theme;

#[derive(Default)]
pub struct AttributesDialog {
    open: bool,
    /// Kept from one use to the next.
    chosen: AttributeSet,
}

/// The attributes that can go from the copied events to the selected ones:
/// each kind of event only receives from its own kind.
pub fn available(editor: &Editor) -> AttributeSet {
    let both = |kind| {
        let copied = editor.clipboard.as_ref().and_then(|clipboard| clipboard.model(kind));
        copied.filter(|_| !editor.selected_of_kind(kind).is_empty())
    };
    let (video, audio) = (both(TrackKind::Video), both(TrackKind::Audio));
    AttributeSet {
        fx: video.is_some(),
        pan_crop: video.is_some_and(|event| event.content != vegars_core::EventContent::Adjustment),
        level: video.is_some() || audio.is_some(),
        speed: [video, audio].into_iter().flatten().any(|event| !event.content.is_generated()),
    }
}

/// The attributes that are both chosen and available.
fn common(chosen: AttributeSet, available: AttributeSet) -> AttributeSet {
    AttributeSet {
        fx: chosen.fx && available.fx,
        pan_crop: chosen.pan_crop && available.pan_crop,
        level: chosen.level && available.level,
        speed: chosen.speed && available.speed,
    }
}

impl AttributesDialog {
    /// Show the window if it is open or was just asked for; call once per frame.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if std::mem::take(&mut editor.attributes_requested) {
            self.open = true;
        }
        if !self.open {
            return;
        }
        if editor.selection().is_empty() || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.open = false;
            return;
        }
        egui::Window::new("Coller les attributs")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| self.contents(ui, editor));
    }

    fn contents(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        ui.set_min_width(320.0);
        let copied = editor.clipboard.as_ref().map_or_else(Vec::new, |clipboard| {
            let models = [TrackKind::Video, TrackKind::Audio].map(|kind| clipboard.model(kind));
            let mut names: Vec<String> = models.into_iter().flatten().map(|event| event.name.clone()).collect();
            names.dedup();
            names
        });
        let count = editor.selection().len();
        let targets = if count == 1 { "1 événement".to_owned() } else { format!("{count} événements") };
        ui.label(RichText::new(format!("De « {} » vers {targets}", copied.join(" », « "))).color(theme::TEXT_DIM));
        ui.add_space(4.0);

        let available = available(editor);
        for (chosen, enabled, text) in [
            (&mut self.chosen.fx, available.fx, "Effets de l'événement (couleurs, LUT, fond vert, masque, flou)"),
            (&mut self.chosen.pan_crop, available.pan_crop, "Recadrage (Pan/Crop) et ses points clés"),
            (&mut self.chosen.level, available.level, "Niveau et enveloppe"),
            (&mut self.chosen.speed, available.speed, "Vitesse, vélocité et hauteur (Pitch)"),
        ] {
            // What cannot apply is shown unticked, without forgetting the choice.
            let mut ticked = *chosen && enabled;
            let response = ui.add_enabled(enabled, egui::Checkbox::new(&mut ticked, text));
            if response.changed() {
                *chosen = ticked;
            }
            response.on_disabled_hover_text("Ne s'applique pas entre les événements copiés et sélectionnés");
        }

        ui.separator();
        ui.horizontal(|ui| {
            let applied = common(self.chosen, available);
            let nothing = AttributeSet { fx: false, pan_crop: false, level: false, speed: false };
            let apply = egui::Button::new(RichText::new("Appliquer").strong());
            if ui.add_enabled(applied != nothing, apply).clicked() {
                editor.paste_attributes(applied);
                self.open = false;
            }
            if ui.button("Annuler").clicked() {
                self.open = false;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::EventContent;

    use super::*;

    #[test]
    fn only_what_makes_sense_between_the_events_is_offered() {
        let all = AttributeSet::default();
        let nothing = AttributeSet { fx: false, pan_crop: false, level: false, speed: false };
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.insert_generated(EventContent::default_text(), None, None);
        let ids = |editor: &Editor, track: usize, wanted: fn(&EventContent) -> bool| {
            let events = editor.project.tracks[track].events.iter();
            events.filter(|event| wanted(&event.content)).map(|event| event.id).collect::<Vec<_>>()
        };
        let pictures = ids(&editor, 1, |content| !content.is_generated());
        let titles = ids(&editor, 0, EventContent::is_generated);
        let sounds = ids(&editor, 2, |_| true);
        assert_eq!(available(&editor), nothing);

        // A picture and its sound were copied.
        editor.set_selection(vec![pictures[0]]);
        editor.copy_selection();
        editor.set_selection(vec![pictures[1]]);
        assert_eq!(available(&editor), all);
        editor.set_selection(vec![sounds[1]]);
        assert_eq!(available(&editor), AttributeSet { fx: false, pan_crop: false, ..all });

        // Only a title was.
        editor.set_selection(titles);
        editor.copy_selection();
        editor.set_selection(vec![pictures[1]]);
        assert_eq!(available(&editor), AttributeSet { speed: false, ..all });
        editor.set_selection(vec![sounds[1]]);
        assert_eq!(available(&editor), nothing);

        let chosen = AttributeSet { level: false, ..all };
        assert_eq!(common(chosen, AttributeSet { speed: false, ..all }), AttributeSet { speed: false, ..chosen });
    }

    /// One frame of the window, with a click at `click` if there is one.
    fn frame(ctx: &egui::Context, dialog: &mut AttributesDialog, editor: &mut Editor, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| dialog.ui(ui.ctx(), editor)).drop_without_applying_deltas();
    }

    #[test]
    fn the_window_opens_on_request_and_closes_with_escape_or_without_a_selection() {
        let ctx = egui::Context::default();
        let mut dialog = AttributesDialog::default();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        frame(&ctx, &mut dialog, &mut editor, vec![]);
        assert!(!dialog.open);

        editor.select_all();
        editor.copy_selection();
        editor.ask_attributes();
        frame(&ctx, &mut dialog, &mut editor, vec![]);
        assert!(dialog.open && !editor.attributes_requested);
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, &mut dialog, &mut editor, vec![escape]);
        assert!(!dialog.open);

        editor.ask_attributes();
        frame(&ctx, &mut dialog, &mut editor, vec![]);
        editor.clear_selection();
        frame(&ctx, &mut dialog, &mut editor, vec![]);
        assert!(!dialog.open);
    }
}
