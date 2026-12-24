//! "Raccourcis clavier" window: the list of the commands, whose shortcuts can
//! be changed.

use egui::{Event, Key, RichText, Ui};

use crate::editor::Editor;
use crate::shortcut_keys::{fixed, is_modifier, Keymap, Shortcut, COMMANDS, FIXED};
use crate::theme;

/// What the window is waiting for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// The keys of the command at this index.
    Keys(usize),
    /// An answer: the keys chosen for a command belong to another one.
    Taken { index: usize, shortcut: Shortcut, owner: usize },
}

#[derive(Default)]
pub struct ShortcutsDialog {
    open: bool,
    filter: String,
    step: Option<Step>,
    /// Why the last keys were refused.
    refusal: Option<String>,
}

/// The combination pressed during this frame, if any.
fn pressed(ctx: &egui::Context) -> Option<Shortcut> {
    ctx.input_mut(|input| {
        let position = input.events.iter().position(|event| {
            match event {
                // Held for the key to come.
                Event::Key { key, pressed, .. } => *pressed && !is_modifier(*key),
                // The window system announces these in its own way.
                Event::Copy | Event::Cut | Event::Paste(_) => true,
                _ => false,
            }
        })?;
        Some(match input.events.remove(position) {
            Event::Key { key, modifiers, .. } => Shortcut::new(modifiers, key),
            Event::Copy => FIXED[1].0,
            Event::Cut => FIXED[0].0,
            _ => FIXED[2].0,
        })
    })
}

impl ShortcutsDialog {
    pub fn show_window(&mut self) {
        *self = Self { open: true, ..Self::default() };
    }

    /// Take the keys chosen for the command at `index`.
    fn choose(&mut self, keymap: &mut Keymap, index: usize, shortcut: Shortcut) {
        self.step = None;
        self.refusal = None;
        if shortcut.key == Key::Escape {
            return;
        }
        if let Some(name) = fixed(shortcut) {
            self.refusal = Some(format!("{} est réservé : {name}", shortcut.label()));
            return;
        }
        match keymap.owner(shortcut).filter(|owner| *owner != index) {
            Some(owner) => self.step = Some(Step::Taken { index, shortcut, owner }),
            None => keymap.set(index, shortcut),
        }
    }

    /// Show the window if it is open; call once per frame.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if self.open {
            if let Some(Step::Keys(index)) = self.step {
                if let Some(shortcut) = pressed(ctx) {
                    self.choose(&mut editor.keymap, index, shortcut);
                }
            }
            let mut open = true;
            egui::Window::new("Raccourcis clavier")
                .open(&mut open)
                .collapsible(false)
                .default_size([520.0, 560.0])
                .show(ctx, |ui| self.contents(ui, &mut editor.keymap));
            if !open {
                *self = Self::default();
            }
        }
        editor.choosing_shortcut = matches!(self.step, Some(Step::Keys(_)));
    }

    fn contents(&mut self, ui: &mut Ui, keymap: &mut Keymap) {
        ui.horizontal(|ui| {
            ui.label("Rechercher");
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(200.0));
            let changed = (0..COMMANDS.len()).any(|index| !keymap.is_default(index));
            if ui.add_enabled(changed, egui::Button::new("Tout réinitialiser")).clicked() {
                *keymap = Keymap::default();
                (self.step, self.refusal) = (None, None);
            }
        });
        // Always one line of the same height: the list must not move.
        ui.horizontal(|ui| match (self.step, &self.refusal) {
            (Some(Step::Taken { index, shortcut, owner }), _) => {
                let text = format!("{} sert déjà à « {} ».", shortcut.label(), COMMANDS[owner].name);
                ui.colored_label(theme::METER_MID, text);
                if ui.button("Remplacer").clicked() {
                    keymap.set(index, shortcut);
                    self.step = None;
                }
                if ui.button("Annuler").clicked() {
                    self.step = None;
                }
            }
            (Some(Step::Keys(index)), _) => {
                let text = format!("Touches pour « {} » ? Échap pour abandonner.", COMMANDS[index].name);
                ui.colored_label(theme::SNAP, text);
            }
            (None, Some(refusal)) => {
                ui.colored_label(theme::METER_HIGH, refusal);
            }
            (None, None) => {
                ui.colored_label(theme::TEXT_DIM, "Cliquez sur un raccourci pour le changer.");
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("shortcuts").num_columns(3).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                self.rows(ui, keymap);
            });
        });
    }

    fn rows(&mut self, ui: &mut Ui, keymap: &mut Keymap) {
        let wanted = self.filter.trim().to_lowercase();
        let matches = |name: &str, keys: &str| {
            wanted.is_empty() || name.to_lowercase().contains(&wanted) || keys.to_lowercase() == wanted
        };
        for (index, command) in COMMANDS.iter().enumerate() {
            let labels: Vec<String> = keymap.of(index).iter().map(|shortcut| shortcut.label()).collect();
            let keys = labels.join("  ou  ");
            if !matches(command.name, &keys) {
                continue;
            }
            ui.label(command.name);
            let (text, color) = if self.step == Some(Step::Keys(index)) {
                ("Appuyez...".to_owned(), theme::SNAP)
            } else if keys.is_empty() {
                ("aucun".to_owned(), theme::TEXT_DIM)
            } else {
                (keys, if keymap.is_default(index) { theme::TEXT } else { theme::ACCENT })
            };
            if ui.add(egui::Button::new(RichText::new(text).color(color)).min_size([170.0, 0.0].into())).clicked() {
                (self.step, self.refusal) = (Some(Step::Keys(index)), None);
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!keymap.of(index).is_empty(), egui::Button::new("Retirer").small()).clicked() {
                    keymap.clear(index);
                }
                let reset = egui::Button::new("Réinitialiser").small();
                if ui.add_enabled(!keymap.is_default(index), reset).clicked() {
                    keymap.reset(index);
                }
            });
            ui.end_row();
        }
        for (shortcut, name) in FIXED {
            if matches(name, &shortcut.label()) {
                ui.colored_label(theme::TEXT_DIM, name);
                ui.colored_label(theme::TEXT_DIM, shortcut.label());
                ui.colored_label(theme::TEXT_DIM, "fixe");
                ui.end_row();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::Modifiers;

    use super::*;
    use crate::shortcuts::Action;

    fn frame(ctx: &egui::Context, dialog: &mut ShortcutsDialog, editor: &mut Editor, events: Vec<Event>) {
        let input = egui::RawInput { events, ..Default::default() };
        let output = ctx.run_ui(input, |ui| dialog.ui(ui.ctx(), editor));
        output.drop_without_applying_deltas();
    }

    fn press(key: Key, modifiers: Modifiers) -> Vec<Event> {
        vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]
    }

    #[test]
    fn a_shortcut_is_chosen_by_pressing_it() {
        let (ctx, mut dialog, mut editor) = (egui::Context::default(), ShortcutsDialog::default(), Editor::default());
        let split = COMMANDS.iter().position(|command| command.id == "split").unwrap();
        dialog.show_window();
        dialog.step = Some(Step::Keys(split));
        frame(&ctx, &mut dialog, &mut editor, vec![]);
        assert!(editor.choosing_shortcut);
        // Ctrl goes down first: it is not the shortcut yet.
        frame(&ctx, &mut dialog, &mut editor, press(Key::ControlLeft, Modifiers::COMMAND));
        assert!(editor.choosing_shortcut);
        frame(&ctx, &mut dialog, &mut editor, press(Key::B, Modifiers::COMMAND));
        assert_eq!(editor.keymap.text(Action::Split), "Ctrl+B");
        assert!(!editor.choosing_shortcut);

        // Taken by another command: nothing changes before the answer.
        dialog.step = Some(Step::Keys(split));
        frame(&ctx, &mut dialog, &mut editor, press(Key::G, Modifiers::NONE));
        assert!(matches!(dialog.step, Some(Step::Taken { index, .. }) if index == split));
        assert_eq!(
            (editor.keymap.text(Action::Split), editor.keymap.text(Action::Group)),
            ("Ctrl+B".into(), "G".into())
        );

        // Reserved, then abandoned.
        dialog.step = Some(Step::Keys(split));
        frame(&ctx, &mut dialog, &mut editor, vec![Event::Copy]);
        assert!(dialog.refusal.as_ref().is_some_and(|text| text.contains("Copier")), "{:?}", dialog.refusal);
        dialog.step = Some(Step::Keys(split));
        frame(&ctx, &mut dialog, &mut editor, press(Key::Escape, Modifiers::NONE));
        assert_eq!((dialog.step, editor.keymap.text(Action::Split)), (None, "Ctrl+B".into()));
    }
}
