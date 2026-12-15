//! File explorer tab. Directories are listed on a worker thread so that a
//! slow disk or network share never freezes the interface. Videos and
//! images show a thumbnail; folders, sounds and projects a dedicated icon.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egui::{pos2, Align2, Color32, FontId, Rect, Response, RichText, ScrollArea, Sense, Ui};
use vegars_core::Time;
use vegars_media::IMAGE_EXTENSIONS;

use crate::icons::{self, icon_button, Icon};
use crate::import;
use crate::theme;
use crate::thumbs::{self, Thumbnails};

const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "mkv", "mov", "avi", "webm", "m4v", "mts"];
const AUDIO_EXTENSIONS: [&str; 6] = ["wav", "mp3", "flac", "aac", "m4a", "ogg"];
const PROJECT_EXTENSION: &str = "vrs";

/// Height of a row of the file list.
const ROW_HEIGHT: f32 = 24.0;

/// What a directory entry is, as far as VegaRS is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    Video,
    Audio,
    Image,
    Project,
    /// A file VegaRS cannot open.
    Other,
}

impl EntryKind {
    fn of_file(path: &Path) -> Self {
        let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
            return EntryKind::Other;
        };
        let extension = extension.to_ascii_lowercase();
        let extension = extension.as_str();
        if VIDEO_EXTENSIONS.contains(&extension) {
            EntryKind::Video
        } else if AUDIO_EXTENSIONS.contains(&extension) {
            EntryKind::Audio
        } else if IMAGE_EXTENSIONS.contains(&extension) {
            EntryKind::Image
        } else if extension == PROJECT_EXTENSION {
            EntryKind::Project
        } else {
            EntryKind::Other
        }
    }

    /// Icon standing for the kind, when there is no thumbnail to show.
    pub fn icon(self) -> Option<Icon> {
        match self {
            EntryKind::Folder => Some(Icon::Folder),
            EntryKind::Video => Some(Icon::Film),
            EntryKind::Audio => Some(Icon::Sound),
            EntryKind::Image => Some(Icon::Picture),
            EntryKind::Project => Some(Icon::Project),
            EntryKind::Other => None,
        }
    }

    /// Whether a thumbnail can be extracted from the file.
    pub fn has_picture(self) -> bool {
        matches!(self, EntryKind::Video | EntryKind::Image)
    }
}

/// Kind of a media file, from its extension.
pub fn kind_of(path: &Path) -> EntryKind {
    EntryKind::of_file(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

impl Entry {
    pub fn kind(&self) -> EntryKind {
        if self.is_dir {
            EntryKind::Folder
        } else {
            EntryKind::of_file(&self.path)
        }
    }

    /// Whether the file is a media file that can be imported in a project.
    pub fn is_importable(&self) -> bool {
        matches!(self.kind(), EntryKind::Video | EntryKind::Audio | EntryKind::Image)
    }
}

/// Which entries the explorer lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// Folders, media files and projects: hides side files such as the
    /// `.sfk` peak files other editors leave next to the media.
    #[default]
    Compatible,
    All,
}

impl Filter {
    pub fn label(self) -> &'static str {
        match self {
            Filter::Compatible => "Médias et dossiers compatibles",
            Filter::All => "Tous les fichiers",
        }
    }

    pub fn accepts(self, entry: &Entry) -> bool {
        self == Filter::All || entry.kind() != EntryKind::Other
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
    pub filter: Filter,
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
            filter: Filter::default(),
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

/// One row of a file list: a thumbnail or an icon, then a text. Returns the
/// response of the whole row.
pub fn file_row(
    ui: &mut Ui,
    thumbnails: &Thumbnails,
    path: &Path,
    kind: EntryKind,
    poster: Time,
    text: &str,
    selected: bool,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    if !ui.is_rect_visible(rect) {
        // Off-screen rows cost nothing: no thumbnail is requested for them.
        return response;
    }
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 2.0, theme::ACCENT.gamma_multiply(0.45));
    } else if response.hovered() {
        painter.rect_filled(rect, 2.0, theme::BORDER);
    }
    let slot =
        Rect::from_min_max(pos2(rect.left() + 4.0, rect.top() + 2.0), pos2(rect.left() + 36.0, rect.bottom() - 2.0));
    let texture = kind.has_picture().then(|| thumbnails.texture(ui.ctx(), path, poster)).flatten();
    match (texture, kind.icon()) {
        (Some(texture), _) => thumbs::paint_cover(painter, &texture, slot),
        (None, Some(icon)) => icons::paint(painter, slot, icon, icon_color(kind)),
        (None, None) => {}
    }
    let color = match kind {
        EntryKind::Other => theme::TEXT_DIM,
        _ => theme::TEXT,
    };
    painter.with_clip_rect(rect).text(
        pos2(slot.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.5),
        color,
    );
    response
}

/// Colour of the icon of each kind of entry.
pub fn icon_color(kind: EntryKind) -> Color32 {
    match kind {
        EntryKind::Folder => Color32::from_rgb(0xE2, 0xB8, 0x5A),
        EntryKind::Video | EntryKind::Image => theme::VIDEO_EVENT,
        EntryKind::Audio => theme::AUDIO_EVENT,
        EntryKind::Project => theme::ACCENT,
        EntryKind::Other => theme::TEXT_DIM,
    }
}

pub fn show(ui: &mut Ui, state: &mut ExplorerState, thumbnails: &Thumbnails) -> Option<ExplorerAction> {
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
    egui::ComboBox::from_id_salt("explorer_filter").selected_text(state.filter.label()).width(230.0).show_ui(
        ui,
        |ui| {
            for filter in [Filter::Compatible, Filter::All] {
                ui.selectable_value(&mut state.filter, filter, filter.label());
            }
        },
    );
    ui.label(RichText::new(state.dir.display().to_string()).color(theme::TEXT_DIM).small());
    if let Some(error) = &state.error {
        ui.colored_label(theme::METER_HIGH, error);
    }
    ui.separator();

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        let mut shown = 0;
        for entry in state.entries.iter().filter(|entry| state.filter.accepts(entry)) {
            shown += 1;
            let kind = entry.kind();
            let selected = state.selected.as_deref() == Some(entry.path.as_path());
            let response = file_row(ui, thumbnails, &entry.path, kind, Time::from_secs(1), &entry.name, selected);
            if response.clicked() {
                state.selected = Some(entry.path.clone());
            }
            match kind {
                EntryKind::Folder if response.double_clicked() => target = Some(entry.path.clone()),
                EntryKind::Project if response.double_clicked() => {
                    action = Some(ExplorerAction::OpenProject(entry.path.clone()));
                }
                EntryKind::Video | EntryKind::Audio | EntryKind::Image => {
                    // Media files go to the project by double-click or by drag-and-drop.
                    if response.double_clicked() {
                        action = Some(ExplorerAction::Import(entry.path.clone()));
                    }
                    import::drag_source(ui, &response, &entry.path);
                }
                _ => {}
            }
        }
        if shown == 0 && state.pending.is_none() {
            ui.weak(if state.entries.is_empty() { "Dossier vide" } else { "Aucun fichier compatible dans ce dossier" });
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

    fn file(name: &str) -> Entry {
        Entry { name: name.into(), path: PathBuf::from(name), is_dir: false }
    }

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
        let kinds: Vec<EntryKind> = entries.iter().map(Entry::kind).collect();
        assert_eq!(kinds, vec![EntryKind::Folder, EntryKind::Folder, EntryKind::Other, EntryKind::Video]);
    }

    #[test]
    fn a_missing_directory_is_an_error() {
        assert!(list_dir(Path::new("Z:/vegars/does/not/exist")).is_err());
    }

    #[test]
    fn kinds_are_recognised_by_extension() {
        let kind = |name: &str| file(name).kind();
        assert_eq!(kind("clip.MOV"), EntryKind::Video);
        assert_eq!(kind("voix.flac"), EntryKind::Audio);
        assert_eq!(kind("photo.JPEG"), EntryKind::Image);
        assert_eq!(kind("logo.webp"), EntryKind::Image);
        assert_eq!(kind("film.vrs"), EntryKind::Project);
        assert_eq!(kind("clip.mp4.sfk"), EntryKind::Other);
        assert_eq!(kind("LISEZMOI"), EntryKind::Other);
        assert!(file("photo.png").is_importable() && file("son.wav").is_importable());
        assert!(!file("film.vrs").is_importable() && !file("notes.txt").is_importable());
    }

    #[test]
    fn the_default_filter_hides_side_files() {
        let folder = Entry { name: "rushes".into(), path: PathBuf::from("rushes"), is_dir: true };
        assert_eq!(Filter::default(), Filter::Compatible);
        assert!(Filter::Compatible.accepts(&folder));
        assert!(Filter::Compatible.accepts(&file("clip.mp4")));
        assert!(Filter::Compatible.accepts(&file("film.vrs")));
        assert!(!Filter::Compatible.accepts(&file("clip.mp4.sfk")));
        assert!(Filter::All.accepts(&file("clip.mp4.sfk")));
    }

    #[test]
    fn every_known_kind_has_an_icon_and_only_pictures_have_thumbnails() {
        for kind in [EntryKind::Folder, EntryKind::Video, EntryKind::Audio, EntryKind::Image, EntryKind::Project] {
            assert!(kind.icon().is_some());
        }
        assert_eq!(EntryKind::Other.icon(), None);
        assert!(EntryKind::Video.has_picture() && EntryKind::Image.has_picture());
        assert!(!EntryKind::Audio.has_picture() && !EntryKind::Folder.has_picture());
    }
}
