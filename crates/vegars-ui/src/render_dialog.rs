//! "Rendre en tant que..." window: choose a file, a preset and an encoder,
//! then render the project to MP4 in the background. What is asked for while a
//! render is in progress waits for its turn (see [`crate::render_queue`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use eframe::wgpu;
use egui::RichText;
use serde::{Deserialize, Serialize};
use vegars_core::ops::precompose::{precompose, Precomposition};
use vegars_core::{EditError, Project};
use vegars_media::encoders::FALLBACK;
use vegars_media::{available_encoders, EncoderFamily, ExportSettings, RateControl, VideoCodec, VideoEncoder};
use vegars_render::{ExportRequest, Outcome, PRESETS};

use crate::audio::audio_sources;
use crate::editor::{describe, Editor};
use crate::render_checks::{missing_files, needs_unread_sound};
use crate::render_parts::{parts, Part, Scope};
use crate::render_queue::{same_file, RenderQueue};
use crate::theme;

/// Index of the preset selected when the window opens: the project's own settings.
const DEFAULT_PRESET: usize = PRESETS.len() - 1;

const PRECOMPOSITION_QUALITY: u8 = 14;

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

/// Settings for a file that goes back in the project: its size and frame rate,
/// and a quality that leaves nothing to lose. H.264 is the lightest to read back.
fn precomposition_settings(choice: &EncodingChoice, project: &Project) -> ExportSettings {
    let chosen = choice.encoder();
    let encoder = if chosen.codec == VideoCodec::H264 { chosen } else { FALLBACK };
    let rate = RateControl::Quality(PRECOMPOSITION_QUALITY);
    ExportSettings { encoder, rate, audio_bitrate: 320_000, ..PRESETS[DEFAULT_PRESET].settings(project) }
}

/// The files of `project` that are not there. What the render needs of them was
/// told to the user: see [`missing_files`].
fn absent_files(project: &Project) -> Vec<PathBuf> {
    project.files().into_iter().filter(|file| !file.is_file()).map(Path::to_owned).collect()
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
    /// The user chose the file: it is no longer suggested from the project.
    chosen: bool,
    /// The user has just agreed to replace the file, if there is one.
    may_replace: bool,
    /// What there is to know before starting the render that was asked for.
    doubts: Vec<String>,
    preset: usize,
    pub encoding: EncodingChoice,
    /// The encoders that work on this machine, once they have been tried.
    encoders: Arc<OnceLock<&'static [VideoEncoder]>>,
    trying_encoders: bool,
    scope: Scope,
    pub queue: RenderQueue,
}

impl Default for RenderDialog {
    fn default() -> Self {
        Self {
            open: false,
            path: None,
            chosen: false,
            may_replace: false,
            doubts: Vec::new(),
            preset: DEFAULT_PRESET,
            encoding: EncodingChoice::default(),
            encoders: Arc::default(),
            trying_encoders: false,
            scope: Scope::default(),
            queue: RenderQueue::default(),
        }
    }
}

impl RenderDialog {
    /// Open the window, suggesting a file named after the project.
    pub fn show_window(&mut self, editor: &Editor) {
        self.open = true;
        self.doubts.clear();
        self.suggest_file(editor);
    }

    /// Another project was opened: its renders have their own file.
    pub fn project_replaced(&mut self, editor: &Editor) {
        (self.chosen, self.may_replace) = (false, false);
        self.doubts.clear();
        self.queue.replace_nothing();
        self.suggest_file(editor);
    }

    fn suggest_file(&mut self, editor: &Editor) {
        if !self.chosen {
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

    /// Run the queue, whether the window is open or not. `gpu` is the device
    /// renders run on.
    pub fn run(&mut self, ctx: &egui::Context, editor: &mut Editor, gpu: Option<(wgpu::Device, wgpu::Queue)>) {
        let waker = ctx.clone();
        if let Some(ended) = self.queue.update(gpu, move || waker.request_repaint()) {
            editor.status = ended.text;
            if let Some(events) = ended.replaces.filter(|_| ended.outcome == Outcome::Finished) {
                editor.precomposed(ended.path, events);
            }
        }
        if self.queue.is_busy() {
            // Keep the progress moving, here and in the status bar.
            ctx.request_repaint_after(std::time::Duration::from_millis(if self.open { 100 } else { 500 }));
        }
    }

    /// Run the queue and draw the window.
    pub fn ui(&mut self, ctx: &egui::Context, editor: &mut Editor, gpu: Option<(wgpu::Device, wgpu::Queue)>) {
        let has_gpu = gpu.is_some();
        self.run(ctx, editor, gpu);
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

    /// Choice of what to render.
    fn scope_choice(&mut self, ui: &mut egui::Ui, editor: &Editor) {
        let regions = editor.project.regions.len();
        let mut chosen = self.scope.now(editor);
        let before = chosen;
        ui.radio_value(&mut chosen, Scope::Project, "Projet entier");
        ui.add_enabled_ui(editor.time_selection.is_some(), |ui| {
            ui.radio_value(&mut chosen, Scope::Loop, "Région de boucle")
                .on_disabled_hover_text("Faites d'abord une sélection temporelle dans la règle");
        });
        ui.add_enabled_ui(regions > 0, |ui| {
            ui.radio_value(&mut chosen, Scope::Regions, format!("Chaque région ({regions})"))
                .on_hover_text("Un fichier par région, nommé d'après elle")
                .on_disabled_hover_text("Créez d'abord des régions : une sélection temporelle, puis R");
        });
        if chosen != before {
            self.scope = chosen;
            self.doubts.clear();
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

    /// What the user should agree to before `parts` are rendered.
    fn find_doubts(&self, editor: &Editor, parts: &[Part]) -> Vec<String> {
        let agreed = |path: &Path| self.may_replace && self.path.as_deref() == Some(path);
        let replaced = parts.iter().map(|part| part.path.as_path()).filter(|path| !agreed(path) && path.exists());
        let names: Vec<_> =
            replaced.map(|path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()).collect();
        let mut doubts = match names.as_slice() {
            [] => Vec::new(),
            [name] => vec![format!("{name} existe déjà et sera remplacé")],
            names => vec![format!("{} fichiers existent déjà et seront remplacés : {}", names.len(), names.join(", "))],
        };
        for missing in parts.iter().flat_map(|part| missing_files(editor, &editor.project, part.range)) {
            if !doubts.contains(&missing) {
                doubts.push(missing);
            }
        }
        doubts
    }

    /// Render the selected events to a file, which will take their place. Asks
    /// where to put it.
    pub fn precompose(&mut self, editor: &mut Editor, has_gpu: bool) {
        let events = match precompose(&editor.project, editor.selection()) {
            Ok(events) => events,
            Err(EditError::NothingToDo(_)) => {
                editor.status = "Précomposer : sélectionnez d'abord des événements".to_owned();
                return;
            }
            Err(error) => {
                editor.status = format!("Précomposer : {}", describe(&error));
                return;
            }
        };
        let folder = editor.project_path.as_ref().and_then(|path| path.parent());
        let mut dialog = rfd::FileDialog::new().add_filter("Vidéo MP4", &["mp4"]);
        if let Some(folder) = folder {
            dialog = dialog.set_directory(folder);
        }
        let name = format!("{} - précomposition.mp4", editor.project.name);
        let Some(path) = dialog.set_title("Précomposer dans un fichier").set_file_name(name).save_file() else {
            return;
        };
        let file = path.with_extension("mp4");
        if file != path && file.exists() {
            // The user was asked about another name.
            editor.status = format!("Précomposer : {} existe déjà, changez de nom", file.display());
            return;
        }
        self.queue_precomposition(editor, events, file, has_gpu);
    }

    fn queue_precomposition(&mut self, editor: &mut Editor, events: Precomposition, path: PathBuf, has_gpu: bool) {
        // What was read from a file of that name would be shown instead.
        let known = editor.library.get(&path).is_some();
        let part = Part { path, range: events.range };
        let blocker = self
            .blocker(editor, has_gpu, &events.project, std::slice::from_ref(&part))
            .or(known.then_some("Ce fichier a déjà servi : changez de nom"));
        if let Some(reason) = blocker {
            editor.status = format!("Précomposer : {reason}");
            return;
        }
        // What is missing would be missing for good.
        if let Some(missing) = missing_files(editor, &events.project, events.range).first() {
            editor.status = format!("Précomposer : {missing}");
            return;
        }
        let request = ExportRequest {
            path: part.path,
            settings: precomposition_settings(&self.encoding, &editor.project),
            range: events.range,
            audio: audio_sources(&events.project, &editor.library),
            missing: absent_files(&events.project),
            project: events.project.clone(),
        };
        editor.status = "Précomposition en cours : les événements seront remplacés à la fin".to_owned();
        self.queue.push(request, Some(events));
    }

    /// Why `parts` of `project` cannot be rendered, if they cannot.
    fn blocker(&self, editor: &Editor, has_gpu: bool, project: &Project, parts: &[Part]) -> Option<&'static str> {
        let is_media = |path: &Path| editor.project.media.iter().any(|media| same_file(&media.path, path));
        if !has_gpu {
            Some("Le rendu a besoin du GPU, qui n'est pas disponible")
        } else if parts.is_empty() {
            Some(if self.path.is_none() { "Choisissez un fichier de sortie" } else { "Le projet est vide" })
        } else if parts.iter().any(|part| self.queue.writes_to(&part.path)) {
            Some("Ce fichier est déjà dans la file : choisissez-en un autre")
        } else if parts.iter().any(|part| is_media(&part.path)) {
            Some("Ce fichier est un média du projet : le rendu l'effacerait")
        } else if editor.library.is_busy() {
            Some("Analyse audio des médias en cours, patientez")
        } else if parts.iter().any(|part| needs_unread_sound(editor, project, part.range)) {
            Some("Un son n'a pas pu être lu jusqu'au bout : rouvrez le projet pour réessayer")
        } else {
            None
        }
    }

    /// Start the render, unless there is something the user was not told yet:
    /// the regions may have changed since they were.
    fn ask(&mut self, editor: &mut Editor, settings: ExportSettings, parts: Vec<Part>) {
        let doubts = self.find_doubts(editor, &parts);
        if doubts.iter().all(|doubt| self.doubts.contains(doubt)) {
            self.start(editor, settings, parts);
        } else {
            self.doubts = doubts;
        }
    }

    /// Add a render of each part to the queue.
    fn start(&mut self, editor: &mut Editor, settings: ExportSettings, parts: Vec<Part>) {
        self.doubts.clear();
        self.may_replace = false;
        editor.status = match parts.len() {
            1 => "Rendu en cours...".to_owned(),
            count => format!("Rendu de {count} fichiers en cours..."),
        };
        let missing = absent_files(&editor.project);
        for Part { path, range } in parts {
            let audio = audio_sources(&editor.project, &editor.library);
            let (project, missing) = (editor.project.clone(), missing.clone());
            self.queue.push(ExportRequest { path, settings, range, audio, project, missing }, None);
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
                        let file = chosen.with_extension("mp4");
                        // The system asked before replacing the name it was given.
                        (self.chosen, self.may_replace) = (true, file == chosen);
                        self.path = Some(file);
                        self.doubts.clear();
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

            ui.label("Étendue");
            ui.horizontal(|ui| self.scope_choice(ui, editor));
            ui.end_row();
        });

        let settings = self.encoding.settings(self.preset, &editor.project);
        let parts = self.path.as_ref().map_or(Vec::new(), |path| parts(editor, self.scope, path));
        let rate = editor.project.settings.frame_rate;
        let length = match parts.as_slice() {
            [] => "rien à rendre".to_owned(),
            [Part { range: (start, end), .. }] => {
                format!("de {} à {}", start.to_timecode(rate), end.to_timecode(rate))
            }
            parts => format!("{} fichiers", parts.len()),
        };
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
        if let [first, .., last] = parts.as_slice() {
            let name = |part: &Part| part.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let all: Vec<String> = parts.iter().map(name).collect();
            let named = format!("De « {} » à « {} »", name(first), name(last));
            ui.label(RichText::new(named).color(theme::TEXT_DIM).small()).on_hover_text(all.join("\n"));
        }
        ui.separator();

        let blocker = self.blocker(editor, has_gpu, &editor.project, &parts);
        if self.doubts.is_empty() {
            ui.horizontal(|ui| {
                let text = if self.queue.is_busy() { "Ajouter à la file" } else { "Rendre" };
                let start = ui.add_enabled(blocker.is_none(), egui::Button::new(RichText::new(text).strong()));
                if let Some(reason) = blocker {
                    ui.label(RichText::new(reason).color(theme::TEXT_DIM).small());
                }
                if start.clicked() {
                    self.ask(editor, settings, parts);
                }
            });
        } else {
            for doubt in &self.doubts {
                ui.colored_label(theme::METER_HIGH, doubt);
            }
            ui.horizontal(|ui| {
                let sure = ui.add_enabled(blocker.is_none(), egui::Button::new("Rendre quand même"));
                if sure.clicked() {
                    self.ask(editor, settings, parts);
                } else if ui.button("Annuler").clicked() {
                    self.doubts.clear();
                }
            });
        }
        if !self.queue.is_empty() {
            ui.separator();
            self.queue.ui(ui);
        }
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::Time;

    use super::*;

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
        let dialog = RenderDialog { path: Some("C:/rushes/x.mp4".into()), ..Default::default() };
        let part = |path: &str| Part { path: path.into(), range: (Time::ZERO, Time::from_secs(5)) };
        let blocker = |has_gpu, parts: &[Part]| dialog.blocker(&editor, has_gpu, &editor.project, parts);
        // Any of them is enough.
        let (free, taken) = (part("C:/rushes/film.mp4"), part("c:\\rushes\\prise.mp4"));
        assert!(blocker(true, &[free.clone(), taken]).unwrap().contains("média du projet"));
        assert_eq!(blocker(true, std::slice::from_ref(&free)), None);
        assert!(blocker(true, &[]).unwrap().contains("vide"));
        assert!(blocker(false, &[free]).unwrap().contains("GPU"));
        let nowhere = RenderDialog::default();
        assert!(nowhere.blocker(&editor, true, &editor.project, &[]).unwrap().contains("Choisissez"));
    }

    #[test]
    fn a_file_is_replaced_only_once_the_user_agreed() {
        let path = std::env::temp_dir().join(format!("vegars-agreed-{}.mp4", std::process::id()));
        let editor = Editor::default();
        let range = (Time::ZERO, Time::from_secs(1));
        let other = Part { path: path.with_extension("autre.mp4"), range };
        let parts = [Part { path: path.clone(), range }, other.clone()];
        let mut dialog = RenderDialog { path: Some(path.clone()), chosen: true, ..Default::default() };
        assert!(dialog.find_doubts(&editor, &parts).is_empty());
        std::fs::write(&path, "a render").unwrap();
        assert!(dialog.find_doubts(&editor, &parts)[0].contains("existe déjà"));
        dialog.may_replace = true;
        assert!(dialog.find_doubts(&editor, &parts).is_empty());
        // Which was only for the file they chose.
        std::fs::write(&other.path, "a render").unwrap();
        assert!(dialog.find_doubts(&editor, &parts)[0].contains("autre.mp4 existe déjà"));
        dialog.may_replace = false;
        assert!(dialog.find_doubts(&editor, &parts)[0].starts_with("2 fichiers existent déjà"));
        for path in [&path, &other.path] {
            std::fs::remove_file(path).unwrap();
        }

        // Another project does not write over the renders of this one.
        dialog.project_replaced(&editor);
        assert!(!dialog.may_replace && dialog.path != Some(path));
    }

    /// The whole way, on a real render: a clip in two parts and its sound become
    /// one file at the same place.
    #[test]
    fn events_are_replaced_with_their_render() {
        let Some(gpu) = vegars_render::headless_device() else { return };
        let dir = std::env::temp_dir().join(format!("vegars-precompose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut editor = Editor::default();
        (editor.project.settings.width, editor.project.settings.height) = (320, 180);
        editor.generate_test_clips();
        editor.set_selection(editor.project.tracks[0].events[..2].iter().map(|event| event.id).collect());
        let before = editor.project.clone();
        let mut dialog = RenderDialog::default();
        let mut run = |editor: &mut Editor, name: &str, change: bool| {
            let events = precompose(&editor.project, editor.selection()).unwrap();
            dialog.queue_precomposition(editor, events, dir.join(name), true);
            assert!(dialog.queue.is_busy(), "{}", editor.status);
            if change {
                editor.split(std::time::Instant::now());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while dialog.queue.is_busy() || editor.precompositions.are_waiting() || editor.library.is_busy() {
                assert!(std::time::Instant::now() < deadline, "{}", editor.status);
                if let Some(ended) = dialog.queue.update(Some(gpu.clone()), || {}) {
                    assert_eq!(ended.outcome, Outcome::Finished, "{}", ended.text);
                    editor.precomposed(ended.path, ended.replaces.unwrap());
                }
                editor.poll_media();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        run(&mut editor, "ouverture.mp4", false);
        // Two clips with their sounds: four events made way for two.
        assert_eq!(editor.project.all_events().count(), before.all_events().count() - 2, "{}", editor.status);
        let picture = editor.project.tracks[0].events[0].clone();
        assert_eq!((picture.start, picture.length), (Time::ZERO, Time::from_secs(10)));
        assert_eq!(picture.name, "ouverture");
        assert_eq!(editor.selection().len(), 2);
        let info = editor.project.media(picture.media.unwrap()).unwrap();
        assert!((info.duration.as_secs_f64() - 10.0).abs() < 0.1 && info.audio.len() == 1);
        editor.undo();
        assert_eq!(editor.project, before);

        // Cut meanwhile: the file no longer shows what is on the timeline.
        editor.set_selection(before.tracks[0].events[..1].iter().map(|event| event.id).collect());
        editor.cursor = Time::from_secs(3);
        run(&mut editor, "autre.mp4", true);
        assert!(editor.status.contains("ont changé"), "{}", editor.status);
        assert!(editor.project.media.is_empty() && dir.join("autre.mp4").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Versions of a film have the same events: those of the one opened while a
    /// precomposition of another is rendered, or read, stay.
    #[test]
    fn a_precomposition_stays_in_its_project() {
        let Some(gpu) = vegars_render::headless_device() else { return };
        let dir = std::env::temp_dir().join(format!("vegars-precompose-versions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut editor, ctx) = (Editor::default(), egui::Context::default());
        (editor.project.settings.width, editor.project.settings.height) = (320, 180);
        editor.generate_test_clips();
        let film = dir.join("film-v2.vrs");
        assert!(editor.save_project(film.clone()));
        let mut dialog = RenderDialog::default();
        for (name, once_rendered) in [("pendant.mp4", false), ("apres.mp4", true)] {
            editor.set_selection(editor.project.tracks[0].events[..1].iter().map(|event| event.id).collect());
            let events = precompose(&editor.project, editor.selection()).unwrap();
            dialog.queue_precomposition(&mut editor, events, dir.join(name), true);
            assert!(dialog.queue.is_busy(), "{}", editor.status);
            let mut opened = false;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while dialog.queue.is_busy() || editor.library.is_busy() || !opened {
                assert!(std::time::Instant::now() < deadline, "{}", editor.status);
                dialog.run(&ctx, &mut editor, Some(gpu.clone()));
                if !opened && (!once_rendered || editor.precompositions.are_waiting()) {
                    // As the application does.
                    opened = editor.open_project(&film, std::time::Instant::now());
                    dialog.project_replaced(&editor);
                }
                editor.poll_media();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            editor.poll_media();
            assert!(dir.join(name).exists() && !editor.is_dirty(), "{name}: {}", editor.status);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_was_not_listed_is_not_replaced() {
        let dir = std::env::temp_dir().join(format!("vegars-listed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "a render").unwrap();
            Part { path, range: (Time::ZERO, Time::from_secs(1)) }
        };
        let (first, second) = (part("film - 01.mp4"), part("film - 02.mp4"));
        let mut editor = Editor::default();
        let mut dialog = RenderDialog { path: Some(dir.join("film.mp4")), ..Default::default() };
        let settings = dialog.encoding.settings(dialog.preset, &editor.project);
        dialog.ask(&mut editor, settings, vec![first.clone()]);
        assert!(dialog.doubts.len() == 1 && !dialog.queue.is_busy());
        // A region was added before the user agreed.
        dialog.ask(&mut editor, settings, vec![first.clone(), second.clone()]);
        assert!(dialog.doubts[0].contains("film - 02.mp4") && !dialog.queue.is_busy());
        dialog.ask(&mut editor, settings, vec![first, second]);
        assert!(dialog.doubts.is_empty() && dialog.queue.is_busy());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On real renders: a file for each region, each as long as it.
    #[test]
    fn three_regions_give_three_files() {
        let Some(gpu) = vegars_render::headless_device() else { return };
        let dir = std::env::temp_dir().join(format!("vegars-regions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut editor = Editor::default();
        (editor.project.settings.width, editor.project.settings.height) = (320, 180);
        editor.generate_test_clips();
        for (start, end, label) in [(0, 1, "Départ"), (4, 6, "Route"), (8, 11, "")] {
            let [start, end] = [start, end].map(Time::from_secs);
            vegars_core::ops::add_region(&mut editor.project, start, end, label).unwrap();
        }
        // A LUT that is already gone, as the user was told, does not stop them.
        let (lut, shown) = (editor.project.add_lut("Z:/perdue.cube".into()), editor.project.tracks[0].events[0].id);
        editor.project.event_mut(shown).unwrap().fx.lut = Some(vegars_core::LutUse { id: lut, amount: 1.0 });
        let mut dialog = RenderDialog { path: Some(dir.join("film.mp4")), scope: Scope::Regions, ..Default::default() };
        let parts = parts(&editor, dialog.scope, dialog.path.as_deref().unwrap());
        assert_eq!(dialog.blocker(&editor, true, &editor.project, &parts), None);
        let settings = dialog.encoding.settings(dialog.preset, &editor.project);
        dialog.start(&mut editor, settings, parts);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while dialog.queue.is_busy() {
            assert!(std::time::Instant::now() < deadline);
            if let Some(ended) = dialog.queue.update(Some(gpu.clone()), || {}) {
                assert_eq!(ended.outcome, Outcome::Finished, "{}", ended.text);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let lengths = ["film - 01 Départ.mp4", "film - 02 Route.mp4", "film - 03.mp4"]
            .map(|name| vegars_media::probe(&dir.join(name)).unwrap().duration.as_secs_f64().round());
        assert_eq!(lengths, [1.0, 2.0, 3.0]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
