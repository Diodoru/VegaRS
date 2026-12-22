//! "Oscilloscopes" tab: measures of the picture on the preview, with their
//! scales.

use egui::{pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use vegars_render::ScopeKind;

use crate::preview_gpu::PreviewRenderer;
use crate::theme;

#[derive(Default)]
pub struct ScopesState {
    /// The scope shown; all of them by default.
    only: Option<ScopeKind>,
    /// The tab was on screen during this frame.
    shown: bool,
}

fn name(kind: ScopeKind) -> &'static str {
    match kind {
        ScopeKind::Waveform => "Forme d'onde",
        ScopeKind::Parade => "Parade RVB",
        ScopeKind::Vectorscope => "Vecteurs",
        ScopeKind::Histogram => "Histogramme",
    }
}

fn hint(kind: ScopeKind) -> &'static str {
    match kind {
        ScopeKind::Waveform => "Luminosité de gauche à droite de l'image : noir en bas, blanc en haut",
        ScopeKind::Parade => "La même chose pour le rouge, le vert et le bleu",
        ScopeKind::Vectorscope => {
            "Couleurs, sans leur luminosité : gris au centre, vives au bord.\nLa peau s'aligne sur le trait oblique."
        }
        ScopeKind::Histogram => "Nombre de pixels de chaque niveau, du noir à gauche au blanc à droite",
    }
}

impl ScopesState {
    /// Draw what is shown for the picture of this frame. To be called once the
    /// preview has been rendered, and before the interface is painted.
    pub fn update(&mut self, renderer: Option<&mut PreviewRenderer>) {
        if std::mem::take(&mut self.shown) {
            if let Some(renderer) = renderer {
                match self.only {
                    Some(kind) => renderer.update_scopes(&[kind]),
                    None => renderer.update_scopes(&ScopeKind::ALL),
                }
            }
        }
    }
}

pub fn show(ui: &mut Ui, state: &mut ScopesState, renderer: Option<&PreviewRenderer>) {
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.only, None, "Tous");
        for kind in ScopeKind::ALL {
            ui.selectable_value(&mut state.only, Some(kind), name(kind)).on_hover_text(hint(kind));
        }
    });
    let area = ui.available_rect_before_wrap();
    ui.allocate_rect(area, Sense::hover());
    let Some(renderer) = renderer else {
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            "Rendu GPU indisponible",
            FontId::proportional(13.0),
            theme::TEXT_DIM,
        );
        return;
    };
    let first = !state.shown && renderer.scope(ScopeKind::Waveform).is_none();
    state.shown = true;
    if first {
        // Their drawings exist from the next frame on.
        ui.ctx().request_repaint();
    }
    match state.only {
        Some(kind) => scope(ui.painter(), area, kind, renderer),
        None => {
            let centre = area.center();
            let corners = [area.left_top(), area.right_top(), area.left_bottom(), area.right_bottom()];
            for (kind, corner) in ScopeKind::ALL.into_iter().zip(corners) {
                scope(ui.painter(), Rect::from_two_pos(corner, centre).shrink(3.0), kind, renderer);
            }
        }
    }
}

/// Where a scope is drawn in `area`: room is left for its scale.
fn plot(area: Rect, kind: ScopeKind) -> Rect {
    if kind == ScopeKind::Vectorscope {
        let side = area.width().min(area.height()) - 8.0;
        return Rect::from_center_size(area.center(), vec2(side, side));
    }
    let left = if kind == ScopeKind::Histogram { 4.0 } else { 26.0 };
    Rect::from_min_max(area.min + vec2(left, 6.0), area.max - vec2(4.0, 6.0))
}

fn scope(painter: &Painter, area: Rect, kind: ScopeKind, renderer: &PreviewRenderer) {
    let painter = painter.with_clip_rect(area);
    painter.rect_filled(area, 2.0, Color32::BLACK);
    let plot = plot(area, kind);
    if !plot.is_positive() {
        return;
    }
    if let Some(texture) = renderer.scope(kind) {
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture, plot, whole, Color32::WHITE);
    }
    let line = Stroke::new(1.0, Color32::from_white_alpha(38));
    let font = FontId::monospace(9.0);
    match kind {
        ScopeKind::Waveform | ScopeKind::Parade => {
            for percent in [0, 25, 50, 75, 100] {
                let y = plot.bottom() - plot.height() * percent as f32 / 100.0;
                painter.hline(plot.x_range(), y, line);
                let at = pos2(plot.left() - 4.0, y);
                painter.text(at, Align2::RIGHT_CENTER, percent, font.clone(), theme::TEXT_DIM);
            }
            if kind == ScopeKind::Parade {
                for third in [1.0, 2.0] {
                    painter.vline(plot.left() + plot.width() * third / 3.0, plot.y_range(), line);
                }
            }
        }
        ScopeKind::Vectorscope => graticule(&painter, plot, line, &font),
        ScopeKind::Histogram => {
            for quarter in 0..=4 {
                painter.vline(plot.left() + plot.width() * quarter as f32 / 4.0, plot.y_range(), line);
            }
        }
    }
}

/// Where a colour is on the vectorscope.
fn on_vectorscope(plot: Rect, [r, g, b]: [f32; 3]) -> Pos2 {
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let (cb, cr) = ((b - luma) / 1.8556, (r - luma) / 1.5748);
    plot.center() + vec2(cb * plot.width(), -cr * plot.height())
}

/// The circle, the six colours of the test bars at 75 %, and the line skins
/// are on.
fn graticule(painter: &Painter, plot: Rect, line: Stroke, font: &FontId) {
    let (centre, radius) = (plot.center(), plot.width() / 2.0);
    painter.circle_stroke(centre, radius, line);
    painter.hline(plot.x_range(), centre.y, line);
    painter.vline(centre.x, plot.y_range(), line);
    let skin = 123.0_f32.to_radians();
    painter.line_segment([centre, centre + vec2(skin.cos(), -skin.sin()) * radius], line);
    for (name, rgb) in [
        ("R", [0.75, 0.0, 0.0]),
        ("J", [0.75, 0.75, 0.0]),
        ("V", [0.0, 0.75, 0.0]),
        ("C", [0.0, 0.75, 0.75]),
        ("B", [0.0, 0.0, 0.75]),
        ("M", [0.75, 0.0, 0.75]),
    ] {
        let at = on_vectorscope(plot, rgb);
        painter.rect_stroke(Rect::from_center_size(at, vec2(10.0, 10.0)), 0.0, line, StrokeKind::Middle);
        let outwards = (at - centre).normalized() * 12.0;
        painter.text(at + outwards, Align2::CENTER_CENTER, name, font.clone(), theme::TEXT_DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_of_the_vectorscope_matches_the_shader() {
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 200.0));
        assert_eq!(on_vectorscope(plot, [0.4; 3]).round(), plot.center());
        let blue = on_vectorscope(plot, [0.0, 0.0, 1.0]);
        // Pure blue has the highest chroma there is, to the right.
        assert!((blue.x - 200.0).abs() < 0.1 && blue.y > 100.0, "{blue:?}");
        let red = on_vectorscope(plot, [1.0, 0.0, 0.0]);
        assert!(red.y.abs() < 0.1 && red.x < 100.0, "{red:?}");
    }

    #[test]
    fn scopes_fit_in_any_panel() {
        for size in [vec2(600.0, 300.0), vec2(120.0, 500.0), vec2(10.0, 10.0)] {
            let area = Rect::from_min_size(pos2(5.0, 5.0), size);
            for kind in ScopeKind::ALL {
                let plot = plot(area, kind);
                assert!(!plot.is_positive() || area.contains_rect(plot), "{kind:?} in {size:?}");
            }
        }
    }
}
