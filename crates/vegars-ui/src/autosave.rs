//! Crash protection: the project is silently copied to a `.vrs.bak` file
//! every so often while it has unsaved changes.
//!
//! The backup sits next to the project file (`film.vrs` → `film.vrs.bak`),
//! or in the user configuration folder for a project that was never saved.
//! It is a normal project file. It goes away as soon as it is of no use: when
//! the project is saved or left properly. One that is still there tells that
//! a session ended badly (see [`crate::recovery`]).

use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use vegars_core::persist::{self, PersistError, PROJECT_EXTENSION};
use vegars_core::Project;

use crate::editor::{same_content, Editor};

/// Time between two backups of a project that keeps changing.
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(60);
/// Extension added to the project file name for its backup.
pub const BACKUP_SUFFIX: &str = "bak";

/// The backup of the project saved at `project_path`.
pub fn backup_of(project_path: &Path) -> PathBuf {
    let mut name = project_path.as_os_str().to_owned();
    name.push(".");
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// Folder, in the configuration folder, for the backups of the projects that
/// were never saved.
pub fn unsaved_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("autosave")
}

/// A new file for the backup of a project that was never saved. It never
/// replaces another one: that could be all that is left of a lost session,
/// or belong to another VegaRS window.
fn free_backup_path(project_name: &str, config_dir: &Path) -> PathBuf {
    let dir = unsaved_dir(config_dir);
    let named = |name: String| dir.join(format!("{name}.{PROJECT_EXTENSION}.{BACKUP_SUFFIX}"));
    let numbered = (2..).map(|number| named(format!("{project_name} ({number})")));
    std::iter::once(named(project_name.to_owned()))
        .chain(numbered)
        .find(|path| !path.exists())
        .unwrap_or_else(|| named(project_name.to_owned()))
}

pub struct Autosave {
    interval: Duration,
    last_check: Instant,
    /// The project as it was last backed up.
    backed_up: Option<Project>,
    /// The backup of the current project, if there is one of this session.
    file: Option<PathBuf>,
    /// The thread writing it.
    writer: Option<thread::JoinHandle<io::Result<()>>>,
    /// Why the last backup could not be written.
    problem: Option<String>,
}

impl Autosave {
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self { interval, last_check: now, backed_up: None, file: None, writer: None, problem: None }
    }

    /// The current project comes from the backup `file`, which is now its own.
    pub fn adopt(&mut self, file: PathBuf) {
        self.discard();
        self.file = Some(file);
    }

    /// The current project needs no backup any more: it was saved, or left
    /// properly. Delete the one of this session, once written if it is being:
    /// a file deleted before that would come back.
    pub fn discard(&mut self) {
        (self.backed_up, self.problem) = (None, None);
        let file = self.file.take();
        let delete = move || {
            // Already gone, or on a drive that is: nothing more to do.
            let _ = file.map(std::fs::remove_file);
        };
        match self.writer.take().filter(|writer| !writer.is_finished()) {
            Some(writer) => {
                self.writer = Some(thread::spawn(move || {
                    let _ = writer.join();
                    delete();
                    Ok(())
                }));
            }
            None => delete(),
        }
    }

    /// The project was saved at `path`: no backup of it is of use any more,
    /// not even one left by an earlier session.
    pub fn saved(&mut self, path: &Path) {
        self.discard();
        let _ = std::fs::remove_file(backup_of(path));
    }

    /// Why the project is not protected, when its last backup failed.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Wait for the disk to be done, before quitting for instance.
    pub fn wait(&mut self) {
        let Some(writer) = self.writer.take() else { return };
        let written = writer.join().unwrap_or_else(|_| Err(io::Error::other("arrêt inattendu")));
        self.problem = written.err().map(|error| error.to_string());
        if let Some(problem) = &self.problem {
            tracing::error!(file = ?self.file, "backup not written: {problem}");
            // The same changes are to be tried again.
            self.backed_up = None;
        }
    }

    fn is_writing(&self) -> bool {
        self.writer.as_ref().is_some_and(|writer| !writer.is_finished())
    }

    /// Back the project up if it is time, it has unsaved changes and it
    /// changed since the last backup. The file is written on another thread;
    /// its path is returned.
    pub fn tick(&mut self, editor: &Editor, fallback_dir: Option<&Path>, now: Instant) -> Option<PathBuf> {
        if self.is_writing() {
            // A slow disk must not hold the interface: later.
            return None;
        }
        self.wait();
        if now.saturating_duration_since(self.last_check) < self.interval {
            return None;
        }
        self.last_check = now;
        if !editor.is_dirty() {
            // Undone back to the saved state: there is nothing to protect.
            self.discard();
            return None;
        }
        self.back_up(editor, fallback_dir)
    }

    /// Back the project up now, unless its last backup is up to date. It must
    /// have unsaved changes.
    pub fn back_up(&mut self, editor: &Editor, fallback_dir: Option<&Path>) -> Option<PathBuf> {
        if self.backed_up.as_ref().is_some_and(|backed_up| same_content(backed_up, &editor.project)) {
            return None;
        }
        let path = match (&editor.project_path, &self.file) {
            (Some(project), _) => backup_of(project),
            (None, Some(file)) => file.clone(),
            (None, None) => free_backup_path(&editor.project.name, fallback_dir?),
        };
        self.backed_up = Some(editor.project.clone());
        self.file = Some(path.clone());
        let (target, project) = (path.clone(), editor.project.clone());
        // The folder of a project that is not there was renamed. Made again, the
        // project would be saved in it, away from its files.
        let makes_folder = editor.project_path.is_none();
        // The disk is not ours to wait for, nor those of the media.
        self.writer = Some(thread::spawn(move || {
            if let Some(folder) = target.parent().filter(|_| makes_folder) {
                std::fs::create_dir_all(folder)?;
            }
            persist::save(&project, &target).map_err(|error| match error {
                PersistError::Io(error) => error,
                other => io::Error::other(other),
            })
        }));
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::Edit;

    use super::*;
    use crate::config::write_atomically;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vegars-autosave-{}-{name}", std::process::id()))
    }

    /// Wait for the backup thread to have written `path`, then load it.
    fn wait_for(path: &Path) -> Project {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(project) = persist::load(path) {
                return project;
            }
            assert!(Instant::now() < deadline, "the backup never appeared");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn backups_sit_next_to_the_project_or_in_the_fallback_folder() {
        assert_eq!(backup_of(Path::new("D:/films/voyage.vrs")), PathBuf::from("D:/films/voyage.vrs.bak"));

        let dir = temp_dir("names");
        let first = free_backup_path("Sans titre", &dir);
        assert_eq!(first, dir.join("autosave").join("Sans titre.vrs.bak"));
        // What another session left is never overwritten.
        write_atomically(&first, "precious").unwrap();
        assert_eq!(free_backup_path("Sans titre", &dir), dir.join("autosave").join("Sans titre (2).vrs.bak"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_goes_away_when_the_project_is_saved_left_or_back_to_its_saved_state() {
        let dir = temp_dir("cleanup");
        let start = Instant::now();
        let mut editor = Editor::default();
        let mut autosave = Autosave::new(Duration::ZERO, start);

        // Never saved, and never will be.
        editor.generate_test_clips();
        let unsaved = autosave.tick(&editor, Some(&dir), start).unwrap();
        autosave.discard();
        autosave.wait();
        assert!(!unsaved.exists(), "the backup being written must not come back");

        // Never saved, then saved.
        let unsaved = autosave.tick(&editor, Some(&dir), start).unwrap();
        let film = dir.join("film.vrs");
        write_atomically(&backup_of(&film), "left by an earlier session").unwrap();
        assert!(editor.save_project(film.clone()));
        autosave.saved(&film);
        autosave.wait();
        assert!(!unsaved.exists() && !backup_of(&film).exists());
        assert!(film.exists());

        // Changed, then undone.
        editor.add_track(vegars_core::TrackKind::Audio);
        let backup = autosave.tick(&editor, Some(&dir), start).unwrap();
        wait_for(&backup);
        autosave.wait();
        editor.undo();
        assert_eq!(autosave.tick(&editor, Some(&dir), start), None);
        assert!(!backup.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_restored_backup_keeps_being_used_by_its_project() {
        let dir = temp_dir("adopted");
        let start = Instant::now();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let file = free_backup_path("Sans titre", &dir);
        write_atomically(&file, "older").unwrap();
        let mut autosave = Autosave::new(Duration::ZERO, start);

        autosave.adopt(file.clone());
        assert!(file.exists());
        assert_eq!(autosave.tick(&editor, Some(&dir), start), Some(file.clone()));
        autosave.discard();
        autosave.wait();
        assert!(!file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_modified_project_is_backed_up_once_per_change() {
        let dir = temp_dir("changes");
        let start = Instant::now();
        let mut editor = Editor::default();
        let mut autosave = Autosave::new(Duration::from_secs(60), start);
        let later = |minutes: u64| start + Duration::from_secs(60 * minutes);

        // Nothing to protect yet, and not before the interval has passed.
        assert_eq!(autosave.tick(&editor, Some(&dir), later(1)), None);
        editor.generate_test_clips();
        assert_eq!(autosave.tick(&editor, Some(&dir), later(1) + Duration::from_secs(10)), None);

        let path = autosave.tick(&editor, Some(&dir), later(2)).unwrap();
        assert_eq!(path, dir.join("autosave").join("Sans titre.vrs.bak"));
        assert_eq!(wait_for(&path), editor.project);
        autosave.wait();

        // Same state: no new backup. Another edit: a new one.
        assert_eq!(autosave.tick(&editor, Some(&dir), later(3)), None);
        let id = editor.project.all_events().next().unwrap().id;
        editor.apply(Edit::DeleteEvents { ids: vec![id] });
        assert!(autosave.tick(&editor, Some(&dir), later(4)).is_some());
        let deadline = Instant::now() + Duration::from_secs(20);
        while wait_for(&path) != editor.project {
            assert!(Instant::now() < deadline, "the backup was not refreshed");
            thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_saved_project_is_backed_up_next_to_its_file_only_when_it_changes_again() {
        let dir = temp_dir("saved");
        std::fs::create_dir_all(&dir).unwrap();
        let start = Instant::now();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        assert!(editor.save_project(dir.join("film.vrs")));
        let mut autosave = Autosave::new(Duration::ZERO, start);

        // Just saved: there is nothing to back up.
        assert_eq!(autosave.tick(&editor, None, start), None);

        editor.add_track(vegars_core::TrackKind::Audio);
        let path = autosave.tick(&editor, None, start).unwrap();
        assert_eq!(path, dir.join("film.vrs.bak"));
        assert_eq!(wait_for(&path).tracks.len(), 3);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_backup_moved_with_its_project_finds_the_media() {
        let dir = temp_dir("moved");
        let (before, after) = (dir.join("avant"), dir.join("apres"));
        std::fs::create_dir_all(&before).unwrap();
        std::fs::write(before.join("rush.mp4"), "a video").unwrap();
        let mut editor = Editor::default();
        editor.project.add_media(before.join("rush.mp4"), vegars_core::Time::from_secs(5), None, []);
        editor.project_path = Some(before.join("film.vrs"));
        let mut autosave = Autosave::new(Duration::ZERO, Instant::now());
        autosave.back_up(&editor, None).unwrap();
        autosave.wait();
        assert_eq!(autosave.problem(), None);
        // The drive comes back under another letter.
        std::fs::rename(&before, &after).unwrap();
        let restored = persist::load(backup_of(&after.join("film.vrs"))).unwrap();
        assert!(restored.files().iter().all(|file| file.is_file()), "{:?}", restored.files());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_does_not_bring_back_the_folder_of_a_project_that_was_renamed() {
        let dir = temp_dir("renamed");
        let file = dir.join("Voyage").join("film.vrs");
        std::fs::create_dir_all(dir.join("Voyage")).unwrap();
        let mut editor = Editor::default();
        assert!(editor.save_project(file.clone()));
        editor.add_track(vegars_core::TrackKind::Audio);
        std::fs::rename(dir.join("Voyage"), dir.join("Voyage 2026")).unwrap();

        let mut autosave = Autosave::new(Duration::ZERO, Instant::now());
        autosave.back_up(&editor, None).unwrap();
        autosave.wait();
        assert!(autosave.problem().is_some());
        assert!(!editor.save_project(file), "{}", editor.status);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_that_fails_is_told_and_tried_again() {
        let dir = temp_dir("failure");
        let start = Instant::now();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let mut autosave = Autosave::new(Duration::ZERO, start);
        // A file where the folder of the backups should be.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(unsaved_dir(&dir), "in the way").unwrap();

        let path = autosave.tick(&editor, Some(&dir), start).unwrap();
        autosave.wait();
        assert!(autosave.problem().is_some() && !path.exists());

        // The disk is back: the same project is written, though it did not change.
        std::fs::remove_file(unsaved_dir(&dir)).unwrap();
        assert_eq!(autosave.tick(&editor, Some(&dir), start), Some(path.clone()));
        autosave.wait();
        assert_eq!(autosave.problem(), None);
        assert_eq!(persist::load(&path).unwrap(), editor.project);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_disk_that_does_not_answer_holds_nothing_back() {
        let dir = temp_dir("slow");
        let start = Instant::now();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let mut autosave = Autosave::new(Duration::ZERO, start);
        let file = free_backup_path("Sans titre", &dir);
        let (answer, disk) = std::sync::mpsc::channel::<()>();
        let target = file.clone();
        autosave.file = Some(file.clone());
        autosave.writer = Some(thread::spawn(move || {
            let _ = disk.recv();
            write_atomically(&target, "late")
        }));

        // None of these waits, or the test would never end.
        assert_eq!(autosave.tick(&editor, Some(&dir), start), None);
        autosave.discard();
        assert_eq!(autosave.tick(&editor, Some(&dir), start), None);
        answer.send(()).unwrap();
        autosave.wait();
        assert!(!file.exists());
        assert!(autosave.tick(&editor, Some(&dir), start).is_some());
        autosave.wait();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_can_be_made_without_waiting_for_its_time() {
        let dir = temp_dir("now");
        let start = Instant::now();
        let mut editor = Editor::default();
        editor.add_track(vegars_core::TrackKind::Audio);
        let mut autosave = Autosave::new(AUTOSAVE_INTERVAL, start);
        assert_eq!(autosave.tick(&editor, Some(&dir), start), None);
        let backup = autosave.back_up(&editor, Some(&dir)).unwrap();
        autosave.wait();
        assert_eq!(persist::load(&backup).unwrap(), editor.project);
        assert_eq!(autosave.back_up(&editor, Some(&dir)), None, "it is up to date");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
