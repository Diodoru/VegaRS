//! "Transitions" tab: the fade curves, applied to the selected events. The
//! curves shape both the fade handles and the automatic crossfades.

use egui::{vec2, RichText, Sense, Stroke, Ui};
use vegars_core::{Edit, FadeCurve};

use crate::editor::Editor;
use crate::theme;
use crate::timeline::events::curve_points;

pub fn curve_name(curve: FadeCurve) -> &'static str {
    match curve {
        FadeCurve::Linear => "Linéaire",
        FadeCurve::Fast => "Rapide",
        FadeCurve::Slow => "Lent",
        FadeCurve::Smooth => "Doux",
        FadeCurve::Sharp => "Net",
    }
}

pub fn show(ui: &mut Ui, editor: &mut Editor) {
    ui.label(RichText::new("Courbes de fondu et de crossfade").color(theme::TEXT_DIM));
    ui.label(RichText::new("Cliquez pour appliquer aux événements sélectionnés.").color(theme::TEXT_DIM).small());
    ui.separator();

    ui.horizontal_wrapped(|ui| {
        for curve in FadeCurve::ALL {
            let (rect, response) = ui.allocate_exact_size(vec2(92.0, 74.0), Sense::click());
            let painter = ui.painter();
            let fill = if response.hovered() { theme::BORDER } else { theme::TIMELINE_BG };
            painter.rect_filled(rect, 4.0, fill);

            // Draw the crossfade this curve produces: one event out, one in.
            let graph = egui::Rect::from_min_max(rect.min + vec2(8.0, 8.0), rect.max - vec2(8.0, 22.0));
            painter.line(curve_points(graph, curve, false), Stroke::new(1.5, theme::MARKER));
            painter.line(curve_points(graph, curve, true), Stroke::new(1.5, theme::ACCENT));
            painter.text(
                egui::pos2(rect.center().x, rect.bottom() - 5.0),
                egui::Align2::CENTER_BOTTOM,
                curve_name(curve),
                egui::FontId::proportional(11.0),
                theme::TEXT,
            );

            if response.on_hover_text("Appliquer à la sélection").clicked() {
                if editor.selection().is_empty() {
                    editor.status = "Courbe de fondu : sélectionnez d'abord un événement".to_owned();
                } else {
                    editor.apply(Edit::SetFadeCurves { ids: editor.selection().to_vec(), curve });
                }
            }
        }
    });
}
