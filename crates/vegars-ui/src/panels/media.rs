//! "Project Media" tab: the media pool of the project, as a grid of
//! thumbnails or as a detailed list.
//!
//! Files arrive here by double-click or drag from the explorer, or by
//! dropping files from the system. From here they go to the timeline by
//! double-click (at the cursor) or by drag-and-drop.

use std::path::PathBuf;

use egui::{pos2, Align2, FontId, Rect, Response, RichText, ScrollArea, Sense, Ui};
use vegars_core::{ops, MediaId, MediaSource, Project};
use vegars_media::poster_time;

use super::explorer::{self, kind_of, EntryKind};
use crate::editor::Editor;
use crate::icons;
use crate::import::{self, MediaDrag, Placement};
use crate::theme;
use crate::thumbs;
use crate::trimmer::TrimRequest;

/// How the media pool is displayed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Default)]
pub struct MediaPanelState {
    pub view: ViewMode,
    /// Only the media whose name holds this are shown.
    search: String,
}

/// Whether a media is one of those searched for: its name or its folder holds
/// every word of `search`.
fn matches(media: &MediaSource, search: &str) -> bool {
    let text = format!("{} {}", media.name, media.path.display()).to_lowercase();
    search.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

/// Size of a cell of the grid view.
const CELL: egui::Vec2 = egui::vec2(140.0, 112.0);

/// Kind of a media of the pool: what its streams say, the extension otherwise.
pub fn media_kind(media: &MediaSource) -> EntryKind {
    match (kind_of(&media.path), media.video.is_some()) {
        (EntryKind::Image, _) => EntryKind::Image,
        (_, true) => EntryKind::Video,
        (_, false) => EntryKind::Audio,
    }
}

/// One-line description of a media: duration and streams.
pub fn describe(media: &MediaSource, project: &Project) -> String {
    let duration = media.duration.to_timecode(project.settings.frame_rate);
    let sound = match media.audio.as_slice() {
        [] => String::new(),
        [_] => " + audio".to_owned(),
        streams => format!(" + {} pistes audio", streams.len()),
    };
    match (media_kind(media), media.video, media.audio.as_slice()) {
        (EntryKind::Image, Some(video), _) => format!("image {}×{}", video.width, video.height),
        (_, Some(video), _) => format!("{duration}   vidéo {}×{}{sound}", video.width, video.height),
        (_, None, [audio]) => format!("{duration}   audio {} Hz", audio.sample_rate),
        (_, None, [audio, rest @ ..]) => {
            format!("{duration}   {} pistes audio {} Hz", rest.len() + 1, audio.sample_rate)
        }
        _ => duration,
    }
}

/// A cell of the grid: thumbnail (or icon) above the name.
fn grid_cell(ui: &mut Ui, editor: &Editor, media: &MediaSource, offline: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(CELL, Sense::click_and_drag());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    let fill = if response.hovered() { theme::BORDER } else { theme::TIMELINE_BG };
    painter.rect_filled(rect, 4.0, fill);
    let picture = Rect::from_min_max(rect.min + egui::vec2(4.0, 4.0), pos2(rect.right() - 4.0, rect.bottom() - 22.0));
    let kind = media_kind(media);
    let texture = kind
        .has_picture()
        .then(|| {
            editor.thumbnails.texture(
                ui.ctx(),
                &media.path,
                poster_time(media.duration),
                media.video.map(|video| video.turns),
            )
        })
        .flatten();
    match (texture, kind.icon()) {
        (Some(texture), _) => thumbs::paint_fit(painter, &texture, picture),
        (None, Some(icon)) => icons::paint(painter, picture, icon, explorer::icon_color(kind)),
        (None, None) => {}
    }
    if offline {
        painter.rect_filled(picture, 2.0, theme::TIMELINE_BG.gamma_multiply(0.75));
        let font = FontId::proportional(12.0);
        painter.text(picture.center(), Align2::CENTER_CENTER, "Hors ligne", font, theme::METER_HIGH);
    }
    painter.with_clip_rect(rect.shrink(3.0)).text(
        pos2(rect.center().x, rect.bottom() - 11.0),
        Align2::CENTER_CENTER,
        &media.name,
        FontId::proportional(11.0),
        theme::TEXT,
    );
    response
}

pub fn show(ui: &mut Ui, editor: &mut Editor, state: &mut MediaPanelState) {
    let panel = ui.available_rect_before_wrap();
    let mut to_import = false;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.view, ViewMode::Grid, "Grille").on_hover_text("Vue en vignettes");
        ui.selectable_value(&mut state.view, ViewMode::List, "Liste").on_hover_text("Vue détaillée");
        ui.separator();
        if ui.button("Importer...").on_hover_text("Ajouter un ou plusieurs fichiers aux médias du projet").clicked() {
            to_import = true;
        }
        let search = egui::TextEdit::singleline(&mut state.search).hint_text("Rechercher").desired_width(110.0);
        ui.add(search).on_hover_text("Par nom ou par dossier");
        if !state.search.is_empty() && ui.small_button("Effacer").clicked() {
            state.search.clear();
        }
        if ui
            .button("Générer des clips de test")
            .on_hover_text("Ajoute quatre clips vidéo et leur audio groupé à la fin de la timeline")
            .clicked()
        {
            editor.generate_test_clips();
        }
        ui.label(RichText::new(format!("{} média(s)", editor.project.media.len())).color(theme::TEXT_DIM));
        let missing: Vec<MediaId> = editor.offline_media().map(|media| media.id).collect();
        if let Some(first) = missing.first() {
            let text = format!("Relocaliser ({} hors ligne)...", missing.len());
            if ui
                .button(RichText::new(text).color(theme::METER_HIGH))
                .on_hover_text("Indiquer où se trouve le premier fichier manquant ; ceux du même dossier suivront")
                .clicked()
            {
                editor.relinks.requested = Some(*first);
            }
        }
    });
    ui.separator();

    let mut to_trim = None;
    let mut to_timeline: Option<PathBuf> = None;
    let mut to_relink: Option<MediaId> = None;
    let mut to_turn: Option<(MediaId, u8)> = None;
    let mut to_remove: Option<MediaId> = None;
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if editor.project.media.is_empty() {
            ui.weak("Aucun média. Double-cliquez sur un fichier de l'explorateur ou déposez-le ici.");
        }
        let mut media_list = editor.project.media.clone();
        media_list.retain(|media| matches(media, &state.search));
        if media_list.is_empty() && !editor.project.media.is_empty() {
            ui.weak("Aucun média ne correspond à la recherche.");
        }
        let mut entry = |response: Response, media: &MediaSource| {
            let asset = editor.library.get(&media.path);
            let state = match &asset {
                None if editor.is_offline(media) => "\nHors ligne : clic droit > Relocaliser le média...".to_owned(),
                None => "\nLecture du fichier...".to_owned(),
                Some(asset) if !asset.is_ready() => {
                    format!("\nAnalyse audio : {:.0} %", asset.audio_progress() * 100.0)
                }
                Some(_) => String::new(),
            };
            let proxy = editor.proxy_hint(&media.path).map(|hint| format!("\n{hint}")).unwrap_or_default();
            let hint = format!(
                "{}\n{}{state}{proxy}\nDouble-clic : insérer au curseur",
                media.path.display(),
                describe(media, &editor.project)
            );
            let response = response.on_hover_text(hint);
            if response.double_clicked() {
                to_timeline = Some(media.path.clone());
            }
            response.context_menu(|ui| {
                if ui.button("Ouvrir dans le Trimmer").clicked() {
                    to_trim = Some(TrimRequest::whole(media.path.clone()));
                    ui.close();
                }
                if ui.button("Relocaliser le média...").clicked() {
                    to_relink = Some(media.id);
                    ui.close();
                }
                if let Some(video) = media.video {
                    ui.menu_button("Orientation de l'image", |ui| {
                        for (turns, name) in
                            ["Celle du capteur", "90° à droite", "180°", "90° à gauche"].iter().enumerate()
                        {
                            if ui.radio(usize::from(video.turns) == turns, *name).clicked() {
                                to_turn = Some((media.id, turns as u8));
                                ui.close();
                            }
                        }
                    });
                }
                let used = editor.project.all_events().filter(|event| event.media == Some(media.id)).count();
                let remove = ui.add_enabled(used == 0, egui::Button::new("Retirer du projet"));
                if remove.on_disabled_hover_text(format!("Utilisé par {used} événement(s) de la timeline")).clicked()
                {
                    to_remove = Some(media.id);
                    ui.close();
                }
            });
            import::drag_source(&response, &media.path);
        };
        match state.view {
            ViewMode::Grid => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for media in &media_list {
                        let response = grid_cell(ui, editor, media, editor.is_offline(media));
                        entry(response, media);
                    }
                });
            }
            ViewMode::List => {
                ui.spacing_mut().item_spacing.y = 1.0;
                for media in &media_list {
                    let offline = if editor.is_offline(media) { "HORS LIGNE   " } else { "" };
                    let text = format!("{}     {offline}{}", media.name, describe(media, &editor.project));
                    let kind = media_kind(media);
                    let poster = poster_time(media.duration);
                    let response = explorer::file_row(ui, &editor.thumbnails, &media.path, kind, poster, &text, false);
                    entry(response, media);
                }
            }
        }
    });
    if to_import {
        editor.ask_media_to_import();
    }
    if let Some(id) = to_remove {
        editor.apply_with("Retirer un média du projet", move |project| ops::remove_media(project, &[id]));
    }
    if let Some((media, turns)) = to_turn {
        editor.apply_with("Orienter l'image", move |project| ops::turn_media(project, media, turns));
    }
    if to_relink.is_some() {
        editor.relinks.requested = to_relink;
    }
    if to_trim.is_some() {
        editor.trim_request = to_trim;
    }
    if let Some(path) = to_timeline {
        let placement = Placement { at: editor.cursor, track_index: None };
        editor.import_media(path, Some(placement));
    }

    // Dropping a file anywhere on the tab adds it to the project media.
    let zone = ui.interact(panel, ui.scope_id().with("media_drop_zone"), Sense::hover());
    if let Some(drag) = zone.dnd_release_payload::<MediaDrag>() {
        editor.import_media(drag.0.clone(), None);
    }
    if zone.dnd_hover_payload::<MediaDrag>().is_some() {
        let stroke = egui::Stroke::new(2.0, theme::ACCENT);
        ui.painter().rect_stroke(panel.shrink(1.0), 2.0, stroke, egui::StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, PointerButton};
    use vegars_core::{AudioStreamInfo, FrameRate, Time, VideoStreamInfo};

    use super::*;

    /// The panel in a window, driven with the mouse.
    struct Bench {
        ctx: egui::Context,
        editor: Editor,
        state: MediaPanelState,
        time: f64,
    }

    impl Bench {
        fn new(view: ViewMode) -> Self {
            let mut editor = Editor::default();
            editor.project.add_media("Z:/vegars/gone/voix.wav", Time::from_secs(3), None, None);
            let mut bench = Self {
                ctx: egui::Context::default(),
                editor,
                state: MediaPanelState { view, ..Default::default() },
                time: 0.0,
            };
            bench.frame(vec![]);
            bench
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.02;
            let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(600.0, 400.0)));
            let input = egui::RawInput { events, screen_rect, time: Some(self.time), ..Default::default() };
            let output = self.ctx.run_ui(input, |ui| show(ui, &mut self.editor, &mut self.state));
            output.drop_without_applying_deltas();
        }

        fn click(&mut self, pos: egui::Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
            }
        }
    }

    #[test]
    fn a_media_takes_clicks_as_well_as_drags() {
        for (view, on_media) in [(ViewMode::Grid, pos2(60.0, 120.0)), (ViewMode::List, pos2(100.0, 72.0))] {
            let mut bench = Bench::new(view);
            bench.click(on_media, PointerButton::Primary);
            assert!(!bench.editor.status.starts_with("Import de"), "{view:?}: one click does nothing");
            bench.click(on_media, PointerButton::Primary);
            assert_eq!(bench.editor.status, "Import de voix.wav...", "{view:?}: a double click inserts it");

            let mut bench = Bench::new(view);
            bench.click(on_media, PointerButton::Secondary);
            bench.frame(vec![]);
            assert!(egui::Popup::is_any_open(&bench.ctx), "{view:?}: a right click opens the menu");

            let mut bench = Bench::new(view);
            bench.frame(vec![Event::PointerMoved(on_media)]);
            let press = Event::PointerButton {
                pos: on_media,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            };
            bench.frame(vec![press]);
            bench.frame(vec![Event::PointerMoved(on_media + egui::vec2(60.0, 0.0))]);
            assert!(egui::DragAndDrop::has_payload_of_type::<MediaDrag>(&bench.ctx), "{view:?}: it can be dragged");
        }
    }

    #[test]
    fn media_are_described_by_their_streams() {
        let mut project = Project::new("test");
        project.settings.frame_rate = FrameRate::FPS_25;
        let video = Some(VideoStreamInfo { turns: 0, width: 1920, height: 1080, frame_rate: FrameRate::FPS_25 });
        let stream = |index| AudioStreamInfo { sample_rate: 48_000, channels: 2, index, title: None };
        let audio = Some(stream(1));
        let clip = project.add_media("clip.mp4", Time::from_secs(12), video, audio.clone());
        let recording = project.add_media("obs.mkv", Time::from_secs(12), video, [stream(1), stream(2), stream(3)]);
        let sound = project.add_media("voix.wav", Time::from_secs(3), None, audio);
        let photo = project.add_media("photo.png", Time::ZERO, video, None);
        let get = |id| project.media(id).unwrap();

        assert_eq!(media_kind(get(clip)), EntryKind::Video);
        assert_eq!(describe(get(clip), &project), "00:00:12:00   vidéo 1920×1080 + audio");
        assert_eq!(describe(get(recording), &project), "00:00:12:00   vidéo 1920×1080 + 3 pistes audio");
        assert_eq!(media_kind(get(sound)), EntryKind::Audio);
        assert_eq!(describe(get(sound), &project), "00:00:03:00   audio 48000 Hz");
        assert_eq!(media_kind(get(photo)), EntryKind::Image);
        assert_eq!(describe(get(photo), &project), "image 1920×1080");
    }

    #[test]
    fn media_are_found_by_name_and_folder() {
        let mut project = Project::new("test");
        let id = project.add_media("D:/Rushes/Été/Plage_01.MP4", Time::from_secs(1), None, None);
        let media = project.media(id).unwrap();
        for found in ["", "plage", "été 01", " PLAGE  rushes "] {
            assert!(matches(media, found), "{found:?}");
        }
        assert!(!matches(media, "plage 02"));
    }
}
