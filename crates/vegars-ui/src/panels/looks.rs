//! The sections of the effects tab beyond the simple sliders: colour wheels,
//! LUT, chroma key and mask.

use std::hash::{Hash, Hasher};
use std::time::Instant;

use egui::{vec2, CollapsingHeader, Color32, Grid, RichText, Sense, Shape, Slider, SliderClamping, Stroke, Ui};
use vegars_core::{
    ChromaKey, Edit, Event, EventContent, EventId, FxKey, Interpolation, LutId, LutUse, Mask, MaskShape, Time, VideoFx,
    Wheels,
};
use vegars_render::Cube;

use crate::editor::Editor;
use crate::panels::edit_slider;
use crate::panels::keys::Keys;
use crate::theme;

/// The effects being edited: those of the first selected event at the cursor.
pub struct Grading {
    /// The selected video events; the first one is on show.
    pub ids: Vec<EventId>,
    pub event: Event,
    pub current: VideoFx,
    /// The keyframes of the effects.
    pub keys: Vec<(Time, Interpolation)>,
    cursor: Keys,
}

/// Key identifying one continuous gesture on one control, for undo merging.
pub fn gesture_key(control: &str, id: EventId) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (control, id).hash(&mut hasher);
    hasher.finish()
}

impl Grading {
    pub fn new(editor: &Editor, ids: Vec<EventId>, now: Instant) -> Option<Self> {
        let event = editor.project.event(*ids.first()?)?.clone();
        let current = event.fx_at(editor.playhead(now).clamp(event.start, event.end()));
        let keys: Vec<_> = event.fx_keys.iter().map(|key| (key.time, key.interpolation)).collect();
        let cursor = Keys::at_cursor(editor, &event, &keys, now);
        Some(Self { ids, event, current, keys, cursor })
    }

    /// A keyframe at the cursor.
    pub fn key(&self, fx: VideoFx) -> FxKey {
        FxKey { time: self.cursor.time, fx, interpolation: self.cursor.interpolation }
    }

    /// Give the events what changes with these effects; each keeps the rest of
    /// its own. An animated event is edited through its keyframes: one is set at
    /// the cursor.
    pub fn change(&self, editor: &mut Editor, fx: VideoFx, control: &str) {
        let id = self.event.id;
        let edit = if self.keys.is_empty() {
            Edit::ChangeEventFx { ids: self.ids.clone(), from: Box::new(self.current), to: Box::new(fx) }
        } else {
            Edit::SetFxKey { id, key: self.key(fx) }
        };
        editor.apply_live(edit, gesture_key(control, id));
    }

    /// Change what is not animated, for the events and all their keyframes.
    pub fn change_throughout(
        &self,
        editor: &mut Editor,
        label: &'static str,
        change: impl Fn(&mut VideoFx) + Send + 'static,
    ) {
        let ids = self.ids.clone();
        editor.apply_with(label, move |project| {
            for id in ids {
                let event = project.event_mut(id)?;
                change(&mut event.fx);
                event.fx_keys.iter_mut().for_each(|key| change(&mut key.fx));
            }
            Ok(())
        });
    }
}

/// What was done to a slider.
enum Moved {
    No,
    To,
    /// Double-clicked: back to the neutral value.
    Reset,
}

fn moved(ui: &mut Ui, editor: &mut Editor, slider: Slider<'_>) -> Moved {
    let response = ui.add(slider).on_hover_text("Double-clic pour revenir à la valeur neutre");
    if response.drag_stopped() || response.lost_focus() {
        editor.end_live();
    }
    // Sliders round what they show, which is not a change.
    let touched = response.dragged() || response.has_focus() || response.lost_focus() || response.clicked();
    match (response.double_clicked(), response.changed() && touched) {
        (true, _) => Moved::Reset,
        (_, true) => Moved::To,
        _ => Moved::No,
    }
}

/// Red, green and blue around the wheel, a third of a turn apart.
const DIRECTIONS: [[f32; 2]; 3] = [[1.0, 0.0], [-0.5, 0.866_025_4], [-0.5, -0.866_025_4]];

/// A balance as its level, common to the three channels, and what it adds to
/// each, as a point of the wheel.
fn to_wheel(rgb: [f32; 3]) -> (f32, [f32; 2]) {
    let level = rgb.iter().sum::<f32>() / 3.0;
    let along = |axis: usize| (0..3).map(|channel| rgb[channel] * DIRECTIONS[channel][axis]).sum::<f32>() * 2.0 / 3.0;
    (level, [along(0), along(1)])
}

fn from_wheel(level: f32, point: [f32; 2]) -> [f32; 3] {
    DIRECTIONS.map(|direction| level + point[0] * direction[0] + point[1] * direction[1])
}

/// A colour wheel for `rgb`, whose rim is `reach` away from its centre.
/// Returns the new value when it changes.
fn wheel(ui: &mut Ui, editor: &mut Editor, rgb: [f32; 3], reach: f32) -> Option<[f32; 3]> {
    const RADIUS: f32 = 42.0;
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(RADIUS * 2.0 + 4.0), Sense::click_and_drag());
    let (level, point) = to_wheel(rgb);
    let mut changed = None;
    if response.double_clicked() {
        changed = Some(from_wheel(level, [0.0; 2]));
    } else if let Some(pos) = response.interact_pointer_pos().filter(|_| response.dragged()) {
        let offset = (pos - rect.center()) / RADIUS;
        let offset = if offset.length() > 1.0 { offset.normalized() } else { offset };
        changed = Some(from_wheel(level, [offset.x * reach, -offset.y * reach]));
    }
    if response.drag_stopped() {
        editor.end_live();
    }

    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), Color32::from_gray(96));
    const SIDES: u32 = 48;
    for side in 0..=SIDES {
        let angle = side as f32 / SIDES as f32 * std::f32::consts::TAU;
        let color = from_wheel(0.45, [angle.cos() * 0.4, angle.sin() * 0.4]);
        let color = color.map(|channel| (channel.clamp(0.0, 1.0) * 255.0) as u8);
        mesh.colored_vertex(
            rect.center() + vec2(angle.cos(), -angle.sin()) * RADIUS,
            Color32::from_rgb(color[0], color[1], color[2]),
        );
        if side > 0 {
            mesh.add_triangle(0, side, side + 1);
        }
    }
    let painter = ui.painter();
    painter.add(Shape::mesh(mesh));
    painter.circle_stroke(rect.center(), RADIUS, Stroke::new(1.0, theme::BORDER));
    let dot = rect.center() + vec2(point[0], -point[1]) / reach * RADIUS;
    painter.circle(dot, 4.0, Color32::WHITE, Stroke::new(1.5, Color32::BLACK));
    response.on_hover_text("Double-clic pour recentrer");
    changed
}

/// Lift, gamma and gain.
pub fn wheels(ui: &mut Ui, editor: &mut Editor, grading: &Grading) {
    let current = grading.current.wheels;
    let used = current != Wheels::default();
    CollapsingHeader::new("Roues : ombres, tons moyens, lumières").default_open(used).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (index, (name, reach, range, neutral)) in [
                ("Ombres", 0.25, Wheels::LIFT_RANGE, 0.0),
                ("Tons moyens", 0.6, Wheels::GAMMA_RANGE, 1.0),
                ("Lumières", 0.6, Wheels::GAIN_RANGE, 1.0),
            ]
            .into_iter()
            .enumerate()
            {
                ui.push_id(name, |ui| {
                    ui.vertical(|ui| {
                        ui.label(name);
                        let value = [current.lift, current.gamma, current.gain][index];
                        let mut changed = wheel(ui, editor, value, reach);
                        let (mut level, point) = to_wheel(value);
                        ui.spacing_mut().slider_width = 60.0;
                        let control = edit_slider(&mut level, range.0..=range.1).max_decimals(2).logarithmic(index > 0);
                        match moved(ui, editor, control) {
                            Moved::To => changed = Some(from_wheel(level, point)),
                            Moved::Reset => changed = Some(from_wheel(neutral, point)),
                            Moved::No => {}
                        }
                        if let Some(rgb) = changed {
                            let mut fx = grading.current;
                            *[&mut fx.wheels.lift, &mut fx.wheels.gamma, &mut fx.wheels.gain][index] = rgb;
                            grading.change(editor, fx, name);
                        }
                    });
                });
            }
        });
        if ui.add_enabled(used, egui::Button::new("Réinitialiser les roues").small()).clicked() {
            grading.change(editor, VideoFx { wheels: Wheels::default(), ..grading.current }, "wheels_reset");
            editor.end_live();
        }
    });
}

/// The colour table.
pub fn lut(ui: &mut Ui, editor: &mut Editor, grading: &Grading) {
    let used = grading.current.lut;
    CollapsingHeader::new("LUT").default_open(used.is_some()).show(ui, |ui| {
        let file = used.and_then(|used| editor.project.lut(used.id)).map(|lut| lut.path.clone());
        ui.horizontal(|ui| {
            if ui.button("Choisir une LUT...").clicked() {
                let mut dialog = rfd::FileDialog::new().add_filter("LUT .cube", &["cube"]);
                if let Some(folder) = file.as_deref().and_then(|file| file.parent()) {
                    dialog = dialog.set_directory(folder);
                }
                if let Some(path) = dialog.set_title("Choisir une LUT").pick_file() {
                    use_lut(editor, grading, path);
                }
            }
            if ui.add_enabled(used.is_some(), egui::Button::new("Retirer")).clicked() {
                grading.change_throughout(editor, "Retirer la LUT", |fx| fx.lut = None);
            }
        });
        let (Some(used), Some(file)) = (used, file) else {
            ui.colored_label(theme::TEXT_DIM, "Aucune. Elle s'applique après l'étalonnage.");
            return;
        };
        let name = file.file_name().unwrap_or(file.as_os_str()).to_string_lossy();
        if file.is_file() {
            ui.label(name).on_hover_text(file.display().to_string());
        } else {
            ui.colored_label(theme::METER_HIGH, format!("Fichier introuvable : {}", file.display()));
            let hint = "Indiquer où se trouve ce fichier, pour tous les clips qui l'utilisent";
            if ui.button("Relier la LUT...").on_hover_text(hint).clicked() {
                let dialog = rfd::FileDialog::new().add_filter("LUT .cube", &["cube"]).set_file_name(name);
                if let Some(path) = dialog.set_title("Relier la LUT").pick_file() {
                    relink_lut(editor, used.id, path);
                }
            }
        }
        ui.horizontal(|ui| {
            ui.label("Intensité");
            let mut amount = used.amount;
            let control = Slider::from_get_set(0.0..=100.0, |value| {
                if let Some(value) = value {
                    amount = value as f32 / 100.0;
                }
                f64::from(amount * 100.0)
            });
            let response = ui.add(control.clamping(SliderClamping::Edits).suffix(" %").max_decimals(0));
            if response.changed() {
                let lut = Some(LutUse { amount, ..used });
                grading.change(editor, VideoFx { lut, ..grading.current }, "lut");
            }
            if response.drag_stopped() || response.lost_focus() {
                editor.end_live();
            }
        });
    });
}

/// Read the table `id` from the file at `path`, if it holds one, for every
/// event that uses it.
fn relink_lut(editor: &mut Editor, id: LutId, path: std::path::PathBuf) -> bool {
    if let Err(error) = Cube::read(&path) {
        editor.status = format!("LUT impossible à lire : {error}");
        return false;
    }
    editor.relinks.retry_failed = true;
    editor.apply_with("Relier la LUT", move |project| {
        project.luts.iter_mut().filter(|lut| lut.id == id).for_each(|lut| lut.path.clone_from(&path));
        Ok(())
    })
}

/// Have the events go through the table in the file at `path`, if it is one.
fn use_lut(editor: &mut Editor, grading: &Grading, path: std::path::PathBuf) -> bool {
    if let Err(error) = Cube::read(&path) {
        editor.status = format!("LUT impossible à lire : {error}");
        return false;
    }
    let ids = grading.ids.clone();
    let amount = grading.current.lut.map_or(1.0, |lut| lut.amount);
    editor.apply_with("Choisir une LUT", move |project| {
        let lut = Some(LutUse { id: project.add_lut(path), amount });
        for id in ids {
            let event = project.event_mut(id)?;
            event.fx.lut = lut;
            event.fx_keys.iter_mut().for_each(|key| key.fx.lut = lut);
        }
        Ok(())
    })
}

/// Chroma key, for what has a picture.
pub fn chroma_key(ui: &mut Ui, editor: &mut Editor, grading: &Grading) {
    if grading.event.content != EventContent::Media {
        return;
    }
    let key = grading.current.key;
    CollapsingHeader::new("Fond vert (incrustation)").default_open(key.enabled).show(ui, |ui| {
        let mut enabled = key.enabled;
        if ui.checkbox(&mut enabled, "Rendre une couleur transparente").changed() {
            grading.change_throughout(editor, "Fond vert", move |fx| fx.key.enabled = enabled);
        }
        ui.add_enabled_ui(key.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("Couleur");
                let mut color = key.color.map(|channel| (channel * 255.0).round() as u8);
                if ui.color_edit_button_srgb(&mut color).changed() {
                    let color = color.map(|channel| f32::from(channel) / 255.0);
                    grading.change(editor, VideoFx { key: ChromaKey { color, ..key }, ..grading.current }, "key_color");
                }
                let picking = editor.picking_color == Some(grading.event.id);
                let hint = "Cliquez ensuite sur le fond dans l'aperçu (Échap pour abandonner)";
                if ui.selectable_label(picking, "Pipette").on_hover_text(hint).clicked() {
                    editor.picking_color = (!picking).then_some(grading.event.id);
                }
            });
            let neutral = ChromaKey::default();
            Grid::new("chroma_key").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                let mut changed = key;
                let mut row = |ui: &mut Ui, name: &str, value: &mut f32, range: (f32, f32), neutral: f32| {
                    ui.label(name);
                    let mut shown = *value;
                    let control = edit_slider(&mut shown, range.0..=range.1).max_decimals(3);
                    match moved(ui, editor, control) {
                        Moved::To => *value = shown,
                        Moved::Reset => *value = neutral,
                        Moved::No => {}
                    }
                    ui.end_row();
                };
                let (tolerance, softness) = (ChromaKey::TOLERANCE_RANGE, ChromaKey::SOFTNESS_RANGE);
                row(ui, "Tolérance", &mut changed.tolerance, tolerance, neutral.tolerance);
                row(ui, "Douceur du bord", &mut changed.softness, softness, neutral.softness);
                row(ui, "Retrait du reflet", &mut changed.spill, (0.0, 1.0), neutral.spill);
                if changed != key {
                    grading.change(editor, VideoFx { key: changed, ..grading.current }, "key");
                }
            });
        });
    });
}

/// The mask: its shape, and where it is.
pub fn mask(ui: &mut Ui, editor: &mut Editor, grading: &Grading) {
    let mask = grading.current.mask;
    let used = mask.shape != MaskShape::None;
    CollapsingHeader::new("Masque").default_open(used).show(ui, |ui| {
        if grading.event.content == EventContent::Adjustment {
            ui.label(RichText::new("Le réglage ne s'applique que dans le masque.").color(theme::TEXT_DIM).small());
        }
        ui.horizontal(|ui| {
            for (shape, name) in
                [(MaskShape::None, "Aucun"), (MaskShape::Ellipse, "Ellipse"), (MaskShape::Rectangle, "Rectangle")]
            {
                if ui.selectable_label(mask.shape == shape, name).clicked() && mask.shape != shape {
                    grading.change_throughout(editor, "Masque", move |fx| fx.mask.shape = shape);
                }
            }
            let mut inverted = mask.inverted;
            if ui.add_enabled(used, egui::Checkbox::new(&mut inverted, "Inverser")).changed() {
                grading.change_throughout(editor, "Masque", move |fx| fx.mask.inverted = inverted);
            }
        });
        if !used {
            return;
        }
        let hint = "Dans l'aperçu : glissez le masque pour le déplacer, son coin pour le redimensionner.";
        ui.label(RichText::new(hint).color(theme::TEXT_DIM).small());
        let neutral = Mask::default();
        Grid::new("mask").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let mut changed = mask;
            let mut row = |ui: &mut Ui, name: &str, value: &mut f32, range: (f32, f32), neutral: f32, unit: &str| {
                ui.label(name);
                let factor = if unit == "°" { 1.0 } else { 100.0 };
                let mut shown = *value * factor;
                let control = edit_slider(&mut shown, range.0 * factor..=range.1 * factor);
                match moved(ui, editor, control.suffix(unit).max_decimals(1)) {
                    Moved::To => *value = shown / factor,
                    Moved::Reset => *value = neutral,
                    Moved::No => {}
                }
                ui.end_row();
            };
            let (center, size) = (Mask::CENTER_RANGE, (0.01, 1.5));
            row(ui, "Centre X", &mut changed.center[0], center, neutral.center[0], " %");
            row(ui, "Centre Y", &mut changed.center[1], center, neutral.center[1], " %");
            row(ui, "Largeur", &mut changed.size[0], size, neutral.size[0], " %");
            row(ui, "Hauteur", &mut changed.size[1], size, neutral.size[1], " %");
            row(ui, "Rotation", &mut changed.rotation, (-180.0, 180.0), neutral.rotation, "°");
            row(ui, "Contour progressif", &mut changed.feather, (0.0, 0.5), neutral.feather, " %");
            if changed != mask {
                grading.change(editor, VideoFx { mask: changed, ..grading.current }, "mask");
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_balance_goes_through_the_wheel_unchanged() {
        for rgb in [[1.0; 3], [0.2, -0.1, 0.4], [1.4, 0.8, 1.0]] {
            let (level, point) = to_wheel(rgb);
            let back = from_wheel(level, point);
            assert!(back.iter().zip(rgb).all(|(a, b)| (a - b).abs() < 1e-5), "{rgb:?}: {back:?}");
        }
        assert_eq!(to_wheel([0.7; 3]).1.map(|value| (value * 1e5).round()), [0.0; 2]);
        // Towards red: more red, less of the others.
        let [r, g, b] = from_wheel(1.0, [0.2, 0.0]);
        assert!(r > 1.0 && g < 1.0 && (g - b).abs() < 1e-6);
    }

    fn editor_with_clip() -> (Editor, EventId) {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let id = editor.project.tracks[0].events[0].id;
        (editor, id)
    }

    #[test]
    fn what_is_on_or_off_is_so_at_every_keyframe() {
        let (mut editor, id) = editor_with_clip();
        let now = Instant::now();
        for (secs, exposure) in [(1, 0.0), (3, 1.0)] {
            let fx = VideoFx { exposure, ..Default::default() };
            let key = FxKey { time: Time::from_secs(secs), fx, interpolation: Interpolation::Linear };
            editor.apply(Edit::SetFxKey { id, key });
        }
        editor.cursor = Time::from_secs(2);
        let grading = Grading::new(&editor, vec![id], now).unwrap();
        assert_eq!(grading.current.exposure, 0.5);
        grading.change_throughout(&mut editor, "Masque", |fx| fx.mask.shape = MaskShape::Ellipse);
        let event = editor.project.event(id).unwrap();
        assert!((0..6).all(|secs| event.fx_at(Time::from_secs(secs)).mask.shape == MaskShape::Ellipse));
        // The rest is changed at the cursor, by one more keyframe.
        let grading = Grading::new(&editor, vec![id], now).unwrap();
        grading.change(&mut editor, VideoFx { exposure: 2.0, ..grading.current }, "exposure");
        let event = editor.project.event(id).unwrap();
        assert_eq!((event.fx_keys.len(), event.fx_keys[1].fx.exposure), (3, 2.0));
    }

    #[test]
    fn only_tables_that_can_be_read_are_used() {
        let (mut editor, id) = editor_with_clip();
        let path = std::env::temp_dir().join(format!("vegars-use-lut-{}.cube", std::process::id()));
        std::fs::write(&path, "LUT_3D_SIZE 2\n0 0 0\n").unwrap();
        let grading = Grading::new(&editor, vec![id], Instant::now()).unwrap();
        assert!(!use_lut(&mut editor, &grading, path.clone()) && editor.status.contains("LUT"));
        std::fs::write(&path, format!("LUT_3D_SIZE 2\n{}", "0 0 0\n".repeat(8))).unwrap();
        assert!(use_lut(&mut editor, &grading, path.clone()));
        let used = editor.project.event(id).unwrap().fx.lut.unwrap();
        assert_eq!((editor.project.lut(used.id).unwrap().path.clone(), used.amount), (path.clone(), 1.0));
        editor.undo();
        assert!(editor.project.luts.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_table_that_moved_is_relinked_for_every_event() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let id = editor.project.add_lut("Z:/gone/chaud.cube".into());
        editor.apply_with("saved", |_| Ok(()));
        let folder = std::env::temp_dir().join(format!("vegars-relink-lut-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let [good, bad] = ["chaud.cube", "faux.cube"].map(|name| folder.join(name));
        let corners: String = (0..8).map(|n| format!("{} {} {}\n", n & 1, n >> 1 & 1, n >> 2)).collect();
        std::fs::write(&good, format!("LUT_3D_SIZE 2\n{corners}")).unwrap();
        std::fs::write(&bad, "nothing").unwrap();
        assert!(!relink_lut(&mut editor, id, bad));
        assert!(relink_lut(&mut editor, id, good.clone()));
        assert_eq!(editor.project.lut(id).unwrap().path, good);
        assert!(editor.is_dirty());
        editor.undo();
        assert_eq!(editor.project.lut(id).unwrap().path, std::path::Path::new("Z:/gone/chaud.cube"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
