//! "Rendre en tant que..." window: choose a file, a preset and an encoder,
//! then render the project to MP4 in the background. What is asked for while a
//! render is in progress waits for its turn (see [`crate::render_queue`]).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use eframe::wgpu;
use egui::RichText;
use serde::{Deserialize, Serialize};
use vegars_core::{Project, Time};
use vegars_media::encoders::FALLBACK;
use vegars_media::{available_encoders, EncoderFamily, ExportSettings, RateControl, VideoCodec, VideoEncoder};
use vegars_render::{ExportRequest, PRESETS};

use crate::audio::audio_sources;
use crate::editor::Editor;
use crate::render_queue::{same_file, RenderQueue};
use crate::theme;

/// Index of the preset selected when the window opens: the project's own settings.
const DEFAULT_PRESET: usize = PRESETS.len() - 1;

/// How the user wants the size of the video decided.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum RateChoice {
    /// A bit rate that follows the size and the rate of the pictures.
    #[default]
    Automatic,
    /// In megabits per second.
    Bitrate(u32),
    /// See [`RateControl::Quality`].
    Quality(u8),
}

/// Bounds of the bit rate that can be asked for, in megabits per second.
const BITRATES: std::ops::RangeInclusive<u32> = 1..=200;

/// Choices about the encoding, remembered between sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncodingChoice {
    /// Name of the encoder in FFmpeg; `None` for the default one.
    pub encoder: Option<String>,
    pub rate: RateChoice,
}

impl EncodingChoice {
    fn encoder(&self) -> VideoEncoder {
        self.encoder.as_deref().and_then(VideoEncoder::find).unwrap_or(FALLBACK)
    }

    fn settings(&self, preset: usize, project: &Project) -> ExportSettings {
        let encoder = self.encoder();
        let automatic = PRESETS[preset].settings(project);
        let rate = match self.rate {
            RateChoice::Automatic => automatic.rate,
            RateChoice::Bitrate(megabits) => {
                RateControl::Bitrate(megabits.clamp(*BITRATES.start(), *BITRATES.end()) as usize * 1_000_000)
            }
            RateChoice::Quality(quality) => RateControl::Quality(quality.min(encoder.codec.max_quality())),
        };
        ExportSettings { encoder, rate, ..automatic }
    }

    /// Use another encoder. A quality only makes sense for a codec: with
    /// another one, it goes back to the usual value.
    fn set_encoder(&mut self, encoder: VideoEncoder) {
        if matches!(self.rate, RateChoice::Quality(_)) && encoder.codec != self.encoder().codec {
            self.rate = RateChoice::Quality(encoder.codec.default_quality());
        }
        self.encoder = Some(encoder.id.to_owned());
    }
}

/// Name of an encoder for the user.
pub fn encoder_name(encoder: VideoEncoder) -> String {
    let by = match (encoder.family, encoder.codec) {
        (EncoderFamily::Software, VideoCodec::H264) => "processeur (x264)",
        (EncoderFamily::Software, VideoCodec::Hevc) => "processeur (x265)",
        (EncoderFamily::Software, VideoCodec::Av1) => "processeur (SVT-AV1)",
        (EncoderFamily::Nvidia, _) => "carte NVIDIA (NVENC)",
        // Never run on such a card while developing: say so.
        (EncoderFamily::Amd, _) => "carte AMD (AMF, expérimental)",
        (EncoderFamily::Intel, _) => "puce Intel (Quick Sync, expérimental)",
    };
    format!("{} - {by}", encoder.codec.name())
}

/// The size decided by `rate`, in words.
fn rate_text(rate: RateControl) -> String {
    match rate {
        RateControl::Bitrate(bits) => format!("{:.1} Mb/s", bits as f64 / 1e6),
        RateControl::Quality(quality) => format!("qualité {quality}"),
    }
}

pub struct RenderDialog {
    pub open: bool,
    path: Option<PathBuf>,
    preset: usize,
    pub encoding: EncodingChoice,
    /// The encoders that work on this machine, once they have been tried.
    encoders: Arc<OnceLock<&'static [VideoEncoder]>>,
    trying_encoders: bool,
    /// Render only the time selection (the loop region).
    loop_only: bool,
    pub queue: RenderQueue,
}

impl Default for RenderDialog {
    fn default() -> Self {
        Self {
            open: false,
            path: None,
            preset: DEFAULT_PRESET,
            encoding: EncodingChoice::default(),
            encoders: Arc::default(),
            trying_encoders: false,
            loop_only: false,
            queue: RenderQueue::default(),
        }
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

    /// Run the queue and draw the window. `gpu` is the device renders run on.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor, gpu: Option<(wgpu::Device, wgpu::Queue)>) {
        let (has_gpu, waker) = (gpu.is_some(), ctx.clone());
        if let Some(ended) = self.queue.update(gpu, move || waker.request_repaint()) {
            editor.status = ended.text;
        }
        if self.queue.is_busy() {
            // Keep the progress moving, here and in the status bar.
            ctx.request_repaint_after(std::time::Duration::from_millis(if self.open { 100 } else { 500 }));
        }
        if !self.open {
            return;
        }
        self.try_encoders(ctx);
        let mut open = true;
        egui::Window::new("Rendre en tant que...")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| self.contents(ui, editor, has_gpu));
        // Closing the window does not stop the renders: only "Annuler" does.
        self.open = open;
    }

    /// Find out in the background which encoders work on this machine.
    fn try_encoders(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut self.trying_encoders, true) {
            return;
        }
        let (found, ctx) = (Arc::clone(&self.encoders), ctx.clone());
        std::thread::spawn(move || {
            let _ = found.set(available_encoders());
            ctx.request_repaint();
        });
    }

    /// Choice of the encoder, among those that work here.
    fn encoder_choice(&mut self, ui: &mut egui::Ui) {
        let current = self.encoding.encoder();
        let Some(encoders) = self.encoders.get() else {
            ui.horizontal(|ui| {
                ui.label(encoder_name(current));
                ui.spinner();
                ui.label(RichText::new("recherche des encodeurs...").color(theme::TEXT_DIM).small());
            });
            return;
        };
        let mut chosen = current;
        egui::ComboBox::from_id_salt("render_encoder").selected_text(encoder_name(current)).width(260.0).show_ui(
            ui,
            |ui| {
                for encoder in *encoders {
                    ui.selectable_value(&mut chosen, *encoder, encoder_name(*encoder));
                }
            },
        );
        // The one remembered may have gone with the graphics card it ran on.
        let chosen = if encoders.contains(&chosen) { chosen } else { FALLBACK };
        if chosen != current {
            self.encoding.set_encoder(chosen);
        }
    }

    /// Choice between an automatic bit rate, a given one and a constant quality.
    fn rate_choice(&mut self, ui: &mut egui::Ui, project: &Project) {
        let codec = self.encoding.encoder().codec;
        ui.horizontal(|ui| {
            let automatic = PRESETS[self.preset].settings(project).rate;
            let usual = match automatic {
                RateControl::Bitrate(bits) => (bits / 1_000_000) as u32,
                RateControl::Quality(_) => *BITRATES.start(),
            };
            let rate = &mut self.encoding.rate;
            ui.selectable_value(rate, RateChoice::Automatic, "Automatique");
            if ui.selectable_label(matches!(rate, RateChoice::Bitrate(_)), "Fixe").clicked() {
                *rate = RateChoice::Bitrate(usual);
            }
            if ui
                .selectable_label(matches!(rate, RateChoice::Quality(_)), "Qualité constante")
                .on_hover_text("CRF ou CQ : la taille du fichier s'adapte au contenu")
                .clicked()
            {
                *rate = RateChoice::Quality(codec.default_quality());
            }
            match rate {
                RateChoice::Automatic => {
                    ui.label(RichText::new(rate_text(automatic)).color(theme::TEXT_DIM));
                }
                RateChoice::Bitrate(megabits) => {
                    ui.add(egui::DragValue::new(megabits).range(BITRATES).suffix(" Mb/s"));
                }
                RateChoice::Quality(quality) => {
                    ui.add(egui::DragValue::new(quality).range(0..=codec.max_quality()))
                        .on_hover_text("Plus bas : meilleure image et fichier plus gros");
                }
            }
        });
    }

    /// Why the render cannot be asked for, if it cannot.
    fn blocker(&self, editor: &Editor, has_gpu: bool, empty: bool) -> Option<&'static str> {
        let Some(path) = &self.path else { return Some("Choisissez un fichier de sortie") };
        if !has_gpu {
            Some("Le rendu a besoin du GPU, qui n'est pas disponible")
        } else if empty {
            Some("Le projet est vide")
        } else if self.queue.writes_to(path) {
            Some("Ce fichier est déjà dans la file : choisissez-en un autre")
        } else if editor.project.media.iter().any(|media| same_file(&media.path, path)) {
            Some("Ce fichier est un média du projet : le rendu l'effacerait")
        } else if editor.library.is_busy() {
            Some("Analyse audio des médias en cours, patientez")
        } else {
            None
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, editor: &mut Editor, has_gpu: bool) {
        ui.set_min_width(460.0);
        egui::Grid::new("render_settings").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Fichier");
            ui.horizontal(|ui| {
                let shown = self.path.as_ref().map_or("(aucun)".to_owned(), |path| path.display().to_string());
                ui.label(RichText::new(shown).monospace().small());
                if ui.button("Parcourir...").clicked() {
                    let mut dialog = rfd::FileDialog::new().add_filter("Vidéo MP4", &["mp4"]);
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

            ui.label("Encodeur");
            self.encoder_choice(ui);
            ui.end_row();

            ui.label("Débit vidéo");
            self.rate_choice(ui, &editor.project);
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

        let settings = self.encoding.settings(self.preset, &editor.project);
        let range = export_range(editor, self.loop_only && editor.time_selection.is_some());
        let rate = editor.project.settings.frame_rate;
        let length = range.map_or("rien à rendre".to_owned(), |(start, end)| {
            format!("de {} à {}", start.to_timecode(rate), end.to_timecode(rate))
        });
        ui.label(
            RichText::new(format!(
                "{}×{} · {:.2} i/s · {} {} · AAC {} kb/s {:.1} kHz · {length}",
                settings.width,
                settings.height,
                settings.frame_rate.as_f64(),
                settings.encoder.codec.name(),
                rate_text(settings.rate),
                settings.audio_bitrate / 1000,
                f64::from(settings.audio_rate) / 1000.0,
            ))
            .color(theme::TEXT_DIM)
            .small(),
        );
        ui.separator();

        let blocker = self.blocker(editor, has_gpu, range.is_none());
        ui.horizontal(|ui| {
            let text = if self.queue.is_busy() { "Ajouter à la file" } else { "Rendre" };
            let start = ui.add_enabled(blocker.is_none(), egui::Button::new(RichText::new(text).strong()));
            if let Some(reason) = blocker {
                ui.label(RichText::new(reason).color(theme::TEXT_DIM).small());
            }
            if start.clicked() {
                if let (Some(path), Some(range)) = (self.path.clone(), range) {
                    editor.status = "Rendu en cours...".to_owned();
                    self.queue.push(ExportRequest {
                        path,
                        settings,
                        range,
                        audio: audio_sources(&editor.project, &editor.library),
                        project: editor.project.clone(),
                    });
                }
            }
        });
        if !self.queue.is_empty() {
            ui.separator();
            self.queue.ui(ui);
        }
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
    fn the_choices_become_encoder_settings() {
        let project = Project::new("choices");
        let mut choice = EncodingChoice::default();
        let automatic = choice.settings(0, &project);
        assert_eq!((automatic.encoder, automatic.rate), (FALLBACK, PRESETS[0].settings(&project).rate));

        choice.rate = RateChoice::Bitrate(25);
        assert_eq!(choice.settings(0, &project).rate, RateControl::Bitrate(25_000_000));
        choice.set_encoder(VideoEncoder::find("hevc_nvenc").unwrap());
        assert_eq!(choice.settings(0, &project).encoder.id, "hevc_nvenc");
        assert_eq!(choice.rate, RateChoice::Bitrate(25), "a bit rate means the same for all");

        // A quality is kept from one encoder of a codec to another, not between codecs.
        choice.rate = RateChoice::Quality(30);
        choice.set_encoder(VideoEncoder::find("libx265").unwrap());
        assert_eq!(choice.rate, RateChoice::Quality(30));
        choice.set_encoder(VideoEncoder::find("libsvtav1").unwrap());
        assert_eq!(choice.rate, RateChoice::Quality(VideoCodec::Av1.default_quality()));

        // An encoder this version does not know.
        let unknown = EncodingChoice { encoder: Some("h266_magic".into()), ..Default::default() };
        assert_eq!(unknown.settings(0, &project).encoder, FALLBACK);
    }

    #[test]
    fn the_window_suggests_a_file_named_after_the_project() {
        let mut editor = Editor::default();
        editor.project.name = "Mon film".to_owned();
        editor.project_path = Some(PathBuf::from("C:/projets/mon-film.vrs"));
        let mut dialog = RenderDialog::default();

        dialog.show_window(&editor);

        assert!(dialog.open && !dialog.queue.is_busy());
        assert_eq!(dialog.path, Some(PathBuf::from("C:/projets").join("Mon film.mp4")));
        assert_eq!(PRESETS[dialog.preset].fits, None);
    }

    #[test]
    fn a_media_of_the_project_is_never_overwritten() {
        let mut editor = Editor::default();
        editor.project.add_media("C:/rushes/Prise.mp4", Time::from_secs(5), None, []);
        let mut dialog = RenderDialog { path: Some("c:\\rushes\\prise.mp4".into()), ..Default::default() };
        assert!(dialog.blocker(&editor, true, false).unwrap().contains("média du projet"));
        dialog.path = Some("C:/rushes/film.mp4".into());
        assert_eq!(dialog.blocker(&editor, true, false), None);
        assert!(dialog.blocker(&editor, false, false).unwrap().contains("GPU"));
    }
}
