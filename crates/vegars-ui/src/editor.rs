//! Editor state and commands, independent of egui so that every Vegas
//! editing gesture can be unit tested without a window.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use vegars_core::ops::{self, Clipboard};
use vegars_core::persist;
use vegars_core::{
    event_gain_at, Edit, EditError, EditResult, EventContent, EventId, FrameRate, History, MediaSource, Project,
    ProjectSettings, Time, Track, TrackId, TrackKind,
};

use vegars_media::{LibraryEvent, MediaInfo, MediaLibrary, OutputDevice, Peaks, ProxyLibrary};

use crate::import::{self, Part, Placement};
use crate::imports::Sequence;
use crate::placeholder;
use crate::precompositions::Precompositions;
use crate::relink::Relinks;
use crate::shortcut_keys::Keymap;
use crate::snap;
use crate::snapshot::Snapshots;
use crate::thumbs::Thumbnails;
use crate::timeline::view::TimelineView;
use crate::transport::{Clock, Direction, PlaybackClock};
use crate::trimmer::TrimRequest;

/// Snapping distance, in screen pixels.
pub const SNAP_PIXELS: f32 = 9.0;

/// Where the user wants to go from the current project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leave {
    New,
    Open(PathBuf),
    Quit,
}

/// The first video of the project does not have the properties of the
/// project: an offer to adapt them.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsOffer {
    /// Name of the video.
    pub video: String,
    /// The properties the project would take.
    pub settings: ProjectSettings,
}

/// A project to show in the preview, and when.
#[derive(Clone, PartialEq)]
pub struct Peek {
    pub project: Project,
    pub time: Time,
}

/// Where a file goes once it is read: a time, and the track it was dropped on, if
/// any. The track itself: it can be somewhere else in the list by then.
type Place = (Time, Option<TrackId>);

/// What the history calls a split.
const SPLIT: &str = "Split";

pub struct Editor {
    pub project: Project,
    history: History,
    selection: Vec<EventId>,
    /// The left and right parts of the splits, for the selection to follow
    /// when they are undone and redone.
    splits: Vec<(EventId, EventId)>,
    /// Edit cursor: where playback starts and where `S`, `M`... act when stopped.
    pub cursor: Time,
    /// Time selection (loop region), `start < end`.
    pub time_selection: Option<(Time, Time)>,
    /// The time selection was made after events were last selected: it is what
    /// `Delete` acts on.
    range_chosen: bool,
    clock: Box<dyn Clock>,
    /// What the preview shows instead of the project, while an edge is dragged.
    pub peek: Option<Peek>,
    /// Show the whole project in the timeline, at its next frame.
    pub fit_timeline: bool,
    /// Imported media: decoded audio and waveform peaks.
    pub library: Arc<MediaLibrary>,
    /// Small copies of the heavy videos; `None` without a cache folder.
    pub proxies: Option<ProxyLibrary>,
    /// Preview the project with them.
    pub use_proxies: bool,
    /// Thumbnails of videos and images, as textures.
    pub thumbnails: Thumbnails,
    /// File the project was opened from or last saved to.
    pub project_path: Option<PathBuf>,
    /// Set to leave the project. The application does it at the end of the
    /// frame, after asking what to do with unsaved changes.
    pub leave_request: Option<Leave>,
    /// The project as it was last saved, opened or created. `None` if it was
    /// never saved as it is: it comes from a backup.
    saved: Option<Project>,
    /// Files being imported, and where to place each on the timeline
    /// (`None`: only add it to the project media).
    pending_imports: Vec<(PathBuf, Option<Place>)>,
    /// Files being placed one after the other.
    pub(crate) sequence: Option<Sequence>,
    /// Pictures saved from the monitor (see [`crate::snapshot`]).
    pub snapshots: Snapshots,
    /// The monitor shows the project without its effects, to compare.
    pub without_effects: bool,
    /// Events being replaced with their render (see [`crate::precompositions`]).
    pub precompositions: Precompositions,
    /// Offline media being given another file (see [`crate::relink`]).
    pub relinks: Relinks,
    /// Offer to adapt the project to its first video when they differ.
    pub adapt_to_first_video: bool,
    /// The offer waiting for an answer.
    pub settings_offer: Option<SettingsOffer>,
    /// Magnetic snapping (`F8`).
    pub snapping: bool,
    /// Loop playback over the time selection (`Q`).
    pub loop_playback: bool,
    /// What to open in the Trimmer at the next frame.
    pub trim_request: Option<TrimRequest>,
    /// Set when the Event FX / Pan-Crop tab should be brought to the front.
    pub focus_fx: bool,
    /// The event whose key colour is being picked on the preview.
    pub picking_color: Option<EventId>,
    /// Show the level envelopes on the events (`V`).
    pub show_envelopes: bool,
    /// The keyboard shortcuts in use.
    pub keymap: Keymap,
    /// The next keys are for the shortcuts window: they run nothing.
    pub choosing_shortcut: bool,
    /// The copied events (see [`crate::clipboard`]).
    pub clipboard: Option<Clipboard>,
    /// Text to put on the clipboard of the system, at the end of the frame.
    pub system_clipboard: Option<String>,
    /// Set when the "Coller les attributs" window should open.
    pub attributes_requested: bool,
    /// What the "Supprimer les silences" window would cut, shown on the timeline.
    pub silences: Vec<(Time, Time)>,
    pub view: TimelineView,
    /// Last action, shown in the status bar.
    pub status: String,
}

impl Default for Editor {
    fn default() -> Self {
        let mut project = Project::new("Sans titre");
        project.settings.frame_rate = FrameRate::FPS_25;
        project.add_track(TrackKind::Video, "Vidéo 1");
        project.add_track(TrackKind::Audio, "Audio 1");
        Self::with_project(project)
    }
}

impl Editor {
    pub fn with_project(project: Project) -> Self {
        Self {
            saved: Some(project.clone()),
            project,
            history: History::default(),
            selection: Vec::new(),
            splits: Vec::new(),
            cursor: Time::ZERO,
            time_selection: None,
            clock: Box::new(PlaybackClock::default()),
            peek: None,
            fit_timeline: false,
            range_chosen: false,
            library: Arc::new(MediaLibrary::new()),
            proxies: None,
            use_proxies: false,
            thumbnails: Thumbnails::default(),
            project_path: None,
            leave_request: None,
            pending_imports: Vec::new(),
            sequence: None,
            snapshots: Snapshots::default(),
            without_effects: false,
            precompositions: Precompositions::default(),
            relinks: Relinks::default(),
            adapt_to_first_video: true,
            settings_offer: None,
            snapping: true,
            loop_playback: false,
            trim_request: None,
            focus_fx: false,
            picking_color: None,
            show_envelopes: true,
            keymap: Keymap::default(),
            choosing_shortcut: false,
            clipboard: None,
            system_clipboard: None,
            attributes_requested: false,
            silences: Vec::new(),
            view: TimelineView::default(),
            status: "Prêt".to_owned(),
        }
    }

    /// Replace the playback clock, typically by the audio engine.
    pub fn set_clock(&mut self, clock: Box<dyn Clock>) {
        self.clock = clock;
    }

    /// Play on `device`, or on the default one of the system.
    pub fn choose_output(&mut self, now: Instant, device: Option<OutputDevice>) {
        self.clock.choose_output(now, device);
    }

    /// Start over with an empty project, keeping the clock and the media library.
    pub fn new_project(&mut self, now: Instant) {
        let fresh = Self::default();
        self.clock.stop(now);
        self.project = fresh.project;
        self.history = fresh.history;
        self.selection.clear();
        self.splits.clear();
        self.clipboard.iter_mut().for_each(Clipboard::leave_project);
        self.cursor = Time::ZERO;
        self.time_selection = None;
        self.project_path = None;
        self.pending_imports.clear();
        self.sequence = None;
        self.relinks = Relinks::default();
        self.precompositions = Precompositions::default();
        self.settings_offer = None;
        self.saved = Some(self.project.clone());
        self.status = "Nouveau projet".to_owned();
    }

    /// Whether the project has changed since it was last saved, opened or
    /// created. Tracks are copy-on-write, so this compares a few pointers:
    /// undoing back to the saved state makes the project clean again.
    pub fn is_dirty(&self) -> bool {
        !self.saved.as_ref().is_some_and(|saved| same_content(saved, &self.project))
    }

    /// Save the project to a `.vrs` file, which becomes the project file.
    /// The project takes the name of the file.
    pub fn save_project(&mut self, path: PathBuf) -> bool {
        if let Some(stem) = path.file_stem() {
            self.project.name = stem.to_string_lossy().into_owned();
        }
        match persist::save(&self.project, &path) {
            Ok(()) => {
                self.status = format!("Projet enregistré : {}", path.display());
                self.project_path = Some(path);
                self.saved = Some(self.project.clone());
                true
            }
            Err(error) => {
                self.status = format!("Enregistrement impossible : {error}");
                false
            }
        }
    }

    /// Open a `.vrs` project file. Its media are imported again in the
    /// background (the audio and the waveforms are not stored in the project).
    pub fn open_project(&mut self, path: &Path, now: Instant) -> bool {
        let mut project = match persist::load(path) {
            Ok(project) => project,
            Err(error) => {
                self.status = format!("Ouverture impossible : {error}");
                return false;
            }
        };
        // The file may have been copied or renamed since it was saved. A backup has
        // the name of its project in it.
        let is_project = path.extension().is_some_and(|name| name.eq_ignore_ascii_case(persist::PROJECT_EXTENSION));
        if let Some(stem) = path.file_stem().filter(|_| is_project) {
            project.name = stem.to_string_lossy().into_owned();
        }
        self.clock.stop(now);
        self.saved = Some(project.clone());
        self.project = project;
        self.history = History::default();
        self.selection.clear();
        self.splits.clear();
        self.clipboard.iter_mut().for_each(Clipboard::leave_project);
        self.cursor = Time::ZERO;
        self.time_selection = None;
        self.pending_imports.clear();
        self.sequence = None;
        self.relinks = Relinks::default();
        self.precompositions = Precompositions::default();
        self.settings_offer = None;
        self.project_path = Some(path.to_owned());
        for media in &self.project.media {
            self.library.import(media.path.clone());
        }
        self.status = format!("Projet ouvert : {}", self.project.name);
        true
    }

    /// Open the automatic backup at `file` as the project saved at `project`
    /// (`None` if it never was). It has unsaved changes: what the backup
    /// holds is not in the project file yet.
    pub fn restore_backup(&mut self, file: &Path, project: Option<PathBuf>, now: Instant) -> bool {
        if !self.open_project(file, now) {
            return false;
        }
        self.project_path = project;
        self.saved = None;
        self.status = "Sauvegarde restaurée : enregistrez le projet pour la garder".to_owned();
        true
    }

    // --- Edits ------------------------------------------------------------

    /// Apply an undoable edit and report it in the status bar.
    pub fn apply(&mut self, edit: Edit) -> bool {
        let label = label_fr(edit.label());
        let result = self.history.apply(&mut self.project, edit);
        self.finish(label, result)
    }

    /// Apply a compound operation as a single undo step.
    pub fn apply_with(
        &mut self,
        label: &'static str,
        action: impl FnOnce(&mut Project) -> EditResult<()> + Send + 'static,
    ) -> bool {
        let result = self.history.apply_with(&mut self.project, label, action);
        self.finish(label, result)
    }

    /// Apply an edit that is part of a continuous gesture (dragging a
    /// slider): edits sharing the same `key` are undone together. Call
    /// [`Editor::end_live`] when the gesture ends.
    pub fn apply_live(&mut self, edit: Edit, key: u64) -> bool {
        let label = label_fr(edit.label());
        let result = self.history.apply_merged(&mut self.project, edit, key);
        self.finish(label, result)
    }

    /// Pause before a gesture that sets a keyframe at the cursor: while playing,
    /// there would be one for each picture.
    pub fn hold_still(&mut self) {
        if self.is_playing() {
            self.pause(Instant::now());
        }
    }

    /// End the current continuous gesture.
    pub fn end_live(&mut self) {
        self.history.end_merge();
    }

    fn finish(&mut self, label: &str, result: EditResult<()>) -> bool {
        match result {
            Ok(()) => {
                self.prune_selection();
                self.status = label.to_owned();
                true
            }
            Err(error) => {
                self.status = format!("{label} : {}", describe(&error));
                false
            }
        }
    }

    pub fn undo(&mut self) {
        match self.history.undo(&mut self.project) {
            Ok(label) => {
                self.status = format!("Annulé : {}", label_fr(&label));
                if label == SPLIT {
                    self.rejoin_splits();
                }
            }
            Err(_) => self.status = "Rien à annuler".to_owned(),
        }
        self.prune_selection();
    }

    pub fn redo(&mut self) {
        let before = self.project.all_events().map(|event| event.id).collect();
        match self.history.redo(&mut self.project) {
            Ok(label) => {
                self.status = format!("Rétabli : {}", label_fr(&label));
                if label == SPLIT {
                    self.follow_splits(&before);
                }
            }
            Err(_) => self.status = "Rien à rétablir".to_owned(),
        }
        self.prune_selection();
    }

    pub fn undo_label(&self) -> Option<String> {
        self.history.undo_label().map(|label| label_fr(&label).to_owned())
    }

    pub fn redo_label(&self) -> Option<String> {
        self.history.redo_label().map(|label| label_fr(&label).to_owned())
    }

    /// Where a command at the cursor acts: on the nearest frame, or right on the
    /// cut the cursor was sent to. Whole files end between two frames.
    pub(crate) fn edit_point(&self, now: Instant) -> Time {
        let at = self.playhead(now);
        let on_a_cut = self.project.all_events().any(|event| event.start == at || event.end() == at);
        if on_a_cut {
            at
        } else {
            self.quantize(at)
        }
    }

    /// What a trim acts on: the selection, if the cursor is on something it
    /// holds, edges included. Otherwise the user has moved on: what is under
    /// the cursor counts.
    fn selection_at(&self, at: Time) -> Vec<EventId> {
        let touched =
            |id: &EventId| self.project.event(*id).is_some_and(|event| event.start <= at && at <= event.end());
        if self.project.expand_groups(&self.selection).iter().any(touched) {
            return self.selection.clone();
        }
        self.project.events_at(at)
    }

    /// `S`: split the selection, or every event under the cursor. The selection
    /// goes on to the right parts, for the next cut to act on the same tracks.
    pub fn split(&mut self, now: Instant) {
        let at = self.edit_point(now);
        let mut selection = self.selection.clone();
        let mut cut = self.cut_by(at, &selection);
        if cut.is_empty() {
            // At the edge of the selected clip too: cutting the others loses nothing.
            selection = self.project.events_at(at);
            cut = self.cut_by(at, &selection);
        }
        // Inside a crossfade, they only become shorter.
        cut.retain(|id| ops::covered_part(&self.project, *id, at).is_none());
        let known: HashSet<EventId> = self.project.all_events().map(|event| event.id).collect();
        // What was undone before is gone for good, and its identifiers with it.
        let undone = |(_, right): &(EventId, EventId)| !known.contains(right);
        if !self.apply(Edit::Split { at, selection }) {
            return;
        }
        self.splits.retain(|split| !undone(split));
        // The right parts are created in the order of the events that are cut.
        let mut created: Vec<EventId> =
            self.project.all_events().map(|event| event.id).filter(|id| !known.contains(id)).collect();
        created.sort_unstable();
        self.splits.extend(cut.into_iter().zip(created));
        self.follow_splits(&known);
    }

    /// Select the right part of the selected events that were split since the
    /// project only had the events of `before`.
    fn follow_splits(&mut self, before: &HashSet<EventId>) {
        for id in &mut self.selection {
            let right = self.splits.iter().find(|(left, right)| left == id && !before.contains(right));
            if let Some((_, right)) = right.filter(|(_, right)| self.project.event(*right).is_some()) {
                *id = *right;
            }
        }
    }

    /// Select the event whose split was undone instead of its right part.
    fn rejoin_splits(&mut self) {
        for id in self.selection.iter_mut().filter(|id| self.project.event(**id).is_none()) {
            if let Some((left, _)) = self.splits.iter().find(|(_, right)| right == id) {
                *id = *left;
            }
        }
    }

    /// Those of `ids`, and of their groups, that `at` cuts.
    fn cut_by(&self, at: Time, ids: &[EventId]) -> Vec<EventId> {
        let cut = |id: &EventId| self.project.event(*id).is_some_and(|event| event.start < at && at < event.end());
        self.project.expand_groups(ids).into_iter().filter(cut).collect()
    }

    /// `Alt+[` / `Alt+]`: trim the start (or the end) of the selected events
    /// to the cursor. Without a selection, the events under the cursor.
    pub fn trim_to_cursor(&mut self, now: Instant, start: bool) {
        let at = self.edit_point(now);
        let ids = self.selection_at(at);
        if ids.is_empty() {
            self.status = "Aucun événement sous le curseur".to_owned();
            return;
        }
        let cut = self.cut_by(at, &ids);
        let trimmed = if start { Edit::TrimStartTo { ids, at } } else { Edit::TrimEndTo { ids, at } };
        if self.apply(trimmed) && start && self.project.auto_ripple {
            // The trimmed event moved back to where it started: follow it.
            if let Some(event) = cut.first().and_then(|id| self.project.event(*id)) {
                self.cursor = event.start;
            }
        }
    }

    /// Freeze the picture under the cursor until the end of its event: that of
    /// the selected events, or of every video event under the cursor.
    pub fn freeze_frame(&mut self, now: Instant) {
        let at = self.edit_point(now);
        let ids = if self.selection.is_empty() {
            self.project.events_at(at)
        } else {
            self.project.expand_groups(&self.selection)
        };
        if self.apply_with("Figer l'image", move |project| ops::freeze_frame(project, &ids, at)) {
            // What was just done is to be seen, and undone by hand if need be.
            self.show_envelopes = true;
        } else {
            self.status = "Figer l'image : placez le curseur sur un clip vidéo".to_owned();
        }
    }

    /// `Delete`: the selected events, or else what the time selection holds.
    pub fn delete_selection(&mut self) {
        if self.is_range_chosen() {
            self.remove_time_selection(self.project.auto_ripple);
            return;
        }
        if self.selection.is_empty() {
            self.status = "Aucun événement sélectionné, ni plage de temps (I et O)".to_owned();
            return;
        }
        self.apply(Edit::DeleteEvents { ids: self.selection.clone() });
    }

    /// `G`.
    pub fn group_selection(&mut self) {
        self.apply(Edit::Group { ids: self.selection.clone() });
    }

    /// `U`.
    pub fn ungroup_selection(&mut self) {
        self.apply(Edit::Ungroup { ids: self.selection.clone() });
    }

    /// `M`: drop a marker at the cursor (or at the playhead while playing).
    pub fn add_marker(&mut self, now: Instant) {
        let time = self.edit_point(now);
        self.apply(Edit::AddMarker { time, label: String::new() });
    }

    /// `R`: turn the time selection into a region.
    pub fn add_region(&mut self) {
        match self.time_selection {
            Some((start, end)) => {
                self.apply(Edit::AddRegion { start, end, label: String::new() });
            }
            None => self.status = "Région : faites d'abord une sélection temporelle".to_owned(),
        }
    }

    /// `1`..`0`: move the cursor to a numbered marker.
    pub fn go_to_marker(&mut self, now: Instant, number: u32) {
        match self.project.marker_by_number(number).map(|marker| marker.time) {
            Some(time) => {
                self.seek(now, time);
                self.status = format!("Marqueur {number}");
            }
            None => self.status = format!("Pas de marqueur {number}"),
        }
    }

    /// `Ctrl+Shift+U`. A mode switch as well.
    pub fn toggle_ignore_groups(&mut self) {
        self.project.ignore_groups = !self.project.ignore_groups;
        self.status = on_off("Ignorer les groupes", self.project.ignore_groups);
    }

    /// `Ctrl+L`. Like in Vegas, this is a mode switch and not an undoable edit.
    pub fn toggle_auto_ripple(&mut self) {
        self.project.auto_ripple = !self.project.auto_ripple;
        self.status = on_off("Auto-Ripple", self.project.auto_ripple);
    }

    /// `F8`.
    pub fn toggle_snapping(&mut self) {
        self.snapping = !self.snapping;
        self.status = on_off("Aimantation", self.snapping);
    }

    /// `I`: the time selection starts at the cursor (or at the playhead while
    /// playing). It ends where it did, or at the end of the project.
    pub fn mark_in(&mut self, now: Instant) {
        let start = self.edit_point(now);
        let end = self.time_selection.map(|selection| selection.1).filter(|end| *end > start);
        self.select_time(start, end.unwrap_or_else(|| self.project.duration()));
    }

    /// `O`: the time selection ends at the cursor. It starts where it did, or
    /// at the start of the project.
    pub fn mark_out(&mut self, now: Instant) {
        let end = self.edit_point(now);
        let start = self.time_selection.map(|selection| selection.0).filter(|start| *start < end);
        self.select_time(start.unwrap_or(Time::ZERO), end);
    }

    fn select_time(&mut self, start: Time, end: Time) {
        if start < end {
            self.choose_range(start, end);
            self.status = "Sélection temporelle".to_owned();
        } else {
            self.status = "Sélection temporelle : rien à sélectionner de ce côté du curseur".to_owned();
        }
    }

    /// Select a stretch of time instead of events: what `Delete` acts on is the
    /// last thing chosen, and it is the only one highlighted.
    pub fn choose_range(&mut self, start: Time, end: Time) {
        self.time_selection = Some((start, end));
        self.selection.clear();
        self.range_chosen = true;
    }

    /// Whether `Delete` acts on the time selection. Not once an event was
    /// selected after it, even if that event is gone: a second press must not
    /// remove more than was asked for.
    pub(crate) fn is_range_chosen(&self) -> bool {
        self.range_chosen && self.time_selection.is_some() && self.selection.is_empty()
    }

    /// `Q`.
    pub fn toggle_loop(&mut self) {
        self.loop_playback = !self.loop_playback;
        self.status = on_off("Lecture en boucle", self.loop_playback);
    }

    /// `V`.
    pub fn toggle_envelopes(&mut self) {
        self.show_envelopes = !self.show_envelopes;
        self.status = on_off("Enveloppes", self.show_envelopes);
    }

    pub fn add_track(&mut self, kind: TrackKind) {
        let name = self.new_track_name(kind);
        self.apply(Edit::AddTrack { kind, name });
    }

    fn new_track_name(&self, kind: TrackKind) -> String {
        let prefix = match kind {
            TrackKind::Video => "Vidéo",
            TrackKind::Audio => "Audio",
        };
        let count = self.project.tracks.iter().filter(|track| track.kind == kind).count();
        format!("{prefix} {}", count + 1)
    }

    /// Put a track at position `to` of the list.
    pub fn move_track(&mut self, track: TrackId, to: usize) {
        self.apply_with("Déplacer la piste", move |project| ops::move_track(project, track, to));
    }

    pub fn remove_track(&mut self, track: TrackId) {
        self.apply(Edit::RemoveTrack { track });
    }

    /// Insert an adjustment event or a generated media event: on the video track
    /// at `track_index` if there is room, over the picture otherwise; at `at` or
    /// at the cursor. It lasts as long as the time selection, or five seconds
    /// without one.
    pub fn insert_generated(&mut self, content: EventContent, track_index: Option<usize>, at: Option<Time>) {
        let name = match &content {
            EventContent::Adjustment => "Réglage",
            EventContent::SolidColor { .. } => "Couleur unie",
            EventContent::Text { .. } => "Titre",
            EventContent::Media => "Média",
        };
        let length = self.time_selection.map_or(Time::from_secs(5), |(start, end)| end - start);
        // Selecting a time leaves the cursor at its end.
        let selected = self.time_selection.filter(|(_, end)| self.is_cursor_at(*end)).map(|(start, _)| start);
        let start = at.or(selected).unwrap_or(self.cursor);
        let wanted = track_index.and_then(|index| self.project.tracks.get(index));
        let wanted = wanted.filter(|track| track.kind == TrackKind::Video && track.is_free(start, start + length));
        if let Some(track) = wanted.map(|track| track.id) {
            self.apply(Edit::InsertGenerated { track, name: name.to_owned(), start, length, content });
            return;
        }
        let new_track = self.new_track_name(TrackKind::Video);
        let label = if content == EventContent::Adjustment {
            "Insérer un événement de réglage"
        } else {
            "Insérer un média généré"
        };
        self.apply_with(label, move |project| {
            ops::insert_over_picture(project, &new_track, name, start, length, content).map(|_| ())
        });
    }

    // --- Media ------------------------------------------------------------

    /// Import a media file in the background. Once it has been recognised
    /// it is added to the project media and, with a `placement`, placed on
    /// the timeline (see [`Editor::poll_media`]).
    pub fn import_media(&mut self, path: PathBuf, placement: Option<Placement>) {
        self.status = format!("Import de {}...", MediaSource::name_of(&path));
        let placement = placement.map(|Placement { at, track_index }| {
            (at, track_index.and_then(|index| self.project.tracks.get(index)).map(|track| track.id))
        });
        self.pending_imports.push((path.clone(), placement));
        self.library.import(path);
    }

    /// Handle what the media library finished since the last call; call
    /// once per frame.
    pub fn poll_media(&mut self) {
        for event in self.library.poll() {
            match event {
                LibraryEvent::Probed(asset) => self.media_probed(&asset.path, &asset.info),
                LibraryEvent::AudioReady(_) => {}
                LibraryEvent::Failed { path, error } => {
                    tracing::warn!(path = %path.display(), error, "media not read");
                    self.pending_imports.retain(|(pending, _)| *pending != path);
                    self.precompositions.forget(&path);
                    self.cancel_relinks(&path);
                    self.go_on_with_sequence(&path, Time::ZERO);
                    let in_project = self.project.media.iter().any(|media| media.path == path);
                    self.status = if in_project && self.library.get(&path).is_none() {
                        format!("Média hors ligne : {}", path.display())
                    } else if self.library.get(&path).is_some() {
                        // The next opening of the project reads it again.
                        format!("Lecture interrompue, son incomplet : {}", path.display())
                    } else {
                        format!("Import impossible : {error}")
                    };
                }
            }
        }
    }

    /// A file was recognised: do what it was imported for.
    fn media_probed(&mut self, path: &Path, info: &MediaInfo) {
        self.finish_relinks(path, info);
        import::refresh_media(&mut self.project, path, info);
        let had_video = self.project.media.iter().any(|media| is_video(media));
        let (mine, others): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.pending_imports).into_iter().partition(|(pending, _)| pending == path);
        self.pending_imports = others;
        for (path, placement) in mine {
            let info = info.clone();
            match placement {
                Some((at, track)) => {
                    let track_index = track.and_then(|track| self.project.track_index(track));
                    let placement = Placement { at, track_index };
                    self.apply_with("Insérer un média", move |project| {
                        import::place_media(project, &path, &info, placement).map(|_| ())
                    });
                }
                None if self.project.media.iter().any(|media| media.path == path) => {
                    self.status = "Ce média est déjà dans le projet".to_owned();
                }
                None => {
                    self.apply_with("Importer un média", move |project| {
                        import::register_media(project, &path, &info);
                        Ok(())
                    });
                }
            }
        }
        if self.adapt_to_first_video && !had_video {
            self.offer_settings_of(path);
        }
        self.finish_precompositions(path, info);
        let part = Part::whole(path, info);
        self.go_on_with_sequence(path, part.end - part.start);
    }

    /// Place a part of a file the media library knows on the timeline.
    pub fn insert_part(&mut self, part: &Part, placement: Placement) -> bool {
        let Some(asset) = self.library.get(&part.path) else { return false };
        let had_video = self.project.media.iter().any(|media| is_video(media));
        let (inserted, info) = (part.clone(), asset.info.clone());
        let done = self.apply_with("Insérer depuis le Trimmer", move |project| {
            import::place_part(project, &inserted, &info, placement).map(|_| ())
        });
        if done && self.adapt_to_first_video && !had_video {
            self.offer_settings_of(&part.path);
        }
        done
    }

    /// Offer to give the project the frame size and rate of the video at
    /// `path`, if they differ and it is in the project.
    fn offer_settings_of(&mut self, path: &Path) {
        let Some(media) = self.project.media.iter().find(|media| media.path == path && is_video(media)) else {
            return;
        };
        let Some(video) = &media.video else { return };
        let settings = self.project.settings.matching(video);
        if settings != self.project.settings {
            self.settings_offer = Some(SettingsOffer { video: media.name.clone(), settings });
        }
    }

    /// Answer the offer to adapt the project to its first video.
    pub fn answer_settings_offer(&mut self, accept: bool) {
        if let Some(offer) = self.settings_offer.take().filter(|_| accept) {
            self.apply(Edit::SetProjectSettings { settings: offer.settings });
        }
    }

    /// Thumbnail of the media of `event` at a position in its source, for
    /// the filmstrip of the timeline. `None` until it has been extracted.
    pub fn event_thumbnail(
        &self,
        ctx: &egui::Context,
        event: &vegars_core::Event,
        source: Time,
    ) -> Option<egui::TextureHandle> {
        let media = self.project.media(event.media?)?;
        let turns = media.video?.turns;
        // A still image has a single picture, whatever the position.
        let source = if media.duration == Time::ZERO { Time::ZERO } else { source };
        self.thumbnails.texture(ctx, &media.path, source, Some(turns))
    }

    /// Waveform peaks of the media of `event`, if it has been imported.
    pub fn peaks_for(&self, event: &vegars_core::Event) -> Option<Arc<RwLock<Peaks>>> {
        let media = self.project.media(event.media?)?;
        let asset = self.library.get(&media.path)?;
        asset.audio_stream(event.audio_stream).map(|audio| Arc::clone(&audio.peaks))
    }

    /// The selected events that live on tracks of `kind`, in selection order.
    /// Asked at each frame: they are not looked for one by one, there can be
    /// thousands of them.
    pub fn selected_of_kind(&self, kind: TrackKind) -> Vec<EventId> {
        let selected: HashSet<EventId> = self.selection.iter().copied().collect();
        let tracks = self.project.tracks.iter().filter(|track| track.kind == kind);
        let ids = tracks.flat_map(|track| track.events.iter().map(|event| event.id));
        let on_kind: HashSet<EventId> = ids.filter(|id| selected.contains(id)).collect();
        self.selection.iter().copied().filter(|id| on_kind.contains(id)).collect()
    }

    /// Tick or untick "keep the pitch" for the selected audio events: on for
    /// all of them unless they all have it already.
    pub fn toggle_preserve_pitch(&mut self) {
        let ids = self.selected_of_kind(TrackKind::Audio);
        let all_on = ids.iter().all(|id| self.project.event(*id).is_some_and(|event| event.preserve_pitch));
        if ids.is_empty() {
            self.status = "Aucun événement audio sélectionné".to_owned();
        } else {
            self.apply(Edit::SetPreservePitch { ids, preserve: !all_on });
        }
    }

    /// The sounds a command about sound acts on: those selected or, when only
    /// pictures are, those that go with them.
    pub fn target_sounds(&self) -> Vec<EventId> {
        let selected = self.selected_of_kind(TrackKind::Audio);
        if !selected.is_empty() {
            return selected;
        }
        let on_audio =
            |id: &EventId| self.project.find_event(*id).is_some_and(|(track, _)| track.kind == TrackKind::Audio);
        self.project.expand_groups(&self.selection).into_iter().filter(on_audio).collect()
    }

    // --- Selection --------------------------------------------------------

    pub fn selection(&self) -> &[EventId] {
        &self.selection
    }

    pub fn is_selected(&self, id: EventId) -> bool {
        self.selection.contains(&id)
    }

    pub fn select_only(&mut self, id: EventId) {
        self.range_chosen = false;
        self.selection = vec![id];
    }

    pub fn add_to_selection(&mut self, id: EventId) {
        self.range_chosen = false;
        if !self.is_selected(id) {
            self.selection.push(id);
        }
    }

    pub fn toggle_selected(&mut self, id: EventId) {
        self.range_chosen = false;
        match self.selection.iter().position(|selected| *selected == id) {
            Some(index) => {
                self.selection.remove(index);
            }
            None => self.selection.push(id),
        }
    }

    pub fn set_selection(&mut self, ids: Vec<EventId>) {
        self.range_chosen &= ids.is_empty();
        self.selection = ids;
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    pub fn select_all(&mut self) {
        self.range_chosen = false;
        self.selection = self.project.all_events().map(|event| event.id).collect();
    }

    fn prune_selection(&mut self) {
        let known: HashSet<EventId> = self.project.all_events().map(|event| event.id).collect();
        self.selection.retain(|id| known.contains(id));
    }

    // --- Transport --------------------------------------------------------

    pub fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    /// Signed playback rate, `0.0` when stopped.
    pub fn playback_rate(&self) -> f64 {
        self.clock.rate()
    }

    /// Position shown by the timecode and the preview: the playhead while
    /// playing, the edit cursor otherwise.
    pub fn playhead(&self, now: Instant) -> Time {
        self.clock.position(now).map_or(self.cursor, |position| position.max(Time::ZERO))
    }

    /// Where playback starts: at the cursor. Selecting a time leaves it at the
    /// end of the selection, where a loop begins again.
    fn playback_start(&self, direction: Direction) -> Time {
        match self.time_selection.filter(|_| self.loop_playback) {
            Some((start, end)) if direction == Direction::Forward && self.is_cursor_at(end) => start,
            Some((start, end)) if direction == Direction::Reverse && self.is_cursor_at(start) => end,
            _ => self.cursor,
        }
    }

    /// Whether the cursor is at `time`, that a selection may have rounded to a frame.
    fn is_cursor_at(&self, time: Time) -> bool {
        self.cursor == time || self.quantize(self.cursor) == time
    }

    /// `Space`: play, or stop and return to where playback started (the
    /// edit cursor does not move).
    pub fn toggle_play_return(&mut self, now: Instant) {
        if self.clock.is_playing() {
            self.clock.stop(now);
        } else {
            self.clock.start(now, self.playback_start(Direction::Forward), 1.0);
        }
    }

    /// `Enter`: play, or pause and leave the cursor where playback stopped.
    pub fn toggle_play_stay(&mut self, now: Instant) {
        if self.clock.is_playing() {
            self.pause(now);
        } else {
            self.clock.start(now, self.playback_start(Direction::Forward), 1.0);
        }
    }

    /// `K`: pause, leaving the cursor at the current position.
    pub fn pause(&mut self, now: Instant) {
        if let Some(position) = self.clock.stop(now) {
            self.cursor = self.quantize(position);
        }
    }

    /// `J` / `L`: shuttle at 1x, 2x, 4x.
    pub fn shuttle(&mut self, now: Instant, direction: Direction) {
        self.clock.shuttle(now, self.playback_start(direction), direction);
    }

    /// Move the cursor; playback continues from there when playing.
    pub fn seek(&mut self, now: Instant, time: Time) {
        self.cursor = time.max(Time::ZERO);
        if self.clock.is_playing() {
            self.clock.start(now, self.cursor, self.clock.rate());
        }
    }

    /// Move the cursor by a number of frames (arrow keys).
    pub fn step_frames(&mut self, now: Instant, frames: i64) {
        let rate = self.project.settings.frame_rate;
        let frame = self.playhead(now).snap_to_frame(rate).to_frames(rate) + frames;
        self.clock.stop(now);
        self.cursor = Time::from_frames(frame.max(0), rate);
    }

    /// Advance transport state; call once per frame. Playback pauses when it
    /// reaches the start of the timeline in reverse or the end of the project.
    pub fn tick(&mut self, now: Instant) {
        self.clock.sync(now, &self.project, &self.library);
        if let Some(notice) = self.clock.take_notice() {
            self.status = notice;
        }
        let (Some(position), Some(origin)) = (self.clock.position(now), self.clock.origin()) else {
            return;
        };
        let end = self.project.duration();
        let rate = self.clock.rate();
        let looping = self.time_selection.filter(|_| self.loop_playback);
        if let Some((loop_start, loop_end)) = looping {
            // Wrap around only when playback entered the selection: starting
            // after it (or before it in reverse) plays on normally.
            if rate > 0.0 && origin < loop_end && position >= loop_end {
                self.clock.start(now, loop_start, rate);
                return;
            }
            if rate < 0.0 && origin > loop_start && position <= loop_start {
                self.clock.start(now, loop_end, rate);
                return;
            }
        }
        // A loop can go on past the last event.
        let stop = looping.filter(|(_, loop_end)| origin < *loop_end).map_or(end, |(_, loop_end)| end.max(loop_end));
        if rate < 0.0 && position <= Time::ZERO {
            self.clock.stop(now);
            self.cursor = Time::ZERO;
        } else if rate > 0.0 && origin < end && position >= stop {
            self.clock.stop(now);
            self.cursor = end;
        }
    }

    /// Start, end and length of the time selection, as shown by the three
    /// time boxes. Without a selection they show the cursor and a zero length.
    pub fn selection_times(&self) -> [Time; 3] {
        match self.time_selection {
            Some((start, end)) => [start, end, end - start],
            None => [self.cursor, self.cursor, Time::ZERO],
        }
    }

    // --- Snapping ---------------------------------------------------------

    pub fn snap_threshold(&self) -> Time {
        self.view.duration_of(SNAP_PIXELS)
    }

    /// Round to the nearest project frame ("quantize to frames").
    pub fn quantize(&self, time: Time) -> Time {
        time.max(Time::ZERO).snap_to_frame(self.project.settings.frame_rate)
    }

    /// Snap targets for a drag that moves the events in `exclude`.
    pub fn snap_targets(&self, exclude: &HashSet<EventId>, with_cursor: bool) -> Vec<Time> {
        if !self.snapping {
            return Vec::new();
        }
        snap::collect_targets(&self.project, exclude, with_cursor.then_some(self.cursor))
    }

    /// Snap `time` to `targets`, falling back to the frame grid. Also
    /// returns the target that attracted it, for the snap indicator.
    pub fn snap_time(&self, time: Time, targets: &[Time]) -> (Time, Option<Time>) {
        match snap::snap(time, targets, self.snap_threshold()) {
            Some(target) => (target, Some(target)),
            None => (self.quantize(time), None),
        }
    }

    // --- Monitoring -------------------------------------------------------

    /// Stereo peak levels of the master bus (0..=1). Until the audio engine
    /// exists they are derived from the placeholder waveforms.
    pub fn master_levels(&self, now: Instant) -> [f32; 2] {
        if let Some(levels) = self.clock.levels() {
            // A clock that produces sound reports what was really played.
            return levels;
        }
        let Some(time) = self.clock.position(now) else {
            return [0.0; 2];
        };
        let mut levels = [0.0_f32; 2];
        for track in active_tracks(&self.project, TrackKind::Audio) {
            for event in track.events_at(time).filter(|event| !event.muted) {
                let gain = event_gain_at(track, event.id, time).unwrap_or(0.0);
                let amplitude = placeholder::amplitude(placeholder::content_seed(event), event.source_time_at(time));
                let level = amplitude * gain * event.level_at(time) * track.level;
                levels[0] += level * (1.0 - track.pan).min(1.0);
                levels[1] += level * (1.0 + track.pan).min(1.0);
            }
        }
        levels.map(|level| level.clamp(0.0, 1.0))
    }
}

/// Whether a media is a video, and not a sound or a still image.
fn is_video(media: &MediaSource) -> bool {
    media.video.is_some() && media.duration > Time::ZERO
}

/// Whether two states of a project hold the same content. Tracks are
/// copy-on-write, so this compares a few pointers rather than every event.
pub fn same_content(a: &Project, b: &Project) -> bool {
    a.luts == b.luts
        && crate::audio::same_tracks(a, b)
        && a.markers == b.markers
        && a.regions == b.regions
        && a.settings == b.settings
        && a.master == b.master
        && a.media
            .iter()
            .map(|media| (&media.path, media.video))
            .eq(b.media.iter().map(|media| (&media.path, media.video)))
}

/// Tracks of `kind` that are heard/seen once mute and solo are applied,
/// from top to bottom.
pub fn active_tracks(project: &Project, kind: TrackKind) -> impl Iterator<Item = &Track> {
    let any_solo = project.tracks.iter().any(|t| t.kind == kind && t.solo);
    project
        .tracks
        .iter()
        .map(|track| track.as_ref())
        .filter(move |t| t.kind == kind && !t.mute && (!any_solo || t.solo))
}

fn on_off(name: &str, enabled: bool) -> String {
    format!("{name} {}", if enabled { "activé" } else { "désactivé" })
}

/// French name of an undo label coming from the core.
fn label_fr(label: &str) -> &str {
    match label {
        "Add Track" => "Ajouter une piste",
        "Delete Track" => "Supprimer la piste",
        "Duplicate Track" => "Dupliquer la piste",
        "Rename Track" => "Renommer la piste",
        "Track Color" => "Couleur de la piste",
        "Track Pan" => "Panoramique de la piste",
        "Insert Track Envelope" => "Insérer une enveloppe de piste",
        "Delete Track Envelope" => "Supprimer l'enveloppe de piste",
        "Track Envelope" => "Enveloppe de piste",
        "Track FX" => "Effets de la piste",
        "Master Bus" => "Bus master",
        "Relink Media" => "Relocaliser un média",
        "Project Properties" => "Propriétés du projet",
        "Reverse" => "Inverser",
        "Reset Rate" => "Vitesse 1.0x",
        "Insert Velocity Envelope" => "Insérer une enveloppe de vélocité",
        "Delete Velocity Envelope" => "Supprimer l'enveloppe de vélocité",
        "Velocity" => "Vélocité",
        "Delete Velocity Point" => "Supprimer le point de vélocité",
        "Preserve Pitch" => "Conserver la hauteur",
        "Mute Event" => "Couper le son du clip",
        "Unmute Event" => "Rétablir le son du clip",
        "Event Channels" => "Canal du clip",
        "Slip" => "Glisser le contenu",
        "Event Level" => "Niveau de l'événement",
        "Envelope Point" => "Point d'enveloppe",
        "Delete Envelope Point" => "Supprimer le point d'enveloppe",
        "Reset Level" => "Réinitialiser le niveau",
        "Insert Adjustment Event" => "Insérer un événement de réglage",
        "Insert Generated Media" => "Insérer un média généré",
        "Generated Media Properties" => "Propriétés du média généré",
        "Event FX" => "Effets de l'événement",
        "Event FX Keyframe" => "Point clé d'effet",
        "Delete Event FX Keyframe" => "Supprimer le point clé d'effet",
        "Pan/Crop" => "Recadrage (Pan/Crop)",
        "Pan/Crop Keyframe" => "Point clé de recadrage",
        "Delete Pan/Crop Keyframe" => "Supprimer le point clé de recadrage",
        "Mute Track" => "Muet",
        "Solo Track" => "Solo",
        "Track Level" => "Niveau de piste",
        "Insert Event" => "Insérer un événement",
        "Delete Events" => "Supprimer",
        "Split" => "Découper",
        "Move Events" => "Déplacer",
        "Trim Event" => "Rogner",
        "Trim Start" => "Rogner le début",
        "Trim End" => "Rogner la fin",
        "Stretch Event" => "Étirer",
        "Fade In" => "Fondu d'entrée",
        "Fade Out" => "Fondu de sortie",
        "Fade Curve" => "Courbe de fondu",
        "Transition" => "Transition",
        "Delete Transition" => "Supprimer la transition",
        "Track Blend Mode" => "Mode de fusion de la piste",
        "Group" => "Grouper",
        "Remove From Group" => "Dégrouper",
        "Insert Marker" => "Insérer un marqueur",
        "Delete Marker" => "Supprimer le marqueur",
        "Insert Region" => "Insérer une région",
        "Delete Region" => "Supprimer la région",
        "Move Marker" => "Déplacer le marqueur",
        "Rename Marker" => "Renommer le marqueur",
        "Move Region" => "Déplacer la région",
        "Resize Region" => "Redimensionner la région",
        "Rename Region" => "Renommer la région",
        other => other,
    }
}

/// French description of an edit error for the status bar.
pub(crate) fn describe(error: &EditError) -> String {
    match error {
        EditError::MediaKindMismatch => "ce fichier n'a ni l'image ni le son du média à remplacer".to_owned(),
        EditError::MediaInUse(_) => "un événement utilise encore ce média".to_owned(),
        EditError::InvalidSettings(_) => "ces propriétés ne sont pas utilisables".to_owned(),
        EditError::DuckedFromOutside => "sélectionnez aussi la voix dont dépend le ducking d'une piste".to_owned(),
        EditError::NothingToDo(_) => "rien à faire ici".to_owned(),
        EditError::SplitOutsideEvent(_) => "le curseur n'est pas dans l'événement".to_owned(),
        EditError::InvalidLength => "longueur invalide".to_owned(),
        EditError::InvalidRange => "plage invalide".to_owned(),
        EditError::InvalidRate(rate) => format!("vitesse {rate:.2}x hors limites (0,25x à 4x)"),
        EditError::TrackOutOfRange => "pas de piste à cet endroit".to_owned(),
        EditError::TrackKindMismatch => "piste de type différent".to_owned(),
        EditError::EventNotFound(_)
        | EditError::MediaNotFound(_)
        | EditError::TrackNotFound(_)
        | EditError::MarkerNotFound(_)
        | EditError::RegionNotFound(_) => "élément introuvable".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use vegars_core::{EventSpec, VideoStreamInfo};

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn after(start: Instant, seconds: f64) -> Instant {
        start + Duration::from_secs_f64(seconds)
    }

    fn editor_with_clip() -> (Editor, EventId) {
        let mut editor = Editor::default();
        let track = editor.project.tracks[0].id;
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::ZERO,
            length: secs(10.0),
            source_offset: Time::ZERO,
        };
        let id = editor.project.add_event(track, spec).unwrap();
        (editor, id)
    }

    fn video_info(width: u32, height: u32, frame_rate: FrameRate) -> MediaInfo {
        let video = Some(VideoStreamInfo::new(width, height, frame_rate));
        MediaInfo { duration: secs(10.0), video, audio: Vec::new(), main_audio: None }
    }

    /// Import `path` as if the library had recognised it as `info`.
    fn import_as(editor: &mut Editor, path: &str, info: &MediaInfo) {
        editor.pending_imports.push((PathBuf::from(path), Some((Time::ZERO, None))));
        editor.media_probed(Path::new(path), info);
    }

    #[test]
    fn a_dropped_file_goes_to_its_track_wherever_it_is_by_then() {
        let info = video_info(1920, 1080, FrameRate::FPS_25);
        let mut editor = Editor::default();
        editor.add_track(TrackKind::Video);
        let wanted = editor.project.tracks[1].id;
        let drop = |editor: &mut Editor| {
            let path = PathBuf::from("Z:/vegars/lent.mp4");
            editor.import_media(path.clone(), Some(Placement { at: Time::ZERO, track_index: Some(1) }));
            path
        };
        // Another track is added above while the file is read.
        let path = drop(&mut editor);
        editor.add_track(TrackKind::Video);
        editor.media_probed(&path, &info);
        assert_eq!(editor.project.track(wanted).unwrap().events.len(), 1);
        // Or the track is removed: the file goes where any other would.
        let path = drop(&mut editor);
        let gone = editor.project.tracks[1].id;
        editor.remove_track(gone);
        editor.media_probed(&path, &info);
        assert_eq!(editor.project.all_events().count(), 2);
    }

    #[test]
    fn a_restored_backup_is_unsaved_work_on_its_project() {
        let dir = std::env::temp_dir().join(format!("vegars-restore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (film, backup) = (dir.join("film.vrs"), dir.join("film.vrs.bak"));
        let mut editor = Editor::default();
        assert!(editor.save_project(film.clone()));
        editor.generate_test_clips();
        persist::save(&editor.project, &backup).unwrap();

        let mut editor = Editor::default();
        assert!(!editor.restore_backup(&dir.join("absent.vrs.bak"), None, Instant::now()));
        assert!(!editor.is_dirty() && editor.project_path.is_none());

        assert!(editor.restore_backup(&backup, Some(film.clone()), Instant::now()));
        assert_eq!(editor.project.all_events().count(), 8);
        assert_eq!(editor.project_path, Some(film.clone()));
        assert!(editor.is_dirty());
        assert!(editor.save_project(film.clone()));
        assert!(!editor.is_dirty());
        assert_eq!(persist::load(&film).unwrap().all_events().count(), 8);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_first_video_offers_to_adapt_the_project() {
        let mut editor = Editor::default();
        let before = editor.project.settings;
        // Neither a photo nor a sound says what the project should be.
        let photo = MediaInfo { duration: Time::ZERO, ..video_info(4000, 3000, FrameRate::FPS_25) };
        import_as(&mut editor, "photo.png", &photo);
        import_as(&mut editor, "voix.wav", &MediaInfo { video: None, ..photo });
        assert_eq!(editor.settings_offer, None);

        import_as(&mut editor, "obs.mkv", &video_info(2560, 1440, FrameRate::FPS_60));
        let offer = editor.settings_offer.clone().unwrap();
        assert_eq!(offer.video, "obs.mkv");
        // Nothing changes until the user agrees, and it can be undone.
        assert_eq!(editor.project.settings, before);
        editor.answer_settings_offer(true);
        let adapted = editor.project.settings;
        assert_eq!((adapted.width, adapted.height, adapted.frame_rate), (2560, 1440, FrameRate::FPS_60));
        assert_eq!(editor.settings_offer, None);
        editor.undo();
        assert_eq!(editor.project.settings, before);

        // Only the first video counts.
        import_as(&mut editor, "autre.mp4", &video_info(1280, 720, FrameRate::FPS_30));
        assert_eq!(editor.settings_offer, None);
    }

    #[test]
    fn the_offer_is_only_made_when_useful_and_wanted() {
        let mut editor = Editor::default();
        import_as(&mut editor, "pareil.mp4", &video_info(1920, 1080, FrameRate::FPS_25));
        assert_eq!(editor.settings_offer, None);

        let mut editor = Editor { adapt_to_first_video: false, ..Editor::default() };
        import_as(&mut editor, "obs.mkv", &video_info(2560, 1440, FrameRate::FPS_60));
        assert_eq!(editor.settings_offer, None);

        let mut editor = Editor::default();
        import_as(&mut editor, "obs.mkv", &video_info(2560, 1440, FrameRate::FPS_60));
        editor.answer_settings_offer(false);
        assert_eq!((editor.project.settings.width, &editor.settings_offer), (1920, &None));
        // An offer does not outlive its project.
        let mut editor = Editor::default();
        import_as(&mut editor, "obs.mkv", &video_info(2560, 1440, FrameRate::FPS_60));
        editor.new_project(Instant::now());
        assert_eq!(editor.settings_offer, None);
    }

    #[test]
    fn a_new_project_keeps_the_clock_and_forgets_the_rest() {
        let (mut editor, id) = editor_with_clip();
        let t0 = Instant::now();
        editor.select_only(id);
        editor.apply(Edit::SetFadeIn { id, length: secs(1.0) });
        editor.toggle_play_return(t0);

        editor.new_project(after(t0, 1.0));

        assert!(!editor.is_playing());
        assert_eq!(editor.project.all_events().count(), 0);
        assert!(editor.selection().is_empty());
        assert_eq!(editor.undo_label(), None);
        assert_eq!(editor.project.tracks.len(), 2);
    }

    #[test]
    fn a_failed_import_is_reported_and_forgotten() {
        let mut editor = Editor::default();
        let placement = Placement { at: Time::ZERO, track_index: None };

        editor.import_media(PathBuf::from("Z:/vegars/missing.mp4"), Some(placement));
        assert!(editor.status.starts_with("Import de missing.mp4"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !editor.status.starts_with("Import impossible") {
            assert!(Instant::now() < deadline, "the import never failed");
            editor.poll_media();
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(editor.pending_imports.is_empty());
        assert!(editor.project.media.is_empty());
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn projects_are_saved_and_reopened() {
        let (mut editor, id) = editor_with_clip();
        let now = Instant::now();
        editor.apply(Edit::SetFadeIn { id, length: secs(2.0) });
        let path = std::env::temp_dir().join(format!("vegars-editor-test-{}.vrs", std::process::id()));

        assert!(editor.save_project(path.clone()));
        let saved = editor.project.clone();
        assert_eq!(saved.name, format!("vegars-editor-test-{}", std::process::id()));
        assert_eq!(editor.project_path.as_deref(), Some(path.as_path()));

        // Change things, then reopen: the saved state is back and the history is fresh.
        editor.delete_selection();
        editor.select_only(id);
        editor.delete_selection();
        editor.cursor = secs(4.0);
        assert!(editor.open_project(&path, now));
        std::fs::remove_file(&path).unwrap();

        assert_eq!(editor.project, saved);
        assert_eq!(editor.undo_label(), None);
        assert!(editor.selection().is_empty());
        assert_eq!(editor.cursor, Time::ZERO);
        assert!(editor.status.starts_with("Projet ouvert"));
    }

    #[test]
    fn a_project_copied_or_renamed_has_the_name_of_its_file() {
        let dir = std::env::temp_dir().join(format!("vegars-renamed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut editor = Editor::default();
        assert!(editor.save_project(dir.join("film.vrs")));
        for copy in ["film court.VRS", "film.vrs.bak"] {
            std::fs::copy(dir.join("film.vrs"), dir.join(copy)).unwrap();
        }
        let mut name_of = |file: &str| {
            assert!(editor.open_project(&dir.join(file), Instant::now()) && !editor.is_dirty());
            editor.project.name.clone()
        };
        assert_eq!([name_of("film court.VRS"), name_of("film.vrs.bak")], ["film court", "film"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_project_is_dirty_until_saved_or_undone() {
        let (mut editor, id) = editor_with_clip();
        // `editor_with_clip` added its event behind the editor's back.
        assert!(editor.is_dirty());
        let path = std::env::temp_dir().join(format!("vegars-editor-dirty-{}.vrs", std::process::id()));
        assert!(editor.save_project(path.clone()));
        assert!(!editor.is_dirty());

        editor.apply(Edit::SetFadeIn { id, length: secs(1.0) });
        assert!(editor.is_dirty());
        editor.undo();
        assert!(!editor.is_dirty());

        let settings = ProjectSettings { width: 1280, height: 720, ..editor.project.settings };
        editor.apply(Edit::SetProjectSettings { settings });
        assert!(editor.is_dirty());
        editor.undo();
        assert!(!editor.is_dirty());

        editor.cursor = secs(2.0);
        editor.add_marker(Instant::now());
        assert!(editor.is_dirty());
        assert!(editor.save_project(path.clone()));
        assert!(!editor.is_dirty());

        // Moving the cursor or the view is not a change to the project.
        editor.cursor = secs(5.0);
        editor.view.pixels_per_second = 10.0;
        editor.toggle_snapping();
        assert!(!editor.is_dirty());

        editor.delete_selection();
        editor.select_only(id);
        editor.delete_selection();
        assert!(editor.is_dirty());
        assert!(editor.open_project(&path, Instant::now()));
        std::fs::remove_file(&path).unwrap();
        assert!(!editor.is_dirty());
        editor.new_project(Instant::now());
        assert!(!editor.is_dirty());
    }

    #[test]
    fn opening_a_broken_file_keeps_the_current_project() {
        let (mut editor, _) = editor_with_clip();
        let before = editor.project.clone();
        let path = std::env::temp_dir().join(format!("vegars-editor-broken-{}.vrs", std::process::id()));
        std::fs::write(&path, "not a project").unwrap();

        let opened = editor.open_project(&path, Instant::now());
        std::fs::remove_file(&path).unwrap();

        assert!(!opened);
        assert_eq!(editor.project, before);
        assert_eq!(editor.project_path, None);
        assert!(editor.status.starts_with("Ouverture impossible"));
    }

    #[test]
    fn trimming_to_the_cursor_uses_the_selection_or_what_is_under_it() {
        let (mut editor, id) = editor_with_clip();
        let now = Instant::now();
        let span = |editor: &Editor| {
            let event = editor.project.event(id).unwrap();
            (event.start, event.end())
        };

        // Nothing selected: the event under the cursor is trimmed.
        editor.cursor = secs(2.0);
        editor.trim_to_cursor(now, true);
        assert_eq!(span(&editor), (secs(2.0), secs(10.0)));
        assert_eq!(editor.undo_label().as_deref(), Some("Rogner le début"));

        editor.select_only(id);
        editor.cursor = secs(8.0);
        editor.trim_to_cursor(now, false);
        assert_eq!(span(&editor), (secs(2.0), secs(8.0)));

        // Outside any event there is nothing to trim.
        editor.clear_selection();
        editor.cursor = secs(30.0);
        editor.trim_to_cursor(now, true);
        assert_eq!(editor.status, "Aucun événement sous le curseur");
        assert_eq!(span(&editor), (secs(2.0), secs(8.0)));
    }

    #[test]
    fn with_auto_ripple_the_cursor_follows_the_trimmed_start() {
        let (mut editor, id) = editor_with_clip();
        editor.project.auto_ripple = true;
        editor.select_only(id);
        editor.cursor = secs(4.0);

        editor.trim_to_cursor(Instant::now(), true);

        let event = editor.project.event(id).unwrap();
        assert_eq!((event.start, event.length, event.source_offset), (Time::ZERO, secs(6.0), secs(4.0)));
        assert_eq!(editor.cursor, Time::ZERO);
    }

    #[test]
    fn keeping_the_pitch_is_toggled_for_the_selected_audio_events() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let picture = editor.project.tracks[0].events[0].id;
        let sounds: Vec<EventId> = editor.project.tracks[1].events.iter().take(2).map(|event| event.id).collect();
        let kept = |editor: &Editor, id| editor.project.event(id).unwrap().preserve_pitch;

        editor.set_selection(vec![picture, sounds[0], sounds[1]]);
        assert_eq!(editor.selected_of_kind(TrackKind::Audio), sounds);
        editor.toggle_preserve_pitch();
        assert!(!kept(&editor, sounds[0]) && !kept(&editor, sounds[1]) && kept(&editor, picture));

        // A mixed selection is brought back on as a whole.
        editor.set_selection(vec![sounds[0]]);
        editor.toggle_preserve_pitch();
        editor.set_selection(sounds.clone());
        editor.toggle_preserve_pitch();
        assert!(kept(&editor, sounds[0]) && kept(&editor, sounds[1]));

        editor.set_selection(vec![picture]);
        editor.toggle_preserve_pitch();
        assert_eq!(editor.status, "Aucun événement audio sélectionné");
    }

    #[test]
    fn default_project_has_one_video_and_one_audio_track() {
        let editor = Editor::default();
        let kinds: Vec<TrackKind> = editor.project.tracks.iter().map(|t| t.kind).collect();
        assert_eq!(kinds, vec![TrackKind::Video, TrackKind::Audio]);
    }

    #[test]
    fn split_acts_at_the_cursor_and_is_undoable() {
        let (mut editor, _) = editor_with_clip();
        editor.cursor = secs(4.0);

        editor.split(Instant::now());
        assert_eq!(editor.project.all_events().count(), 2);
        assert_eq!(editor.status, "Découper");

        editor.undo();
        assert_eq!(editor.project.all_events().count(), 1);
        editor.redo();
        assert_eq!(editor.project.all_events().count(), 2);
    }

    #[test]
    fn freezing_acts_on_the_picture_under_the_cursor() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.show_envelopes = false;
        editor.cursor = secs(2.0);
        editor.freeze_frame(Instant::now());
        let frozen = |editor: &Editor| editor.project.all_events().filter(|event| !event.velocity.is_empty()).count();
        assert_eq!((frozen(&editor), editor.show_envelopes), (1, true));
        let event = &editor.project.tracks[0].events[0];
        assert_eq!((event.velocity_at(secs(1.0)), event.velocity_at(secs(3.0))), (1.0, 0.0));
        editor.undo();
        assert_eq!(frozen(&editor), 0);

        editor.cursor = secs(500.0);
        editor.freeze_frame(Instant::now());
        assert!(editor.status.contains("placez le curseur"), "{}", editor.status);
    }

    #[test]
    fn cutting_again_goes_on_along_the_same_clip() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let [picture, _] = [0, 1].map(|track| editor.project.tracks[track].events[0].id);
        editor.select_only(picture);
        for cut in [2.0, 4.0] {
            editor.cursor = secs(cut);
            editor.split(Instant::now());
        }
        // Three parts of the picture and of its sound; the last one is selected.
        let ends = |editor: &Editor, track: usize| -> Vec<Time> {
            editor.project.tracks[track].events[..3].iter().map(|event| event.end()).collect()
        };
        assert_eq!([ends(&editor, 0), ends(&editor, 1)], [[2.0, 4.0, 6.0].map(secs), [2.0, 4.0, 6.0].map(secs)]);
        assert_eq!(editor.selection(), [editor.project.tracks[0].events[2].id]);

        // Somewhere else, what is under the cursor counts; the selection stays.
        let before = editor.selection().to_vec();
        editor.cursor = secs(8.0);
        editor.split(Instant::now());
        assert_eq!(editor.project.all_events().count(), 8 + 6);
        assert_eq!(editor.selection(), before);
        editor.trim_to_cursor(Instant::now(), false);
        assert!(editor.status.contains("Aucun") || editor.status.contains("Rogner"), "{}", editor.status);
    }

    /// A video track with a clip per `(start, length)`, in seconds, all from
    /// the same file.
    fn editor_with_takes(takes: &[(f64, f64)]) -> (Editor, Vec<EventId>) {
        let mut editor = Editor::default();
        editor.add_track(TrackKind::Video);
        let track = editor.project.tracks[0].id;
        let add = |(start, length): &(f64, f64)| {
            let spec = EventSpec {
                name: "prise.mp4".into(),
                media: None,
                start: secs(*start),
                length: secs(*length),
                source_offset: Time::ZERO,
            };
            editor.project.add_event(track, spec).unwrap()
        };
        let ids = takes.iter().map(add).collect();
        (editor, ids)
    }

    /// Start and end of each clip of the first track, in seconds.
    fn spans(editor: &Editor) -> Vec<(f64, f64)> {
        let events = &editor.project.tracks[0].events;
        events.iter().map(|event| (event.start.as_secs_f64(), event.end().as_secs_f64())).collect()
    }

    #[test]
    fn commands_act_right_on_a_cut_that_falls_between_two_frames() {
        let now = Instant::now();
        // At 25 fps, the nearest frame is after the first cut, and before the second one.
        for cut in [12.345, 12.335] {
            let at_the_cut = || {
                let (mut editor, ids) = editor_with_takes(&[(0.0, cut), (cut, 10.0)]);
                editor.go_to_cut(now, true);
                assert_eq!(editor.cursor, secs(cut));
                (editor, ids)
            };
            let whole = [(0.0, cut), (cut, cut + 10.0)];
            let (mut editor, ids) = at_the_cut();
            editor.split(now);
            assert_eq!(spans(&editor), whole, "split");
            for (selected, start) in [(0, false), (1, true)] {
                editor.select_only(ids[selected]);
                editor.trim_to_cursor(now, start);
                assert_eq!(spans(&editor), whole, "trim");
            }
            editor.add_marker(now);
            assert_eq!(editor.project.markers[0].time, secs(cut));
            let (mut editor, ids) = at_the_cut();
            editor.select_only(ids[1]);
            editor.freeze_frame(now);
            let frozen = [0, 1].map(|index| !editor.project.event(ids[index]).unwrap().velocity.is_empty());
            assert_eq!(frozen, [false, true], "{}", editor.status);
        }
        // Anywhere else, on the nearest frame.
        let (mut editor, _) = editor_with_takes(&[(0.0, 10.0)]);
        editor.cursor = secs(5.015);
        editor.split(now);
        assert_eq!(spans(&editor), [(0.0, 5.0), (5.0, 10.0)]);
    }

    #[test]
    fn at_the_edge_of_the_selected_clip_the_others_are_cut_but_not_trimmed() {
        let now = Instant::now();
        // On a frame, and between two frames, closer to the one before or after.
        for cut in [12.32, 12.335, 12.345] {
            let (mut editor, ids) = editor_with_takes(&[(0.0, cut), (cut, 10.0)]);
            let music = editor.project.tracks.last().unwrap().id;
            let spec = EventSpec {
                name: "musique".into(),
                media: None,
                start: Time::ZERO,
                length: secs(60.0),
                source_offset: Time::ZERO,
            };
            let music = editor.project.add_event(music, spec).unwrap();
            editor.go_to_cut(now, true);
            let before = editor.project.clone();
            for selected in [ids[0], ids[1]] {
                editor.select_only(selected);
                for start in [true, false] {
                    editor.trim_to_cursor(now, start);
                    assert!(editor.project == before, "{cut}: {}", editor.status);
                }
                editor.split(now);
                assert_eq!(editor.project.event(music).unwrap().end(), secs(cut), "{}", editor.status);
                assert_eq!(editor.project.all_events().count(), 4);
                assert_eq!(editor.selection(), [selected]);
                editor.undo();
            }
            // Inside the selected clip, it is cut alone, then the others with a second S.
            editor.cursor = secs(5.0);
            editor.select_only(ids[0]);
            editor.split(now);
            assert_eq!(editor.project.event(music).unwrap().end(), secs(60.0));
            editor.split(now);
            assert_eq!(editor.project.event(music).unwrap().end(), secs(5.0), "{}", editor.status);
        }
    }

    #[test]
    fn what_lies_from_cut_to_cut_is_removed_whole() {
        let (mut editor, _) = editor_with_takes(&[(0.0, 12.345), (12.345, 9.99), (22.335, 10.0)]);
        let now = Instant::now();
        editor.go_to_cut(now, true);
        editor.mark_in(now);
        editor.go_to_cut(now, true);
        editor.mark_out(now);
        editor.delete_and_close();
        assert_eq!(spans(&editor), [(0.0, 12.345), (12.345, 22.345)]);
    }

    #[test]
    fn the_selection_follows_splits_that_are_undone_and_redone() {
        let (mut editor, ids) = editor_with_takes(&[(0.0, 20.0)]);
        editor.select_only(ids[0]);
        for cut in [5.0, 10.0] {
            editor.cursor = secs(cut);
            editor.split(Instant::now());
        }
        let starts = |editor: &Editor| -> Vec<Time> {
            editor.selection().iter().map(|id| editor.project.event(*id).unwrap().start).collect()
        };
        assert_eq!(starts(&editor), [secs(10.0)]);
        editor.undo();
        assert_eq!(starts(&editor), [secs(5.0)]);
        editor.undo();
        assert_eq!(editor.selection(), ids);
        editor.redo();
        assert_eq!(starts(&editor), [secs(5.0)]);
        editor.redo();
        assert_eq!(starts(&editor), [secs(10.0)]);
    }

    #[test]
    fn a_split_never_selects_a_neighbour() {
        // The second take starts where the first one is cut.
        let (mut editor, ids) = editor_with_takes(&[(0.0, 10.0), (5.0, 3.0)]);
        editor.select_only(ids[0]);
        editor.cursor = secs(5.0);
        editor.split(Instant::now());
        let selected = editor.project.event(editor.selection()[0]).unwrap();
        assert!(selected.id != ids[1] && selected.end() == secs(10.0));
    }

    #[test]
    fn splitting_inside_a_crossfade_keeps_the_selection_on_its_clips() {
        let (mut editor, ids) = editor_with_takes(&[(0.0, 10.0), (8.0, 10.0)]);
        let title = editor.project.add_track(TrackKind::Video, "Titre");
        let spec = EventSpec {
            name: "titre".into(),
            media: None,
            start: secs(0.0),
            length: secs(20.0),
            source_offset: Time::ZERO,
        };
        let title = editor.project.add_event(title, spec).unwrap();
        editor.select_all();
        editor.cursor = secs(9.0);
        editor.split(Instant::now());
        // Only the title has a right part.
        assert!(editor.selection().contains(&ids[0]) && editor.selection().contains(&ids[1]));
        assert!(!editor.selection().contains(&title));
        assert_eq!(editor.project.all_events().count(), 4);
        editor.undo();
        assert!(editor.selection().contains(&title));
    }

    #[test]
    fn trimming_what_is_under_the_cursor_leaves_the_cursor_there() {
        let (mut editor, ids) = editor_with_takes(&[(10.0, 10.0), (100.0, 5.0)]);
        editor.toggle_auto_ripple();
        editor.select_only(ids[1]);
        editor.cursor = secs(15.0);
        editor.trim_to_cursor(Instant::now(), true);
        assert_eq!(editor.cursor, secs(10.0));
        assert_eq!(editor.project.event(ids[1]).unwrap().start, secs(95.0));
    }

    #[test]
    fn undoing_an_edit_leaves_the_switches_alone() {
        let mut editor = Editor::default();
        editor.toggle_auto_ripple();
        editor.add_marker(Instant::now());
        editor.toggle_auto_ripple();
        editor.project.ripple_scope = vegars_core::RippleScope::AllTracks;
        editor.project.name = "Film".to_owned();
        editor.undo();
        let state =
            |editor: &Editor| (editor.project.auto_ripple, editor.project.ripple_scope, editor.project.name.clone());
        let expected = (false, vegars_core::RippleScope::AllTracks, "Film".to_owned());
        assert!(editor.project.markers.is_empty());
        assert_eq!(state(&editor), expected);
        editor.redo();
        assert_eq!((editor.project.markers.len(), state(&editor)), (1, expected));
    }

    #[test]
    fn failed_edits_are_reported_not_recorded() {
        let (mut editor, _) = editor_with_clip();
        editor.cursor = secs(50.0);

        editor.split(Instant::now());

        assert!(editor.status.starts_with("Découper : "));
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn deleting_prunes_the_selection() {
        let (mut editor, id) = editor_with_clip();
        editor.select_only(id);

        editor.delete_selection();

        assert!(editor.selection().is_empty());
        assert_eq!(editor.project.all_events().count(), 0);
    }

    #[test]
    fn thousands_of_selected_events_are_sorted_out_at_once() {
        let takes: Vec<(f64, f64)> = (0..30_000).map(|index| (f64::from(index), 1.0)).collect();
        let (mut editor, ids) = editor_with_takes(&takes);
        editor.select_all();
        let track = editor.project.tracks[0].id;
        // What a frame does while a slider is dragged.
        let quickest = (0..5).map(|step| {
            let start = Instant::now();
            assert_eq!(editor.selected_of_kind(TrackKind::Video), ids);
            editor.apply_live(Edit::SetTrackLevel { track, level: step as f32 / 10.0 }, 1);
            start.elapsed()
        });
        // Looked for one by one, they take seconds. The limit is far from both: the
        // computer can be slow or busy.
        assert!(quickest.min().unwrap() < Duration::from_millis(400));
    }

    #[test]
    fn selection_toggles() {
        let (mut editor, id) = editor_with_clip();
        editor.toggle_selected(id);
        assert!(editor.is_selected(id));
        editor.add_to_selection(id);
        assert_eq!(editor.selection().len(), 1);
        editor.toggle_selected(id);
        assert!(!editor.is_selected(id));
    }

    #[test]
    fn space_returns_to_the_cursor() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();
        editor.cursor = secs(2.0);

        editor.toggle_play_return(t0);
        assert!(editor.is_playing());
        assert_eq!(editor.playhead(after(t0, 3.0)), secs(5.0));

        editor.toggle_play_return(after(t0, 3.0));
        assert!(!editor.is_playing());
        assert_eq!(editor.playhead(after(t0, 3.0)), secs(2.0));
    }

    #[test]
    fn enter_leaves_the_cursor_where_playback_stopped() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();
        editor.cursor = secs(2.0);

        editor.toggle_play_stay(t0);
        editor.toggle_play_stay(after(t0, 3.0));

        assert!(!editor.is_playing());
        assert_eq!(editor.cursor, secs(5.0));
    }

    #[test]
    fn jkl_shuttle_and_pause() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();
        editor.cursor = secs(4.0);

        editor.shuttle(t0, Direction::Forward);
        editor.shuttle(t0, Direction::Forward);
        assert_eq!(editor.playback_rate(), 2.0);
        editor.shuttle(after(t0, 1.0), Direction::Reverse);
        assert_eq!(editor.playback_rate(), -1.0);
        editor.pause(after(t0, 2.0));

        // 1 s forward at 2x, then 1 s backward at 1x.
        assert_eq!(editor.cursor, secs(5.0));
    }

    #[test]
    fn playback_pauses_at_both_ends_of_the_project() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();

        editor.cursor = secs(8.0);
        editor.toggle_play_return(t0);
        editor.tick(after(t0, 5.0));
        assert!(!editor.is_playing());
        assert_eq!(editor.cursor, secs(10.0));

        editor.cursor = secs(1.0);
        editor.shuttle(t0, Direction::Reverse);
        editor.tick(after(t0, 5.0));
        assert!(!editor.is_playing());
        assert_eq!(editor.cursor, Time::ZERO);
    }

    #[test]
    fn loop_playback_wraps_around_the_time_selection() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();
        editor.time_selection = Some((secs(2.0), secs(4.0)));
        editor.toggle_loop();
        editor.cursor = secs(3.0);

        editor.toggle_play_return(t0);
        editor.tick(after(t0, 0.5));
        assert_eq!(editor.playhead(after(t0, 0.5)), secs(3.5));
        // Reaching the end of the selection jumps back to its start.
        editor.tick(after(t0, 1.0));
        assert!(editor.is_playing());
        assert_eq!(editor.playhead(after(t0, 1.5)), secs(2.5));

        // In reverse the loop wraps the other way.
        editor.shuttle(after(t0, 1.5), Direction::Reverse);
        editor.tick(after(t0, 2.0));
        assert_eq!(editor.playhead(after(t0, 2.5)), secs(3.5));

        // With the loop off, playback runs through the selection.
        editor.toggle_loop();
        editor.shuttle(after(t0, 2.5), Direction::Forward);
        editor.tick(after(t0, 4.0));
        assert_eq!(editor.playhead(after(t0, 4.0)), secs(5.0));
    }

    #[test]
    fn playback_started_after_the_loop_is_not_captured() {
        let (mut editor, _) = editor_with_clip();
        let t0 = Instant::now();
        editor.time_selection = Some((secs(2.0), secs(4.0)));
        editor.toggle_loop();
        editor.cursor = secs(6.0);

        editor.toggle_play_return(t0);
        editor.tick(after(t0, 1.0));

        assert_eq!(editor.playhead(after(t0, 1.0)), secs(7.0));
    }

    #[test]
    fn time_boxes_show_the_selection_or_the_cursor() {
        let (mut editor, _) = editor_with_clip();
        editor.cursor = secs(3.0);
        assert_eq!(editor.selection_times(), [secs(3.0), secs(3.0), Time::ZERO]);
        editor.time_selection = Some((secs(2.0), secs(6.5)));
        assert_eq!(editor.selection_times(), [secs(2.0), secs(6.5), secs(4.5)]);
    }

    #[test]
    fn markers_regions_and_navigation() {
        let (mut editor, _) = editor_with_clip();
        let now = Instant::now();
        editor.cursor = secs(3.0);
        editor.add_marker(now);
        editor.cursor = Time::ZERO;

        editor.go_to_marker(now, 1);
        assert_eq!(editor.cursor, secs(3.0));
        editor.go_to_marker(now, 7);
        assert_eq!(editor.status, "Pas de marqueur 7");

        editor.add_region();
        assert!(editor.project.regions.is_empty());
        editor.time_selection = Some((secs(1.0), secs(2.0)));
        editor.add_region();
        assert_eq!(editor.project.regions.len(), 1);
    }

    #[test]
    fn mode_toggles_are_not_undoable() {
        let mut editor = Editor::default();
        editor.toggle_auto_ripple();
        editor.toggle_snapping();
        assert!(editor.project.auto_ripple);
        assert!(!editor.snapping);
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn snapping_can_be_disabled() {
        let (mut editor, _) = editor_with_clip();
        editor.view.pixels_per_second = 10.0;
        let targets = editor.snap_targets(&HashSet::new(), false);
        assert_eq!(editor.snap_time(secs(10.4), &targets), (secs(10.0), Some(secs(10.0))));

        editor.toggle_snapping();
        let targets = editor.snap_targets(&HashSet::new(), false);
        let (time, target) = editor.snap_time(secs(10.4), &targets);
        assert_eq!(target, None);
        // Still quantized to the frame grid.
        assert_eq!(time, secs(10.4).snap_to_frame(editor.project.settings.frame_rate));
    }

    #[test]
    fn tracks_are_named_by_kind() {
        let mut editor = Editor::default();
        editor.add_track(TrackKind::Video);
        editor.add_track(TrackKind::Audio);
        let names: Vec<&str> = editor.project.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["Vidéo 2", "Vidéo 1", "Audio 1", "Audio 2"]);

        let removed = editor.project.tracks[1].id;
        editor.remove_track(removed);
        assert_eq!(editor.project.tracks.len(), 3);
        editor.undo();
        assert_eq!(editor.project.tracks.len(), 4);
    }

    #[test]
    fn muted_and_non_solo_tracks_are_inactive() {
        let mut editor = Editor::default();
        editor.add_track(TrackKind::Audio);
        let (first, second) = (editor.project.tracks[1].id, editor.project.tracks[2].id);

        editor.apply(Edit::SetTrackMute { track: first, mute: true });
        let active: Vec<TrackId> = active_tracks(&editor.project, TrackKind::Audio).map(|t| t.id).collect();
        assert_eq!(active, vec![second]);

        editor.apply(Edit::SetTrackMute { track: first, mute: false });
        editor.apply(Edit::SetTrackSolo { track: first, solo: true });
        let active: Vec<TrackId> = active_tracks(&editor.project, TrackKind::Audio).map(|t| t.id).collect();
        assert_eq!(active, vec![first]);
    }

    #[test]
    fn meters_are_silent_when_stopped_and_move_when_playing() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let t0 = Instant::now();
        assert_eq!(editor.master_levels(t0), [0.0, 0.0]);

        editor.toggle_play_return(t0);
        let peak =
            (1..40).map(|step| editor.master_levels(after(t0, f64::from(step) * 0.1))[0]).fold(0.0_f32, f32::max);
        assert!(peak > 0.05);
    }

    #[test]
    fn a_title_is_seen_over_the_footage_wherever_it_is_asked_for() {
        let (mut editor, footage) = editor_with_takes(&[(0.0, 20.0)]);
        editor.cursor = secs(5.0);
        let on = editor.project.track_index(editor.project.find_event(footage[0]).unwrap().0.id);
        // From the menu, then on the very track of the footage.
        for (track, at) in [(None, None), (on, Some(secs(12.0)))] {
            editor.insert_generated(EventContent::default_text(), track, at);
        }
        let titles: Vec<Time> = editor.project.tracks[0].events.iter().map(|event| event.start).collect();
        assert_eq!(titles, [secs(5.0), secs(12.0)]);
        // Where there is room, the track asked for is the right one.
        let lowest = editor.project.track_index(editor.project.find_event(footage[0]).unwrap().0.id).unwrap();
        editor.insert_generated(EventContent::default_text(), Some(lowest), Some(secs(30.0)));
        assert_eq!(editor.project.tracks[lowest].events.len(), 2);
        // A track and its title are one step.
        for _ in 0..3 {
            editor.undo();
        }
        assert_eq!(editor.project.all_events().count(), 1);
    }

    #[test]
    fn a_loop_goes_on_past_the_last_event() {
        let (mut editor, _) = editor_with_takes(&[(0.0, 10.0)]);
        let start = Instant::now();
        let at = |seconds: f64| start + std::time::Duration::from_secs_f64(seconds);
        editor.time_selection = Some((secs(8.0), secs(12.0)));
        editor.loop_playback = true;
        editor.cursor = secs(8.0);
        editor.toggle_play_stay(start);
        editor.tick(at(3.0));
        assert!(editor.is_playing() && editor.playhead(at(3.0)) == secs(11.0));
        editor.tick(at(4.5));
        assert_eq!(editor.playhead(at(4.5)), secs(8.0), "around again");
        // Without the loop, playback ends with the project.
        editor.loop_playback = false;
        editor.tick(at(8.0));
        assert!(!editor.is_playing() && editor.cursor == secs(10.0));
    }

    #[test]
    fn undo_leaves_the_height_of_the_tracks_alone() {
        let mut editor = Editor::default();
        editor.add_marker(Instant::now());
        let track = editor.project.tracks[0].id;
        editor.project.track_mut(track).unwrap().set_height(150.0);
        editor.undo();
        assert!(editor.project.markers.is_empty());
        assert_eq!(editor.project.tracks[0].height, 150.0);
        editor.redo();
        assert_eq!(editor.project.tracks[0].height, 150.0);
    }

    #[test]
    fn sound_commands_reach_the_sounds_of_the_selected_pictures() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let grouped = |editor: &Editor, kind| {
            let track = editor.project.tracks.iter().find(|track| track.kind == kind).unwrap();
            track.events.iter().find(|event| event.group.is_some()).unwrap().clone()
        };
        let (picture, sound) = (grouped(&editor, TrackKind::Video), grouped(&editor, TrackKind::Audio));
        assert_eq!(picture.group, sound.group);
        editor.select_only(picture.id);
        assert_eq!(editor.target_sounds(), [sound.id]);
        editor.select_only(sound.id);
        assert_eq!(editor.target_sounds(), [sound.id]);
        editor.apply(Edit::SetMuted { ids: editor.target_sounds(), muted: true });
        assert_eq!(editor.undo_label().as_deref(), Some("Couper le son du clip"));
        assert!(editor.project.event(sound.id).unwrap().muted && !editor.project.event(picture.id).unwrap().muted);
        // Ignoring groups, a picture is on its own.
        editor.project.ignore_groups = true;
        editor.select_only(picture.id);
        assert!(editor.target_sounds().is_empty());
    }

    #[test]
    fn a_loop_plays_from_the_selection_that_was_just_made() {
        let now = Instant::now();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.time_selection = Some((Time::from_secs(2), Time::from_secs(4)));
        editor.cursor = Time::from_secs(4);
        editor.toggle_play_return(now);
        assert_eq!(editor.playhead(now), Time::from_secs(4), "without a loop, from the cursor");
        editor.toggle_play_return(now);
        editor.loop_playback = true;
        editor.toggle_play_return(now);
        assert_eq!(editor.playhead(now), Time::from_secs(2));
        editor.tick(now + Duration::from_millis(2500));
        assert!(editor.is_playing() && editor.playhead(now + Duration::from_millis(2500)) < Time::from_secs(4));
        editor.toggle_play_return(now);
        // At the end of a clip that is between two frames: `O` rounds it.
        editor.cursor = Time::from_secs(4) + Time::from_millis(7);
        editor.mark_out(now);
        assert_ne!(editor.time_selection.unwrap().1, editor.cursor);
        editor.toggle_play_return(now);
        assert_eq!(editor.playhead(now), Time::from_secs(2));
        editor.toggle_play_return(now);
        editor.time_selection = Some((Time::from_secs(2), Time::from_secs(4)));
        editor.cursor = Time::from_secs(2);
        editor.shuttle(now, Direction::Reverse);
        assert_eq!(editor.playhead(now), Time::from_secs(4));
        // A title over the selection, not after it.
        let selection = Some((Time::from_secs(2), Time::from_secs(4)));
        let mut editor = Editor { time_selection: selection, cursor: Time::from_secs(4), ..Default::default() };
        editor.insert_generated(EventContent::default_text(), None, None);
        let title = editor.project.all_events().next().unwrap();
        assert_eq!((title.start, title.end()), (Time::from_secs(2), Time::from_secs(4)));
    }

    #[test]
    fn what_is_still_being_imported_does_not_go_to_a_new_project() {
        let mut editor = Editor::default();
        editor.import_media("Z:/vegars/lent.mp4".into(), Some(Placement { at: Time::ZERO, track_index: None }));
        editor.new_project(Instant::now());
        assert!(editor.pending_imports.is_empty());
    }
}
