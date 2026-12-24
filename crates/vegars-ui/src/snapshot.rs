//! "Capturer l'image": the picture on the monitor, saved to a file in one click.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use egui::Ui;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use serde::{Deserialize, Serialize};
use vegars_core::{Project, Time, TrackKind};
use vegars_media::RgbaImage;
use vegars_render::snapshot::snapshot;

use crate::editor::Editor;
use crate::icons::{icon_button, Icon};
use crate::logs;
use crate::preview_gpu::PreviewRenderer;
use crate::render_checks::missing_files;
use crate::shortcuts::Action;

/// Folder of the pictures, next to the project.
const FOLDER: &str = "Captures";
/// Barely lighter than a perfect one, and small enough to be sent anywhere.
const JPEG_QUALITY: u8 = 92;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotFormat {
    #[default]
    Png,
    Jpeg,
}

impl SnapshotFormat {
    const ALL: [(Self, &'static str); 2] = [(Self::Png, "PNG, sans perte"), (Self::Jpeg, "JPG, plus léger")];

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// How pictures are saved, remembered between sessions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnapshotSettings {
    pub format: SnapshotFormat,
    /// Where the user wants them; `None` for next to the project.
    pub folder: Option<PathBuf>,
}

#[derive(Default)]
pub struct Snapshots {
    pub settings: SnapshotSettings,
    /// Asked for, to be taken at the end of the frame.
    pub requested: bool,
    /// The one being saved.
    job: Option<Job>,
}

/// How long quitting waits for a picture being saved.
const LONGEST_WAIT: Duration = Duration::from_secs(5);

struct Job {
    result: Receiver<Result<PathBuf, String>>,
    thread: JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        // Quitting must not leave half a picture. It is a matter of a second,
        // unless a drive no longer answers.
        let limit = Instant::now() + LONGEST_WAIT;
        while !self.thread.is_finished() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The folder pictures go to: the one chosen, or next to the project, or among
/// the pictures of the user while the project was never saved.
fn folder(settings: &SnapshotSettings, project: Option<&Path>) -> Option<PathBuf> {
    let next_to_project = || project.and_then(Path::parent).map(|folder| folder.join(FOLDER));
    let among_pictures = || dirs::picture_dir().map(|folder| folder.join("VegaRS"));
    settings.folder.clone().or_else(next_to_project).or_else(among_pictures)
}

/// `name` without what Windows refuses in the name of a file.
pub fn clean_name(name: &str) -> String {
    let refused = |letter: char| letter.is_control() || "<>:\"/\\|?*".contains(letter);
    name.chars().map(|letter| if refused(letter) { '-' } else { letter }).collect()
}

/// The name of a picture, without its extension: the project and the time.
fn file_stem(project: &Project, time: Time) -> String {
    let name = clean_name(&project.name);
    format!("{name}_{}", time.to_timecode(project.settings.frame_rate).replace([':', ';'], "-"))
}

/// A new file in `folder`, numbered when the name is taken: nothing is replaced.
fn create(folder: &Path, stem: &str, extension: &str) -> io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(folder)?;
    let mut number = 1;
    loop {
        let suffix = if number > 1 { format!(" ({number})") } else { String::new() };
        let path = folder.join(format!("{stem}{suffix}.{extension}"));
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

fn encode(picture: &RgbaImage, format: SnapshotFormat, output: impl Write) -> Result<(), image::ImageError> {
    let rgb: Vec<u8> = picture.pixels.as_chunks::<4>().0.iter().flat_map(|[r, g, b, _]| [*r, *g, *b]).collect();
    let (width, height, color) = (picture.width, picture.height, ExtendedColorType::Rgb8);
    match format {
        SnapshotFormat::Png => PngEncoder::new(output).write_image(&rgb, width, height, color),
        SnapshotFormat::Jpeg => {
            JpegEncoder::new_with_quality(output, JPEG_QUALITY).write_image(&rgb, width, height, color)
        }
    }
}

/// Save `picture` to a new file of `folder`.
fn save(picture: &RgbaImage, folder: &Path, stem: &str, format: SnapshotFormat) -> Result<PathBuf, String> {
    let (path, file) =
        create(folder, stem, format.extension()).map_err(|error| format!("{} : {error}", folder.display()))?;
    let mut output = BufWriter::new(file);
    let written = encode(picture, format, &mut output).map_err(|error| error.to_string());
    let written = written.and_then(|()| output.flush().map_err(|error| error.to_string()));
    drop(output);
    if let Err(error) = written {
        // Only the file that was just made.
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

/// Take the picture at the playhead, in the background.
fn take(ctx: &egui::Context, editor: &mut Editor, renderer: &PreviewRenderer, now: Instant) {
    let time = editor.playhead(now);
    let instant = (time, time + Time::from_ticks(1));
    // A sound that is missing does not show.
    let mut pictures = editor.project.clone();
    pictures.tracks.retain(|track| track.kind == TrackKind::Video);
    if let Some(missing) = missing_files(editor, &pictures, instant).into_iter().next() {
        editor.status = format!("Capture impossible. {missing}");
        return;
    }
    let Some(folder) = folder(&editor.snapshots.settings, editor.project_path.as_deref()) else {
        editor.status = "Capture impossible : choisissez un dossier (clic droit sur le bouton)".to_owned();
        return;
    };
    let (device, queue) = renderer.gpu();
    let (project, format, ctx) = (editor.project.clone(), editor.snapshots.settings.format, ctx.clone());
    let (sender, receiver) = channel();
    let thread = std::thread::spawn(move || {
        let work = || {
            let picture = snapshot(device, queue, &project, time)?;
            save(&picture, &folder, &file_stem(&project, time), format)
        };
        // Graphics libraries panic when memory runs out: it has to be told.
        let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("erreur inattendue".to_owned()));
        let _ = sender.send(done);
        ctx.request_repaint();
    });
    editor.snapshots.job = Some(Job { result: receiver, thread });
    editor.status = "Capture de l'image...".to_owned();
}

/// Tell how the picture being saved ended.
fn poll(editor: &mut Editor) {
    let Some(job) = &editor.snapshots.job else { return };
    let done = match job.result.try_recv() {
        Ok(done) => done,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("erreur inattendue".to_owned()),
    };
    editor.snapshots.job = None;
    editor.status = match done {
        Ok(path) => format!("Image capturée : {}", path.display()),
        Err(error) => format!("Capture impossible : {error}"),
    };
}

/// Take the picture that was asked for, and tell how the last one ended. Once
/// per frame, whether the monitor is in sight or not.
pub fn update(ctx: &egui::Context, editor: &mut Editor, now: Instant, renderer: Option<&PreviewRenderer>) {
    poll(editor);
    if !std::mem::take(&mut editor.snapshots.requested) || editor.snapshots.job.is_some() {
        return;
    }
    match renderer {
        Some(renderer) => take(ctx, editor, renderer, now),
        None => editor.status = "Capture impossible sans carte graphique".to_owned(),
    }
}

/// The button of the monitor: a click takes the picture, a right click chooses
/// its format and its folder.
pub fn button(ui: &mut Ui, editor: &mut Editor, size: egui::Vec2) {
    let hint = editor.keymap.hint("Capturer l'image", Action::Snapshot);
    let hint =
        format!("{hint}\nÀ la taille du projet, depuis les fichiers d'origine.\nClic droit : PNG ou JPG, dossier");
    let ready = editor.snapshots.job.is_none();
    let response = ui.add_enabled_ui(ready, |ui| icon_button(ui, Icon::Disk, size)).inner.on_hover_text(hint);
    editor.snapshots.requested |= response.clicked();
    response.context_menu(|ui| menu(ui, editor));
}

fn menu(ui: &mut Ui, editor: &mut Editor) {
    for (format, name) in SnapshotFormat::ALL {
        if ui.radio_value(&mut editor.snapshots.settings.format, format, name).clicked() {
            ui.close();
        }
    }
    ui.separator();
    let current = folder(&editor.snapshots.settings, editor.project_path.as_deref());
    if let Some(folder) = &current {
        ui.weak(folder.display().to_string());
    }
    if ui.button("Choisir le dossier...").clicked() {
        let mut dialog = rfd::FileDialog::new().set_title("Dossier des images capturées");
        if let Some(folder) = current.as_deref().and_then(|folder| folder.ancestors().find(|folder| folder.is_dir())) {
            dialog = dialog.set_directory(folder);
        }
        if let Some(folder) = dialog.pick_folder() {
            editor.snapshots.settings.folder = Some(folder);
        }
        ui.close();
    }
    let chosen = editor.snapshots.settings.folder.is_some();
    if ui.add_enabled(chosen, egui::Button::new("Revenir au dossier du projet")).clicked() {
        editor.snapshots.settings.folder = None;
        ui.close();
    }
    let existing = current.filter(|folder| folder.is_dir());
    if ui.add_enabled(existing.is_some(), egui::Button::new("Ouvrir le dossier")).clicked() {
        if let Some(Err(error)) = existing.as_deref().map(logs::open_folder) {
            editor.status = format!("Impossible d'ouvrir le dossier : {error}");
        }
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vegars-snapshot-{}-{name}", std::process::id()))
    }

    /// Red on the left, blue on the right.
    fn picture() -> RgbaImage {
        let row = (0..64).flat_map(|x| if x < 32 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
        RgbaImage { width: 64, height: 36, pixels: row.collect::<Vec<u8>>().repeat(36) }
    }

    #[test]
    fn both_formats_hold_the_picture_and_nothing_is_replaced() {
        let folder = scratch("formats").join("Captures");
        for (format, tolerance) in [(SnapshotFormat::Png, 0), (SnapshotFormat::Jpeg, 6)] {
            let paths = [0, 1].map(|_| save(&picture(), &folder, "Voyage_00-00-01-05", format).unwrap());
            let extension = format.extension();
            assert_eq!(paths[0], folder.join(format!("Voyage_00-00-01-05.{extension}")));
            assert_eq!(paths[1], folder.join(format!("Voyage_00-00-01-05 (2).{extension}")));
            for path in paths {
                // Read by FFmpeg, not by what wrote it.
                let mut reader = vegars_media::VideoReader::open(&path).unwrap();
                let frame = reader.frame_at(0).unwrap().unwrap().to_rgba(1000);
                assert_eq!((frame.width, frame.height), (64, 36));
                for (x, expected) in [(8, [255, 0, 0]), (56, [0, 0, 255])] {
                    let pixel = &frame.pixels[(18 * 64 + x) * 4..][..3];
                    assert!(
                        pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= tolerance),
                        "{extension}: {pixel:?}"
                    );
                }
            }
        }
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    #[test]
    fn names_and_folders_suit_windows_and_the_project() {
        let mut project = Project::new("Épisode 3 : la fin ?");
        project.settings.frame_rate = vegars_core::FrameRate::FPS_25;
        assert_eq!(file_stem(&project, Time::from_millis(83_400)), "Épisode 3 - la fin -_00-01-23-10");
        let settings = SnapshotSettings::default();
        assert_eq!(folder(&settings, Some(Path::new("D:/films/a.vrs"))), Some(PathBuf::from("D:/films/Captures")));
        let elsewhere = SnapshotSettings { folder: Some("E:/images".into()), ..settings };
        assert_eq!(folder(&elsewhere, Some(Path::new("D:/films/a.vrs"))), Some("E:/images".into()));
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_told() {
        let taken = scratch("taken");
        std::fs::write(&taken, "a file").unwrap();
        assert!(save(&picture(), &taken, "a", SnapshotFormat::Png).unwrap_err().contains("taken"));
        std::fs::remove_file(&taken).unwrap();
    }

    #[test]
    fn quitting_waits_for_the_picture_being_saved() {
        let saved = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (done, (_sender, result)) = (saved.clone(), channel());
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        drop(Job { result, thread });
        assert!(saved.load(std::sync::atomic::Ordering::SeqCst));
    }
}
