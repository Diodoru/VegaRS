//! Choice of the blend mode of a video track, in the menu of its header.

use egui::Ui;
use vegars_core::{BlendMode, Edit, Track, TrackKind};

use crate::editor::Editor;

pub fn name(blend: BlendMode) -> &'static str {
    match blend {
        BlendMode::Normal => "Normal",
        BlendMode::Add => "Addition",
        BlendMode::Screen => "Écran (Screen)",
        BlendMode::Multiply => "Produit (Multiply)",
        BlendMode::Overlay => "Incrustation (Overlay)",
        BlendMode::Difference => "Différence",
    }
}

pub fn menu(ui: &mut Ui, editor: &mut Editor, track: &Track) {
    if track.kind != TrackKind::Video {
        return;
    }
    ui.menu_button("Mode de fusion", |ui| {
        for blend in BlendMode::ALL {
            if ui.radio(track.blend == blend, name(blend)).clicked() {
                if track.blend != blend {
                    editor.apply(Edit::SetTrackBlend { track: track.id, blend });
                }
                ui.close();
            }
        }
    })
    .response
    .on_hover_text("Comment l'image de la piste se mélange à celles des pistes du dessous");
}
