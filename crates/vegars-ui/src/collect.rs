//! "Rassembler le projet": copy the project and every file it uses to a folder
//! of its own, to archive it or to take it to another computer. The project
//! being worked on is left as it is.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use vegars_core::persist::{self, PROJECT_EXTENSION};
use vegars_core::Project;

use crate::editor::Editor;

/// Folder of the copies, next to the copy of the project.
const FOLDER: &str = "Médias";
const BLOCK: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Progress {
    copied: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
}

/// How a copy ended.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// The copy of the project, and the files that could not be found.
    Done(PathBuf, Vec<PathBuf>),
    Cancelled,
    Failed(String),
}

struct Job {
    progress: Arc<Progress>,
    outcome: Arc<Mutex<Option<Outcome>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        // Leaving nothing half copied behind.
        self.progress.cancelled.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// `name` in `folder`, numbered if it is taken there.
fn free_name(folder: &Path, name: &Path) -> PathBuf {
    let (stem, extension) = (name.file_stem().unwrap_or_default(), name.extension());
    let numbered = |number: u32| {
        let mut name = stem.to_owned();
        if number > 1 {
            name.push(format!(" ({number})"));
        }
        if let Some(extension) = extension {
            name.push(".");
            name.push(extension);
        }
        folder.join(name)
    };
    (1..).map(numbered).find(|path| !path.exists()).unwrap_or_else(|| numbered(1))
}

/// Copy a file and its date, which its audio cache is known by. `Ok(false)` when
/// cancelled.
fn copy(from: &Path, to: &Path, progress: &Progress) -> io::Result<bool> {
    let (mut input, mut output) = (File::open(from)?, File::create_new(to)?);
    let mut block = vec![0; BLOCK];
    loop {
        if progress.cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let read = input.read(&mut block)?;
        if read == 0 {
            break;
        }
        output.write_all(&block[..read])?;
        progress.copied.fetch_add(read as u64, Ordering::Relaxed);
    }
    output.set_modified(input.metadata()?.modified()?)?;
    output.sync_all()?;
    Ok(true)
}

/// Copy `project` and its files to a new folder of `parent`.
fn collect(mut project: Project, parent: &Path, progress: &Progress) -> Outcome {
    let folder = free_name(parent, Path::new(&project.name));
    if let Err(error) = std::fs::create_dir(&folder) {
        return Outcome::Failed(format!("{} : {error}", folder.display()));
    }
    let outcome = copy_files(&mut project, &folder, progress);
    if !matches!(outcome, Outcome::Done(..)) {
        // Only what was just made here.
        let _ = std::fs::remove_dir_all(&folder);
    }
    outcome
}

fn copy_files(project: &mut Project, folder: &Path, progress: &Progress) -> Outcome {
    let medias = folder.join(FOLDER);
    if let Err(error) = std::fs::create_dir(&medias) {
        return Outcome::Failed(error.to_string());
    }
    let (present, missing): (Vec<PathBuf>, Vec<PathBuf>) =
        project.files().into_iter().map(Path::to_owned).partition(|file| file.is_file());
    let size = |file: &PathBuf| std::fs::metadata(file).map_or(0, |metadata| metadata.len());
    progress.total.store(present.iter().map(size).sum(), Ordering::Relaxed);
    let mut copies: HashMap<PathBuf, PathBuf> = HashMap::new();
    for file in present {
        let copy_path = free_name(&medias, Path::new(file.file_name().unwrap_or_default()));
        match copy(&file, &copy_path, progress) {
            Ok(true) => copies.insert(file, copy_path),
            Ok(false) => return Outcome::Cancelled,
            Err(error) => return Outcome::Failed(format!("{} : {error}", file.display())),
        };
    }
    project.move_files(|file| copies.get(file).cloned());
    let path = folder.join(format!("{}.{PROJECT_EXTENSION}", project.name));
    match persist::save(project, &path) {
        Ok(()) => Outcome::Done(path, missing),
        Err(error) => Outcome::Failed(error.to_string()),
    }
}

#[derive(Default)]
pub struct Collector {
    job: Option<Job>,
}

impl Collector {
    /// Whether a copy is not done yet.
    pub fn is_busy(&self) -> bool {
        // Its end is only told, and the job dropped, once the window is drawn again.
        let is_running = |job: &Job| job.outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_none();
        self.job.as_ref().is_some_and(is_running)
    }

    /// Ask where to, then start copying in the background.
    pub fn ask(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if self.job.is_some() {
            return;
        }
        let mut dialog = rfd::FileDialog::new().set_title("Rassembler le projet dans...");
        if let Some(folder) = editor.project_path.as_ref().and_then(|path| path.parent()) {
            dialog = dialog.set_directory(folder);
        }
        let Some(parent) = dialog.pick_folder() else { return };
        let (progress, outcome) = (Arc::<Progress>::default(), Arc::new(Mutex::new(None)));
        let (shared, result) = (Arc::clone(&progress), Arc::clone(&outcome));
        let (project, ctx) = (editor.project.clone(), ctx.clone());
        let thread = thread::spawn(move || {
            let ended = collect(project, &parent, &shared);
            *result.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ended);
            ctx.request_repaint();
        });
        self.job = Some(Job { progress, outcome, thread: Some(thread) });
    }

    /// Show how far the copy is; call once per frame.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        let Some(job) = &self.job else { return };
        let ended = job.outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(ended) = ended {
            editor.status = match ended {
                Outcome::Done(path, missing) if missing.is_empty() => format!("Projet rassemblé : {}", path.display()),
                Outcome::Done(path, missing) => {
                    let names = missing.iter().take(3).map(|file| file.display().to_string()).collect::<Vec<_>>();
                    let (count, names) = (missing.len(), names.join(", "));
                    format!("Projet rassemblé sans {count} fichier(s) introuvable(s) ({names}) : {}", path.display())
                }
                Outcome::Cancelled => "Copie du projet annulée".to_owned(),
                Outcome::Failed(error) => format!("Copie du projet impossible : {error}"),
            };
            self.job = None;
            return;
        }
        let (copied, total) = (&job.progress.copied, &job.progress.total);
        let [copied, total] = [copied, total].map(|bytes| bytes.load(Ordering::Relaxed) as f32 / 1e6);
        let mut cancel = false;
        egui::Window::new("Rassembler le projet")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let text = format!("{copied:.0} / {total:.0} Mo");
                ui.add(egui::ProgressBar::new(copied / total.max(1.0)).text(text).desired_width(320.0));
                cancel = ui.button("Annuler").clicked();
            });
        if cancel {
            job.progress.cancelled.store(true, Ordering::Relaxed);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
impl Collector {
    /// One whose copy goes on until [`Collector::end`].
    pub fn copying() -> Self {
        Self { job: Some(Job { progress: Arc::default(), outcome: Arc::default(), thread: None }) }
    }

    pub fn end(&self) {
        self.job.iter().for_each(|job| *job.outcome.lock().unwrap() = Some(Outcome::Cancelled));
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::Time;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("vegars-collect-{}-{name}", std::process::id()));
        std::fs::create_dir_all(folder.join("un")).unwrap();
        std::fs::create_dir_all(folder.join("deux")).unwrap();
        folder
    }

    /// Two media of the same name, a LUT, and a media that is gone.
    fn project(folder: &Path) -> Project {
        let mut project = Project::new("Voyage");
        for (file, content) in [("un/a.mp4", "first"), ("deux/A.mp4", "second"), ("b.cube", "table")] {
            std::fs::write(folder.join(file), content).unwrap();
        }
        for file in ["un/a.mp4", "deux/A.mp4", "gone.mp4"] {
            project.add_media(folder.join(file), Time::from_secs(1), None, None);
        }
        project.add_lut(folder.join("b.cube"));
        project
    }

    #[test]
    fn the_copy_stands_on_its_own_and_the_original_is_untouched() {
        let folder = folder("whole");
        let project = project(&folder);
        let before = project.clone();
        let progress = Progress::default();
        let Outcome::Done(path, missing) = collect(project.clone(), &folder, &progress) else { panic!() };
        assert_eq!(missing, [folder.join("gone.mp4")]);
        assert_eq!(progress.copied.load(Ordering::Relaxed), 16);
        assert_eq!(project, before);
        // Taken elsewhere, without the originals.
        let away = folder.join("ailleurs");
        std::fs::rename(folder.join("Voyage"), &away).unwrap();
        for file in ["un/a.mp4", "deux/A.mp4", "b.cube"] {
            std::fs::remove_file(folder.join(file)).unwrap();
        }
        assert_eq!(path, folder.join("Voyage").join("Voyage.vrs"));
        let copy = persist::load(away.join("Voyage.vrs")).unwrap();
        let contents: Vec<_> = copy.files().iter().map(|file| std::fs::read_to_string(file).ok()).collect();
        let expected = [Some("first"), Some("second"), None, Some("table")].map(|content| content.map(str::to_owned));
        assert_eq!(contents, expected);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_copy_that_does_not_end_leaves_nothing_and_never_replaces_a_folder() {
        let folder = folder("cancelled");
        let project = project(&folder);
        std::fs::create_dir(folder.join("Voyage")).unwrap();
        std::fs::write(folder.join("Voyage").join("mine"), "precious").unwrap();
        let progress = Progress::default();
        progress.cancelled.store(true, Ordering::Relaxed);
        assert_eq!(collect(project.clone(), &folder, &progress), Outcome::Cancelled);
        assert!(!folder.join("Voyage (2)").exists());
        assert!(matches!(collect(project, &folder, &Progress::default()), Outcome::Done(..)));
        assert_eq!(std::fs::read(folder.join("Voyage").join("mine")).unwrap(), b"precious");
        assert!(folder.join("Voyage (2)").join("Voyage.vrs").exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
