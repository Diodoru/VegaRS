//! "Project Media" tab: the media pool of the project.

use egui::{RichText, ScrollArea, Ui};

use crate::editor::Editor;
use crate::theme;

pub fn show(ui: &mut Ui, editor: &mut Editor) {
    ui.horizontal(|ui| {
        if ui
            .button("Générer des clips de test")
            .on_hover_text("Ajoute quatre clips vidéo et leur audio groupé à la fin de la timeline")
            .clicked()
        {
            editor.generate_test_clips();
        }
        ui.label(RichText::new(format!("{} média(s)", editor.project.media.len())).color(theme::TEXT_DIM));
    });
    ui.separator();

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if editor.project.media.is_empty() {
            ui.weak("Aucun média importé. L'import de fichiers arrive avec le moteur média.");
        }
        for media in &editor.project.media {
            let streams = match (media.video, media.audio) {
                (Some(_), Some(_)) => "vidéo + audio",
                (Some(_), None) => "vidéo",
                (None, Some(_)) => "audio",
                (None, None) => "inconnu",
            };
            let timecode = media.duration.to_timecode(editor.project.settings.frame_rate);
            ui.label(format!("{}   {timecode}   {streams}", media.name))
                .on_hover_text(media.path.display().to_string());
        }
    });
}
