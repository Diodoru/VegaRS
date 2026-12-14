//! "Project Media" tab: the media pool of the project.
//!
//! Files arrive here by double-click or drag from the explorer, or by
//! dropping files from the system. From here they go to the timeline by
//! double-click (at the cursor) or by drag-and-drop.

use egui::{RichText, ScrollArea, Sense, Ui};

use crate::editor::Editor;
use crate::import::{self, MediaDrag, Placement};
use crate::theme;

pub fn show(ui: &mut Ui, editor: &mut Editor) {
    let panel = ui.available_rect_before_wrap();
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

    let mut to_timeline = None;
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if editor.project.media.is_empty() {
            ui.weak("Aucun média. Double-cliquez sur un fichier de l'explorateur ou déposez-le ici.");
        }
        let rate = editor.project.settings.frame_rate;
        for media in &editor.project.media {
            let streams = match (media.video, media.audio) {
                (Some(video), Some(_)) => format!("vidéo {}×{} + audio", video.width, video.height),
                (Some(video), None) => format!("vidéo {}×{}", video.width, video.height),
                (None, Some(audio)) => format!("audio {} Hz", audio.sample_rate),
                (None, None) => "inconnu".to_owned(),
            };
            let asset = editor.library.get(&media.path);
            let progress = asset.as_ref().map_or(0.0, |asset| asset.audio_progress());
            let state = match &asset {
                None => "  (hors ligne)".to_owned(),
                Some(asset) if !asset.is_ready() => format!("  (analyse audio {:.0} %)", progress * 100.0),
                Some(_) => String::new(),
            };
            let text = format!("{}   {}   {streams}{state}", media.name, media.duration.to_timecode(rate));
            let response = ui
                .selectable_label(false, text)
                .on_hover_text(format!("{}\nDouble-clic : insérer au curseur", media.path.display()));
            if response.double_clicked() {
                to_timeline = Some(media.path.clone());
            }
            import::drag_source(ui, &response, &media.path);
        }
    });
    if let Some(path) = to_timeline {
        let placement = Placement { at: editor.cursor, track_index: None };
        editor.import_media(path, Some(placement));
    }

    // Dropping a file anywhere on the tab adds it to the project media.
    let zone = ui.interact(panel, ui.scope_id().with("media_drop_zone"), Sense::hover());
    if let Some(drag) = zone.dnd_release_payload::<MediaDrag>() {
        editor.import_media(drag.0.clone(), None);
    }
    if zone.dnd_hover_payload::<MediaDrag>().is_some() {
        ui.painter().rect_stroke(
            panel.shrink(1.0),
            2.0,
            egui::Stroke::new(2.0, theme::ACCENT),
            egui::StrokeKind::Inside,
        );
    }
}
