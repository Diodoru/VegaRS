//! File explorer tab. Directories are listed on a worker thread so that a
//! slow disk or network share never freezes the interface. Videos and
//! images show a thumbnail; folders, sounds and projects a dedicated icon.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egui::{pos2, Align2, Color32, FontId, Rect, Response, RichText, ScrollArea, Sense, Ui};
use serde::{Deserialize, Serialize};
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
/// The extensions of the files that can be imported.
pub fn media_extensions() -> Vec<&'static str> {
    [&VIDEO_EXTENSIONS[..], &AUDIO_EXTENSIONS, &IMAGE_EXTENSIONS].concat()
}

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

/// How the explorer shows a folder: thumbnails of three sizes, or a list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExplorerView {
    Small,
    Medium,
    #[default]
    Large,
    List,
}

impl ExplorerView {
    pub const ALL: [ExplorerView; 4] =
        [ExplorerView::Small, ExplorerView::Medium, ExplorerView::Large, ExplorerView::List];

    pub fn label(self) -> &'static str {
        match self {
            ExplorerView::Small => "Petites miniatures",
            ExplorerView::Medium => "Moyennes miniatures",
            ExplorerView::Large => "Grandes miniatures",
            ExplorerView::List => "Liste",
        }
    }

    /// Width of a thumbnail cell; `None` for the list.
    pub fn cell_width(self) -> Option<f32> {
        match self {
            ExplorerView::Small => Some(92.0),
            ExplorerView::Medium => Some(136.0),
            ExplorerView::Large => Some(188.0),
            ExplorerView::List => None,
        }
    }
}

/// Size of a thumbnail cell of `width`: a 16:9 picture above one line of title.
pub fn cell_size(width: f32) -> egui::Vec2 {
    egui::vec2(width, (width - 8.0) * 9.0 / 16.0 + CELL_TITLE_HEIGHT + 8.0)
}

/// Height of the title under a thumbnail.
const CELL_TITLE_HEIGHT: f32 = 20.0;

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
    pub view: ExplorerView,
    /// Folder the explorer starts in, chosen with "Définir comme dossier par défaut".
    pub default_dir: Option<PathBuf>,
}

/// The user's home folder, or the current folder when it is not known.
pub fn home_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    home.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
}

/// Folder the explorer opens in: the default folder chosen by the user if
/// it still exists (an unplugged drive must not leave the explorer empty),
/// the home folder otherwise.
pub fn start_dir(default_dir: Option<&Path>) -> PathBuf {
    default_dir.filter(|dir| dir.is_dir()).map_or_else(home_dir, Path::to_path_buf)
}

impl Default for ExplorerState {
    fn default() -> Self {
        Self::starting_in(None)
    }
}

impl ExplorerState {
    /// An explorer opening in the user's default folder, if there is one.
    pub fn starting_in(default_dir: Option<PathBuf>) -> Self {
        let dir = start_dir(default_dir.as_deref());
        let mut state = Self {
            dir: dir.clone(),
            entries: Vec::new(),
            roots: Vec::new(),
            error: None,
            selected: None,
            pending: None,
            filter: Filter::default(),
            view: ExplorerView::default(),
            default_dir,
        };
        state.navigate(dir, None);
        state
    }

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
    /// Look at a media file in the Trimmer.
    Trim(PathBuf),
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
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click_and_drag());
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
    let texture = kind.has_picture().then(|| thumbnails.texture(ui.ctx(), path, poster, None)).flatten();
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

/// A file or folder to show in a grid.
#[derive(Clone, Copy)]
pub struct FileItem<'a> {
    pub path: &'a Path,
    pub kind: EntryKind,
    /// Position of the thumbnail in the media.
    pub poster: Time,
    pub name: &'a str,
}

/// One cell of a thumbnail grid: a thumbnail or a large icon, with the name
/// centred underneath. Returns the response of the whole cell.
pub fn grid_cell(ui: &mut Ui, thumbnails: &Thumbnails, item: FileItem<'_>, width: f32, selected: bool) -> Response {
    let FileItem { path, kind, poster, name } = item;
    let (rect, response) = ui.allocate_exact_size(cell_size(width), Sense::click_and_drag());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 4.0, theme::ACCENT.gamma_multiply(0.45));
    } else if response.hovered() {
        painter.rect_filled(rect, 4.0, theme::BORDER);
    }
    let picture = Rect::from_min_max(
        rect.min + egui::vec2(4.0, 4.0),
        pos2(rect.right() - 4.0, rect.bottom() - CELL_TITLE_HEIGHT - 4.0),
    );
    let texture = kind.has_picture().then(|| thumbnails.texture(ui.ctx(), path, poster, None)).flatten();
    match (texture, kind.icon()) {
        (Some(texture), _) => {
            painter.rect_filled(picture, 2.0, Color32::BLACK);
            thumbs::paint_fit(painter, &texture, picture);
        }
        (None, Some(icon)) => icons::paint(painter, picture, icon, icon_color(kind)),
        (None, None) => {}
    }
    let color = if kind == EntryKind::Other { theme::TEXT_DIM } else { theme::TEXT };
    let font = FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(name.to_owned(), font, color);
    // Centred when it fits; a long name starts at the left edge and is cut.
    let title = Rect::from_min_max(
        pos2(rect.left() + 3.0, rect.bottom() - CELL_TITLE_HEIGHT - 2.0),
        pos2(rect.right() - 3.0, rect.bottom() - 2.0),
    );
    let x = if galley.size().x <= title.width() { title.center().x - galley.size().x / 2.0 } else { title.left() };
    painter.with_clip_rect(title).galley(pos2(x, title.center().y - galley.size().y / 2.0), galley, color);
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
        if icon_button(ui, Icon::Home, egui::vec2(20.0, 18.0))
            .on_hover_text("Dossier d'accueil : le dossier par défaut, sinon le dossier personnel")
            .clicked()
        {
            target = Some(start_dir(state.default_dir.as_deref()));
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
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("explorer_filter").selected_text(state.filter.label()).width(220.0).show_ui(
            ui,
            |ui| {
                for filter in [Filter::Compatible, Filter::All] {
                    ui.selectable_value(&mut state.filter, filter, filter.label());
                }
            },
        );
        egui::ComboBox::from_id_salt("explorer_view").selected_text(state.view.label()).width(150.0).show_ui(
            ui,
            |ui| {
                for view in ExplorerView::ALL {
                    ui.selectable_value(&mut state.view, view, view.label());
                }
            },
        );
    });
    ui.horizontal(|ui| {
        let is_default = state.default_dir.as_deref() == Some(state.dir.as_path());
        let label = if is_default { "Dossier par défaut" } else { "Définir comme dossier par défaut" };
        let button = ui.add_enabled(!is_default, egui::Button::new(label).small());
        if button.on_hover_text("VegaRS ouvrira l'explorateur dans ce dossier à chaque lancement").clicked() {
            state.default_dir = Some(state.dir.clone());
        }
        ui.label(RichText::new(state.dir.display().to_string()).color(theme::TEXT_DIM).small());
    });
    if let Some(error) = &state.error {
        ui.colored_label(theme::METER_HIGH, error);
    }
    ui.separator();

    let cell_width = state.view.cell_width();
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let mut shown = 0;
        let mut entries = |ui: &mut Ui| {
            for entry in state.entries.iter().filter(|entry| state.filter.accepts(entry)) {
                shown += 1;
                let kind = entry.kind();
                let selected = state.selected.as_deref() == Some(entry.path.as_path());
                let poster = Time::from_secs(1);
                let response = match cell_width {
                    Some(width) => {
                        let item = FileItem { path: &entry.path, kind, poster, name: &entry.name };
                        grid_cell(ui, thumbnails, item, width, selected)
                    }
                    None => file_row(ui, thumbnails, &entry.path, kind, poster, &entry.name, selected),
                };
                let response = response.on_hover_text(&entry.name);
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
                        import::drag_source(&response, &entry.path);
                        response.context_menu(|ui| {
                            if ui.button("Ouvrir dans le Trimmer").clicked() {
                                action = Some(ExplorerAction::Trim(entry.path.clone()));
                                ui.close();
                            }
                        });
                    }
                    _ => {}
                }
            }
        };
        if cell_width.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                entries(ui);
            });
        } else {
            ui.spacing_mut().item_spacing.y = 1.0;
            entries(ui);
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
    fn the_explorer_opens_on_large_thumbnails() {
        assert_eq!(ExplorerView::default(), ExplorerView::Large);
        let widths: Vec<Option<f32>> = ExplorerView::ALL.iter().map(|view| view.cell_width()).collect();
        assert!(widths[0] < widths[1] && widths[1] < widths[2]);
        assert_eq!(widths[3], None);
        // A cell holds a 16:9 picture and its title.
        let cell = cell_size(168.0);
        assert_eq!((cell.x, cell.y), (168.0, 90.0 + CELL_TITLE_HEIGHT + 8.0));
    }

    #[test]
    fn the_explorer_starts_in_the_default_folder_when_it_exists() {
        let existing = std::env::temp_dir();
        assert_eq!(start_dir(Some(&existing)), existing);
        // A default folder that is gone (unplugged drive) falls back to the home folder.
        assert_eq!(start_dir(Some(Path::new("Z:/vegars/unplugged"))), home_dir());
        assert_eq!(start_dir(None), home_dir());

        let state = ExplorerState::starting_in(Some(existing.clone()));
        assert_eq!((state.dir.clone(), state.default_dir.clone()), (existing.clone(), Some(existing)));
        assert_eq!(ExplorerState::default().dir, home_dir());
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
