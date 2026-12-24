//! Clipboard commands of the editor: cut, copy, paste, duplicate and paste
//! attributes.
//!
//! The copied events live in the editor. The clipboard of the system only
//! receives their names: that is a courtesy to other applications, and what
//! makes `Ctrl+V` reach the timeline, since the window system announces a
//! paste only when it has something to paste.

use std::collections::HashSet;
use std::time::Instant;

use vegars_core::ops::{self, AttributeSet, Clipboard};
use vegars_core::{EventId, Project, Time, TrackId};

use crate::editor::Editor;

impl Editor {
    /// `Ctrl+C`: copy the selected events and the members of their groups.
    /// Returns whether there was something to copy.
    pub fn copy_selection(&mut self) -> bool {
        let Ok(clipboard) = Clipboard::copy(&self.project, self.selection()) else {
            self.status = "Aucun événement sélectionné".to_owned();
            return false;
        };
        self.status = match clipboard.len() {
            1 => "1 événement copié".to_owned(),
            count => format!("{count} événements copiés"),
        };
        self.system_clipboard = Some(clipboard.names().join("\n"));
        self.clipboard = Some(clipboard);
        true
    }

    /// `Ctrl+X`: copy the selected events, then delete them.
    pub fn cut_selection(&mut self) {
        if self.copy_selection() {
            let ids = self.selection().to_vec();
            self.apply_with("Couper", move |project| ops::delete_events(project, &ids));
        }
    }

    /// `Ctrl+V`: paste at the cursor, on the tracks the events come from.
    /// The cursor moves to the end of what was pasted, so that pasting
    /// several times in a row lays the copies one after the other.
    pub fn paste_at_cursor(&mut self, now: Instant) {
        let at = self.edit_point(now);
        if let Some(end) = self.paste(at, None) {
            if !self.is_playing() {
                self.cursor = end;
            }
        }
    }

    /// Paste with the first event starting at `at`, on the track `onto` if
    /// given (see [`ops::paste_events`]), and select what was pasted.
    /// Returns where it ends.
    pub fn paste(&mut self, at: Time, onto: Option<TrackId>) -> Option<Time> {
        let Some(clipboard) = self.clipboard.clone() else {
            self.status = "Le presse-papiers est vide : copiez d'abord un événement".to_owned();
            return None;
        };
        let end = at + clipboard.duration();
        self.insert_copies("Coller", clipboard, at, onto).then_some(end)
    }

    /// `Ctrl+D`: copy the selected events right after themselves. The copies
    /// become the selection, so that duplicating again carries on from them.
    /// The clipboard is left as it is.
    pub fn duplicate_selection(&mut self) {
        match Clipboard::copy(&self.project, self.selection()) {
            Ok(copies) => {
                let at = copies.end();
                self.insert_copies("Dupliquer", copies, at, None);
            }
            Err(_) => self.status = "Aucun événement sélectionné".to_owned(),
        }
    }

    /// Paste `copies` as one undo step and select them.
    fn insert_copies(&mut self, label: &'static str, copies: Clipboard, at: Time, onto: Option<TrackId>) -> bool {
        let ids = |project: &Project| -> Vec<EventId> { project.all_events().map(|event| event.id).collect() };
        let before: HashSet<EventId> = ids(&self.project).into_iter().collect();
        let done = self.apply_with(label, move |project| ops::paste_events(project, &copies, at, onto).map(|_| ()));
        if done {
            let pasted = ids(&self.project).into_iter().filter(|id| !before.contains(id)).collect();
            self.set_selection(pasted);
        }
        done
    }

    /// `Ctrl+Shift+V`: ask which attributes of the copied events the
    /// selected ones should take, when there are both.
    pub fn ask_attributes(&mut self) {
        if self.clipboard.is_none() {
            self.status = "Coller les attributs : copiez d'abord un événement".to_owned();
        } else if self.selection().is_empty() {
            self.status = "Coller les attributs : sélectionnez les événements à modifier".to_owned();
        } else {
            self.attributes_requested = true;
        }
    }

    /// Give the selected events the chosen attributes of the copied ones.
    pub fn paste_attributes(&mut self, attributes: AttributeSet) -> bool {
        let Some(clipboard) = self.clipboard.clone() else { return false };
        let ids = self.selection().to_vec();
        self.apply_with("Coller les attributs", move |project| {
            ops::paste_attributes(project, &ids, &clipboard, attributes)
        })
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{Edit, TrackKind};

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// The test clips: grouped picture and sound pairs. Returns the ids of the
    /// first pair, which starts at zero and lasts six seconds.
    fn editor_with_clips() -> (Editor, EventId, EventId) {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let (picture, sound) = (editor.project.tracks[0].events[0].id, editor.project.tracks[1].events[0].id);
        let first = editor.project.event(picture).unwrap();
        assert_eq!((first.start, first.end()), (Time::ZERO, secs(6.0)));
        (editor, picture, sound)
    }

    /// `(start, kind of track)` of the selected events, in timeline order.
    fn selected(editor: &Editor) -> Vec<(f64, TrackKind)> {
        let place = |id: &EventId| editor.project.find_event(*id).map(|(track, e)| (e.start.as_secs_f64(), track.kind));
        editor.selection().iter().filter_map(place).collect()
    }

    #[test]
    fn copy_and_paste_at_the_cursor_one_after_the_other() {
        let (mut editor, picture, _) = editor_with_clips();
        let now = Instant::now();
        let count = editor.project.all_events().count();
        editor.select_only(picture);

        assert!(editor.copy_selection());
        assert_eq!(editor.status, "2 événements copiés");
        assert!(editor.system_clipboard.take().is_some_and(|names| !names.is_empty()));
        assert_eq!(editor.undo_label().as_deref(), Some("Générer des clips de test"));

        editor.cursor = secs(40.0);
        editor.paste_at_cursor(now);
        assert_eq!(selected(&editor), vec![(40.0, TrackKind::Video), (40.0, TrackKind::Audio)]);
        assert_eq!(editor.cursor, secs(46.0));
        editor.paste_at_cursor(now);
        assert_eq!(selected(&editor), vec![(46.0, TrackKind::Video), (46.0, TrackKind::Audio)]);
        assert_eq!(editor.project.all_events().count(), count + 4);

        // Each paste is one undo step.
        assert_eq!(editor.undo_label().as_deref(), Some("Coller"));
        editor.undo();
        assert_eq!(editor.project.all_events().count(), count + 2);
        editor.undo();
        assert_eq!(editor.project.all_events().count(), count);
    }

    #[test]
    fn pastes_in_a_row_leave_no_hole_whatever_their_length() {
        let mut editor = Editor::default();
        let track = editor.project.tracks[1].id;
        // Not a whole number of frames.
        let (start, length) = (Time::ZERO, secs(5.39));
        let spec = vegars_core::EventSpec { name: "loop".into(), media: None, start, length, source_offset: start };
        let id = editor.project.add_event(track, spec).unwrap();
        editor.select_only(id);
        editor.copy_selection();
        editor.cursor = secs(10.0);
        for _ in 0..3 {
            editor.paste_at_cursor(Instant::now());
        }
        let pasted = &editor.project.tracks[1].events[1..];
        assert!(pasted.len() == 3 && pasted.windows(2).all(|pair| pair[0].end() == pair[1].start));
    }

    #[test]
    fn cutting_is_one_undo_step_and_can_be_pasted_back() {
        let (mut editor, picture, sound) = editor_with_clips();
        let before = editor.project.clone();
        editor.select_only(sound);

        editor.cut_selection();
        assert!(editor.project.event(picture).is_none() && editor.project.event(sound).is_none());
        assert_eq!(editor.undo_label().as_deref(), Some("Couper"));
        editor.undo();
        assert_eq!(editor.project, before);
        editor.redo();

        editor.cursor = secs(100.0);
        editor.paste_at_cursor(Instant::now());
        assert_eq!(selected(&editor), vec![(100.0, TrackKind::Video), (100.0, TrackKind::Audio)]);
    }

    #[test]
    fn duplicating_repeats_the_selection_right_after_it() {
        let (mut editor, picture, _) = editor_with_clips();
        editor.project.auto_ripple = true;
        let next = editor.project.tracks[0].events[1].id;
        let next_start = editor.project.event(next).unwrap().start;
        editor.select_only(picture);

        editor.duplicate_selection();
        assert_eq!(selected(&editor), vec![(6.0, TrackKind::Video), (6.0, TrackKind::Audio)]);
        editor.duplicate_selection();
        assert_eq!(selected(&editor), vec![(12.0, TrackKind::Video), (12.0, TrackKind::Audio)]);

        // With auto-ripple on, what follows made room for both copies.
        assert_eq!(editor.project.event(next).unwrap().start, next_start + secs(12.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Dupliquer"));
        assert!(editor.clipboard.is_none());
    }

    #[test]
    fn nothing_selected_or_copied_is_reported() {
        let (mut editor, picture, _) = editor_with_clips();
        let before = editor.project.clone();
        editor.paste_at_cursor(Instant::now());
        assert!(editor.status.starts_with("Le presse-papiers est vide"));
        editor.ask_attributes();
        assert!(editor.status.contains("copiez d'abord"));

        editor.clear_selection();
        editor.cut_selection();
        assert_eq!(editor.status, "Aucun événement sélectionné");
        editor.duplicate_selection();
        assert_eq!(editor.status, "Aucun événement sélectionné");
        assert_eq!((&editor.project, &editor.system_clipboard), (&before, &None));

        editor.select_only(picture);
        editor.copy_selection();
        editor.clear_selection();
        editor.ask_attributes();
        assert!(!editor.attributes_requested && editor.status.contains("sélectionnez"));
        // A failed copy does not empty the clipboard.
        assert!(!editor.copy_selection() && editor.clipboard.is_some());
    }

    #[test]
    fn attributes_are_pasted_on_the_whole_selection_in_one_step() {
        let (mut editor, picture, _) = editor_with_clips();
        editor.apply(Edit::SetEventGain { ids: vec![picture], gain: 0.25 });
        editor.select_only(picture);
        editor.copy_selection();
        let others: Vec<EventId> = editor.project.tracks[0].events[1..3].iter().map(|event| event.id).collect();
        editor.set_selection(others.clone());
        editor.ask_attributes();
        assert!(editor.attributes_requested);

        assert!(editor.paste_attributes(AttributeSet::default()));
        let gains =
            |editor: &Editor| -> Vec<f32> { others.iter().map(|id| editor.project.event(*id).unwrap().gain).collect() };
        assert_eq!(gains(&editor), vec![0.25, 0.25]);
        assert_eq!(editor.selection(), others);
        editor.undo();
        assert_eq!(gains(&editor), vec![1.0, 1.0]);
    }

    #[test]
    fn a_clip_taken_to_another_project_keeps_its_own_file() {
        let mut editor = Editor::default();
        let add = |editor: &mut Editor, path: &str| {
            let media = editor.project.add_media(path, Time::from_secs(10), None, None);
            let track = editor.project.tracks[0].id;
            let spec = vegars_core::EventSpec {
                name: "clip".into(),
                media: Some(media),
                start: Time::ZERO,
                length: Time::from_secs(5),
                source_offset: Time::ZERO,
            };
            editor.project.add_event(track, spec).unwrap()
        };
        let id = add(&mut editor, "D:/a/MVI_0001.mp4");
        editor.select_only(id);
        editor.copy_selection();
        editor.new_project(std::time::Instant::now());
        // The same number, name and length, as two takes of a camera can have.
        add(&mut editor, "D:/b/MVI_0001.mp4");
        editor.paste_at_cursor(std::time::Instant::now());
        let used = editor.project.event(editor.selection()[0]).unwrap().media.unwrap();
        assert_eq!(editor.project.media(used).unwrap().path, std::path::Path::new("D:/a/MVI_0001.mp4"));
    }
}
