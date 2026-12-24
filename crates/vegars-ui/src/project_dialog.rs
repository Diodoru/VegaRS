//! The "Propriétés du projet" window, and the offer to give a project the
//! frame size and frame rate of its first video.

use egui::{Align2, ComboBox, DragValue, Grid, Key, Modifiers, RichText, Ui, Window};
use vegars_core::{Edit, FrameRate, ProjectSettings};

use crate::editor::Editor;
use crate::theme;

/// Usual frame sizes.
const FRAME_SIZES: [(&str, u32, u32); 9] = [
    ("HD 1080p", 1920, 1080),
    ("HD 720p", 1280, 720),
    ("QHD 1440p", 2560, 1440),
    ("UHD 4K", 3840, 2160),
    ("Vertical 9:16 1080p", 1080, 1920),
    ("Vertical 9:16 720p", 720, 1280),
    ("Portrait 4:5", 1080, 1350),
    ("Carré", 1080, 1080),
    ("SD PAL 16:9", 1024, 576),
];

/// A frame rate as text: `25`, `29.97`, `23.976`.
fn rate_text(rate: FrameRate) -> String {
    let text = format!("{:.3}", rate.as_f64());
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A frame size and rate as text.
fn picture_text(settings: &ProjectSettings) -> String {
    format!("{}×{} à {} i/s", settings.width, settings.height, rate_text(settings.frame_rate))
}

fn size_name(width: u32, height: u32) -> &'static str {
    FRAME_SIZES.iter().find(|(_, w, h)| (*w, *h) == (width, height)).map_or("Personnalisée", |(name, ..)| *name)
}

/// Whether `Alt+Enter` was pressed. To be called before the other shortcuts:
/// egui would take it for `Enter`, which starts playback.
pub fn shortcut_pressed(ctx: &egui::Context) -> bool {
    !ctx.egui_wants_keyboard_input() && ctx.input_mut(|input| input.consume_key(Modifiers::ALT, Key::Enter))
}

#[derive(Default)]
pub struct ProjectDialog {
    /// What is being edited; `None` while the window is closed.
    draft: Option<Draft>,
}

struct Draft {
    settings: ProjectSettings,
    adapt_to_first_video: bool,
}

impl ProjectDialog {
    /// Open the window on the properties of the current project.
    pub fn show_window(&mut self, editor: &Editor) {
        self.draft =
            Some(Draft { settings: editor.project.settings, adapt_to_first_video: editor.adapt_to_first_video });
    }

    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor) {
        if self.draft.is_none() {
            show_offer(ctx, editor);
            return;
        }
        let mut open = true;
        let mut done = false;
        Window::new("Propriétés du projet")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if let Some(draft) = &mut self.draft {
                    done = contents(ui, draft, editor);
                }
            });
        if done || !open {
            self.draft = None;
        }
    }
}

/// The contents of the window. Returns whether the user is done with it.
fn contents(ui: &mut Ui, draft: &mut Draft, editor: &mut Editor) -> bool {
    let settings = &mut draft.settings;
    Grid::new("project_properties").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Taille de l'image");
        ComboBox::from_id_salt("frame_size")
            .width(170.0)
            .selected_text(size_name(settings.width, settings.height))
            .show_ui(ui, |ui| {
                for (name, width, height) in FRAME_SIZES {
                    let selected = (settings.width, settings.height) == (width, height);
                    if ui.selectable_label(selected, format!("{name}   {width}×{height}")).clicked() {
                        (settings.width, settings.height) = (width, height);
                    }
                }
            });
        ui.end_row();

        ui.label("Largeur × hauteur");
        ui.horizontal(|ui| {
            let (min, max) = ProjectSettings::SIZE_RANGE;
            ui.add(DragValue::new(&mut settings.width).range(min..=max).speed(2));
            ui.label("×");
            ui.add(DragValue::new(&mut settings.height).range(min..=max).speed(2));
            ui.label("pixels");
        });
        ui.end_row();

        ui.label("Images par seconde");
        ComboBox::from_id_salt("frame_rate").width(170.0).selected_text(rate_text(settings.frame_rate)).show_ui(
            ui,
            |ui| {
                for rate in FrameRate::STANDARD {
                    ui.selectable_value(&mut settings.frame_rate, rate, rate_text(rate));
                }
            },
        );
        ui.end_row();

        ui.label("Échantillonnage audio");
        ComboBox::from_id_salt("sample_rate")
            .width(170.0)
            .selected_text(format!("{} Hz", settings.sample_rate))
            .show_ui(ui, |ui| {
                for rate in ProjectSettings::SAMPLE_RATES {
                    ui.selectable_value(&mut settings.sample_rate, rate, format!("{rate} Hz"));
                }
            })
            .response
            .on_hover_text("Fréquence du son dans les fichiers exportés");
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.checkbox(&mut draft.adapt_to_first_video, "Adapter les paramètres du projet au premier média vidéo ajouté")
        .on_hover_text("Le propose quand la première vidéo n'a pas la taille ou la cadence du projet");
    ui.add_space(8.0);

    let mut done = false;
    ui.horizontal(|ui| {
        if ui.button("OK").clicked() {
            editor.adapt_to_first_video = draft.adapt_to_first_video;
            // Video encoders only take even sizes. Not while typing: 19 is on
            // the way to 1920.
            let ProjectSettings { width, height, .. } = draft.settings;
            let settings = ProjectSettings { width: width & !1, height: height & !1, ..draft.settings };
            if settings != editor.project.settings {
                editor.apply(Edit::SetProjectSettings { settings });
            }
            done = true;
        }
        done |= ui.button("Annuler").clicked();
    });
    done
}

/// The offer to adapt the project to its first video: a small window in a
/// corner, which does not get in the way of the work.
fn show_offer(ctx: &egui::Context, editor: &mut Editor) {
    let Some(offer) = editor.settings_offer.clone() else { return };
    let mut answer = None;
    Window::new("Adapter le projet à la vidéo ?")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::RIGHT_BOTTOM, [-16.0, -40.0])
        .show(ctx, |ui| {
            ui.label(format!("« {} » : {}", offer.video, picture_text(&offer.settings)));
            ui.label(format!("Projet actuel : {}", picture_text(&editor.project.settings)));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Adapter le projet").clicked() {
                    answer = Some(true);
                }
                if ui.button("Garder les paramètres actuels").clicked() {
                    answer = Some(false);
                }
            });
            let hint = "Cette proposition se désactive dans Fichier > Propriétés...";
            ui.label(RichText::new(hint).color(theme::TEXT_DIM).small());
        });
    if let Some(accept) = answer {
        editor.answer_settings_offer(accept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_read_well() {
        assert_eq!(rate_text(FrameRate::FPS_25), "25");
        assert_eq!(rate_text(FrameRate::FPS_30), "30");
        assert_eq!(rate_text(FrameRate::NTSC_29_97), "29.97");
        assert_eq!(rate_text(FrameRate::NTSC_23_976), "23.976");
        let settings =
            ProjectSettings { width: 1080, height: 1920, frame_rate: FrameRate::FPS_60, sample_rate: 48_000 };
        assert_eq!(picture_text(&settings), "1080×1920 à 60 i/s");
        assert_eq!(size_name(1080, 1920), "Vertical 9:16 1080p");
        assert_eq!(size_name(1234, 568), "Personnalisée");
    }

    #[test]
    fn every_choice_offered_is_accepted_by_the_project() {
        for (name, width, height) in FRAME_SIZES {
            for frame_rate in FrameRate::STANDARD {
                for sample_rate in ProjectSettings::SAMPLE_RATES {
                    let settings = ProjectSettings { width, height, frame_rate, sample_rate };
                    assert_eq!(settings.validate(), Ok(()), "{name}");
                }
            }
        }
    }

    #[test]
    fn alt_enter_is_not_taken_for_enter() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let mut press = |modifiers: Modifiers| {
            let event =
                egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers };
            let input = egui::RawInput { events: vec![event], ..Default::default() };
            let mut asked = false;
            let output = ctx.run_ui(input, |ui| {
                asked |= shortcut_pressed(ui.ctx());
                let mut trimmer = crate::trimmer::Trimmer::default();
                crate::shortcuts::handle(ui.ctx(), &mut editor, &mut trimmer, std::time::Instant::now());
            });
            output.drop_without_applying_deltas();
            (asked, editor.is_playing())
        };
        assert_eq!(press(Modifiers::ALT), (true, false));
        assert_eq!(press(Modifiers::NONE), (false, true));
    }
}
