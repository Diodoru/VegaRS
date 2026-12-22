//! Offline media: files of the project that have moved, been renamed or are
//! on a drive that is not there. The user shows where a file is now; the
//! other missing files found in the same folder can follow at once.

use std::path::{Path, PathBuf};

use egui::{Align2, Window};
use vegars_core::{Edit, MediaId, MediaSource};
use vegars_media::MediaInfo;

use crate::editor::Editor;

/// Merges the relinks that follow one answer into a single undo step.
const GESTURE: u64 = 0x5245_4C49_4E4B_0000;
/// Files named in the offer to relink the others.
const NAMES_SHOWN: usize = 6;

#[derive(Default)]
pub struct Relinks {
    /// Media the user wants to choose a file for. The file dialog opens at
    /// the end of the frame.
    pub requested: Option<MediaId>,
    /// Other offline media found in the folder of the last relinked file,
    /// and their files, waiting for the answer of the user.
    pub offer: Vec<(MediaId, PathBuf)>,
    /// Set when files that could not be read should be tried again.
    pub retry_failed: bool,
    /// Media whose new file is being read.
    pending: Vec<(MediaId, PathBuf)>,
    /// Look for the other offline media next to the file being read.
    search: bool,
}

impl Editor {
    /// Whether the file of a media could not be read.
    pub fn is_offline(&self, media: &MediaSource) -> bool {
        self.library.get(&media.path).is_none() && !self.library.is_importing(&media.path)
    }

    /// The media of the project whose file could not be read.
    pub fn offline_media(&self) -> impl Iterator<Item = &MediaSource> {
        self.project.media.iter().map(AsRef::as_ref).filter(|media| self.is_offline(media))
    }

    /// The media the selected events play, if they all play the same one.
    pub fn selected_media(&self) -> Option<MediaId> {
        let mut media = self.selection().iter().map(|id| self.project.event(*id).and_then(|event| event.media));
        let first = media.next()??;
        media.all(|other| other == Some(first)).then_some(first)
    }

    /// Give `media` the file at `path`. The file is read in the background;
    /// once recognised it replaces the previous one, as an undoable edit.
    pub fn relink(&mut self, media: MediaId, path: PathBuf) {
        self.end_live();
        self.relinks.search = true;
        self.start_relink(media, path);
    }

    fn start_relink(&mut self, media: MediaId, path: PathBuf) {
        self.status = format!("Lecture de {}...", MediaSource::name_of(&path));
        self.relinks.pending.push((media, path.clone()));
        self.library.import(path);
    }

    /// Relink the media waiting for the file at `path`, now recognised.
    pub(crate) fn finish_relinks(&mut self, path: &Path, info: &MediaInfo) {
        let mine = self.take_pending(path);
        for media in &mine {
            let Some(old) = self.project.media(*media) else { continue };
            let relinked = if old.path == path {
                self.status = format!("Média de nouveau disponible : {}", old.name);
                true
            } else {
                let source = MediaSource {
                    id: *media,
                    path: path.to_owned(),
                    name: MediaSource::name_of(path),
                    duration: info.duration,
                    video: info.video,
                    audio: info.audio.clone(),
                };
                self.apply_live(Edit::RelinkMedia { source }, GESTURE)
            };
            if relinked && std::mem::take(&mut self.relinks.search) {
                self.relinks.offer = path.parent().map(|folder| self.offline_in(folder)).unwrap_or_default();
            }
        }
        if !mine.is_empty() {
            self.thumbnails.retry_failed();
            self.relinks.retry_failed = true;
            self.end_relinks();
        }
    }

    /// The file at `path` could not be read: its media keep their previous one.
    pub(crate) fn cancel_relinks(&mut self, path: &Path) {
        if !self.take_pending(path).is_empty() {
            self.end_relinks();
        }
    }

    fn take_pending(&mut self, path: &Path) -> Vec<MediaId> {
        let pending = std::mem::take(&mut self.relinks.pending);
        let (mine, others): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(_, pending)| pending == path);
        self.relinks.pending = others;
        mine.into_iter().map(|(media, _)| media).collect()
    }

    /// Once nothing is being read any more, the next relink is another undo step.
    fn end_relinks(&mut self) {
        if self.relinks.pending.is_empty() {
            self.relinks.search = false;
            self.end_live();
        }
    }

    /// Offline media whose file is in `folder`.
    fn offline_in(&self, folder: &Path) -> Vec<(MediaId, PathBuf)> {
        let candidates = self.offline_media().map(|media| (media.id, folder.join(&media.name)));
        candidates.filter(|(_, path)| path.is_file()).collect()
    }

    /// Answer the offer to relink the other offline media of the folder.
    pub fn answer_relink_offer(&mut self, accept: bool) {
        for (media, path) in std::mem::take(&mut self.relinks.offer) {
            if accept {
                self.start_relink(media, path);
            }
        }
    }
}

/// Ask where the file of `media` is now.
fn ask_file(editor: &mut Editor, media: MediaId) {
    let Some(source) = editor.project.media(media) else { return };
    let mut dialog =
        rfd::FileDialog::new().set_title(format!("Relocaliser « {} »", source.name)).set_file_name(&source.name);
    if let Some(extension) = source.path.extension().and_then(|extension| extension.to_str()) {
        dialog = dialog.add_filter(format!("Fichiers {}", extension.to_uppercase()), &[extension]);
    }
    dialog = dialog.add_filter("Tous les fichiers", &["*"]);
    // The closest folder that still exists.
    if let Some(folder) = source.path.ancestors().skip(1).find(|folder| folder.is_dir()) {
        dialog = dialog.set_directory(folder);
    }
    if let Some(path) = dialog.pick_file() {
        editor.relink(media, path);
    }
}

/// Run the dialogs about offline media; call once per frame.
pub fn show(ctx: &egui::Context, editor: &mut Editor) {
    if let Some(media) = editor.relinks.requested.take() {
        ask_file(editor, media);
    }
    if editor.relinks.offer.is_empty() {
        return;
    }
    let mut answer = None;
    Window::new("Autres médias hors ligne")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let offer = &editor.relinks.offer;
            ui.label(match offer.len() {
                1 => "Un autre média hors ligne se trouve dans ce dossier :".to_owned(),
                count => format!("{count} autres médias hors ligne se trouvent dans ce dossier :"),
            });
            for (_, path) in offer.iter().take(NAMES_SHOWN) {
                ui.label(format!("  •  {}", MediaSource::name_of(path)));
            }
            if offer.len() > NAMES_SHOWN {
                ui.label(format!("  et {} de plus", offer.len() - NAMES_SHOWN));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Relier automatiquement").clicked() {
                    answer = Some(true);
                }
                if ui.button("Non").clicked() {
                    answer = Some(false);
                }
            });
        });
    if let Some(accept) = answer {
        editor.answer_relink_offer(accept);
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{AudioStreamInfo, Time};

    use super::*;

    fn sound() -> MediaInfo {
        let stream = AudioStreamInfo { sample_rate: 48_000, channels: 2, index: 0, title: None };
        MediaInfo { duration: Time::from_secs(5), video: None, audio: vec![stream], main_audio: Some(0) }
    }

    /// An editor whose three media are on a drive that is gone, and a folder
    /// where the first two are now.
    fn moved_project(name: &str) -> (Editor, [MediaId; 3], PathBuf) {
        let mut editor = Editor::default();
        let media = ["a.wav", "b.wav", "c.wav"].map(|name| {
            editor.project.add_media(format!("Z:/vegars/gone/{name}"), Time::from_secs(5), None, sound().audio)
        });
        let folder = std::env::temp_dir().join(format!("vegars-relink-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["a.wav", "b.wav", "unrelated.wav"] {
            std::fs::write(folder.join(name), "sound").unwrap();
        }
        (editor, media, folder)
    }

    /// Delete the folder of a [`moved_project`], once the library is done with
    /// the files it was asked to read in the background.
    fn remove(editor: &Editor, folder: &Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while editor.library.is_busy() {
            assert!(std::time::Instant::now() < deadline, "the library never finished");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    fn path(editor: &Editor, media: MediaId) -> &Path {
        &editor.project.media(media).unwrap().path
    }

    #[test]
    fn the_other_files_of_the_folder_follow_as_one_undo_step() {
        let (mut editor, [a, b, c], folder) = moved_project("follow");
        assert_eq!(editor.offline_media().count(), 3);

        editor.relink(a, folder.join("a.wav"));
        assert_eq!(path(&editor, a), Path::new("Z:/vegars/gone/a.wav"), "the file is not read yet");
        editor.finish_relinks(&folder.join("a.wav"), &sound());
        let found = editor.relinks.offer.clone();

        editor.answer_relink_offer(true);
        assert!(editor.relinks.offer.is_empty());
        editor.finish_relinks(&folder.join("b.wav"), &sound());
        remove(&editor, &folder);

        assert_eq!(path(&editor, a), folder.join("a.wav"));
        // Only what is offline and in this folder is offered.
        assert_eq!(found, vec![(b, folder.join("b.wav"))]);
        assert_eq!(path(&editor, b), folder.join("b.wav"));
        assert_eq!(path(&editor, c), Path::new("Z:/vegars/gone/c.wav"));
        assert!(editor.relinks.offer.is_empty(), "the others are searched for only once");
        assert!(editor.is_dirty());

        // What the user chose, then what followed: two undo steps.
        editor.undo();
        assert_eq!(path(&editor, b), Path::new("Z:/vegars/gone/b.wav"));
        assert_eq!(path(&editor, a), folder.join("a.wav"));
        editor.undo();
        assert_eq!(path(&editor, a), Path::new("Z:/vegars/gone/a.wav"));
    }

    #[test]
    fn several_files_accepted_together_are_undone_together() {
        let (mut editor, [a, b, _], folder) = moved_project("together");
        editor.relinks.offer = vec![(a, folder.join("a.wav")), (b, folder.join("b.wav"))];
        editor.answer_relink_offer(true);
        editor.finish_relinks(&folder.join("b.wav"), &sound());
        editor.finish_relinks(&folder.join("a.wav"), &sound());
        remove(&editor, &folder);
        assert_eq!((path(&editor, a), path(&editor, b)), (&*folder.join("a.wav"), &*folder.join("b.wav")));

        editor.undo();
        assert!([a, b].iter().all(|media| path(&editor, *media).starts_with("Z:/vegars/gone")));
    }

    #[test]
    fn a_refused_or_unreadable_file_changes_nothing() {
        let (mut editor, [a, ..], folder) = moved_project("refused");
        editor.relink(a, folder.join("a.wav"));
        editor.cancel_relinks(&folder.join("a.wav"));
        // Too late: nobody is waiting for this file any more.
        editor.finish_relinks(&folder.join("a.wav"), &sound());
        assert!(editor.undo_label().is_none());

        // A file without any sound cannot stand for a sound.
        editor.relink(a, folder.join("b.wav"));
        editor.finish_relinks(&folder.join("b.wav"), &MediaInfo { audio: vec![], ..sound() });
        remove(&editor, &folder);
        assert_eq!(path(&editor, a), Path::new("Z:/vegars/gone/a.wav"));
        assert!(editor.relinks.offer.is_empty());
        assert!(editor.undo_label().is_none());
    }

    #[test]
    fn a_file_that_came_back_needs_no_edit() {
        let (mut editor, [a, ..], folder) = moved_project("back");
        remove(&editor, &folder);
        editor.relink(a, PathBuf::from("Z:/vegars/gone/a.wav"));
        editor.finish_relinks(Path::new("Z:/vegars/gone/a.wav"), &sound());
        assert!(editor.undo_label().is_none());
        assert!(editor.relinks.retry_failed);
        assert!(editor.status.contains("de nouveau disponible"), "{}", editor.status);
    }
}
