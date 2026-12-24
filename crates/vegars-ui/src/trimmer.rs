//! The Trimmer: look at a media and choose a part of it before placing it on
//! the timeline.
//!
//! It is an [`Editor`] of its own on a project holding nothing but that media:
//! playback, preview and sound work as they do for the main one, and its time
//! selection is what lies between the in and out points.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use vegars_core::{Event, Time};
use vegars_media::MediaInfo;

use crate::editor::Editor;
use crate::import::{self, Part, Placement};
use crate::preview_gpu::PreviewRenderer;
use crate::shortcuts::{self, Action};

/// A media to open in the Trimmer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrimRequest {
    pub path: PathBuf,
    /// The part to select, as positions in the file; all of it by default.
    pub range: Option<(Time, Time)>,
}

impl TrimRequest {
    pub fn whole(path: PathBuf) -> Self {
        Self { path, range: None }
    }

    /// The media of an event, with the part the event plays selected.
    pub fn of_event(editor: &Editor, event: &Event) -> Option<Self> {
        let media = editor.project.media(event.media?)?;
        let end = (event.source_offset + event.source_span()).min(media.duration);
        let range = Some((event.source_offset, end)).filter(|(start, end)| start < end);
        Some(Self { path: media.path.clone(), range })
    }
}

/// What the pointer is moving in the strip under the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grab {
    In,
    Out,
    Cursor,
}

pub struct Trimmer {
    pub editor: Editor,
    /// The media on show.
    path: Option<PathBuf>,
    /// The media to show once it has been read.
    pending: Option<TrimRequest>,
    /// Which parts of the media to place.
    pub picture: bool,
    pub sound: bool,
    pub grab: Option<Grab>,
    /// The strip has to show the whole media.
    pub fit_view: bool,
    pub renderer: Option<PreviewRenderer>,
    /// The keyboard is for the Trimmer: the user last clicked in it.
    pub active: bool,
    /// Its tab was on screen during the last frame.
    pub shown: bool,
    was_playing: bool,
    /// It was given a sound output of its own.
    pub has_output: bool,
    /// Its tab has to come to the front.
    focus: bool,
}

impl Default for Trimmer {
    fn default() -> Self {
        Self {
            editor: Editor::default(),
            path: None,
            pending: None,
            picture: true,
            sound: true,
            grab: None,
            fit_view: false,
            renderer: None,
            active: false,
            shown: false,
            was_playing: false,
            has_output: false,
            focus: false,
        }
    }
}

impl Trimmer {
    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    /// Whether the media to show is still being read.
    pub fn is_opening(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether the tab has to come to the front; asked once.
    pub fn take_focus(&mut self) -> bool {
        std::mem::take(&mut self.focus)
    }

    /// Follow the main editor; call once per frame, before showing anything.
    pub fn update(&mut self, main: &mut Editor, now: Instant) {
        if let Some(request) = main.trim_request.take() {
            if main.library.get(&request.path).is_none() {
                main.library.import(request.path.clone());
            }
            self.pending = Some(request);
            self.focus = true;
        }
        if let Some(request) = self.pending.take() {
            if let Some(asset) = main.library.get(&request.path) {
                self.open(main, request, &asset.info, now);
            } else if main.library.is_importing(&request.path) {
                self.pending = Some(request);
            }
            // Otherwise it cannot be read: the main editor says so.
        }

        if !std::mem::take(&mut self.shown) && !self.focus {
            self.active = false;
            self.editor.pause(now);
        }
        // One of them plays at a time: the last one started.
        if self.editor.is_playing() && main.is_playing() {
            if self.was_playing {
                self.editor.pause(now);
            } else {
                main.pause(now);
            }
        }
        self.was_playing = self.editor.is_playing();
        self.editor.tick(now);
    }

    fn open(&mut self, main: &Editor, request: TrimRequest, info: &MediaInfo, now: Instant) {
        self.editor.new_project(now);
        self.editor.library = Arc::clone(&main.library);
        // Turned as it is in the project, whatever its file says.
        let known = main.project.media.iter().find(|media| media.path == request.path);
        let info = &MediaInfo { video: known.map_or(info.video, |media| media.video), ..info.clone() };
        let project = &mut self.editor.project;
        project.settings = main.project.settings;
        if let Some(video) = &info.video {
            // The picture as it is, but cut where the project can be cut.
            let rate = project.settings.frame_rate;
            project.settings = project.settings.matching(video);
            project.settings.frame_rate = rate;
        }
        let placement = Placement { at: Time::ZERO, track_index: None };
        if import::place_media(project, &request.path, info, placement).is_err() {
            self.path = None;
            return;
        }
        let whole = (Time::ZERO, project.duration());
        let range = request.range.unwrap_or(whole);
        self.editor.time_selection = Some(range);
        self.editor.cursor = range.0;
        self.path = Some(request.path);
        self.fit_view = true;
    }

    /// What is between the in and out points.
    pub fn part(&self) -> Option<Part> {
        let (start, end) = self.editor.time_selection?;
        Some(Part { path: self.path.clone()?, start, end, picture: self.picture, sound: self.sound })
    }

    /// Place that part at the cursor of the main editor, which goes to its
    /// end: the next one will follow.
    pub fn insert(&mut self, main: &mut Editor, now: Instant) {
        let Some(part) = self.part() else {
            main.status = "Ouvrez d'abord un média dans le Trimmer".to_owned();
            return;
        };
        let at = main.quantize(main.playhead(now));
        if main.insert_part(&part, Placement { at, track_index: None }) && !main.is_playing() {
            main.cursor = at + (part.end - part.start);
        }
    }

    /// Run a command if it is for the Trimmer. Returns whether it was.
    pub fn run(&mut self, main: &mut Editor, action: Action, now: Instant) -> bool {
        if action == Action::InsertFromTrimmer {
            self.insert(main, now);
            return true;
        }
        if !self.active || self.path.is_none() {
            return false;
        }
        match action {
            Action::MarkIn
            | Action::MarkOut
            | Action::PlayReturn
            | Action::PlayStay
            | Action::ShuttleReverse
            | Action::Pause
            | Action::ShuttleForward
            | Action::StepFrames(_)
            | Action::GoToStart
            | Action::GoToEnd
            | Action::ToggleLoop => shortcuts::run(&mut self.editor, action, now),
            // About the whole project, wherever the user is.
            Action::File(_)
            | Action::Undo
            | Action::Redo
            | Action::ToggleAutoRipple
            | Action::ToggleIgnoreGroups
            | Action::ToggleSnapping
            | Action::Snapshot
            | Action::ToggleEnvelopes => return false,
            // The timeline must not change behind the back of a user who is
            // looking at the Trimmer.
            _ => {}
        }
        true
    }

    /// Move an in or out point, keeping at least a frame between them.
    pub fn drag_mark(&mut self, grab: Grab, to: Time) {
        let Some((start, end)) = self.editor.time_selection else { return };
        let frame = Time::from_frames(1, self.editor.project.settings.frame_rate);
        let to = self.editor.quantize(to).min(self.editor.project.duration());
        self.editor.time_selection = Some(match grab {
            Grab::In => (to.min(end - frame).max(Time::ZERO), end),
            Grab::Out => (start, to.max(start + frame)),
            Grab::Cursor => return,
        });
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{FrameRate, TrackKind, VideoStreamInfo};

    use super::*;

    fn secs(seconds: i64) -> Time {
        Time::from_secs(seconds)
    }

    fn info() -> MediaInfo {
        let video = Some(VideoStreamInfo { turns: 0, width: 1280, height: 720, frame_rate: FrameRate::FPS_60 });
        let stream = |index| vegars_core::AudioStreamInfo { sample_rate: 48_000, channels: 2, index, title: None };
        MediaInfo { duration: secs(60), video, audio: vec![stream(1), stream(2)], main_audio: Some(1) }
    }

    fn opened(main: &Editor, range: Option<(Time, Time)>) -> Trimmer {
        let mut trimmer = Trimmer::default();
        trimmer.open(main, TrimRequest { path: "a.mp4".into(), range }, &info(), Instant::now());
        trimmer
    }

    #[test]
    fn a_media_opens_whole_or_on_a_part() {
        let main = Editor::default();
        let trimmer = opened(&main, None);
        assert_eq!(trimmer.editor.time_selection, Some((secs(0), secs(60))));
        // The size of the picture, at the pace of the project.
        let settings = trimmer.editor.project.settings;
        assert_eq!((settings.width, settings.height, settings.frame_rate), (1280, 720, FrameRate::FPS_25));
        assert_eq!(trimmer.editor.project.all_events().count(), 3);

        let trimmer = opened(&main, Some((secs(10), secs(12))));
        assert_eq!((trimmer.editor.time_selection, trimmer.editor.cursor), (Some((secs(10), secs(12))), secs(10)));
        assert_eq!(main.project.media.len(), 0);
    }

    #[test]
    fn the_keyboard_is_for_the_trimmer_when_it_is_active() {
        let mut main = Editor::default();
        main.generate_test_clips();
        let events = main.project.all_events().count();
        let mut trimmer = opened(&main, None);
        let now = Instant::now();
        assert!(!trimmer.run(&mut main, Action::PlayStay, now));
        trimmer.active = true;

        trimmer.editor.cursor = secs(20);
        assert!(trimmer.run(&mut main, Action::MarkIn, now));
        trimmer.editor.cursor = secs(25);
        assert!(trimmer.run(&mut main, Action::MarkOut, now));
        assert_eq!((trimmer.editor.time_selection, main.time_selection), (Some((secs(20), secs(25))), None));
        assert!(trimmer.run(&mut main, Action::PlayStay, now));
        assert!(trimmer.editor.is_playing() && !main.is_playing());

        // Neither splits nor deletes anything on the timeline.
        main.cursor = secs(2);
        main.select_all();
        assert!(trimmer.run(&mut main, Action::Split, now) && trimmer.run(&mut main, Action::Delete, now));
        assert_eq!(main.project.all_events().count(), events);
        assert!(!trimmer.run(&mut main, Action::Undo, now));
    }

    #[test]
    fn only_one_of_them_plays_and_only_when_shown() {
        let mut main = Editor::default();
        main.generate_test_clips();
        let mut trimmer = opened(&main, None);
        let now = Instant::now();
        let frame = |trimmer: &mut Trimmer, main: &mut Editor| {
            trimmer.shown = true;
            trimmer.update(main, now);
            (trimmer.editor.is_playing(), main.is_playing())
        };
        main.toggle_play_stay(now);
        assert_eq!(frame(&mut trimmer, &mut main), (false, true));
        trimmer.editor.toggle_play_stay(now);
        assert_eq!(frame(&mut trimmer, &mut main), (true, false));
        main.toggle_play_stay(now);
        assert_eq!(frame(&mut trimmer, &mut main), (false, true));

        trimmer.editor.toggle_play_stay(now);
        frame(&mut trimmer, &mut main);
        trimmer.shown = false;
        trimmer.update(&mut main, now);
        assert!(!trimmer.editor.is_playing());
    }

    #[test]
    fn a_part_of_the_picture_or_of_the_sounds_is_placed() {
        let mut project = Editor::default().project;
        let mut part = opened(&Editor::default(), Some((secs(10), secs(14)))).part().unwrap();
        let placement = Placement { at: secs(3), track_index: None };
        import::place_part(&mut project, &part, &info(), placement).unwrap();
        assert_eq!(project.all_events().count(), 3);
        for event in project.all_events() {
            assert_eq!((event.start, event.length, event.source_offset), (secs(3), secs(4), secs(10)));
        }
        (part.picture, part.sound) = (true, false);
        import::place_part(&mut project, &part, &info(), Placement { at: secs(20), track_index: None }).unwrap();
        let after = |kind| {
            let tracks = project.tracks.iter().filter(|track| track.kind == kind);
            tracks.flat_map(|track| &track.events).filter(|event| event.start == secs(20)).count()
        };
        assert_eq!((after(TrackKind::Video), after(TrackKind::Audio)), (1, 0));
        part.picture = false;
        assert!(import::place_part(&mut project, &part, &info(), placement).is_err());
    }

    #[test]
    fn the_points_never_cross() {
        let mut trimmer = opened(&Editor::default(), Some((secs(10), secs(14))));
        let frame = Time::from_frames(1, FrameRate::FPS_25);
        trimmer.drag_mark(Grab::In, secs(20));
        assert_eq!(trimmer.editor.time_selection, Some((secs(14) - frame, secs(14))));
        trimmer.drag_mark(Grab::Out, secs(90));
        assert_eq!(trimmer.editor.time_selection.unwrap().1, secs(60));
        trimmer.drag_mark(Grab::Out, secs(1));
        assert_eq!(trimmer.editor.time_selection, Some((secs(14) - frame, secs(14))));
    }

    #[test]
    fn the_tab_can_be_folded_to_nothing() {
        let mut main = Editor::default();
        let mut trimmer = opened(&main, None);
        let ctx = egui::Context::default();
        for half in (1..60).rev() {
            let size = egui::vec2(half as f32 / 2.0, 400.0);
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
            let output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    crate::panels::trimmer::show(ui, &mut trimmer, None, &mut main, Instant::now());
                });
            });
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn an_event_opens_on_what_it_plays() {
        let mut editor = Editor::default();
        let media = editor.project.add_media("a.mp4", secs(60), info().video, []);
        let track = editor.project.tracks[0].id;
        let spec = vegars_core::EventSpec {
            name: "a".into(),
            media: Some(media),
            start: secs(5),
            length: secs(10),
            source_offset: secs(50),
        };
        let id = editor.project.add_event(track, spec).unwrap();
        let request = |editor: &Editor| TrimRequest::of_event(editor, editor.project.event(id).unwrap()).unwrap();
        assert_eq!(request(&editor).range, Some((secs(50), secs(60))));
        // Twice as fast, it goes past the end of the file.
        editor.project.event_mut(id).unwrap().rate = 2.0;
        assert_eq!(request(&editor).range, Some((secs(50), secs(60))));
    }
}
