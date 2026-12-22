//! "Nettoyer le projet" window: take the unused media and the empty tracks out
//! of the project.

use egui::RichText;
use vegars_core::{ops, MediaId, TrackId};

use crate::editor::Editor;
use crate::theme;

/// Names shown before "et N autres".
const NAMES: usize = 8;

pub struct CleanupDialog {
    open: bool,
    media: bool,
    tracks: bool,
}

impl Default for CleanupDialog {
    fn default() -> Self {
        Self { open: false, media: true, tracks: true }
    }
}

fn empty_tracks(editor: &Editor) -> Vec<TrackId> {
    editor.project.tracks.iter().filter(|track| track.events.is_empty()).map(|track| track.id).collect()
}

/// Remove these media and tracks as one undo step.
fn clean(editor: &mut Editor, media: Vec<MediaId>, tracks: Vec<TrackId>) -> bool {
    let removed = format!("Projet nettoyé : {} média(s) et {} piste(s) en moins", media.len(), tracks.len());
    let done = editor.apply_with("Nettoyer le projet", move |project| {
        if !media.is_empty() {
            ops::remove_media(project, &media)?;
        }
        for track in tracks {
            project.remove_track(track)?;
        }
        Ok(())
    });
    if done {
        editor.status = removed;
    }
    done
}

impl CleanupDialog {
    pub fn show_window(&mut self) {
        *self = Self { open: true, ..Self::default() };
    }

    /// Show the window if it is open; call once per frame.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if !self.open {
            return;
        }
        let mut open = !ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let mut done = false;
        egui::Window::new("Nettoyer le projet")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| done = self.contents(ui, editor));
        self.open = open && !done;
    }

    /// Returns whether the user is done.
    fn contents(&mut self, ui: &mut egui::Ui, editor: &mut Editor) -> bool {
        ui.set_min_width(340.0);
        let (media, tracks) = (ops::unused_media(&editor.project), empty_tracks(editor));
        let media_names = media.iter().filter_map(|id| editor.project.media(*id)).map(|media| media.name.as_str());
        let track_names = tracks.iter().filter_map(|id| editor.project.track(*id)).map(|track| track.name.as_str());
        section(ui, &mut self.media, "Médias inutilisés", media_names.collect());
        section(ui, &mut self.tracks, "Pistes vides", track_names.collect());
        ui.label(RichText::new("Les fichiers restent sur le disque.").color(theme::TEXT_DIM).small());
        ui.separator();
        let media = if self.media { media } else { Vec::new() };
        let tracks = if self.tracks { tracks } else { Vec::new() };
        let mut done = false;
        ui.horizontal(|ui| {
            let button = egui::Button::new(RichText::new("Nettoyer").strong());
            if ui.add_enabled(!(media.is_empty() && tracks.is_empty()), button).clicked() {
                done = clean(editor, media, tracks);
            }
            done |= ui.button("Annuler").clicked();
        });
        done
    }
}

/// A tick box with what it is about.
fn section(ui: &mut egui::Ui, ticked: &mut bool, title: &str, names: Vec<&str>) {
    let mut shown = *ticked && !names.is_empty();
    let text = format!("{title} ({})", names.len());
    if ui.add_enabled(!names.is_empty(), egui::Checkbox::new(&mut shown, text)).changed() {
        *ticked = shown;
    }
    ui.indent(title, |ui| {
        for name in names.iter().take(NAMES) {
            ui.label(RichText::new(*name).color(theme::TEXT_DIM));
        }
        if let Some(more) = names.len().checked_sub(NAMES + 1) {
            ui.label(RichText::new(format!("et {} autre(s)", more + 1)).color(theme::TEXT_DIM));
        }
    });
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use vegars_core::{Time, TrackKind};

    use super::*;

    #[test]
    fn unused_media_and_empty_tracks_go_in_one_step() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.project.add_media("inutile.mp4", Time::from_secs(5), None, []);
        editor.add_track(TrackKind::Audio);
        let before = editor.project.clone();

        let (media, tracks) = (ops::unused_media(&editor.project), empty_tracks(&editor));
        assert_eq!((media.len(), tracks.len()), (1, 1));
        assert!(clean(&mut editor, media, tracks));
        assert_eq!((editor.project.media.len(), editor.project.tracks.len()), (0, 2));
        assert_eq!(editor.undo_label().as_deref(), Some("Nettoyer le projet"));
        editor.undo();
        assert_eq!(editor.project, before);
    }
}
