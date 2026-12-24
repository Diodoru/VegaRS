//! Importing and exporting subtitles.

use std::collections::BTreeSet;
use std::path::Path;

use vegars_core::subtitles::{parse_srt, to_srt};
use vegars_core::{ops, EventContent, TrackId, TrackKind};

use crate::editor::Editor;
use crate::imports::renamed;

const EXTENSION: &str = "srt";

/// Whether `path` is that of a subtitle file.
pub fn is_subtitles(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
}

fn dialog(title: &str) -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("Sous-titres SubRip", &[EXTENSION]).set_title(title)
}

impl Editor {
    pub fn ask_subtitles_to_import(&mut self) {
        if let Some(path) = dialog("Importer des sous-titres").pick_file() {
            self.import_subtitles(&path);
        }
    }

    pub fn ask_where_to_export_subtitles(&mut self) {
        let suggested = format!("{}.{EXTENSION}", self.project.name);
        if let Some(path) = dialog("Exporter les sous-titres").set_file_name(suggested).save_file() {
            match renamed(&path, EXTENSION) {
                Ok(path) => drop(self.export_subtitles(&path)),
                Err(refusal) => self.status = refusal,
            }
        }
    }

    /// Place the subtitles of a `.srt` file on a new track, and select them.
    pub fn import_subtitles(&mut self, path: &Path) -> bool {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.status = format!("Lecture des sous-titres impossible : {error}");
                return false;
            }
        };
        let cues = parse_srt(&bytes);
        if cues.is_empty() {
            self.status = format!("Aucun sous-titre dans {}", path.display());
            return false;
        }
        let name =
            path.file_stem().map_or_else(|| "Sous-titres".to_owned(), |stem| stem.to_string_lossy().into_owned());
        let settings = self.project.settings;
        let look = EventContent::subtitle(settings.width as f32 / settings.height as f32);
        let count = cues.len();
        let known: BTreeSet<TrackId> = self.project.tracks.iter().map(|track| track.id).collect();
        let done = self.apply_with("Importer des sous-titres", move |project| {
            ops::insert_subtitles(project, &name, &cues, &look).map(|_| ())
        });
        if done {
            // Ready to change their look all at once.
            let added = self.project.tracks.iter().filter(|track| !known.contains(&track.id));
            let ids = added.flat_map(|track| &track.events).map(|event| event.id).collect();
            self.set_selection(ids);
            self.status = format!("{count} sous-titre(s) importé(s)");
        }
        done
    }

    /// The tracks whose titles are to be exported: those of the selected
    /// titles, or every visible one without any.
    fn subtitle_tracks(&self) -> Vec<TrackId> {
        let is_title =
            |id| matches!(self.project.event(id).map(|event| &event.content), Some(EventContent::Text { .. }));
        let selected = self.selection().iter().filter(|id| is_title(**id));
        let tracks: BTreeSet<TrackId> =
            selected.filter_map(|id| self.project.find_event(*id)).map(|(track, _)| track.id).collect();
        if tracks.is_empty() {
            crate::editor::active_tracks(&self.project, TrackKind::Video).map(|track| track.id).collect()
        } else {
            tracks.into_iter().collect()
        }
    }

    /// Write the titles of the timeline to a `.srt` file.
    pub fn export_subtitles(&mut self, path: &Path) -> bool {
        let cues = ops::subtitles_of(&self.project, &self.subtitle_tracks());
        if cues.is_empty() {
            self.status = "Aucun titre à exporter en sous-titres".to_owned();
            return false;
        }
        match std::fs::write(path, to_srt(&cues)) {
            Ok(()) => {
                self.status = format!("{} sous-titre(s) exporté(s) : {}", cues.len(), path.display());
                true
            }
            Err(error) => {
                self.status = format!("Export des sous-titres impossible : {error}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitles_go_through_the_timeline() {
        let dir = std::env::temp_dir().join(format!("vegars-srt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (input, output) = (dir.join("film.srt"), dir.join("sortie.srt"));
        let file =
            "1\r\n00:00:01,000 --> 00:00:02,040\r\nÀ bientôt\r\n\r\n2\r\n00:00:03,333 --> 00:00:05,000\r\nFin\r\n\r\n";
        std::fs::write(&input, file).unwrap();

        let mut editor = Editor::default();
        assert!(!editor.export_subtitles(&output) && !output.exists());
        editor.insert_generated(EventContent::default_text(), None, None);
        assert!(editor.import_subtitles(&input), "{}", editor.status);
        assert_eq!((editor.project.tracks[0].name.as_str(), editor.selection().len()), ("film", 2));

        // Only the track of the selected titles.
        assert!(editor.export_subtitles(&output));
        assert_eq!(std::fs::read_to_string(&output).unwrap(), file);
        editor.clear_selection();
        assert!(editor.export_subtitles(&output));
        assert_eq!(std::fs::read_to_string(&output).unwrap().matches("-->").count(), 3);

        editor.undo();
        assert_eq!(editor.project.tracks.len(), 2);
        std::fs::write(&input, "rien").unwrap();
        assert!(!editor.import_subtitles(&input) && !editor.import_subtitles(&dir.join("absent.srt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
