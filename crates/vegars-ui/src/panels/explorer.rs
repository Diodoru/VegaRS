//! File explorer tab. Directories are listed on a worker thread so that a
//! slow disk or network share never freezes the interface.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egui::{RichText, ScrollArea, Ui};

use crate::icons::{icon_button, Icon};
use crate::import;
use crate::theme;

const MEDIA_EXTENSIONS: [&str; 14] =
    ["mp4", "mkv", "mov", "avi", "webm", "m4v", "mts", "wav", "mp3", "flac", "aac", "m4a", "ogg", "vrs"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

impl Entry {
    /// Whether the file looks like something VegaRS will be able to open.
    pub fn is_media(&self) -> bool {
        !self.is_dir
            && self
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| MEDIA_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
    }
}

impl Entry {
    /// Whether the file is a media file that can be imported in a project.
    pub fn is_importable(&self) -> bool {
        self.is_media() && !self.path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vrs"))
    }
}

/// List a directory: folders first, then files, each sorted by name.
pub fn list_dir(dir: &Path) -> Result<Vec<Entry>, String> {
    let read = std::fs::read_dir(dir).map_err(|error| error.to_string())?;
    let mut entries: Vec<Entry> = read
        .flatten()
        .map(|entry| {
            let path = entry.path();
            Entry { name: entry.file_name().to_string_lossy().into_owned(), is_dir: path.is_dir(), path }
        })
        .filter(|entry| !entry.name.starts_with('.'))
        .collect();
    entries.sort_by_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

/// Filesystem roots: drive letters on Windows, `/` elsewhere.
fn roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        ('A'..='Z').map(|letter| PathBuf::from(format!("{letter}:\\"))).filter(|root| root.exists()).collect()
    } else {
        vec![PathBuf::from("/")]
    }
}

type Listing = (PathBuf, Result<Vec<Entry>, String>, Vec<PathBuf>);

pub struct ExplorerState {
    dir: PathBuf,
    entries: Vec<Entry>,
    roots: Vec<PathBuf>,
    error: Option<String>,
    selected: Option<PathBuf>,
    pending: Option<Receiver<Listing>>,
}

impl Default for ExplorerState {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        let dir = home.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
        let mut state = Self {
            dir: dir.clone(),
            entries: Vec::new(),
            roots: Vec::new(),
            error: None,
            selected: None,
            pending: None,
        };
        state.navigate(dir, None);
        state
    }
}

impl ExplorerState {
    /// Start listing `dir` in the background.
    fn navigate(&mut self, dir: PathBuf, ctx: Option<&egui::Context>) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.cloned();
        thread::spawn(move || {
            let listing = list_dir(&dir);
            // The receiver is gone if the user navigated elsewhere meanwhile.
            let _ = sender.send((dir, listing, roots()));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
        self.pending = Some(receiver);
    }

    fn poll(&mut self) {
        let Some(receiver) = &self.pending else { return };
        match receiver.try_recv() {
            Ok((dir, listing, roots)) => {
                self.pending = None;
                self.roots = roots;
                match listing {
                    Ok(entries) => {
                        self.dir = dir;
                        self.entries = entries;
                        self.error = None;
                    }
                    Err(error) => self.error = Some(format!("{} : {error}", dir.display())),
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
        }
    }
}

/// What the user asked for in the explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplorerAction {
    /// Double-click on a media file: import it and place it at the cursor.
    Import(PathBuf),
    /// Double-click on a `.vrs` file: open that project.
    OpenProject(PathBuf),
}

pub fn show(ui: &mut Ui, state: &mut ExplorerState) -> Option<ExplorerAction> {
    state.poll();
    let mut target = None;
    let mut action = None;

    ui.horizontal_wrapped(|ui| {
        if icon_button(ui, Icon::Up, egui::vec2(20.0, 18.0)).on_hover_text("Dossier parent").clicked() {
            target = state.dir.parent().map(Path::to_path_buf);
        }
        for root in &state.roots {
            let label = root.display().to_string();
            if ui.small_button(label.trim_end_matches('\\')).clicked() {
                target = Some(root.clone());
            }
        }
        if state.pending.is_some() {
            ui.spinner();
        }
    });
    ui.label(RichText::new(state.dir.display().to_string()).color(theme::TEXT_DIM).small());
    if let Some(error) = &state.error {
        ui.colored_label(theme::METER_HIGH, error);
    }
    ui.separator();

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for entry in &state.entries {
            let selected = state.selected.as_deref() == Some(entry.path.as_path());
            let text = if entry.is_dir {
                RichText::new(format!("[ {} ]", entry.name)).strong()
            } else if entry.is_media() {
                RichText::new(format!("    {}", entry.name)).color(theme::ACCENT)
            } else {
                RichText::new(format!("    {}", entry.name)).color(theme::TEXT_DIM)
            };
            let response = ui.selectable_label(selected, text);
            if response.clicked() {
                state.selected = Some(entry.path.clone());
            }
            if entry.is_dir {
                if response.double_clicked() {
                    target = Some(entry.path.clone());
                }
            } else if entry.is_importable() {
                // Media files go to the project by double-click or by drag-and-drop.
                if response.double_clicked() {
                    action = Some(ExplorerAction::Import(entry.path.clone()));
                }
                import::drag_source(ui, &response, &entry.path);
            } else if entry.is_media() && response.double_clicked() {
                action = Some(ExplorerAction::OpenProject(entry.path.clone()));
            }
        }
        if state.entries.is_empty() && state.pending.is_none() {
            ui.weak("Dossier vide");
        }
    });

    if let Some(dir) = target {
        state.navigate(dir, Some(ui.ctx()));
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_first_then_files_by_name() {
        let dir = std::env::temp_dir().join(format!("vegars-explorer-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("zeta")).unwrap();
        std::fs::create_dir_all(dir.join("Alpha")).unwrap();
        for file in ["b.MP4", "a.txt", ".hidden"] {
            std::fs::write(dir.join(file), b"").unwrap();
        }

        let entries = list_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();

        let entries = entries.unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "zeta", "a.txt", "b.MP4"]);
        let media: Vec<bool> = entries.iter().map(Entry::is_media).collect();
        assert_eq!(media, vec![false, false, false, true]);
        assert!(entries[3].is_importable());
        let project = Entry { name: "film.vrs".into(), path: dir.join("film.vrs"), is_dir: false };
        assert!(project.is_media() && !project.is_importable());
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        assert!(list_dir(Path::new("Z:/vegars/does/not/exist")).is_err());
    }
}
