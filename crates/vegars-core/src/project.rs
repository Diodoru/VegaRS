//! The project: settings, media pool, tracks, markers and regions.
//!
//! Tracks and media entries are held behind `Arc` with copy-on-write
//! mutation (`Arc::make_mut`). Cloning a `Project` is therefore cheap, which
//! is what makes snapshot-based undo affordable and lets the render and audio
//! threads read a consistent snapshot without locking the UI.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{EditError, EditResult};
use crate::event::{Event, EventSpec};
use crate::ids::{EventId, GroupId, MediaId, TrackId};
use crate::lut::Lut;
use crate::marker::{Marker, Region};
use crate::master::MasterBus;
use crate::media::{AudioStreamInfo, MediaSource, VideoStreamInfo};
use crate::time::{FrameRate, Time};
use crate::track::{Track, TrackKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub sample_rate: u32,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self { width: 1920, height: 1080, frame_rate: FrameRate::NTSC_29_97, sample_rate: 48_000 }
    }
}

/// What an auto-ripple edit drags along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RippleScope {
    /// Only the tracks touched by the edit.
    #[default]
    AffectedTracks,
    /// Every track, plus markers and regions.
    AllTracks,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub settings: ProjectSettings,
    pub media: Vec<Arc<MediaSource>>,
    #[serde(default)]
    pub luts: Vec<Lut>,
    /// Tracks from top to bottom.
    pub tracks: Vec<Arc<Track>>,
    pub markers: Vec<Marker>,
    pub regions: Vec<Region>,
    /// Auto-ripple toggle (`Ctrl+L`).
    pub auto_ripple: bool,
    pub ripple_scope: RippleScope,
    /// Edit the events one by one, as if they were not grouped. Off again when
    /// the project is opened.
    #[serde(skip)]
    pub ignore_groups: bool,
    #[serde(default = "MasterBus::absent")]
    pub master: MasterBus,
    next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self::new("Untitled")
    }
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            settings: ProjectSettings::default(),
            media: Vec::new(),
            luts: Vec::new(),
            tracks: Vec::new(),
            markers: Vec::new(),
            regions: Vec::new(),
            auto_ripple: false,
            ripple_scope: RippleScope::default(),
            ignore_groups: false,
            master: MasterBus::default(),
            next_id: 1,
        }
    }

    /// Allocate a fresh id, unique within the project.
    pub(crate) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Active ripple scope, or `None` when auto-ripple is off.
    pub fn ripple(&self) -> Option<RippleScope> {
        self.auto_ripple.then_some(self.ripple_scope)
    }

    // --- Media pool -------------------------------------------------------

    pub fn add_media(
        &mut self,
        path: impl Into<PathBuf>,
        duration: Time,
        video: Option<VideoStreamInfo>,
        audio: impl IntoIterator<Item = AudioStreamInfo>,
    ) -> MediaId {
        let path = path.into();
        let id = MediaId(self.alloc_id());
        let name = MediaSource::name_of(&path);
        let audio = audio.into_iter().collect();
        self.media.push(Arc::new(MediaSource { id, path, name, duration, video, audio }));
        id
    }

    pub fn media(&self, id: MediaId) -> Option<&MediaSource> {
        self.media.iter().find(|m| m.id == id).map(Arc::as_ref)
    }

    // --- Tracks -----------------------------------------------------------

    /// Add a track. Video tracks stay above audio tracks, as in Vegas: a
    /// video track goes below the last video track, an audio track at the
    /// bottom of the list.
    pub fn add_track(&mut self, kind: TrackKind, name: impl Into<String>) -> TrackId {
        let index = match kind {
            TrackKind::Video => {
                self.tracks.iter().rposition(|t| t.kind == TrackKind::Video).map_or(0, |last_video| last_video + 1)
            }
            TrackKind::Audio => self.tracks.len(),
        };
        self.insert_track(index, kind, name)
    }

    /// Add a track where it is of most use: a video track above the others,
    /// for what goes over the picture; an audio track at the bottom.
    pub fn add_track_in_front(&mut self, kind: TrackKind, name: impl Into<String>) -> TrackId {
        let first_video = self.tracks.iter().position(|track| track.kind == TrackKind::Video);
        let index = match kind {
            TrackKind::Video => first_video.unwrap_or(0),
            TrackKind::Audio => self.tracks.len(),
        };
        self.insert_track(index, kind, name)
    }

    fn insert_track(&mut self, index: usize, kind: TrackKind, name: impl Into<String>) -> TrackId {
        let id = TrackId(self.alloc_id());
        self.tracks.insert(index, Arc::new(Track::new(id, kind, name)));
        id
    }

    pub fn remove_track(&mut self, id: TrackId) -> EditResult<Track> {
        let index = self.track_index(id).ok_or(EditError::TrackNotFound(id))?;
        Ok(Arc::unwrap_or_clone(self.tracks.remove(index)))
    }

    pub fn track_index(&self, id: TrackId) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id)
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id).map(Arc::as_ref)
    }

    pub fn track_mut(&mut self, id: TrackId) -> EditResult<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id).map(Arc::make_mut).ok_or(EditError::TrackNotFound(id))
    }

    // --- Events -----------------------------------------------------------

    /// Place a new event on a track, without rippling.
    pub fn add_event(&mut self, track: TrackId, spec: EventSpec) -> EditResult<EventId> {
        if spec.length <= Time::ZERO {
            return Err(EditError::InvalidLength);
        }
        if self.track_index(track).is_none() {
            return Err(EditError::TrackNotFound(track));
        }
        let id = EventId(self.alloc_id());
        self.track_mut(track)?.insert_event(Event::new(id, spec));
        Ok(id)
    }

    /// Index of the track holding the event.
    pub fn track_index_of_event(&self, id: EventId) -> Option<usize> {
        self.tracks.iter().position(|t| t.event(id).is_some())
    }

    pub fn find_event(&self, id: EventId) -> Option<(&Track, &Event)> {
        self.tracks.iter().find_map(|t| t.event(id).map(|e| (t.as_ref(), e)))
    }

    pub fn event(&self, id: EventId) -> Option<&Event> {
        self.find_event(id).map(|(_, event)| event)
    }

    /// Mutable access to the track holding the event. Callers that change
    /// event start times must call [`Track::sort_events`] afterwards.
    pub fn track_of_event_mut(&mut self, id: EventId) -> EditResult<&mut Track> {
        let index = self.track_index_of_event(id).ok_or(EditError::EventNotFound(id))?;
        Ok(Arc::make_mut(&mut self.tracks[index]))
    }

    /// Mutable access to an event. Must not be used to change its start
    /// time (see [`Project::track_of_event_mut`]).
    pub fn event_mut(&mut self, id: EventId) -> EditResult<&mut Event> {
        self.track_of_event_mut(id)?.event_mut(id).ok_or(EditError::EventNotFound(id))
    }

    /// Ids of every event under `time`, top track first.
    pub fn events_at(&self, time: Time) -> Vec<EventId> {
        self.tracks.iter().flat_map(|t| t.events_at(time).map(|e| e.id)).collect()
    }

    pub fn all_events(&self) -> impl Iterator<Item = &Event> {
        self.tracks.iter().flat_map(|t| t.events.iter())
    }

    // --- Groups -----------------------------------------------------------

    pub fn group_members(&self, group: GroupId) -> Vec<EventId> {
        self.all_events().filter(|e| e.group == Some(group)).map(|e| e.id).collect()
    }

    /// What an edit of `ids` acts on: `ids` (deduplicated, order preserved)
    /// followed by every other member of the groups they belong to, unless
    /// groups are ignored. Unknown ids are kept so that callers report them as
    /// errors.
    pub fn expand_groups(&self, ids: &[EventId]) -> Vec<EventId> {
        if self.ignore_groups {
            let mut seen = HashSet::new();
            return ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        }
        self.whole_groups(ids)
    }

    /// Like [`Project::expand_groups`], even when groups are ignored.
    pub fn whole_groups(&self, ids: &[EventId]) -> Vec<EventId> {
        let mut seen = HashSet::new();
        let mut expanded: Vec<EventId> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let groups: HashSet<GroupId> = ids.iter().filter_map(|id| self.event(*id)?.group).collect();
        if !groups.is_empty() {
            for event in self.all_events() {
                if event.group.is_some_and(|g| groups.contains(&g)) && seen.insert(event.id) {
                    expanded.push(event.id);
                }
            }
        }
        expanded
    }

    // --- Markers ----------------------------------------------------------

    pub fn marker_by_number(&self, number: u32) -> Option<&Marker> {
        self.markers.iter().find(|m| m.number == number)
    }

    // --- Global -----------------------------------------------------------

    /// End of the last event of the project.
    pub fn duration(&self) -> Time {
        self.tracks.iter().map(|t| t.end()).max().unwrap_or(Time::ZERO)
    }
}

/// Helpers shared by the unit tests of the crate.
#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    pub fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    pub fn spec(start: f64, length: f64) -> EventSpec {
        EventSpec {
            name: "clip".into(),
            media: None,
            start: secs(start),
            length: secs(length),
            source_offset: Time::ZERO,
        }
    }

    /// A project with one video track.
    pub fn project_with_track() -> (Project, TrackId) {
        let mut project = Project::new("test");
        let track = project.add_track(TrackKind::Video, "Video 1");
        (project, track)
    }

    pub fn add(project: &mut Project, track: TrackId, start: f64, length: f64) -> EventId {
        project.add_event(track, spec(start, length)).expect("valid event")
    }

    /// `(start, end)` of an event in seconds.
    pub fn span(project: &Project, id: EventId) -> (f64, f64) {
        let event = project.event(id).expect("event exists");
        (event.start.as_secs_f64(), event.end().as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    #[test]
    fn events_stay_sorted_on_insert() {
        let (mut project, track) = project_with_track();
        let late = add(&mut project, track, 10.0, 2.0);
        let early = add(&mut project, track, 1.0, 2.0);
        let order: Vec<EventId> = project.track(track).unwrap().events.iter().map(|e| e.id).collect();
        assert_eq!(order, vec![early, late]);
        assert_eq!(project.duration(), secs(12.0));
    }

    #[test]
    fn rejects_invalid_events() {
        let (mut project, track) = project_with_track();
        assert_eq!(project.add_event(track, spec(0.0, 0.0)), Err(EditError::InvalidLength));
        assert_eq!(project.add_event(TrackId(999), spec(0.0, 1.0)), Err(EditError::TrackNotFound(TrackId(999))));
    }

    #[test]
    fn events_at_looks_across_tracks() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let a = add(&mut project, video, 0.0, 5.0);
        let b = add(&mut project, audio, 2.0, 5.0);
        add(&mut project, audio, 20.0, 1.0);
        assert_eq!(project.events_at(secs(3.0)), vec![a, b]);
        assert_eq!(project.events_at(secs(6.0)), vec![b]);
    }

    #[test]
    fn cloning_shares_tracks_until_mutation() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 5.0);
        let snapshot = project.clone();
        assert!(Arc::ptr_eq(&project.tracks[0], &snapshot.tracks[0]));

        project.event_mut(event).unwrap().gain = 0.5;
        assert!(!Arc::ptr_eq(&project.tracks[0], &snapshot.tracks[0]));
        assert_eq!(snapshot.event(event).unwrap().gain, 1.0);
    }

    #[test]
    fn video_tracks_stay_above_audio_tracks() {
        let mut project = Project::new("test");
        let a1 = project.add_track(TrackKind::Audio, "Audio 1");
        let v1 = project.add_track(TrackKind::Video, "Video 1");
        let v2 = project.add_track(TrackKind::Video, "Video 2");
        let a2 = project.add_track(TrackKind::Audio, "Audio 2");
        let order: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![v1, v2, a1, a2]);
    }

    #[test]
    fn media_pool_names_entries_after_the_file() {
        let mut project = Project::new("test");
        let id = project.add_media("C:/footage/take 01.mp4", secs(12.0), None, None);
        assert_eq!(project.media(id).unwrap().name, "take 01.mp4");
    }
}
