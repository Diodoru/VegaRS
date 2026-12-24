//! The keyboard shortcuts: the commands they run, their default keys, and
//! those the user chose instead.

use std::collections::BTreeMap;

use egui::{Key, Modifiers};

use crate::shortcuts::{Action, FileAction};

/// A combination of keys. `Ctrl` stands for the command key of the platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Key,
}

const fn plain(key: Key) -> Shortcut {
    Shortcut { ctrl: false, alt: false, shift: false, key }
}

const fn ctrl(key: Key) -> Shortcut {
    Shortcut { ctrl: true, ..plain(key) }
}

const fn ctrl_shift(key: Key) -> Shortcut {
    Shortcut { ctrl: true, shift: true, ..plain(key) }
}

const fn alt(key: Key) -> Shortcut {
    Shortcut { alt: true, ..plain(key) }
}

const fn alt_shift(key: Key) -> Shortcut {
    Shortcut { alt: true, shift: true, ..plain(key) }
}

/// Whether `key` is held with others, and does nothing alone.
pub fn is_modifier(key: Key) -> bool {
    use Key::{AltLeft, AltRight, ControlLeft, ControlRight, ShiftLeft, ShiftRight, SuperLeft, SuperRight};
    matches!(key, ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft | SuperRight)
}

impl Shortcut {
    /// The combination of a key event.
    pub fn new(modifiers: Modifiers, key: Key) -> Self {
        Self { ctrl: modifiers.command, alt: modifiers.alt, shift: modifiers.shift, key }
    }

    pub fn modifiers(self) -> Modifiers {
        let mut modifiers = Modifiers::NONE;
        for (held, modifier) in
            [(self.ctrl, Modifiers::COMMAND), (self.alt, Modifiers::ALT), (self.shift, Modifiers::SHIFT)]
        {
            if held {
                modifiers |= modifier;
            }
        }
        modifiers
    }

    fn modifier_count(self) -> usize {
        [self.ctrl, self.alt, self.shift].into_iter().filter(|held| *held).count()
    }

    fn join(self, names: [&str; 3], key: &str) -> String {
        let held = [(self.ctrl, names[0]), (self.alt, names[1]), (self.shift, names[2])];
        let mut parts: Vec<&str> = held.into_iter().filter(|(held, _)| *held).map(|(_, name)| name).collect();
        parts.push(key);
        parts.join("+")
    }

    /// As written in the configuration: `Ctrl+Shift+S`.
    fn to_text(self) -> String {
        self.join(["Ctrl", "Alt", "Shift"], self.key.name())
    }

    fn parse(text: &str) -> Option<Self> {
        let (modifiers, key) = match text.rsplit_once('+') {
            // The key can be "+" itself.
            Some((modifiers, "")) => (modifiers.strip_suffix('+').unwrap_or_default(), "+"),
            Some((modifiers, key)) => (modifiers, key),
            None => ("", text),
        };
        let mut shortcut = plain(Key::from_name(key).filter(|key| !is_modifier(*key))?);
        for modifier in modifiers.split('+').filter(|modifier| !modifier.is_empty()) {
            match modifier {
                "Ctrl" => shortcut.ctrl = true,
                "Alt" => shortcut.alt = true,
                "Shift" => shortcut.shift = true,
                _ => return None,
            }
        }
        Some(shortcut)
    }

    /// For the user, in French: `Ctrl+Maj+S`.
    pub fn label(self) -> String {
        let key = match self.key {
            Key::ArrowLeft => "Gauche",
            Key::ArrowRight => "Droite",
            Key::ArrowUp => "Haut",
            Key::ArrowDown => "Bas",
            Key::Space => "Espace",
            Key::Enter => "Entrée",
            Key::Delete => "Suppr",
            Key::Backspace => "Retour arrière",
            Key::Insert => "Inser",
            Key::Home => "Début",
            Key::End => "Fin",
            Key::PageUp => "Page préc.",
            Key::PageDown => "Page suiv.",
            other => other.symbol_or_name(),
        };
        self.join(["Ctrl", "Alt", "Maj"], key)
    }
}

/// Something a shortcut can run.
pub struct Command {
    /// Name in the configuration: never change it.
    pub id: &'static str,
    /// Name for the user.
    pub name: &'static str,
    pub action: Action,
    pub defaults: &'static [Shortcut],
}

const fn command(id: &'static str, name: &'static str, action: Action, defaults: &'static [Shortcut]) -> Command {
    Command { id, name, action, defaults }
}

/// Every command, in the order they are listed to the user.
pub const COMMANDS: &[Command] = &[
    command("open", "Ouvrir un projet", Action::File(FileAction::Open), &[ctrl(Key::O)]),
    command("save", "Enregistrer", Action::File(FileAction::Save), &[ctrl(Key::S)]),
    command("save_as", "Enregistrer sous", Action::File(FileAction::SaveAs), &[ctrl_shift(Key::S)]),
    command("render", "Rendre en tant que", Action::File(FileAction::Render), &[]),
    command("import_media", "Importer des médias", Action::File(FileAction::ImportMedia), &[ctrl(Key::I)]),
    command("collect", "Rassembler le projet et ses médias", Action::File(FileAction::Collect), &[]),
    command("import_subtitles", "Importer des sous-titres", Action::File(FileAction::ImportSubtitles), &[]),
    command("export_subtitles", "Exporter les sous-titres", Action::File(FileAction::ExportSubtitles), &[]),
    command("undo", "Annuler", Action::Undo, &[ctrl(Key::Z)]),
    command("redo", "Rétablir", Action::Redo, &[ctrl_shift(Key::Z), ctrl(Key::Y)]),
    command("paste_attributes", "Coller les attributs", Action::PasteAttributes, &[ctrl_shift(Key::V)]),
    command("duplicate", "Dupliquer", Action::Duplicate, &[ctrl(Key::D)]),
    command("select_all", "Tout sélectionner", Action::SelectAll, &[ctrl(Key::A)]),
    command("delete", "Supprimer", Action::Delete, &[plain(Key::Delete)]),
    command("delete_close", "Supprimer et refermer", Action::DeleteAndClose, &[ctrl(Key::Delete)]),
    command("select_to_end", "Sélectionner jusqu'à la fin", Action::SelectToEnd, &[ctrl_shift(Key::A)]),
    command("nudge_left", "Décaler d'une image à gauche", Action::Nudge(-1), &[alt(Key::ArrowLeft)]),
    command("nudge_right", "Décaler d'une image à droite", Action::Nudge(1), &[alt(Key::ArrowRight)]),
    command("nudge_left_10", "Décaler de dix images à gauche", Action::Nudge(-10), &[alt_shift(Key::ArrowLeft)]),
    command("nudge_right_10", "Décaler de dix images à droite", Action::Nudge(10), &[alt_shift(Key::ArrowRight)]),
    command("split", "Découper au curseur", Action::Split, &[plain(Key::S)]),
    command("trim_start", "Rogner le début au curseur", Action::TrimStart, &[alt(Key::OpenBracket)]),
    command("trim_end", "Rogner la fin au curseur", Action::TrimEnd, &[alt(Key::CloseBracket)]),
    command("freeze_frame", "Figer l'image au curseur", Action::FreezeFrame, &[]),
    command("group", "Grouper", Action::Group, &[plain(Key::G)]),
    command("ungroup", "Dégrouper", Action::Ungroup, &[plain(Key::U)]),
    command("precompose", "Précomposer la sélection", Action::Precompose, &[]),
    command("snapshot", "Capturer l'image", Action::Snapshot, &[]),
    command("marker", "Insérer un marqueur", Action::Marker, &[plain(Key::M)]),
    command("region", "Insérer une région", Action::Region, &[plain(Key::R)]),
    command("play_return", "Lecture / arrêt et retour au curseur", Action::PlayReturn, &[plain(Key::Space)]),
    command("play_stay", "Lecture / pause sur place", Action::PlayStay, &[plain(Key::Enter)]),
    command("shuttle_reverse", "Lecture arrière", Action::ShuttleReverse, &[plain(Key::J)]),
    command("pause", "Pause", Action::Pause, &[plain(Key::K)]),
    command("shuttle_forward", "Lecture avant", Action::ShuttleForward, &[plain(Key::L)]),
    command("previous_frame", "Image précédente", Action::StepFrames(-1), &[plain(Key::ArrowLeft)]),
    command("next_frame", "Image suivante", Action::StepFrames(1), &[plain(Key::ArrowRight)]),
    command("go_to_start", "Aller au début", Action::GoToStart, &[plain(Key::Home)]),
    command("go_to_end", "Aller à la fin", Action::GoToEnd, &[plain(Key::End)]),
    command("previous_cut", "Coupe précédente", Action::PreviousCut, &[ctrl(Key::ArrowLeft)]),
    command("next_cut", "Coupe suivante", Action::NextCut, &[ctrl(Key::ArrowRight)]),
    command("zoom_fit", "Tout afficher dans la timeline", Action::ZoomToFit, &[plain(Key::F)]),
    command("zoom_in", "Zoom avant", Action::Zoom(1.25), &[plain(Key::ArrowUp)]),
    command("zoom_out", "Zoom arrière", Action::Zoom(0.8), &[plain(Key::ArrowDown)]),
    command("loop", "Lecture en boucle", Action::ToggleLoop, &[plain(Key::Q)]),
    command("mark_in", "Début de sélection au curseur (entrée)", Action::MarkIn, &[plain(Key::I)]),
    command("mark_out", "Fin de sélection au curseur (sortie)", Action::MarkOut, &[plain(Key::O)]),
    command("trimmer_insert", "Insérer la sélection du Trimmer", Action::InsertFromTrimmer, &[plain(Key::A)]),
    command("snapping", "Aimantation", Action::ToggleSnapping, &[plain(Key::F8)]),
    command("auto_ripple", "Auto-Ripple", Action::ToggleAutoRipple, &[ctrl(Key::L)]),
    command("ignore_groups", "Ignorer les groupes", Action::ToggleIgnoreGroups, &[ctrl_shift(Key::U)]),
    command("envelopes", "Afficher les enveloppes", Action::ToggleEnvelopes, &[plain(Key::V)]),
    command("marker_1", "Aller au marqueur 1", Action::GoToMarker(1), &[plain(Key::Num1)]),
    command("marker_2", "Aller au marqueur 2", Action::GoToMarker(2), &[plain(Key::Num2)]),
    command("marker_3", "Aller au marqueur 3", Action::GoToMarker(3), &[plain(Key::Num3)]),
    command("marker_4", "Aller au marqueur 4", Action::GoToMarker(4), &[plain(Key::Num4)]),
    command("marker_5", "Aller au marqueur 5", Action::GoToMarker(5), &[plain(Key::Num5)]),
    command("marker_6", "Aller au marqueur 6", Action::GoToMarker(6), &[plain(Key::Num6)]),
    command("marker_7", "Aller au marqueur 7", Action::GoToMarker(7), &[plain(Key::Num7)]),
    command("marker_8", "Aller au marqueur 8", Action::GoToMarker(8), &[plain(Key::Num8)]),
    command("marker_9", "Aller au marqueur 9", Action::GoToMarker(9), &[plain(Key::Num9)]),
    command("marker_10", "Aller au marqueur 10", Action::GoToMarker(10), &[plain(Key::Num0)]),
];

/// Combinations that cannot be given to a command, and what they do. The
/// window system takes the first three for itself.
pub const FIXED: [(Shortcut, &str); 5] = [
    (ctrl(Key::X), "Couper"),
    (ctrl(Key::C), "Copier"),
    (ctrl(Key::V), "Coller"),
    (alt(Key::Enter), "Propriétés du projet"),
    (plain(Key::Escape), "Abandonner un geste ou fermer une fenêtre"),
];

/// Shortcuts by command, as written in the configuration.
pub type Saved = BTreeMap<String, Vec<String>>;

/// The shortcuts in use. A combination runs a single command.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    /// One list per command, in the order of [`COMMANDS`].
    shortcuts: Vec<Vec<Shortcut>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self { shortcuts: COMMANDS.iter().map(|command| command.defaults.to_vec()).collect() }
    }
}

impl Keymap {
    /// The default shortcuts changed by those of the configuration. What
    /// cannot be understood, or is taken, is left out.
    pub fn from_saved(saved: &Saved) -> Self {
        let mut keymap = Self::default();
        // First make room: a shortcut can go from a command to another.
        let chosen: Vec<(usize, &Vec<String>)> =
            COMMANDS.iter().enumerate().filter_map(|(index, command)| Some((index, saved.get(command.id)?))).collect();
        // Nothing left of what was saved: the default is better than no shortcut.
        let is_lost = |texts: &[String]| !texts.is_empty() && texts.iter().all(|text| Shortcut::parse(text).is_none());
        let chosen: Vec<_> = chosen.into_iter().filter(|(_, texts)| !is_lost(texts)).collect();
        chosen.iter().for_each(|(index, _)| keymap.shortcuts[*index].clear());
        for (index, texts) in chosen {
            for shortcut in texts.iter().filter_map(|text| Shortcut::parse(text)) {
                // What the user chose wins over a default.
                if fixed(shortcut).is_none() {
                    keymap.take(shortcut);
                    keymap.shortcuts[index].push(shortcut);
                }
            }
        }
        keymap
    }

    /// Only what differs from the defaults, so that later defaults apply.
    pub fn to_saved(&self) -> Saved {
        let changed =
            COMMANDS.iter().zip(&self.shortcuts).filter(|(command, shortcuts)| command.defaults != *shortcuts);
        changed
            .map(|(command, shortcuts)| {
                (command.id.to_owned(), shortcuts.iter().map(|shortcut| shortcut.to_text()).collect())
            })
            .collect()
    }

    /// The shortcuts of the command at `index` in [`COMMANDS`].
    pub fn of(&self, index: usize) -> &[Shortcut] {
        &self.shortcuts[index]
    }

    pub fn is_default(&self, index: usize) -> bool {
        self.shortcuts[index] == COMMANDS[index].defaults
    }

    /// The command `shortcut` runs, as an index in [`COMMANDS`].
    pub fn owner(&self, shortcut: Shortcut) -> Option<usize> {
        self.shortcuts.iter().position(|shortcuts| shortcuts.contains(&shortcut))
    }

    /// Take `shortcut` away from the command that has it.
    fn take(&mut self, shortcut: Shortcut) {
        self.shortcuts.iter_mut().for_each(|shortcuts| shortcuts.retain(|other| *other != shortcut));
    }

    /// Make `shortcut` the only one of the command at `index`; the command
    /// that had it loses it.
    pub fn set(&mut self, index: usize, shortcut: Shortcut) {
        self.take(shortcut);
        self.shortcuts[index] = vec![shortcut];
    }

    pub fn clear(&mut self, index: usize) {
        self.shortcuts[index].clear();
    }

    /// Give its default shortcuts back to the command at `index`.
    pub fn reset(&mut self, index: usize) {
        for shortcut in COMMANDS[index].defaults {
            self.take(*shortcut);
        }
        self.shortcuts[index] = COMMANDS[index].defaults.to_vec();
    }

    /// Every shortcut with its action, in matching order: egui matches
    /// modifiers loosely, so `Ctrl+L` would otherwise also be `L`.
    pub fn bindings(&self) -> Vec<(Shortcut, Action)> {
        let all = COMMANDS.iter().zip(&self.shortcuts);
        let mut bindings: Vec<(Shortcut, Action)> =
            all.flat_map(|(command, shortcuts)| shortcuts.iter().map(|shortcut| (*shortcut, command.action))).collect();
        bindings.sort_by_key(|(shortcut, _)| std::cmp::Reverse(shortcut.modifier_count()));
        bindings
    }

    /// The first shortcut of `action`, for a menu; empty without one.
    pub fn text(&self, action: Action) -> String {
        let fixed = match action {
            Action::Cut => Some(FIXED[0].0),
            Action::Copy => Some(FIXED[1].0),
            Action::Paste => Some(FIXED[2].0),
            _ => None,
        };
        let index = COMMANDS.iter().position(|command| command.action == action);
        let shortcut = fixed.or_else(|| self.shortcuts[index?].first().copied());
        shortcut.map(Shortcut::label).unwrap_or_default()
    }

    /// `text`, followed by the shortcut of `action` if it has one.
    pub fn hint(&self, text: &str, action: Action) -> String {
        match self.text(action) {
            shortcut if shortcut.is_empty() => text.to_owned(),
            shortcut => format!("{text} ({shortcut})"),
        }
    }
}

/// What a combination that cannot be changed does.
pub fn fixed(shortcut: Shortcut) -> Option<&'static str> {
    FIXED.iter().find(|(other, _)| *other == shortcut).map(|(_, name)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(id: &str) -> usize {
        COMMANDS.iter().position(|command| command.id == id).unwrap()
    }

    #[test]
    fn commands_have_their_own_names_actions_and_shortcuts() {
        let keymap = Keymap::default();
        for (position, command) in COMMANDS.iter().enumerate() {
            for other in &COMMANDS[position + 1..] {
                assert!(command.id != other.id && command.name != other.name && command.action != other.action);
            }
            for shortcut in command.defaults {
                assert_eq!(keymap.owner(*shortcut), Some(position), "{} is taken", shortcut.label());
                assert_eq!(fixed(*shortcut), None);
            }
        }
    }

    #[test]
    fn shortcuts_are_written_and_read_back() {
        let odd = [ctrl(Key::Plus), Shortcut { shift: true, ..alt(Key::ArrowUp) }, plain(Key::Num0)];
        for shortcut in COMMANDS.iter().flat_map(|command| command.defaults).copied().chain(odd) {
            assert_eq!(Shortcut::parse(&shortcut.to_text()), Some(shortcut), "{}", shortcut.to_text());
        }
        assert_eq!(ctrl_shift(Key::S).to_text(), "Ctrl+Shift+S");
        assert_eq!((ctrl_shift(Key::S).label(), plain(Key::Delete).label()), ("Ctrl+Maj+S".into(), "Suppr".into()));
        for wrong in ["", "Ctrl+", "Meta+S", "Ctrl+Nothing", "+"] {
            assert!(Shortcut::parse(wrong).is_none_or(|shortcut| shortcut.key == Key::Plus), "{wrong}");
        }
    }

    #[test]
    fn a_shortcut_goes_from_one_command_to_another() {
        let mut keymap = Keymap::default();
        keymap.set(index("marker"), plain(Key::S));
        assert_eq!(keymap.of(index("marker")), [plain(Key::S)]);
        assert!(keymap.of(index("split")).is_empty());
        assert_eq!(keymap.owner(plain(Key::M)), None);
        assert_eq!((keymap.text(Action::Split), keymap.text(Action::Marker)), (String::new(), "S".into()));
        assert_eq!(keymap.hint("Découper", Action::Split), "Découper");

        // Back to normal, the other one gives it back.
        keymap.reset(index("split"));
        assert_eq!(keymap.of(index("split")), [plain(Key::S)]);
        assert!(keymap.of(index("marker")).is_empty() && !keymap.is_default(index("marker")));
        assert_eq!(keymap.text(Action::Copy), "Ctrl+C");
    }

    #[test]
    fn only_changes_are_saved_and_nonsense_is_ignored() {
        assert!(Keymap::default().to_saved().is_empty());
        let mut keymap = Keymap::default();
        keymap.set(index("marker"), plain(Key::S));
        keymap.set(index("split"), ctrl(Key::B));
        keymap.clear(index("loop"));
        let saved = keymap.to_saved();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["loop", "marker", "split"]);
        assert_eq!(Keymap::from_saved(&saved), keymap);

        let texts = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
        let odd = Saved::from([
            ("no_such_command".into(), texts(&["A"])),
            // Not a key, taken by the system, then a default of another command.
            ("marker".into(), texts(&["Ctrl+Nothing", "Ctrl+C", "S"])),
        ]);
        let keymap = Keymap::from_saved(&odd);
        assert_eq!(keymap.of(index("marker")), [plain(Key::S)]);
        assert!(keymap.of(index("split")).is_empty());
    }

    #[test]
    fn combinations_are_matched_before_plain_keys() {
        let mut keymap = Keymap::default();
        keymap.set(index("marker"), Shortcut { alt: true, ..ctrl_shift(Key::S) });
        let bindings = keymap.bindings();
        assert!(bindings.windows(2).all(|pair| pair[0].0.modifier_count() >= pair[1].0.modifier_count()));
        assert_eq!(bindings[0].1, Action::Marker);
        assert_eq!(bindings.len(), COMMANDS.iter().map(|command| command.defaults.len()).sum::<usize>());
    }

    #[test]
    fn a_held_key_saved_as_a_shortcut_is_forgotten() {
        for text in ["Ctrl+ControlLeft", "ShiftLeft", "Alt+AltRight"] {
            assert_eq!(Shortcut::parse(text), None, "{text}");
        }
        let saved = Saved::from([("split".into(), vec!["Ctrl+ControlLeft".into()])]);
        assert_eq!(Keymap::from_saved(&saved).text(Action::Split), "S");
    }
}
