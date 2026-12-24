//! The application: menu bar, toolbar, docked workspace and status bar.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align, RichText, Ui};
use egui_dock::DockState;
use vegars_core::persist::PROJECT_EXTENSION;
use vegars_core::{RippleScope, TrackKind};
use vegars_media::engine::output_devices;
use vegars_media::{media_cache, MediaCache, MediaLibrary, OutputDevice, ProxyLibrary, ProxySize};

use crate::attributes_dialog::AttributesDialog;
use crate::audio_output::OutputClock;
use crate::autosave::{backup_of, Autosave, AUTOSAVE_INTERVAL, BACKUP_SUFFIX};
use crate::cleanup::CleanupDialog;
use crate::collect::Collector;
use crate::config::{self, ConfigStore, UserConfig, LAYOUT_SLOTS};
use crate::dock::{self, Panels, Tab};
use crate::editor::{Editor, Leave};
use crate::import::{MediaDrag, Part};
use crate::imports::{is_project, renamed};
use crate::logs;
use crate::panels::explorer::ExplorerState;
use crate::preview_gpu::PreviewRenderer;
use crate::project_dialog::{self, ProjectDialog};
use crate::proxies::size_name;
use crate::recovery::{self, Choice, InstanceLock, RecoveryDialog};
use crate::relink;
use crate::render_dialog::RenderDialog;
use crate::render_queue::same_file;
use crate::shortcut_keys::Keymap;
use crate::shortcuts::{self, Action, FileAction};
use crate::shortcuts_dialog::ShortcutsDialog;
use crate::silences::SilencesDialog;
use crate::theme;

/// Longest time between two frames: what is done now and then, such as backing
/// up the project, is done while drawing.
const HEARTBEAT: Duration = Duration::from_secs(5);

/// Answer to the "unsaved changes" question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseChoice {
    Save,
    Discard,
    Cancel,
}

pub struct VegarsApp {
    /// The title of the window.
    title: String,
    editor: Editor,
    dock: DockState<Tab>,
    panels: Panels,
    cleanup: CleanupDialog,
    render: RenderDialog,
    silences: SilencesDialog,
    attributes: AttributesDialog,
    shortcuts: ShortcutsDialog,
    /// User preferences, mirrored to `config.json`.
    config: UserConfig,
    config_store: ConfigStore,
    /// Periodic `.vrs.bak` backup of unsaved work.
    autosave: Autosave,
    /// Where the user is going, while the "unsaved changes" question is on screen.
    leaving: Option<Leave>,
    /// The user decided: the window may close without asking again.
    allow_close: bool,
    /// The "Propriétés du projet" window.
    properties: ProjectDialog,
    /// Copying the project and its files, once asked to.
    collector: Collector,
    collecting: bool,
    /// The question about the backups left by a crash.
    recovery: RecoveryDialog,
    /// Files VegaRS was started with, until the work left by a crash is dealt with.
    to_open: Vec<PathBuf>,
    /// The audio outputs, listed when their menu opens.
    outputs: Option<Vec<OutputDevice>>,
    /// Tells other VegaRS windows that this one is running. A window that starts
    /// without it must not take it later: the next one to start would no longer
    /// offer the work of a window that crashed.
    _instance: Option<InstanceLock>,
}

impl VegarsApp {
    /// The window, to be shown with `to_open` in it.
    pub fn new(creation: &eframe::CreationContext<'_>, to_open: Vec<PathBuf>) -> Self {
        theme::apply(&creation.egui_ctx);
        let mut editor = Editor::default();
        if let Some(dir) = config::cache_dir() {
            let cache = Arc::new(MediaCache::new(dir, media_cache::DEFAULT_BUDGET));
            editor.library = Arc::new(MediaLibrary::with_cache(Arc::clone(&cache)));
            editor.proxies = Some(ProxyLibrary::new(cache, ProxySize::default()));
        }
        let ctx = creation.egui_ctx.clone();
        editor.library.set_waker(move || ctx.request_repaint());
        let ctx = creation.egui_ctx.clone();
        editor.thumbnails.set_waker(move || ctx.request_repaint());
        match &creation.wgpu_render_state {
            Some(state) => tracing::info!(adapter = ?state.adapter.get_info(), "graphics"),
            None => tracing::error!("no graphics device: no preview and no render"),
        }
        let preview = creation.wgpu_render_state.as_ref().map(PreviewRenderer::new);
        let panels = Panels { preview, ..Default::default() };
        if let Some(preview) = &panels.preview {
            let ctx = creation.egui_ctx.clone();
            preview.set_waker(move || ctx.request_repaint());
        }
        let (config_store, config) = ConfigStore::open(config::config_path(), Instant::now());
        // The audio engine is the master clock. Without an output device,
        // playback falls back to a silent monotonic clock.
        editor.set_clock(Box::new(OutputClock::new(Instant::now(), config.audio_output.clone())));
        let mut panels = panels;
        panels.explorer = ExplorerState::starting_in(config.default_dir.clone());
        panels.explorer.view = config.explorer_view;
        panels.media.view = config.media_view;
        let mut render = RenderDialog::default();
        if let Some(preset) = &config.export_preset {
            render.select_preset(preset);
        }
        render.encoding = config.export_encoding.clone();
        if let Some(proxies) = &editor.proxies {
            let ctx = creation.egui_ctx.clone();
            proxies.set_waker(move || ctx.request_repaint());
            proxies.set_size(config.proxy_size);
            editor.use_proxies = config.use_proxies;
        }
        editor.adapt_to_first_video = !config.keep_project_settings;
        editor.keymap = Keymap::from_saved(&config.shortcuts);
        editor.snapshots.settings = config.snapshots.clone();
        let config_dir = config::config_dir();
        let instance = recovery::lock_instance(config_dir.as_deref());
        let mut recovery = RecoveryDialog::default();
        if instance.is_some() {
            // The backup of the last project is offered when that one is opened
            // again: another may be wanted now.
            let given = to_open.iter().any(|file| is_project(file) && file.is_file());
            let last = config.last_project.as_deref().filter(|_| !given);
            recovery.ask(recovery::left_behind(last, config_dir.as_deref()));
        }
        // Restore the panels as they were left, if that layout is still valid.
        let layout = config.layout.as_deref().and_then(dock::layout_from_text);
        Self {
            title: String::new(),
            editor,
            dock: layout.unwrap_or_else(dock::default_layout),
            panels,
            render,
            cleanup: CleanupDialog::default(),
            silences: SilencesDialog::default(),
            attributes: AttributesDialog::default(),
            shortcuts: ShortcutsDialog::default(),
            config,
            config_store,
            autosave: Autosave::new(AUTOSAVE_INTERVAL, Instant::now()),
            leaving: None,
            allow_close: false,
            properties: ProjectDialog::default(),
            recovery,
            to_open,
            collector: Collector::default(),
            collecting: false,
            outputs: None,
            _instance: instance,
        }
    }

    /// Bring the configuration up to date with the state of the interface.
    fn collect_config(&mut self) {
        self.config.explorer_view = self.panels.explorer.view;
        self.config.default_dir = self.panels.explorer.default_dir.clone();
        self.config.media_view = self.panels.media.view;
        self.config.layout = dock::layout_to_text(&self.dock);
        self.config.export_preset = Some(self.render.preset_name().to_owned());
        self.config.export_encoding = self.render.encoding.clone();
        if let Some(proxies) = &self.editor.proxies {
            (self.config.use_proxies, self.config.proxy_size) = (self.editor.use_proxies, proxies.size());
        }
        self.config.keep_project_settings = !self.editor.adapt_to_first_video;
        self.config.shortcuts = self.editor.keymap.to_saved();
        self.config.snapshots = self.editor.snapshots.settings.clone();
        if !self.recovery.is_open() {
            self.config.last_project = self.editor.project_path.clone();
        }
    }

    /// Write the configuration when it changed; checked every few seconds.
    fn sync_config(&mut self, now: Instant, force: bool) {
        if force || self.config_store.is_due(now) {
            self.collect_config();
            self.config_store.save_if_changed(&self.config, now);
        }
    }

    /// Back the project up when it is time.
    fn protect(&mut self, now: Instant) {
        if self.autosave.tick(&self.editor, config::config_dir().as_deref(), now).is_some() {
            self.lead_to_backup(now);
        }
    }

    /// Have the preferences name the project just backed up, for the next start to
    /// find it: another window may have put its own there.
    fn lead_to_backup(&mut self, now: Instant) {
        self.config_store.forget_project();
        self.sync_config(now, true);
    }

    /// Whether a render or a copy of the project is running, or about to.
    fn is_working(&self) -> bool {
        self.render.queue.is_busy() || self.editor.precompositions.are_waiting() || self.collector.is_busy()
    }

    /// Whether quitting now would lose changes, a render or a copy.
    fn has_something_to_lose(&self) -> bool {
        self.editor.is_dirty() || self.is_working()
    }

    /// Leave the project when asked to. With unsaved changes, or work that
    /// quitting would stop, ask what to do first.
    fn guard_leave(&mut self, ctx: &egui::Context, now: Instant) {
        let dirty = self.editor.is_dirty();
        let working = self.is_working();
        if ctx.input(|input| input.viewport().close_requested()) && !self.allow_close && (dirty || working) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.leaving = Some(Leave::Quit);
        }
        match self.editor.leave_request.take() {
            Some(request) if dirty => self.leaving = Some(request),
            Some(request) => self.leave(request, ctx, now),
            None => {}
        }
        let Some(leaving) = self.leaving.clone() else { return };
        let stops_work = working && leaving == Leave::Quit;
        if !dirty {
            // Only the work is in the way, unless it ended meanwhile.
            let quit = if stops_work { ask_to_stop_work(ctx) } else { Some(true) };
            if let Some(quit) = quit {
                self.leaving = None;
                if quit {
                    self.leave(leaving, ctx, now);
                }
            }
            return;
        }
        let mut choice = None;
        egui::Window::new("Modifications non enregistrées")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "Le projet « {} » contient des modifications non enregistrées.",
                    self.editor.project.name
                ));
                ui.label(match leaving {
                    Leave::Quit => "Voulez-vous les enregistrer avant de quitter ?",
                    Leave::New | Leave::Open(_) => "Voulez-vous les enregistrer avant de changer de projet ?",
                });
                if stops_work {
                    let text = "Un rendu ou une copie du projet est en cours : quitter l'annulera.";
                    ui.colored_label(theme::METER_MID, text);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    for (label, answer) in [
                        ("Enregistrer", CloseChoice::Save),
                        ("Ne pas enregistrer", CloseChoice::Discard),
                        ("Annuler", CloseChoice::Cancel),
                    ] {
                        if ui.button(label).clicked() {
                            choice = Some(answer);
                        }
                    }
                });
            });
        match choice {
            Some(CloseChoice::Save) => {
                let is_backup =
                    |project: &PathBuf| matches!(&leaving, Leave::Open(file) if same_file(file, &backup_of(project)));
                match self.editor.project_path.clone().filter(is_backup) {
                    // The usual command would delete the backup that is about to be opened.
                    Some(project) => {
                        self.editor.save_project(project);
                    }
                    None => self.file_action(FileAction::Save),
                }
                // Still dirty if the save dialog was cancelled or the save failed: stay open.
                if !self.editor.is_dirty() {
                    self.leaving = None;
                    self.leave(leaving, ctx, now);
                }
            }
            Some(CloseChoice::Discard) => {
                self.leaving = None;
                self.leave(leaving, ctx, now);
            }
            Some(CloseChoice::Cancel) => self.leaving = None,
            None => {}
        }
    }

    /// Another project is open: have the windows forget the one before.
    fn project_replaced(&mut self) {
        self.render.project_replaced(&self.editor);
        self.properties = ProjectDialog::default();
    }

    /// Leave the project: its changes are saved, or the user gave them up.
    fn leave(&mut self, to: Leave, ctx: &egui::Context, now: Instant) {
        match to {
            Leave::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Leave::New => {
                self.autosave.discard();
                self.editor.new_project(now);
                self.project_replaced();
            }
            Leave::Open(path) => {
                let backup = recovery::protected_project(&path, config::config_dir().as_deref());
                let opened = match backup {
                    Some(project) => self.editor.restore_backup(&path, project, now),
                    None => self.editor.open_project(&path, now),
                };
                // A project that cannot be opened leaves the current one in place.
                if opened {
                    self.autosave.discard();
                    self.project_replaced();
                    self.recovery.ask(recovery::newer_backup(&path));
                }
            }
        }
    }

    /// Ask about the backups left by a crash, and act on the answer.
    fn recover(&mut self, ctx: &egui::Context, now: Instant) {
        let Some((backup, choice)) = self.recovery.ui(ctx) else { return };
        // What waited for the answer goes on.
        ctx.request_repaint();
        match choice {
            Choice::Restore => {
                if self.editor.restore_backup(&backup.file, backup.project, now) {
                    self.autosave.adopt(backup.file);
                    self.project_replaced();
                }
            }
            Choice::Ignore => {}
            Choice::Delete => {
                self.editor.status = match std::fs::remove_file(&backup.file) {
                    Ok(()) => "Sauvegarde automatique supprimée".to_owned(),
                    Err(error) => format!("Suppression impossible : {error}"),
                };
            }
        }
    }

    /// Run a file command, asking for a file when one is needed.
    fn file_action(&mut self, action: FileAction) {
        let dialog = || rfd::FileDialog::new().add_filter("Projet VegaRS", &[PROJECT_EXTENSION]);
        // Backups are ordinary project files: they open like any other.
        let with_backups = || dialog().add_filter("Sauvegarde automatique VegaRS", &[BACKUP_SUFFIX]);
        match action {
            FileAction::Render => self.render.show_window(&self.editor),
            FileAction::Open => {
                if let Some(path) = with_backups().set_title("Ouvrir un projet").pick_file() {
                    self.editor.leave_request = Some(Leave::Open(path));
                }
            }
            FileAction::ImportMedia => self.editor.ask_media_to_import(),
            FileAction::Collect => self.collecting = true,
            FileAction::ImportSubtitles => self.editor.ask_subtitles_to_import(),
            FileAction::ExportSubtitles => self.editor.ask_where_to_export_subtitles(),
            FileAction::Save | FileAction::SaveAs => {
                let is_ours =
                    |path: &PathBuf| path.extension().is_some_and(|name| name.eq_ignore_ascii_case(PROJECT_EXTENSION));
                let known = self.editor.project_path.clone().filter(|path| action == FileAction::Save && is_ours(path));
                let chosen = known.or_else(|| {
                    let suggested = format!("{}.{PROJECT_EXTENSION}", self.editor.project.name);
                    dialog().set_title("Enregistrer le projet").set_file_name(suggested).save_file()
                });
                if let Some(path) = chosen {
                    match renamed(&path, PROJECT_EXTENSION) {
                        Ok(path) if self.editor.save_project(path.clone()) => self.autosave.saved(&path),
                        Ok(_) => {}
                        Err(refusal) => self.editor.status = refusal,
                    }
                }
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui, now: Instant) {
        let mut file_action = None;
        self.menus(ui, now, &mut file_action);
        if let Some(action) = file_action {
            self.file_action(action);
        }
    }

    fn menus(&mut self, ui: &mut Ui, now: Instant, file_action: &mut Option<FileAction>) {
        let editor = &mut self.editor;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("Fichier", |ui| {
                if ui.button("Nouveau projet").clicked() {
                    editor.leave_request = Some(Leave::New);
                    ui.close();
                }
                for (label, action) in [
                    ("Ouvrir...", FileAction::Open),
                    ("Enregistrer", FileAction::Save),
                    ("Enregistrer sous...", FileAction::SaveAs),
                ] {
                    let shortcut = editor.keymap.text(Action::File(action));
                    if ui.add(egui::Button::new(label).shortcut_text(shortcut)).clicked() {
                        *file_action = Some(action);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.add(egui::Button::new("Propriétés...").shortcut_text("Alt+Entrée")).clicked() {
                    self.properties.show_window(editor);
                    ui.close();
                }
                let hint = "Retirer du projet les médias inutilisés et les pistes vides";
                if ui.button("Nettoyer le projet...").on_hover_text(hint).clicked() {
                    self.cleanup.show_window();
                    ui.close();
                }
                ui.separator();
                let export_hint = "Les titres de la même piste que la sélection, ou tous sans sélection";
                let collect_hint =
                    "Copier le projet et tous ses fichiers dans un dossier, pour l'archiver ou l'emporter";
                for (label, action, hint) in [
                    ("Importer des médias...", FileAction::ImportMedia, "Un ou plusieurs fichiers"),
                    ("Rassembler le projet et ses médias...", FileAction::Collect, collect_hint),
                    (
                        "Importer des sous-titres...",
                        FileAction::ImportSubtitles,
                        "Fichier .srt : un titre par sous-titre",
                    ),
                    ("Exporter les sous-titres...", FileAction::ExportSubtitles, export_hint),
                ] {
                    let shortcut = editor.keymap.text(Action::File(action));
                    if ui.add(egui::Button::new(label).shortcut_text(shortcut)).on_hover_text(hint).clicked() {
                        *file_action = Some(action);
                        ui.close();
                    }
                }
                ui.separator();
                let shortcut = editor.keymap.text(Action::File(FileAction::Render));
                if ui.add(egui::Button::new("Rendre en tant que...").shortcut_text(shortcut)).clicked() {
                    *file_action = Some(FileAction::Render);
                    ui.close();
                }
                ui.separator();
                if ui.button("Quitter").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

            ui.menu_button("Édition", |ui| {
                let undo = editor.undo_label().map_or("Annuler".to_owned(), |label| format!("Annuler : {label}"));
                let redo = editor.redo_label().map_or("Rétablir".to_owned(), |label| format!("Rétablir : {label}"));
                let mut action = None;
                let keymap = editor.keymap.clone();
                let mut item = |ui: &mut Ui, text: &str, picked: Action| {
                    let shortcut = keymap.text(picked);
                    if ui.add(egui::Button::new(text).shortcut_text(shortcut)).clicked() {
                        action = Some(picked);
                        ui.close();
                    }
                };
                item(ui, &undo, Action::Undo);
                item(ui, &redo, Action::Redo);
                ui.separator();
                item(ui, "Couper", Action::Cut);
                item(ui, "Copier", Action::Copy);
                item(ui, "Coller", Action::Paste);
                item(ui, "Coller les attributs...", Action::PasteAttributes);
                item(ui, "Dupliquer", Action::Duplicate);
                ui.separator();
                item(ui, "Précomposer la sélection...", Action::Precompose);
                ui.separator();
                item(ui, "Découper", Action::Split);
                item(ui, "Rogner le début au curseur", Action::TrimStart);
                item(ui, "Rogner la fin au curseur", Action::TrimEnd);
                item(ui, "Figer l'image au curseur", Action::FreezeFrame);
                item(ui, "Supprimer", Action::Delete);
                item(ui, "Supprimer et refermer", Action::DeleteAndClose);
                item(ui, "Tout sélectionner", Action::SelectAll);
                item(ui, "Sélectionner jusqu'à la fin", Action::SelectToEnd);
                ui.separator();
                item(ui, "Grouper", Action::Group);
                item(ui, "Dégrouper", Action::Ungroup);
                ui.separator();
                let hint = "Couper les pauses d'une piste audio, avec l'image et les sons groupés";
                if ui.button("Supprimer les silences...").on_hover_text(hint).clicked() {
                    self.silences.show_window(editor);
                    ui.close();
                }
                if let Some(action) = action {
                    shortcuts::run(editor, action, now);
                }
            });

            ui.menu_button("Insertion", |ui| {
                if ui.button("Piste vidéo").clicked() {
                    editor.add_track(TrackKind::Video);
                    ui.close();
                }
                if ui.button("Piste audio").clicked() {
                    editor.add_track(TrackKind::Audio);
                    ui.close();
                }
                ui.separator();
                if ui.add(egui::Button::new("Marqueur").shortcut_text(editor.keymap.text(Action::Marker))).clicked() {
                    editor.add_marker(now);
                    ui.close();
                }
                if ui.add(egui::Button::new("Région").shortcut_text(editor.keymap.text(Action::Region))).clicked() {
                    editor.add_region();
                    ui.close();
                }
                let hint = "Les marqueurs, au format de la description d'une vidéo.\nPour un rendu du projet entier.";
                if ui.button("Copier les chapitres YouTube").on_hover_text(hint).clicked() {
                    editor.copy_chapters();
                    ui.close();
                }
                ui.separator();
                for (label, content) in [
                    ("Événement de réglage", vegars_core::EventContent::Adjustment),
                    ("Couleur unie", vegars_core::EventContent::default_solid_color()),
                    ("Texte / titre", vegars_core::EventContent::default_text()),
                ] {
                    if ui.button(label).clicked() {
                        editor.insert_generated(content, None, None);
                        ui.close();
                    }
                }
            });

            ui.menu_button("Options", |ui| {
                if ui.button("Raccourcis clavier...").clicked() {
                    self.shortcuts.show_window();
                    ui.close();
                }
                let mut chosen = self.config.audio_output.clone();
                let menu = ui.menu_button("Sortie audio", |ui| {
                    let outputs = self.outputs.get_or_insert_with(output_devices);
                    ui.radio_value(&mut chosen, None, "Sortie par défaut de Windows");
                    for output in outputs.iter() {
                        ui.radio_value(&mut chosen, Some(output.clone()), &output.name);
                    }
                    if let Some(absent) = self.config.audio_output.as_ref().filter(|output| !outputs.contains(output)) {
                        ui.add_enabled(false, egui::RadioButton::new(true, format!("{} (absente)", absent.name)));
                    }
                });
                if menu.inner.is_none() {
                    self.outputs = None;
                }
                if chosen != self.config.audio_output {
                    editor.choose_output(now, chosen.clone());
                    self.panels.trimmer.editor.choose_output(now, chosen.clone());
                    self.config.audio_output = chosen;
                }
                ui.separator();
                let mut snapping = editor.snapping;
                let text = editor.keymap.hint("Aimantation", Action::ToggleSnapping);
                if ui.add(egui::Checkbox::new(&mut snapping, text)).changed() {
                    editor.toggle_snapping();
                }
                let mut envelopes = editor.show_envelopes;
                let text = editor.keymap.hint("Enveloppes de niveau", Action::ToggleEnvelopes);
                if ui.add(egui::Checkbox::new(&mut envelopes, text)).changed() {
                    editor.toggle_envelopes();
                }
                let mut looping = editor.loop_playback;
                let text = editor.keymap.hint("Lecture en boucle", Action::ToggleLoop);
                if ui.add(egui::Checkbox::new(&mut looping, text)).changed() {
                    editor.toggle_loop();
                }
                let mut ripple = editor.project.auto_ripple;
                let text = editor.keymap.hint("Auto-Ripple", Action::ToggleAutoRipple);
                if ui.add(egui::Checkbox::new(&mut ripple, text)).changed() {
                    editor.toggle_auto_ripple();
                }
                let mut ignored = editor.project.ignore_groups;
                let text = editor.keymap.hint("Ignorer les groupes", Action::ToggleIgnoreGroups);
                if ui.add(egui::Checkbox::new(&mut ignored, text)).changed() {
                    editor.toggle_ignore_groups();
                }
                ui.separator();
                ui.label(RichText::new("Portée de l'Auto-Ripple").color(theme::TEXT_DIM).small());
                let scope = &mut editor.project.ripple_scope;
                ui.radio_value(scope, RippleScope::AffectedTracks, "Pistes affectées");
                ui.radio_value(scope, RippleScope::AllTracks, "Toutes les pistes, marqueurs et régions");
                if let Some(size) = editor.proxies.as_ref().map(ProxyLibrary::size) {
                    ui.separator();
                    let mut used = editor.use_proxies;
                    if ui.checkbox(&mut used, "Aperçu en proxys").changed() {
                        editor.toggle_proxies();
                    }
                    for choice in ProxySize::ALL {
                        let text = format!("Taille des proxys : {}", size_name(choice));
                        if ui.radio(size == choice, text).clicked() {
                            editor.proxies.iter().for_each(|proxies| proxies.set_size(choice));
                        }
                    }
                }
            });

            ui.menu_button("Affichage", |ui| {
                let shortcut = editor.keymap.text(Action::ZoomToFit);
                if ui.add(egui::Button::new("Tout afficher dans la timeline").shortcut_text(shortcut)).clicked() {
                    editor.fit_timeline = true;
                    ui.close();
                }
                ui.separator();
                // Three layouts of the user's own, like the Vegas window layouts.
                for slot in 0..LAYOUT_SLOTS {
                    if ui.button(format!("Enregistrer la disposition {}", slot + 1)).clicked() {
                        self.config.saved_layouts[slot] = dock::layout_to_text(&self.dock);
                        editor.status = format!("Disposition {} enregistrée", slot + 1);
                        ui.close();
                    }
                }
                ui.separator();
                for slot in 0..LAYOUT_SLOTS {
                    let saved = self.config.saved_layouts[slot].as_deref().and_then(dock::layout_from_text);
                    let button = egui::Button::new(format!("Charger la disposition {}", slot + 1));
                    if ui.add_enabled(saved.is_some(), button).clicked() {
                        if let Some(saved) = saved {
                            self.dock = saved;
                        }
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Réinitialiser la disposition").clicked() {
                    self.dock = dock::default_layout();
                    ui.close();
                }
            });

            ui.menu_button("Aide", |ui| {
                let dir = config::log_dir().filter(|dir| dir.is_dir());
                let button = egui::Button::new("Ouvrir le dossier des journaux");
                let hint = "Ce que VegaRS a fait, et ses rapports de plantage. Rien n'est envoyé.";
                if ui.add_enabled(dir.is_some(), button).on_hover_text(hint).clicked() {
                    if let Some(Err(error)) = dir.as_deref().map(logs::open_folder) {
                        editor.status = format!("Impossible d'ouvrir le dossier : {error}");
                    }
                    ui.close();
                }
                ui.separator();
                ui.label(RichText::new(format!("VegaRS {}", logs::version())).color(theme::TEXT_DIM));
            });
        });
    }

    /// Open in the Trimmer what was asked for, and bring its tab to the front.
    fn update_trimmer(&mut self, now: Instant) {
        let trimmer = &mut self.panels.trimmer;
        trimmer.update(&mut self.editor, now);
        if !trimmer.take_focus() {
            return;
        }
        if let Some(tab) = self.dock.find_tab(&Tab::Trimmer) {
            // The tab was just found: it exists.
            self.dock.set_active_tab(tab).ok();
        }
        // It plays through a sound output of its own, opened when first needed.
        if !std::mem::replace(&mut trimmer.has_output, true) {
            trimmer.editor.set_clock(Box::new(OutputClock::new(now, self.config.audio_output.clone())));
        }
    }

    /// Files dropped on the window from the system.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        self.editor.open_files(dropped.iter().map(|file| file.path().to_owned()).collect());
    }

    /// Name of the media file being dragged, next to the pointer.
    fn paint_drag_ghost(ctx: &egui::Context) {
        let whole = egui::DragAndDrop::payload::<MediaDrag>(ctx).map(|drag| drag.0.clone());
        let Some(path) = whole.or_else(|| egui::DragAndDrop::payload::<Part>(ctx).map(|part| part.path.clone())) else {
            return;
        };
        let Some(pos) = ctx.input(|input| input.pointer.latest_pos()) else { return };
        let name = path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("media_drag_ghost"));
        let painter = ctx.layer_painter(layer);
        let galley = painter.layout_no_wrap(name, egui::FontId::proportional(12.0), egui::Color32::WHITE);
        let rect = egui::Rect::from_min_size(pos + egui::vec2(14.0, 10.0), galley.size()).expand(4.0);
        painter.rect_filled(rect, 3.0, theme::ACCENT.gamma_multiply(0.9));
        painter.galley(rect.min + egui::vec2(4.0, 4.0), galley, egui::Color32::WHITE);
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let editor = &mut self.editor;
        ui.horizontal(|ui| {
            let hint = editor.keymap.hint("Aimantation magnétique", Action::ToggleSnapping);
            if ui.selectable_label(editor.snapping, "Aimantation").on_hover_text(hint).clicked() {
                editor.toggle_snapping();
            }
            let hint =
                editor.keymap.hint("Les événements suivants suivent les modifications", Action::ToggleAutoRipple);
            if ui.selectable_label(editor.project.auto_ripple, "Auto-Ripple").on_hover_text(hint).clicked() {
                editor.toggle_auto_ripple();
            }
            let hint = "Modifier l'image et les sons d'un clip séparément, sans les dégrouper";
            let hint = editor.keymap.hint(hint, Action::ToggleIgnoreGroups);
            if ui.selectable_label(editor.project.ignore_groups, "Ignorer les groupes").on_hover_text(hint).clicked() {
                editor.toggle_ignore_groups();
            }
            ui.separator();
            let reminders = [
                ("découper", Action::Split),
                ("grouper", Action::Group),
                ("marqueur", Action::Marker),
                ("région", Action::Region),
                ("lecture", Action::PlayReturn),
                ("lecture sur place", Action::PlayStay),
            ];
            let reminders = reminders.map(|(name, action)| (editor.keymap.text(action), name));
            let shown = reminders.iter().filter(|(keys, _)| !keys.is_empty());
            let text = shown.map(|(keys, name)| format!("{keys} {name}")).collect::<Vec<_>>().join(" · ");
            ui.label(RichText::new(text).color(theme::TEXT_DIM).small());
        });
    }

    fn status_bar(&self, ui: &mut Ui, now: Instant) {
        let editor = &self.editor;
        ui.horizontal(|ui| {
            ui.label(RichText::new(&editor.status).small());
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let rate = editor.project.settings.frame_rate;
                ui.label(RichText::new(editor.playhead(now).to_timecode(rate)).monospace().small());
                ui.separator();
                let selected = editor.selection().len();
                ui.label(RichText::new(format!("{selected} sélectionné(s)")).color(theme::TEXT_DIM).small());
                ui.separator();
                let zoom = editor.view.pixels_per_second;
                ui.label(RichText::new(format!("{zoom:.0} px/s")).color(theme::TEXT_DIM).small());
                if let Some(problem) = self.autosave.problem() {
                    ui.separator();
                    ui.label(RichText::new("Sauvegarde automatique impossible").color(theme::METER_HIGH).small())
                        .on_hover_text(format!("{problem}\nEnregistrez le projet, sur un autre disque au besoin."));
                }
                if let Some(progress) = self.render.queue.summary() {
                    ui.separator();
                    ui.label(RichText::new(progress).color(theme::ACCENT).small());
                }
            });
        });
    }
}

/// Ask whether to quit although it stops the renders, or the copy of the
/// project. `None` until the answer.
fn ask_to_stop_work(ctx: &egui::Context) -> Option<bool> {
    let mut answer = None;
    egui::Window::new("Travail en cours")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label("Un rendu ou une copie du projet est en cours : quitter maintenant l'annulera.");
            ui.label("Sans réponse, VegaRS se fermera quand tout sera terminé.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Continuer").clicked() {
                    answer = Some(false);
                }
                if ui.button("Quitter quand même").clicked() {
                    answer = Some(true);
                }
            });
        });
    answer
}

/// Time between two looks at what plays while the window is hidden.
const HIDDEN_PLAYBACK: Duration = Duration::from_millis(100);

impl eframe::App for VegarsApp {
    /// All that goes on while the window is minimised, when nothing is drawn.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|input| input.viewport().visible()) != Some(false) {
            // See `ui`, which comes next.
            return;
        }
        let now = Instant::now();
        self.editor.poll_media();
        self.editor.sync_proxies();
        self.editor.tick(now);
        let gpu = self.panels.preview.as_ref().map(PreviewRenderer::gpu);
        self.render.run(ctx, &mut self.editor, gpu);
        if ctx.input(|input| input.viewport().close_requested()) && !self.allow_close && self.has_something_to_lose() {
            // The question needs a window to be asked in.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.leaving = Some(Leave::Quit);
        }
        if self.leaving == Some(Leave::Quit) && !self.has_something_to_lose() {
            // What the question was about has ended.
            self.leaving = None;
            self.leave(Leave::Quit, ctx, now);
        }
        self.protect(now);
        ctx.request_repaint_after(if self.editor.is_playing() { HIDDEN_PLAYBACK } else { HEARTBEAT });
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let ctx = ui.ctx().clone();
        if ctx.input(|input| input.events.contains(&egui::Event::WindowFocused(true))) {
            // Back from another application, which may have written a file again.
            self.editor.library.refresh();
            self.editor.relinks.retry_failed = true;
        }
        self.editor.poll_media();
        self.editor.sync_proxies();
        self.editor.tick(now);
        self.update_trimmer(now);
        // Not behind a question about the project: Delete would edit what it is about.
        if !self.recovery.is_open() && self.leaving.is_none() {
            if !self.editor.choosing_shortcut && project_dialog::shortcut_pressed(&ctx) {
                self.properties.show_window(&self.editor);
            }
            for action in shortcuts::handle(&ctx, &mut self.editor, &mut self.panels.trimmer, now) {
                self.file_action(action);
            }
            self.handle_dropped_files(&ctx);
            if !self.to_open.is_empty() {
                self.editor.open_files(std::mem::take(&mut self.to_open));
            }
        }

        egui::Panel::top("menu_bar").show(ui, |ui| self.menu_bar(ui, now));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status_bar").show(ui, |ui| self.status_bar(ui, now));
        let status = self.editor.status.clone();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::TIMELINE_BG))
            .show(ui, |ui| dock::show(ui, &mut self.dock, &mut self.editor, &mut self.panels, now));
        self.panels.scopes.update(self.panels.preview.as_mut());

        // Only when it changes: each command to the window draws one more frame.
        let title = format!("VegaRS — {}", self.editor.project.name);
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        self.properties.ui(&ctx, &mut self.editor);
        relink::show(&ctx, &mut self.editor);
        if std::mem::take(&mut self.editor.relinks.retry_failed) {
            if let Some(preview) = &mut self.panels.preview {
                preview.retry_failed();
            }
        }
        self.recover(&ctx, now);
        self.guard_leave(&ctx, now);
        crate::snapshot::update(&ctx, &mut self.editor, now, self.panels.preview.as_ref());
        let gpu = self.panels.preview.as_ref().map(PreviewRenderer::gpu);
        if std::mem::take(&mut self.editor.precompositions.requested) {
            self.render.precompose(&mut self.editor, gpu.is_some());
        }
        self.render.ui(&ctx, &mut self.editor, gpu);
        if std::mem::take(&mut self.collecting) {
            self.collector.ask(&ctx, &mut self.editor);
        }
        self.collector.ui(&ctx, &mut self.editor);
        self.cleanup.ui(&ctx, &mut self.editor);
        self.silences.ui(&ctx, &mut self.editor);
        self.attributes.ui(&ctx, &mut self.editor);
        self.shortcuts.ui(&ctx, &mut self.editor);
        let focused = std::mem::take(&mut self.editor.focus_fx);
        if focused {
            if let Some(tab) = self.dock.find_tab(&Tab::VideoFx) {
                // The tab was just found: it exists.
                self.dock.set_active_tab(tab).ok();
            }
        }
        Self::paint_drag_ghost(&ctx);
        if let Some(text) = self.editor.system_clipboard.take() {
            ctx.copy_text(text);
        }
        self.sync_config(now, false);
        self.protect(now);
        let playing = self.editor.is_playing() || self.panels.trimmer.editor.is_playing();
        // The playhead and timecode are derived from the clock every frame. And
        // what was said or shown once this frame was drawn takes another one.
        if playing || focused || self.editor.status != status {
            ctx.request_repaint();
        }
        // Nothing is drawn while nothing happens, yet backups must go on.
        ctx.request_repaint_after(HEARTBEAT);
    }

    fn on_exit(&mut self) {
        self.save_on_exit();
    }
}

impl VegarsApp {
    /// When the window closes: save the preferences and tidy up.
    fn save_on_exit(&mut self) {
        self.sync_config(Instant::now(), true);
        // Changes the user was not asked about keep their backup.
        if self.allow_close || !self.editor.is_dirty() {
            self.autosave.discard();
        } else {
            self.autosave.wait();
            self.autosave.back_up(&self.editor, config::config_dir().as_deref());
            self.lead_to_backup(Instant::now());
        }
        self.autosave.wait();
    }
}

/// Open the VegaRS window, with `files` in it, and run until it is closed.
pub fn run(files: Vec<PathBuf>) -> Result<(), String> {
    logs::start(config::log_dir());
    let options = eframe::NativeOptions {
        // The preview monitor will sample a wgpu texture directly (phase 4).
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("VegaRS")
            .with_inner_size([1600.0, 940.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native("VegaRS", options, Box::new(|creation| Ok(Box::new(VegarsApp::new(creation, files)))))
        .map_err(|error| error.to_string())
}

/// Tell the user, once the window is gone, that the application stopped by
/// itself: there is no console to read.
pub fn show_failure(error: Option<&str>) {
    let mut text = match error {
        Some(error) => format!("VegaRS n'a pas pu démarrer : {error}"),
        None => "VegaRS a rencontré un problème et a dû s'arrêter.\n\n\
                 Au prochain lancement, il proposera de restaurer votre travail."
            .to_owned(),
    };
    if let Some(report) = logs::last_report() {
        text.push_str(&format!("\n\nRapport : {}", report.display()));
    }
    tracing::error!("{text}");
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("VegaRS").set_description(text).show();
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use egui::{pos2, vec2, Event, Key, Modifiers, Pos2, Rect, ViewportCommand, ViewportId};
    use vegars_core::persist;

    use super::*;
    use crate::render_dialog::{EncodingChoice, RateChoice};

    /// The application without its window, with preferences of its own.
    struct Bench {
        dir: PathBuf,
        /// The folder of the preferences is that of the process: one test at a time.
        _turn: MutexGuard<'static, ()>,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            static TURN: Mutex<()> = Mutex::new(());
            let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = std::env::temp_dir().join(format!("vegars-app-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var(config::CONFIG_DIR_VARIABLE, dir.join("config"));
            Self { dir, _turn: turn }
        }

        fn start(&self) -> VegarsApp {
            VegarsApp::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), Vec::new())
        }
    }

    /// Draw a frame of the application, and tell where `text` is, if it is there.
    fn frame(app: &mut VegarsApp, ctx: &egui::Context, events: Vec<Event>, text: &str) -> Option<Pos2> {
        ctx.enable_accesskit();
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 940.0)));
        let input = egui::RawInput { screen_rect, events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest()));
        let shown = output.platform_output.accesskit_update.take().map_or(Vec::new(), |update| update.nodes);
        output.drop_without_applying_deltas();
        let says = |node: &egui::accesskit::Node| node.label().or(node.value()) == Some(text);
        let bounds = shown.iter().find(|(_, node)| says(node))?.1.bounds()?;
        Some(pos2((bounds.x0 + bounds.x1) as f32 / 2.0, (bounds.y0 + bounds.y1) as f32 / 2.0))
    }

    /// Where `text` is, once a window that has just opened has found its place.
    fn find(app: &mut VegarsApp, ctx: &egui::Context, text: &str) -> Option<Pos2> {
        (0..3).map(|_| frame(app, ctx, vec![], text)).last().flatten()
    }

    /// What the application does while its window is minimised, and what it asks of it.
    fn run_minimised(app: &mut VegarsApp) -> Vec<ViewportCommand> {
        let mut input = egui::RawInput::default();
        input.viewports.entry(ViewportId::ROOT).or_default().minimized = Some(true);
        let run = |ctx: &egui::Context| eframe::App::logic(app, ctx, &mut eframe::Frame::_new_kittest());
        let mut output = egui::Context::default().run_logic(&input, run);
        output.viewport_commands.remove(&ViewportId::ROOT).unwrap_or_default()
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn the_choices_of_the_last_export_come_back() {
        let bench = Bench::new("export");
        let chosen = EncodingChoice { encoder: Some("hevc_nvenc".to_owned()), rate: RateChoice::Quality(18) };
        let mut app = bench.start();
        app.render.select_preset("720p");
        app.render.encoding = chosen.clone();
        app.save_on_exit();
        drop(app);
        let app = bench.start();
        assert_eq!((app.render.preset_name(), &app.render.encoding), ("720p", &chosen));
    }

    #[test]
    fn the_work_of_a_window_that_crashed_is_offered_while_another_one_is_open() {
        // It was there first, or it came after the other one.
        for came_after in [false, true] {
            let bench = Bench::new("windows");
            let (mut crashed, mut open) = (bench.start(), bench.start());
            if came_after {
                crashed.save_on_exit();
                drop(crashed);
                open.sync_config(Instant::now(), true);
                crashed = bench.start();
            }
            crashed.editor.add_marker(Instant::now());
            crashed.autosave.back_up(&crashed.editor, config::config_dir().as_deref()).unwrap();
            crashed.autosave.wait();
            drop(crashed);
            open.sync_config(Instant::now(), true);
            assert!(bench.start().recovery.is_open(), "came after: {came_after}");
        }
    }

    /// The preferences name a single project, whatever the number of windows.
    #[test]
    fn the_project_of_a_window_that_crashed_is_offered_whichever_was_opened_last() {
        for state in ["drawn", "minimised", "closed without asking"] {
            for names in [["film", "autre"], ["autre", "film"]] {
                let bench = Bench::new("projects");
                let [first, last] = names.map(|name| {
                    let path = bench.dir.join(name).with_extension("vrs");
                    persist::save(&vegars_core::Project::new(name), &path).unwrap();
                    let mut app = bench.start();
                    app.leave(Leave::Open(path), &egui::Context::default(), Instant::now());
                    app.sync_config(Instant::now(), true);
                    app
                });
                let (mut crashed, mut other) = if names[0] == "film" { (first, last) } else { (last, first) };
                crashed.editor.add_marker(Instant::now());
                crashed.autosave = Autosave::new(Duration::ZERO, Instant::now());
                match state {
                    "drawn" => _ = frame(&mut crashed, &egui::Context::default(), vec![], ""),
                    "minimised" => _ = run_minimised(&mut crashed),
                    _ => crashed.save_on_exit(),
                }
                crashed.autosave.wait();
                drop(crashed);
                // The other one goes on, and is closed as usual.
                other.editor.adapt_to_first_video ^= true;
                other.save_on_exit();
                drop(other);
                let film = bench.dir.join("film.vrs");
                let next = bench.start();
                assert_eq!(next.config.last_project, Some(film), "{state}, opened in this order: {names:?}");
                assert!(next.recovery.is_open());
            }
        }
    }

    #[test]
    fn a_minimised_window_closes_when_the_last_render_ends() {
        let bench = Bench::new("minimised");
        let mut app = bench.start();
        assert!(!run_minimised(&mut app).contains(&ViewportCommand::Close));
        // The question about the renders has no answer, and they have just ended.
        app.leaving = Some(Leave::Quit);
        assert!(run_minimised(&mut app).contains(&ViewportCommand::Close) && app.allow_close);
        // Changes that are not saved wait for the answer.
        app.leaving = Some(Leave::Quit);
        app.editor.add_marker(Instant::now());
        assert!(!run_minimised(&mut app).contains(&ViewportCommand::Close));
    }

    #[test]
    fn a_backup_can_be_opened_after_saving_its_project() {
        let bench = Bench::new("backup");
        let (mut app, ctx) = (bench.start(), egui::Context::default());
        let film = bench.dir.join("film.vrs");
        assert!(app.editor.save_project(film.clone()));
        // Work left by a crash, then ignored.
        let mut lost = vegars_core::Project::new("film");
        lost.add_track(TrackKind::Video, "une heure de travail");
        persist::save(&lost, backup_of(&film)).unwrap();
        app.editor.add_marker(Instant::now());
        app.editor.leave_request = Some(Leave::Open(backup_of(&film)));

        let pos = find(&mut app, &ctx, "Enregistrer").unwrap();
        let button = |pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for event in [Event::PointerMoved(pos), button(true), button(false)] {
            frame(&mut app, &ctx, vec![event], "");
        }
        assert_eq!(app.editor.project.tracks[0].name, "une heure de travail", "{}", app.editor.status);
        assert_eq!(app.editor.project_path.as_ref(), Some(&film));
        assert_eq!(persist::load(&film).unwrap().markers.len(), 1);
    }

    #[test]
    fn closing_asks_before_giving_up_a_copy_of_the_project() {
        let bench = Bench::new("copy");
        let (mut app, ctx) = (bench.start(), egui::Context::default());
        app.collector = Collector::copying();
        assert!(app.has_something_to_lose());
        app.leaving = Some(Leave::Quit);
        assert!(find(&mut app, &ctx, "Quitter quand même").is_some() && !app.allow_close);
        // Once it is over, even if nobody was there to see it, nothing is in the way.
        app.collector.end();
        assert!(run_minimised(&mut app).contains(&ViewportCommand::Close));
    }

    #[test]
    fn shortcuts_change_nothing_behind_the_question_about_unsaved_changes() {
        let bench = Bench::new("question");
        let (mut app, ctx) = (bench.start(), egui::Context::default());
        app.editor.generate_test_clips();
        app.editor.select_all();
        app.editor.leave_request = Some(Leave::New);
        assert!(find(&mut app, &ctx, "Ne pas enregistrer").is_some());
        let before = app.editor.project.clone();
        let press = |app: &mut VegarsApp, key: Key| {
            let modifiers = Modifiers::NONE;
            let event = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            frame(app, &ctx, vec![event], "");
        };
        press(&mut app, Key::Delete);
        press(&mut app, Key::Enter);
        assert!(app.editor.project == before && !app.editor.is_playing());
        // They work again once it is answered.
        app.leaving = None;
        press(&mut app, Key::Delete);
        assert!(app.editor.project != before);
    }

    #[test]
    fn the_properties_window_closes_with_its_project() {
        let bench = Bench::new("properties");
        let (mut app, ctx) = (bench.start(), egui::Context::default());
        let film = bench.dir.join("film.vrs");
        persist::save(&vegars_core::Project::new("film"), &film).unwrap();
        for next in [Leave::New, Leave::Open(film)] {
            app.properties.show_window(&app.editor);
            assert!(find(&mut app, &ctx, "Taille de l'image").is_some());
            // Otherwise its OK gives the settings it shows to the project just opened.
            app.leave(next, &ctx, Instant::now());
            assert!(find(&mut app, &ctx, "Taille de l'image").is_none());
        }
    }
}
