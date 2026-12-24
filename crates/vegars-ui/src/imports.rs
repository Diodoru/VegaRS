//! Importing several files at once: into the project media, or one after the
//! other on the timeline.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use vegars_core::persist::PROJECT_EXTENSION;
use vegars_core::Time;

use crate::editor::{Editor, Leave};
use crate::import::Placement;
use crate::panels::explorer::media_extensions;
use crate::recovery;
use crate::subtitles::is_subtitles;

/// Whether `file` is a project, or the automatic backup of one.
pub fn is_project(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(PROJECT_EXTENSION))
        || recovery::protected_project(file, None).is_some()
}

/// The file to write when the user chose `chosen`: the same with `extension`. An
/// error, in words, if that is another file they were not asked about.
pub fn renamed(chosen: &Path, extension: &str) -> Result<PathBuf, String> {
    if chosen.extension().is_some_and(|known| known.eq_ignore_ascii_case(extension)) {
        return Ok(chosen.to_owned());
    }
    let file = chosen.with_extension(extension);
    if file.exists() {
        return Err(format!("{} existe déjà : choisissez-le dans la fenêtre pour le remplacer", file.display()));
    }
    Ok(file)
}

/// Files being placed one after the other. How long one lasts is only known
/// once it was read: the next one waits for it.
pub struct Sequence {
    current: PathBuf,
    waiting: VecDeque<PathBuf>,
    at: Time,
}

impl Editor {
    /// Take files given by the system, dropped on the window or named when
    /// VegaRS was started: a project is opened, once the current one can be left;
    /// media and subtitles are placed from the cursor on.
    pub fn open_files(&mut self, files: Vec<PathBuf>) {
        if let Some(project) = files.iter().rfind(|file| is_project(file)) {
            // The rest would go with the project that is left.
            self.leave_request = Some(Leave::Open(project.clone()));
            return;
        }
        let (subtitles, media): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| is_subtitles(file));
        for file in &subtitles {
            self.import_subtitles(file);
        }
        if !media.is_empty() {
            self.import_in_sequence(media, self.cursor);
        }
    }

    /// Ask for files to add to the project media.
    pub fn ask_media_to_import(&mut self) {
        let extensions = media_extensions();
        let mut dialog = rfd::FileDialog::new().set_title("Importer des médias");
        dialog = dialog.add_filter("Vidéos, sons et images", &extensions).add_filter("Tous les fichiers", &["*"]);
        if let Some(files) = dialog.pick_files() {
            self.import_all(files);
        }
    }

    /// Add files to the project media.
    pub fn import_all(&mut self, files: Vec<PathBuf>) {
        let count = files.len();
        for file in files {
            self.import_media(file, None);
        }
        if count > 1 {
            self.status = format!("Import de {count} fichiers...");
        }
    }

    /// Place files on the timeline from `at` on, one after the other in the
    /// order of their names.
    pub fn import_in_sequence(&mut self, mut files: Vec<PathBuf>, at: Time) {
        files.sort_by_key(|file| file.to_string_lossy().to_lowercase());
        let mut waiting = VecDeque::from(files);
        // Those of an earlier drop still come first.
        if let Some(sequence) = &mut self.sequence {
            sequence.waiting.append(&mut waiting);
            return;
        }
        if let Some(current) = waiting.pop_front() {
            self.sequence = Some(Sequence { current: current.clone(), waiting, at });
            self.import_media(current, Some(Placement { at, track_index: None }));
        }
    }

    /// The file `done` was placed and lasts `length`, or could not be read.
    pub(crate) fn go_on_with_sequence(&mut self, done: &Path, length: Time) {
        let Some(mut sequence) = self.sequence.take_if(|sequence| sequence.current == done) else { return };
        sequence.at += length;
        if let Some(next) = sequence.waiting.pop_front() {
            sequence.current = next.clone();
            let placement = Placement { at: sequence.at, track_index: None };
            self.sequence = Some(sequence);
            self.import_media(next, Some(placement));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A silent sound file of `seconds`.
    fn sound(folder: &Path, name: &str, seconds: u32) -> PathBuf {
        let data = 48_000 * 2 * seconds;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend([1, 0, 1, 0]);
        bytes.extend(48_000u32.to_le_bytes());
        bytes.extend(96_000u32.to_le_bytes());
        bytes.extend([2, 0, 16, 0]);
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        bytes.resize(bytes.len() + data as usize, 0);
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_project_among_the_files_is_opened() {
        let mut editor = Editor::default();
        let open = |editor: &mut Editor, files: &[&str]| {
            editor.open_files(files.iter().map(PathBuf::from).collect());
            editor.leave_request.take()
        };
        for file in ["D:/films/voyage.vrs", "D:/films/Voyage.VRS", "D:/films/voyage.vrs.bak"] {
            assert_eq!(open(&mut editor, &["Z:/a.mp4", file]), Some(Leave::Open(file.into())));
            assert!(editor.sequence.is_none(), "nothing goes to the project that is left");
        }
        assert_eq!(open(&mut editor, &[]), None);
        assert_eq!(open(&mut editor, &["Z:/vegars/a.mp4", "Z:/vegars/notes.bak"]), None);
        assert!(editor.sequence.is_some());
    }

    #[test]
    fn dropped_files_follow_each_other() {
        let folder = std::env::temp_dir().join(format!("vegars-sequence-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut files = vec![sound(&folder, "C.wav", 1), sound(&folder, "a.wav", 2), sound(&folder, "d.wav", 3)];
        // One of them is not a media.
        files.push(folder.join("b.wav"));
        std::fs::write(&files[3], "nothing").unwrap();
        let mut editor = Editor::default();
        editor.import_in_sequence(files, Time::from_secs(10));
        let deadline = Instant::now() + Duration::from_secs(20);
        while editor.sequence.is_some() || editor.library.is_busy() {
            assert!(Instant::now() < deadline, "{}", editor.status);
            editor.poll_media();
            std::thread::sleep(Duration::from_millis(1));
        }
        std::fs::remove_dir_all(&folder).unwrap();
        let events = &editor.project.tracks[1].events;
        let placed: Vec<_> = events.iter().map(|event| (event.name.as_str(), event.start.as_secs_f64())).collect();
        assert_eq!(placed, [("a", 10.0), ("C", 12.0), ("d", 13.0)]);
    }

    #[test]
    fn a_file_the_user_did_not_choose_is_not_replaced() {
        let folder = std::env::temp_dir().join(format!("vegars-renamed-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str| folder.join(name);
        assert_eq!(renamed(&file("film"), "vrs"), Ok(file("film.vrs")));
        std::fs::write(file("film.vrs"), "a project").unwrap();
        assert_eq!(renamed(&file("film.vrs"), "vrs"), Ok(file("film.vrs")), "they were asked about it");
        assert_eq!(renamed(&file("FILM.VRS"), "vrs"), Ok(file("FILM.VRS")), "as it is written");
        for other in ["film.mp4", "film.bak", "film"] {
            assert!(renamed(&file(other), "vrs").unwrap_err().contains("existe déjà"), "{other}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
