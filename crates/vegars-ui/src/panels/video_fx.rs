//! "Video FX" tab. Effects are GPU shaders: the list fills in once the
//! render pipeline exists.

use egui::Ui;

pub fn show(ui: &mut Ui) {
    ui.weak("Aucun effet vidéo disponible pour l'instant.");
    ui.weak("Les effets sont des shaders GPU : ils arrivent avec le moteur de rendu.");
}
