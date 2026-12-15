//! Crash protection: the project is silently copied to a `.vrs.bak` file
//! every so often while it has unsaved changes.
//!
//! The backup sits next to the project file (`film.vrs` → `film.vrs.bak`),
//! or in the user configuration folder for a project that was never saved.
//! It is a normal project file: open it with `Fichier > Ouvrir`.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use vegars_core::persist::{self, PROJECT_EXTENSION};
use vegars_core::Project;

use crate::config::write_atomically;
use crate::editor::{same_content, Editor};

/// Time between two backups of a project that keeps changing.
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(60);
/// Extension added to the project file name for its backup.
pub const BACKUP_SUFFIX: &str = "bak";

/// Where the backup of a project goes. `None` if the project was never
/// saved and there is no folder to fall back to.
pub fn backup_path(project_path: Option<&Path>, project_name: &str, fallback_dir: Option<&Path>) -> Option<PathBuf> {
    match project_path {
        Some(path) => {
            let mut name = path.as_os_str().to_owned();
            name.push(".");
            name.push(BACKUP_SUFFIX);
            Some(PathBuf::from(name))
        }
        None => {
            let name = format!("{project_name}.{PROJECT_EXTENSION}.{BACKUP_SUFFIX}");
            Some(fallback_dir?.join("autosave").join(name))
        }
    }
}

pub struct Autosave {
    interval: Duration,
    last_check: Instant,
    /// The project as it was last backed up.
    backed_up: Option<Project>,
}

impl Autosave {
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self { interval, last_check: now, backed_up: None }
    }

    /// Back the project up if it is time, it has unsaved changes and it
    /// changed since the last backup. The file is written on another thread;
    /// its path is returned.
    pub fn tick(&mut self, editor: &Editor, fallback_dir: Option<&Path>, now: Instant) -> Option<PathBuf> {
        if now.saturating_duration_since(self.last_check) < self.interval {
            return None;
        }
        self.last_check = now;
        if !editor.is_dirty() {
            // Saved by the user: the next change starts from a clean slate.
            self.backed_up = None;
            return None;
        }
        if self.backed_up.as_ref().is_some_and(|backed_up| same_content(backed_up, &editor.project)) {
            return None;
        }
        let path = backup_path(editor.project_path.as_deref(), &editor.project.name, fallback_dir)?;
        // Serialising is quick (and needs the project); the disk is not ours to wait for.
        let json = persist::to_json(&editor.project).ok()?;
        self.backed_up = Some(editor.project.clone());
        let target = path.clone();
        thread::spawn(move || {
            // A failed backup must never disturb the work in progress.
            let _ = write_atomically(&target, &json);
        });
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::Edit;

    use super::*;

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
        let saved = backup_path(Some(Path::new("D:/films/voyage.vrs")), "voyage", None);
        assert_eq!(saved, Some(PathBuf::from("D:/films/voyage.vrs.bak")));
        let unsaved = backup_path(None, "Sans titre", Some(Path::new("C:/config/VegaRS")));
        assert_eq!(unsaved, Some(Path::new("C:/config/VegaRS").join("autosave").join("Sans titre.vrs.bak")));
        assert_eq!(backup_path(None, "Sans titre", None), None);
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
}
