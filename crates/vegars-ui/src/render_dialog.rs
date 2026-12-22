//! "Rendre en tant que..." window: choose a file and a preset, then render
//! the project to MP4 in the background with progress and cancellation.

use std::path::PathBuf;

use eframe::wgpu;
use egui::{ProgressBar, RichText};
use vegars_core::Time;
use vegars_render::{ExportJob, ExportRequest, Outcome, PRESETS};

use crate::audio::audio_sources;
use crate::editor::Editor;
use crate::theme;

/// Index of the preset selected when the window opens: the project's own settings.
const DEFAULT_PRESET: usize = PRESETS.len() - 1;

pub struct RenderDialog {
    pub open: bool,
    path: Option<PathBuf>,
    preset: usize,
    /// Render only the time selection (the loop region).
    loop_only: bool,
    job: Option<ExportJob>,
    /// Result of the last render: `(succeeded, text)`.
    message: Option<(bool, String)>,
}

impl Default for RenderDialog {
    fn default() -> Self {
        Self { open: false, path: None, preset: DEFAULT_PRESET, loop_only: false, job: None, message: None }
    }
}

/// Part of the timeline to render: the time selection when asked for and
/// there is one, the whole project otherwise. `None` when it is empty.
pub fn export_range(editor: &Editor, loop_only: bool) -> Option<(Time, Time)> {
    let range = match editor.time_selection {
        Some(selection) if loop_only => selection,
        _ => (Time::ZERO, editor.project.duration()),
    };
    (range.1 > range.0).then_some(range)
}

impl RenderDialog {
    /// Open the window, suggesting a file named after the project.
    pub fn show_window(&mut self, editor: &Editor) {
        self.open = true;
        self.message = None;
        if self.path.is_none() {
            let folder = editor.project_path.as_ref().and_then(|path| path.parent().map(PathBuf::from));
            let folder = folder
                .or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from));
            self.path = folder.map(|folder| folder.join(format!("{}.mp4", editor.project.name)));
        }
    }

    /// Name of the selected preset, to remember it between sessions.
    pub fn preset_name(&self) -> &'static str {
        PRESETS[self.preset].name
    }

    /// Select the preset called `name`; an unknown name changes nothing.
    pub fn select_preset(&mut self, name: &str) {
        if let Some(index) = PRESETS.iter().position(|preset| preset.name == name) {
            self.preset = index;
        }
    }

    /// Whether a render is in progress.
    pub fn is_rendering(&self) -> bool {
        self.job.is_some()
    }

    /// Draw the window. `gpu` is the device the render runs on.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor, gpu: Option<(wgpu::Device, wgpu::Queue)>) {
        self.collect_outcome(editor);
        if !self.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Rendre en tant que...")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| self.contents(ui, editor, gpu));
        // Closing the window does not stop a render in progress: only "Annuler" does.
        self.open = open;
    }

    /// Take note of a render that ended since the last frame.
    fn collect_outcome(&mut self, editor: &mut Editor) {
        let Some(outcome) = self.job.as_ref().and_then(ExportJob::outcome) else { return };
        let path = self.job.take().map(|job| job.path.clone()).unwrap_or_default();
        let message = match outcome {
            Outcome::Finished => (true, format!("Rendu terminé : {}", path.display())),
            Outcome::Cancelled => (false, "Rendu annulé".to_owned()),
            Outcome::Failed(error) => (false, format!("Rendu impossible : {error}")),
        };
        editor.status = message.1.clone();
        self.message = Some(message);
    }

    fn contents(&mut self, ui: &mut egui::Ui, editor: &mut Editor, gpu: Option<(wgpu::Device, wgpu::Queue)>) {
        ui.set_min_width(460.0);
        let rendering = self.job.is_some();
        ui.add_enabled_ui(!rendering, |ui| {
            egui::Grid::new("render_settings").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Fichier");
                ui.horizontal(|ui| {
                    let shown = self.path.as_ref().map_or("(aucun)".to_owned(), |path| path.display().to_string());
                    ui.label(RichText::new(shown).monospace().small());
                    if ui.button("Parcourir...").clicked() {
                        let mut dialog = rfd::FileDialog::new().add_filter("Vidéo MP4 (H.264 + AAC)", &["mp4"]);
                        if let Some(current) = &self.path {
                            if let Some(folder) = current.parent() {
                                dialog = dialog.set_directory(folder);
                            }
                            if let Some(name) = current.file_name() {
                                dialog = dialog.set_file_name(name.to_string_lossy());
                            }
                        }
                        if let Some(chosen) = dialog.save_file() {
                            self.path = Some(chosen.with_extension("mp4"));
                        }
                    }
                });
                ui.end_row();

                ui.label("Modèle");
                egui::ComboBox::from_id_salt("render_preset")
                    .selected_text(PRESETS[self.preset].name)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (index, preset) in PRESETS.iter().enumerate() {
                            ui.selectable_value(&mut self.preset, index, preset.name);
                        }
                    });
                ui.end_row();

                ui.label("");
                let has_selection = editor.time_selection.is_some();
                ui.add_enabled(
                    has_selection,
                    egui::Checkbox::new(&mut self.loop_only, "Rendre uniquement la région de boucle"),
                )
                .on_disabled_hover_text("Faites d'abord une sélection temporelle dans la règle");
                ui.end_row();
            });
        });

        let settings = PRESETS[self.preset].settings(&editor.project);
        let range = export_range(editor, self.loop_only && editor.time_selection.is_some());
        let rate = editor.project.settings.frame_rate;
        let length = range.map_or("rien à rendre".to_owned(), |(start, end)| {
            format!("de {} à {}", start.to_timecode(rate), end.to_timecode(rate))
        });
        ui.label(
            RichText::new(format!(
                "{}×{} · {:.2} i/s · {:.1} Mb/s · AAC {} kb/s {:.1} kHz · {length}",
                settings.width,
                settings.height,
                settings.frame_rate.as_f64(),
                settings.video_bitrate as f64 / 1e6,
                settings.audio_bitrate / 1000,
                f64::from(settings.audio_rate) / 1000.0,
            ))
            .color(theme::TEXT_DIM)
            .small(),
        );
        ui.separator();

        if let Some(job) = &self.job {
            let (done, total) = job.progress().frames();
            ui.add(
                ProgressBar::new(job.progress().fraction())
                    .text(if job.progress().is_measuring() {
                        "Mesure du volume sonore...".to_owned()
                    } else {
                        format!("{done} / {total} images")
                    })
                    .desired_width(440.0),
            );
            if ui.button("Annuler").clicked() {
                job.progress().cancel();
            }
            // Keep the bar moving while the render thread works.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }

        if let Some((succeeded, text)) = &self.message {
            ui.colored_label(if *succeeded { theme::METER_LOW } else { theme::METER_HIGH }, text);
        }
        let blocker = if gpu.is_none() {
            Some("Le rendu a besoin du GPU, qui n'est pas disponible")
        } else if self.path.is_none() {
            Some("Choisissez un fichier de sortie")
        } else if range.is_none() {
            Some("Le projet est vide")
        } else if editor.library.is_busy() {
            Some("Analyse audio des médias en cours, patientez")
        } else {
            None
        };
        ui.horizontal(|ui| {
            let start = ui.add_enabled(blocker.is_none(), egui::Button::new(RichText::new("Rendre").strong()));
            if let Some(reason) = blocker {
                ui.label(RichText::new(reason).color(theme::TEXT_DIM).small());
            }
            if start.clicked() {
                if let (Some((device, queue)), Some(path), Some(range)) = (gpu, self.path.clone(), range) {
                    let request = ExportRequest {
                        path,
                        settings,
                        range,
                        audio: audio_sources(&editor.project, &editor.library),
                        project: editor.project.clone(),
                    };
                    let ctx = ui.ctx().clone();
                    self.message = None;
                    self.job = Some(ExportJob::start(device, queue, request, move || ctx.request_repaint()));
                    editor.status = "Rendu en cours...".to_owned();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_range_is_the_project_or_the_loop_region() {
        let mut editor = Editor::default();
        assert_eq!(export_range(&editor, false), None);

        editor.generate_test_clips();
        let end = editor.project.duration();
        assert_eq!(export_range(&editor, false), Some((Time::ZERO, end)));
        // Without a selection, "loop only" falls back to the whole project.
        assert_eq!(export_range(&editor, true), Some((Time::ZERO, end)));

        let selection = (Time::from_secs(2), Time::from_secs(5));
        editor.time_selection = Some(selection);
        assert_eq!(export_range(&editor, true), Some(selection));
        assert_eq!(export_range(&editor, false), Some((Time::ZERO, end)));
    }

    #[test]
    fn the_preset_is_recalled_by_name() {
        let mut dialog = RenderDialog::default();
        let default = dialog.preset_name();
        dialog.select_preset("720p");
        assert_eq!(dialog.preset_name(), "720p");
        dialog.select_preset("a preset that no longer exists");
        assert_eq!(dialog.preset_name(), "720p");
        assert_ne!(default, "720p");
    }

    #[test]
    fn the_window_suggests_a_file_named_after_the_project() {
        let mut editor = Editor::default();
        editor.project.name = "Mon film".to_owned();
        editor.project_path = Some(PathBuf::from("C:/projets/mon-film.vrs"));
        let mut dialog = RenderDialog::default();

        dialog.show_window(&editor);

        assert!(dialog.open && !dialog.is_rendering());
        assert_eq!(dialog.path, Some(PathBuf::from("C:/projets").join("Mon film.mp4")));
        assert_eq!(PRESETS[dialog.preset].size, None);
    }
}
