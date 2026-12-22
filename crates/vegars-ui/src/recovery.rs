//! Getting work back after a crash. An automatic backup that is still there
//! when VegaRS starts, or that is more recent than the project being opened,
//! was left by a session that ended badly: the user chooses what becomes of it.

use std::collections::VecDeque;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use egui::{Id, Modal, RichText};
use vegars_core::persist::PROJECT_EXTENSION;

use crate::autosave::{backup_of, unsaved_dir, BACKUP_SUFFIX};
use crate::theme;

/// An automatic backup left by an earlier session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub file: PathBuf,
    /// The project it is a backup of; `None` for one that was never saved.
    pub project: Option<PathBuf>,
    pub written: SystemTime,
}

/// What to do with a backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Restore,
    /// Leave it where it is and carry on without it.
    Ignore,
    Delete,
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// The backup of the project saved at `project`, if it is more recent.
pub fn newer_backup(project: &Path) -> Option<Backup> {
    let file = backup_of(project);
    let written = modified(&file)?;
    let newer = modified(project).is_none_or(|saved| written > saved);
    newer.then(|| Backup { file, project: Some(project.to_owned()), written })
}

/// The project that the backup at `file` protects: `film.vrs` for
/// `film.vrs.bak`, `None` for a project that was never saved. The outer
/// `None` means that `file` is not a backup.
pub fn protected_project(file: &Path, config_dir: Option<&Path>) -> Option<Option<PathBuf>> {
    let project = file.with_extension("");
    let has = |path: &Path, wanted: &str| path.extension().is_some_and(|found| found.eq_ignore_ascii_case(wanted));
    if !has(file, BACKUP_SUFFIX) || !has(&project, PROJECT_EXTENSION) {
        return None;
    }
    let never_saved = config_dir.is_some_and(|dir| file.parent() == Some(&unsaved_dir(dir)));
    Some((!never_saved).then_some(project))
}

/// The backups to offer when VegaRS starts, most recent first: the one of
/// the last project worked on and those of the projects never saved.
pub fn left_behind(last_project: Option<&Path>, config_dir: Option<&Path>) -> Vec<Backup> {
    let entries = config_dir.and_then(|dir| std::fs::read_dir(unsaved_dir(dir)).ok());
    let unsaved = entries.into_iter().flatten().flatten().filter_map(|entry| {
        let file = entry.path();
        protected_project(&file, config_dir)?;
        Some(Backup { written: modified(&file)?, file, project: None })
    });
    let mut found: Vec<Backup> = last_project.and_then(newer_backup).into_iter().chain(unsaved).collect();
    found.sort_by_key(|backup| std::cmp::Reverse(backup.written));
    found
}

/// Held while VegaRS runs, and released by the system even after a crash.
pub struct InstanceLock(#[allow(dead_code)] Option<File>);

/// Take the lock telling that VegaRS is running. `None` if another window has
/// it: the backups in the configuration folder may then be its work in progress.
pub fn lock_instance(config_dir: Option<&Path>) -> Option<InstanceLock> {
    let open = |dir: &Path| {
        std::fs::create_dir_all(dir).ok()?;
        File::create(dir.join("instance.lock")).ok()
    };
    let Some(file) = config_dir.and_then(open) else { return Some(InstanceLock(None)) };
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => None,
        // Without locks on this drive, act as if alone, as before.
        Ok(()) | Err(TryLockError::Error(_)) => Some(InstanceLock(Some(file))),
    }
}

/// How long ago something happened.
fn ago(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    let count = |count: u64, unit: &str| format!("il y a {count} {unit}{}", if count > 1 { "s" } else { "" });
    match minutes {
        0 => "il y a moins d'une minute".to_owned(),
        1..60 => count(minutes, "minute"),
        60..1440 => count(minutes / 60, "heure"),
        _ => count(minutes / 1440, "jour"),
    }
}

fn age(time: SystemTime) -> String {
    ago(time.elapsed().unwrap_or_default())
}

/// The question about the backups found, one at a time.
#[derive(Default)]
pub struct RecoveryDialog {
    waiting: VecDeque<Backup>,
}

impl RecoveryDialog {
    /// Ask about `backups`, instead of any question still on screen.
    pub fn ask(&mut self, backups: impl IntoIterator<Item = Backup>) {
        self.waiting = backups.into_iter().collect();
    }

    /// Whether a question is on screen. Nothing else should react to the
    /// keyboard meanwhile.
    pub fn is_open(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Show the question, if there is one, and return the answer.
    pub fn ui(&mut self, ctx: &egui::Context) -> Option<(Backup, Choice)> {
        let backup = self.waiting.front()?;
        let mut choice = None;
        Modal::new(Id::unique("recovery")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading("Récupérer votre travail ?");
            ui.add_space(6.0);
            match &backup.project {
                Some(project) => {
                    ui.label("Une sauvegarde automatique plus récente que ce projet a été trouvée :");
                    ui.label(RichText::new(project.display().to_string()).strong());
                    if let Some(saved) = modified(project) {
                        ui.label(format!("Projet enregistré {}", age(saved)));
                    }
                }
                None => {
                    ui.label("VegaRS ne s'est pas fermé normalement. Un projet jamais enregistré a été sauvegardé :");
                    let name = backup.file.file_name().unwrap_or_default().to_string_lossy();
                    ui.label(RichText::new(name).strong());
                }
            }
            ui.label(format!("Sauvegarde automatique faite {}", age(backup.written)));
            if self.waiting.len() > 1 {
                let others = format!("{} autre(s) sauvegarde(s) à examiner ensuite", self.waiting.len() - 1);
                ui.label(RichText::new(others).color(theme::TEXT_DIM).small());
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                for (label, hint, answer) in [
                    ("Restaurer", "Ouvrir la sauvegarde. Enregistrez ensuite le projet pour la garder", Choice::Restore),
                    (
                        "Ignorer",
                        "Continuer sans elle. Elle reste sur le disque, jusqu'à ce que ce projet soit de nouveau modifié",
                        Choice::Ignore,
                    ),
                    ("Supprimer la sauvegarde", "L'effacer définitivement", Choice::Delete),
                ] {
                    if ui.button(label).on_hover_text(hint).clicked() {
                        choice = Some(answer);
                    }
                }
            });
        });
        let choice = choice?;
        let backup = self.waiting.pop_front()?;
        if choice == Choice::Restore {
            // One project at a time: the other backups stay for later.
            self.waiting.clear();
        }
        Some((backup, choice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vegars-recovery-{}-{name}", std::process::id()));
        std::fs::create_dir_all(unsaved_dir(&dir)).unwrap();
        dir
    }

    /// Write a file dated `minutes` ago.
    fn write_dated(path: &Path, minutes: u64) {
        std::fs::write(path, "{}").unwrap();
        let time = SystemTime::now() - Duration::from_secs(60 * minutes);
        File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn only_a_backup_more_recent_than_the_project_counts() {
        let dir = temp_dir("newer");
        let project = dir.join("film.vrs");
        write_dated(&project, 10);
        assert_eq!(newer_backup(&project), None);
        write_dated(&backup_of(&project), 30);
        assert_eq!(newer_backup(&project), None);
        write_dated(&backup_of(&project), 5);
        let found = newer_backup(&project).unwrap();
        assert_eq!((found.file, found.project.as_ref()), (dir.join("film.vrs.bak"), Some(&project)));
        // All that is left of the project.
        std::fs::remove_file(&project).unwrap();
        assert!(newer_backup(&project).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_crash_is_noticed_at_the_next_start() {
        let dir = temp_dir("start");
        assert_eq!(left_behind(None, Some(&dir)), vec![]);
        let project = dir.join("film.vrs");
        write_dated(&project, 60);
        write_dated(&backup_of(&project), 20);
        write_dated(&unsaved_dir(&dir).join("Sans titre.vrs.bak"), 40);
        write_dated(&unsaved_dir(&dir).join("Sans titre (2).vrs.bak"), 3);
        // A write cut short by the crash is not a backup.
        write_dated(&unsaved_dir(&dir).join("Sans titre (3).vrs.bak.tmp"), 1);

        let found = left_behind(Some(&project), Some(&dir));
        std::fs::remove_dir_all(&dir).unwrap();

        let names: Vec<_> = found.iter().map(|backup| backup.file.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["Sans titre (2).vrs.bak", "film.vrs.bak", "Sans titre.vrs.bak"]);
        assert_eq!(found[1].project, Some(project));
        assert_eq!(found[0].project, None);
        assert_eq!(left_behind(None, None), vec![]);
    }

    #[test]
    fn backups_know_their_project() {
        let config = Path::new("C:/config/VegaRS");
        let project = |file: &str| protected_project(Path::new(file), Some(config));
        assert_eq!(project("D:/films/voyage.vrs.bak"), Some(Some(PathBuf::from("D:/films/voyage.vrs"))));
        assert_eq!(protected_project(&unsaved_dir(config).join("Sans titre.vrs.bak"), Some(config)), Some(None));
        assert_eq!(project("D:/films/voyage.vrs"), None);
        assert_eq!(project("D:/films/notes.bak"), None);
    }

    #[test]
    fn a_second_window_does_not_touch_the_work_of_the_first() {
        let dir = temp_dir("lock");
        let first = lock_instance(Some(&dir));
        assert!(first.is_some());
        assert!(lock_instance(Some(&dir)).is_none());
        drop(first);
        assert!(lock_instance(Some(&dir)).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(lock_instance(None).is_some());
    }

    #[test]
    fn ages_read_well() {
        let minutes = |minutes: u64| ago(Duration::from_secs(60 * minutes + 10));
        assert_eq!(minutes(0), "il y a moins d'une minute");
        assert_eq!(minutes(1), "il y a 1 minute");
        assert_eq!(minutes(59), "il y a 59 minutes");
        assert_eq!(minutes(90), "il y a 1 heure");
        assert_eq!(minutes(60 * 50), "il y a 2 jours");
    }
}
