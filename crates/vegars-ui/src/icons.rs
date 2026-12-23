//! Small vector icons painted directly, so that buttons do not depend on
//! which symbol glyphs the UI font happens to contain.

use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Stop,
    ToStart,
    ToEnd,
    Rewind,
    FastForward,
    Close,
    Up,
    /// The explorer's home (default) folder.
    Home,
    Loop,
    Folder,
    /// A video file.
    Film,
    /// An audio file.
    Sound,
    /// A still image.
    Picture,
    /// A VegaRS project.
    Project,
    /// Pan/crop: a frame with its corner handles.
    Transform,
    /// A floppy disk: save the picture.
    Disk,
}

/// A two-state button showing `icon`, highlighted while `selected`.
pub fn icon_toggle(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        let fill = if selected { theme::ACCENT } else { visuals.weak_bg_fill };
        let color = if selected { Color32::WHITE } else { visuals.fg_stroke.color };
        ui.painter().rect_filled(rect, 3.0, fill);
        paint(ui.painter(), rect, icon, color);
    }
    response
}

/// A button showing `icon`. Honours the enabled state of `ui`.
pub fn icon_button(ui: &mut Ui, icon: Icon, size: Vec2) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        let color = if ui.is_enabled() { visuals.fg_stroke.color } else { theme::BORDER };
        ui.painter().rect_filled(rect, 3.0, visuals.weak_bg_fill);
        paint(ui.painter(), rect, icon, color);
    }
    response
}

/// Paint `icon` centred in `rect`.
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let half = rect.width().min(rect.height()) * 0.28;
    let at = |x: f32, y: f32| rect.center() + vec2(x, y) * half;
    let triangle = |points: [Pos2; 3]| {
        painter.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
    };
    let bar = |from: Pos2, to: Pos2| {
        painter.rect_filled(Rect::from_two_pos(from, to), 0.0, color);
    };
    // Triangles pointing right (`direction` = 1) or left (-1), spanning `from..to` horizontally.
    let arrow = |from: f32, to: f32| triangle([at(from, -1.0), at(to, 0.0), at(from, 1.0)]);

    match icon {
        Icon::Play => arrow(-0.8, 1.0),
        Icon::Pause => {
            bar(at(-0.8, -1.0), at(-0.2, 1.0));
            bar(at(0.2, -1.0), at(0.8, 1.0));
        }
        Icon::Stop => bar(at(-0.85, -0.85), at(0.85, 0.85)),
        Icon::ToStart => {
            bar(at(-1.0, -1.0), at(-0.65, 1.0));
            arrow(1.0, -0.6);
        }
        Icon::ToEnd => {
            bar(at(0.65, -1.0), at(1.0, 1.0));
            arrow(-1.0, 0.6);
        }
        Icon::Rewind => {
            arrow(0.0, -1.1);
            arrow(1.1, 0.0);
        }
        Icon::FastForward => {
            arrow(-1.1, 0.0);
            arrow(0.0, 1.1);
        }
        Icon::Close => {
            let stroke = Stroke::new(1.6, color);
            painter.line_segment([at(-0.7, -0.7), at(0.7, 0.7)], stroke);
            painter.line_segment([at(-0.7, 0.7), at(0.7, -0.7)], stroke);
        }
        Icon::Up => triangle([at(-1.0, 0.7), at(0.0, -0.8), at(1.0, 0.7)]),
        Icon::Home => {
            // A house: roof and walls.
            triangle([at(-1.1, -0.05), at(0.0, -1.0), at(1.1, -0.05)]);
            bar(at(-0.7, -0.05), at(0.7, 0.9));
        }
        Icon::Folder => {
            // A tab on the left, then the body of the folder.
            bar(at(-1.0, -0.8), at(-0.1, -0.35));
            bar(at(-1.0, -0.5), at(1.0, 0.8));
        }
        Icon::Film => {
            // A strip of film: frame in the middle, perforations on both sides.
            let stroke = Stroke::new(1.4, color);
            painter.rect_stroke(
                Rect::from_two_pos(at(-1.0, -0.8), at(1.0, 0.8)),
                1.0,
                stroke,
                egui::StrokeKind::Middle,
            );
            for y in [-0.45, 0.0, 0.45] {
                bar(at(-0.82, y - 0.12), at(-0.58, y + 0.12));
                bar(at(0.58, y - 0.12), at(0.82, y + 0.12));
            }
            bar(at(-0.36, -0.5), at(0.36, 0.5));
        }
        Icon::Sound => {
            // A sound wave: bars of varying height around the centre line.
            for (index, height) in [0.3, 0.7, 1.0, 0.5, 0.85, 0.35, 0.6].into_iter().enumerate() {
                let x = -0.9 + index as f32 * 0.3;
                bar(at(x - 0.08, -height), at(x + 0.08, height));
            }
        }
        Icon::Disk => {
            let stroke = Stroke::new(1.4, color);
            let corners = [(-1.0, -1.0), (0.55, -1.0), (1.0, -0.55), (1.0, 1.0), (-1.0, 1.0)];
            painter.add(Shape::closed_line(corners.map(|(x, y)| at(x, y)).to_vec(), stroke));
            // The shutter, then the label.
            bar(at(-0.5, -1.0), at(0.3, -0.4));
            bar(at(-0.6, 0.15), at(0.6, 1.0));
        }
        Icon::Picture => {
            // A frame with a mountain and a sun.
            let stroke = Stroke::new(1.4, color);
            painter.rect_stroke(
                Rect::from_two_pos(at(-1.0, -0.8), at(1.0, 0.8)),
                1.0,
                stroke,
                egui::StrokeKind::Middle,
            );
            triangle([at(-0.8, 0.6), at(-0.2, -0.2), at(0.4, 0.6)]);
            triangle([at(0.1, 0.6), at(0.5, 0.1), at(0.85, 0.6)]);
            painter.circle_filled(at(0.5, -0.4), half * 0.18, color);
        }
        Icon::Project => {
            // A timeline: three tracks with clips.
            bar(at(-1.0, -0.8), at(0.3, -0.4));
            bar(at(-0.5, -0.2), at(1.0, 0.2));
            bar(at(-1.0, 0.4), at(-0.2, 0.8));
            bar(at(0.0, 0.4), at(0.7, 0.8));
        }
        Icon::Transform => {
            let stroke = Stroke::new(1.3, color);
            painter.rect_stroke(
                Rect::from_two_pos(at(-0.7, -0.6), at(0.7, 0.6)),
                0.0,
                stroke,
                egui::StrokeKind::Middle,
            );
            for (x, y) in [(-0.7, -0.6), (0.7, -0.6), (-0.7, 0.6), (0.7, 0.6)] {
                bar(at(x - 0.25, y - 0.25), at(x + 0.25, y + 0.25));
            }
        }
        Icon::Loop => {
            // A rounded track with an arrow head: "go round".
            let track = Rect::from_two_pos(at(-1.0, -0.6), at(1.0, 0.7));
            painter.rect_stroke(track, half * 0.6, Stroke::new(1.6, color), egui::StrokeKind::Middle);
            triangle([at(-0.1, -1.15), at(0.6, -0.6), at(-0.1, -0.05)]);
        }
    }
}

/// A keyframe marker: a diamond centred on `center`.
pub fn paint_diamond(painter: &Painter, center: Pos2, half: f32, fill: Color32) {
    let points = vec![
        pos2(center.x, center.y - half),
        pos2(center.x + half, center.y),
        pos2(center.x, center.y + half),
        pos2(center.x - half, center.y),
    ];
    painter.add(Shape::convex_polygon(points, fill, Stroke::new(1.0, Color32::BLACK)));
}

/// Convenience for a square-ish transport button.
pub fn transport_size() -> Vec2 {
    vec2(30.0, 24.0)
}

/// Bounding box of what [`paint`] draws for a `rect`, for tests and layout.
pub fn glyph_bounds(rect: Rect) -> Rect {
    let half = rect.width().min(rect.height()) * 0.28;
    Rect::from_center_size(pos2(rect.center().x, rect.center().y), vec2(2.2, 2.0) * half)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_fit_inside_their_button() {
        let rect = Rect::from_min_size(pos2(10.0, 10.0), transport_size());
        assert!(rect.contains_rect(glyph_bounds(rect)));
    }
}
