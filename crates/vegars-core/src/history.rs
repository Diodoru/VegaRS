//! Undo/redo built on the Command pattern.
//!
//! [`Command`] is the open interface stored by [`History`]. [`EditCommand`]
//! is the command used for every built-in [`Edit`]: it keeps the project
//! state from before the edit. Because tracks are shared copy-on-write (see
//! [`crate::project`]), that snapshot only costs the tracks the edit actually
//! modified, and undo/redo are a constant-time swap that can never diverge
//! from what the edit really did.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use crate::audio_fx::AudioFx;
use crate::envelope::{EnvelopeKind, EnvelopePoint};
use crate::error::{EditError, EditResult};
use crate::event::{Channels, EventContent, EventSpec};
use crate::fade::FadeCurve;
use crate::fx::{FxKey, VideoFx};
use crate::ids::{EventId, MarkerId, RegionId, TrackId};
use crate::master::MasterBus;
use crate::media::MediaSource;
use crate::ops::{self, Edge};
use crate::project::{Project, ProjectSettings};
use crate::time::Time;
use crate::track::{Track, TrackKind};
use crate::transform::{Transform2D, TransformKey};
use crate::transition::{BlendMode, Transition};

/// An undoable change to a project.
pub trait Command: fmt::Debug + Send {
    /// Short description for the Edit menu ("Undo Split").
    fn label(&self) -> String;

    /// Perform the change. On error the project must be left untouched.
    fn apply(&mut self, project: &mut Project) -> EditResult<()>;

    /// Revert a change previously made by [`Command::apply`].
    fn undo(&mut self, project: &mut Project);

    /// Re-perform a change previously reverted by [`Command::undo`].
    fn redo(&mut self, project: &mut Project);
}

/// Every built-in undoable edit.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    AddTrack {
        kind: TrackKind,
        name: String,
    },
    RemoveTrack {
        track: TrackId,
    },
    DuplicateTrack {
        track: TrackId,
    },
    RenameTrack {
        track: TrackId,
        name: String,
    },
    SetTrackColor {
        track: TrackId,
        color: [u8; 3],
    },
    SetTrackMute {
        track: TrackId,
        mute: bool,
    },
    SetTrackSolo {
        track: TrackId,
        solo: bool,
    },
    SetTrackLevel {
        track: TrackId,
        level: f32,
    },
    /// Stereo pan of a track, from -1.0 (left) to 1.0 (right).
    SetTrackPan {
        track: TrackId,
        pan: f32,
    },
    AddTrackEnvelope {
        track: TrackId,
        kind: EnvelopeKind,
    },
    RemoveTrackEnvelope {
        track: TrackId,
        kind: EnvelopeKind,
    },
    /// Add (`index` is `None`) or move a point of a track envelope.
    SetTrackEnvelopePoint {
        track: TrackId,
        kind: EnvelopeKind,
        index: Option<usize>,
        point: EnvelopePoint,
    },
    RemoveTrackEnvelopePoint {
        track: TrackId,
        kind: EnvelopeKind,
        index: usize,
    },
    OffsetTrackEnvelope {
        track: TrackId,
        kind: EnvelopeKind,
        delta: f32,
    },
    SetTrackAudioFx {
        track: TrackId,
        fx: AudioFx,
    },
    SetMaster {
        master: MasterBus,
    },
    /// Give the media with the id of `source` another file: it becomes `source`.
    RelinkMedia {
        source: MediaSource,
    },
    /// Frame size, frame rate and sample rate of the project.
    SetProjectSettings {
        settings: ProjectSettings,
    },
    InsertEvent {
        track: TrackId,
        spec: EventSpec,
    },
    /// Insert an adjustment event or a generated media event.
    InsertGenerated {
        track: TrackId,
        name: String,
        start: Time,
        length: Time,
        content: EventContent,
    },
    SetEventContent {
        id: EventId,
        content: EventContent,
    },
    /// Give titles the look of the title `look`; each keeps its text.
    SetTitleLook {
        ids: Vec<EventId>,
        look: EventContent,
    },
    /// Give the events what changed from the look `from` to the look `to`.
    ChangeTitleLook {
        ids: Vec<EventId>,
        from: EventContent,
        to: EventContent,
    },
    /// Give the events what changed from the effects `from` to the effects `to`.
    ChangeEventFx {
        ids: Vec<EventId>,
        from: Box<VideoFx>,
        to: Box<VideoFx>,
    },
    /// Add an effect keyframe or replace the one at the same time.
    SetFxKey {
        id: EventId,
        key: FxKey,
    },
    RemoveFxKey {
        id: EventId,
        index: usize,
    },
    /// Pan/crop.
    /// Give the events what changed from the pan/crop `from` to the pan/crop `to`.
    ChangeEventTransform {
        ids: Vec<EventId>,
        from: Transform2D,
        to: Transform2D,
    },
    /// Add a pan/crop keyframe or replace the one at the same time.
    SetTransformKey {
        id: EventId,
        key: TransformKey,
    },
    RemoveTransformKey {
        id: EventId,
        index: usize,
    },
    DeleteEvents {
        ids: Vec<EventId>,
    },
    /// `S`: split the selection, or everything under the cursor.
    Split {
        at: Time,
        selection: Vec<EventId>,
    },
    MoveEvents {
        ids: Vec<EventId>,
        delta: Time,
        track_delta: i32,
    },
    TrimStart {
        id: EventId,
        new_start: Time,
    },
    TrimEnd {
        id: EventId,
        new_end: Time,
    },
    /// `Alt+[`: cut what is before the cursor.
    TrimStartTo {
        ids: Vec<EventId>,
        at: Time,
    },
    /// `Alt+]`: cut what is after the cursor.
    TrimEndTo {
        ids: Vec<EventId>,
        at: Time,
    },
    /// `Ctrl` + right edge drag.
    Stretch {
        id: EventId,
        new_end: Time,
    },
    /// `Ctrl` + left edge drag.
    StretchStart {
        id: EventId,
        new_start: Time,
    },
    SetFadeIn {
        id: EventId,
        length: Time,
    },
    SetFadeOut {
        id: EventId,
        length: Time,
    },
    SetFadeCurves {
        ids: Vec<EventId>,
        curve: FadeCurve,
    },
    /// How events replace the one they overlap; `None` for a plain crossfade.
    SetTransition {
        ids: Vec<EventId>,
        transition: Option<Transition>,
    },
    SetTrackBlend {
        track: TrackId,
        blend: BlendMode,
    },
    /// Flat level of events without keyframes.
    SetEventGain {
        ids: Vec<EventId>,
        gain: f32,
    },
    /// Add (`index` is `None`) or move a level keyframe.
    SetEnvelopePoint {
        id: EventId,
        index: Option<usize>,
        point: EnvelopePoint,
    },
    RemoveEnvelopePoint {
        id: EventId,
        index: usize,
    },
    OffsetEnvelope {
        id: EventId,
        delta: f32,
    },
    ResetLevel {
        ids: Vec<EventId>,
    },
    ReverseEvents {
        ids: Vec<EventId>,
    },
    ResetRate {
        ids: Vec<EventId>,
    },
    /// Give video events a velocity envelope.
    AddVelocity {
        ids: Vec<EventId>,
    },
    ClearVelocity {
        ids: Vec<EventId>,
    },
    /// Add (`index` is `None`) or move a velocity keyframe.
    SetVelocityPoint {
        id: EventId,
        index: Option<usize>,
        point: EnvelopePoint,
    },
    RemoveVelocityPoint {
        id: EventId,
        index: usize,
    },
    OffsetVelocity {
        id: EventId,
        delta: f32,
    },
    SetPreservePitch {
        ids: Vec<EventId>,
        preserve: bool,
    },
    SetMuted {
        ids: Vec<EventId>,
        muted: bool,
    },
    SetChannels {
        ids: Vec<EventId>,
        channels: Channels,
    },
    /// `Alt` + drag: move the content inside the events.
    Slip {
        ids: Vec<EventId>,
        delta: Time,
    },
    /// `G`.
    Group {
        ids: Vec<EventId>,
    },
    /// `U`.
    Ungroup {
        ids: Vec<EventId>,
    },
    /// `M`.
    AddMarker {
        time: Time,
        label: String,
    },
    RemoveMarker {
        id: MarkerId,
    },
    /// `R`.
    AddRegion {
        start: Time,
        end: Time,
        label: String,
    },
    RemoveRegion {
        id: RegionId,
    },
    MoveMarker {
        id: MarkerId,
        time: Time,
    },
    RenameMarker {
        id: MarkerId,
        label: String,
    },
    /// Move a region as a whole.
    MoveRegion {
        id: RegionId,
        start: Time,
    },
    SetRegionRange {
        id: RegionId,
        start: Time,
        end: Time,
    },
    RenameRegion {
        id: RegionId,
        label: String,
    },
}

impl Edit {
    pub fn label(&self) -> &'static str {
        match self {
            Edit::AddTrack { .. } => "Add Track",
            Edit::RemoveTrack { .. } => "Delete Track",
            Edit::DuplicateTrack { .. } => "Duplicate Track",
            Edit::RenameTrack { .. } => "Rename Track",
            Edit::SetTrackColor { .. } => "Track Color",
            Edit::SetTrackMute { .. } => "Mute Track",
            Edit::SetTrackSolo { .. } => "Solo Track",
            Edit::SetTrackLevel { .. } => "Track Level",
            Edit::SetTrackPan { .. } => "Track Pan",
            Edit::AddTrackEnvelope { .. } => "Insert Track Envelope",
            Edit::RemoveTrackEnvelope { .. } => "Delete Track Envelope",
            Edit::SetTrackEnvelopePoint { .. } | Edit::OffsetTrackEnvelope { .. } => "Track Envelope",
            Edit::RemoveTrackEnvelopePoint { .. } => "Delete Envelope Point",
            Edit::SetTrackAudioFx { .. } => "Track FX",
            Edit::SetMaster { .. } => "Master Bus",
            Edit::RelinkMedia { .. } => "Relink Media",
            Edit::SetProjectSettings { .. } => "Project Properties",
            Edit::InsertEvent { .. } => "Insert Event",
            Edit::InsertGenerated { content: EventContent::Adjustment, .. } => "Insert Adjustment Event",
            Edit::InsertGenerated { .. } => "Insert Generated Media",
            Edit::SetEventContent { .. } | Edit::SetTitleLook { .. } | Edit::ChangeTitleLook { .. } => {
                "Generated Media Properties"
            }
            Edit::ChangeEventFx { .. } => "Event FX",
            Edit::SetFxKey { .. } => "Event FX Keyframe",
            Edit::RemoveFxKey { .. } => "Delete Event FX Keyframe",
            Edit::ChangeEventTransform { .. } => "Pan/Crop",
            Edit::SetTransformKey { .. } => "Pan/Crop Keyframe",
            Edit::RemoveTransformKey { .. } => "Delete Pan/Crop Keyframe",
            Edit::DeleteEvents { .. } => "Delete Events",
            Edit::Split { .. } => "Split",
            Edit::MoveEvents { .. } => "Move Events",
            Edit::TrimStart { .. } | Edit::TrimEnd { .. } => "Trim Event",
            Edit::TrimStartTo { .. } => "Trim Start",
            Edit::TrimEndTo { .. } => "Trim End",
            Edit::Stretch { .. } | Edit::StretchStart { .. } => "Stretch Event",
            Edit::SetFadeIn { .. } => "Fade In",
            Edit::SetFadeOut { .. } => "Fade Out",
            Edit::SetFadeCurves { .. } => "Fade Curve",
            Edit::SetTransition { transition: None, .. } => "Delete Transition",
            Edit::SetTransition { .. } => "Transition",
            Edit::SetTrackBlend { .. } => "Track Blend Mode",
            Edit::SetEventGain { .. } | Edit::OffsetEnvelope { .. } => "Event Level",
            Edit::SetEnvelopePoint { .. } => "Envelope Point",
            Edit::RemoveEnvelopePoint { .. } => "Delete Envelope Point",
            Edit::ResetLevel { .. } => "Reset Level",
            Edit::ReverseEvents { .. } => "Reverse",
            Edit::ResetRate { .. } => "Reset Rate",
            Edit::AddVelocity { .. } => "Insert Velocity Envelope",
            Edit::ClearVelocity { .. } => "Delete Velocity Envelope",
            Edit::SetVelocityPoint { .. } | Edit::OffsetVelocity { .. } => "Velocity",
            Edit::RemoveVelocityPoint { .. } => "Delete Velocity Point",
            Edit::SetPreservePitch { .. } => "Preserve Pitch",
            Edit::SetMuted { muted: true, .. } => "Mute Event",
            Edit::SetMuted { .. } => "Unmute Event",
            Edit::SetChannels { .. } => "Event Channels",
            Edit::Slip { .. } => "Slip",
            Edit::Group { .. } => "Group",
            Edit::Ungroup { .. } => "Remove From Group",
            Edit::AddMarker { .. } => "Insert Marker",
            Edit::RemoveMarker { .. } => "Delete Marker",
            Edit::AddRegion { .. } => "Insert Region",
            Edit::RemoveRegion { .. } => "Delete Region",
            Edit::MoveMarker { .. } => "Move Marker",
            Edit::RenameMarker { .. } => "Rename Marker",
            Edit::MoveRegion { .. } => "Move Region",
            Edit::SetRegionRange { .. } => "Resize Region",
            Edit::RenameRegion { .. } => "Rename Region",
        }
    }

    /// Run the edit against the project.
    pub fn apply(&self, project: &mut Project) -> EditResult<()> {
        match self {
            Edit::AddTrack { kind, name } => {
                project.add_track_in_front(*kind, name.clone());
            }
            Edit::RemoveTrack { track } => {
                project.remove_track(*track)?;
            }
            Edit::DuplicateTrack { track } => {
                ops::duplicate_track(project, *track)?;
            }
            Edit::RenameTrack { track, name } => ops::rename_track(project, *track, name)?,
            Edit::SetTrackColor { track, color } => ops::set_track_color(project, *track, *color)?,
            Edit::SetTrackMute { track, mute } => project.track_mut(*track)?.mute = *mute,
            Edit::SetTrackSolo { track, solo } => project.track_mut(*track)?.solo = *solo,
            Edit::SetTrackLevel { track, level } => {
                project.track_mut(*track)?.level = level.max(0.0);
            }
            Edit::SetTrackPan { track, pan } => {
                project.track_mut(*track)?.pan = pan.clamp(-1.0, 1.0);
            }
            Edit::AddTrackEnvelope { track, kind } => ops::add_track_envelope(project, *track, *kind)?,
            Edit::RemoveTrackEnvelope { track, kind } => ops::remove_track_envelope(project, *track, *kind)?,
            Edit::SetTrackEnvelopePoint { track, kind, index, point } => {
                ops::set_track_envelope_point(project, *track, *kind, *index, *point)?;
            }
            Edit::RemoveTrackEnvelopePoint { track, kind, index } => {
                ops::remove_track_envelope_point(project, *track, *kind, *index)?;
            }
            Edit::OffsetTrackEnvelope { track, kind, delta } => {
                ops::offset_track_envelope(project, *track, *kind, *delta)?;
            }
            Edit::SetTrackAudioFx { track, fx } => ops::set_track_audio_fx(project, *track, *fx)?,
            Edit::SetMaster { master } => project.master = *master,
            Edit::RelinkMedia { source } => ops::relink_media(project, source.clone())?,
            Edit::SetProjectSettings { settings } => ops::set_project_settings(project, *settings)?,
            Edit::InsertEvent { track, spec } => {
                ops::insert_event(project, *track, spec.clone())?;
            }
            Edit::InsertGenerated { track, name, start, length, content } => {
                ops::insert_generated(project, *track, name, *start, *length, content.clone())?;
            }
            Edit::SetEventContent { id, content } => ops::set_event_content(project, *id, content.clone())?,
            Edit::SetTitleLook { ids, look } => ops::set_title_look(project, ids, look)?,
            Edit::ChangeTitleLook { ids, from, to } => ops::change_title_look(project, ids, from, to)?,
            Edit::ChangeEventFx { ids, from, to } => ops::change_event_fx(project, ids, from, to)?,
            Edit::SetFxKey { id, key } => ops::set_fx_key(project, *id, *key)?,
            Edit::RemoveFxKey { id, index } => ops::remove_fx_key(project, *id, *index)?,
            Edit::ChangeEventTransform { ids, from, to } => ops::change_event_transform(project, ids, from, to)?,
            Edit::SetTransformKey { id, key } => ops::set_transform_key(project, *id, *key)?,
            Edit::RemoveTransformKey { id, index } => ops::remove_transform_key(project, *id, *index)?,
            Edit::DeleteEvents { ids } => ops::delete_events(project, ids)?,
            Edit::Split { at, selection } => {
                ops::split_at(project, *at, selection)?;
            }
            Edit::MoveEvents { ids, delta, track_delta } => {
                ops::move_events(project, ids, *delta, *track_delta)?;
            }
            Edit::TrimStart { id, new_start } => ops::trim_group_start(project, *id, *new_start)?,
            Edit::TrimEnd { id, new_end } => ops::trim_group_end(project, *id, *new_end)?,
            Edit::TrimStartTo { ids, at } => ops::trim_start_to(project, ids, *at)?,
            Edit::TrimEndTo { ids, at } => ops::trim_end_to(project, ids, *at)?,
            Edit::Stretch { id, new_end } => ops::stretch_group(project, *id, Edge::End, *new_end)?,
            Edit::StretchStart { id, new_start } => ops::stretch_group(project, *id, Edge::Start, *new_start)?,
            Edit::SetFadeIn { id, length } => ops::set_group_fade(project, *id, Edge::Start, *length)?,
            Edit::SetFadeOut { id, length } => ops::set_group_fade(project, *id, Edge::End, *length)?,
            Edit::SetFadeCurves { ids, curve } => ops::set_fade_curves(project, ids, *curve)?,
            Edit::SetTransition { ids, transition } => ops::transition::set_transition(project, ids, *transition)?,
            Edit::SetTrackBlend { track, blend } => ops::transition::set_track_blend(project, *track, *blend)?,
            Edit::SetEventGain { ids, gain } => ops::set_event_gain(project, ids, *gain)?,
            Edit::SetEnvelopePoint { id, index, point } => ops::set_envelope_point(project, *id, *index, *point)?,
            Edit::RemoveEnvelopePoint { id, index } => ops::remove_envelope_point(project, *id, *index)?,
            Edit::OffsetEnvelope { id, delta } => ops::offset_envelope(project, *id, *delta)?,
            Edit::ResetLevel { ids } => ops::reset_level(project, ids)?,
            Edit::ReverseEvents { ids } => ops::reverse_events(project, ids)?,
            Edit::ResetRate { ids } => ops::reset_rate(project, ids)?,
            Edit::AddVelocity { ids } => ops::velocity::add_velocity(project, ids)?,
            Edit::ClearVelocity { ids } => ops::velocity::clear_velocity(project, ids)?,
            Edit::SetVelocityPoint { id, index, point } => {
                ops::velocity::set_velocity_point(project, *id, *index, *point)?;
            }
            Edit::RemoveVelocityPoint { id, index } => ops::velocity::remove_velocity_point(project, *id, *index)?,
            Edit::OffsetVelocity { id, delta } => ops::velocity::offset_velocity(project, *id, *delta)?,
            Edit::SetPreservePitch { ids, preserve } => ops::set_preserve_pitch(project, ids, *preserve)?,
            Edit::SetMuted { ids, muted } => ops::set_muted(project, ids, *muted)?,
            Edit::SetChannels { ids, channels } => ops::set_channels(project, ids, *channels)?,
            Edit::Slip { ids, delta } => ops::slip_events(project, ids, *delta)?,
            Edit::Group { ids } => {
                ops::group_events(project, ids)?;
            }
            Edit::Ungroup { ids } => ops::ungroup_events(project, ids)?,
            Edit::AddMarker { time, label } => {
                ops::add_marker(project, *time, label.clone())?;
            }
            Edit::RemoveMarker { id } => {
                ops::remove_marker(project, *id)?;
            }
            Edit::AddRegion { start, end, label } => {
                ops::add_region(project, *start, *end, label.clone())?;
            }
            Edit::RemoveRegion { id } => {
                ops::remove_region(project, *id)?;
            }
            Edit::MoveMarker { id, time } => ops::marker::move_marker(project, *id, *time)?,
            Edit::RenameMarker { id, label } => ops::marker::rename_marker(project, *id, label.clone())?,
            Edit::MoveRegion { id, start } => ops::marker::move_region(project, *id, *start)?,
            Edit::SetRegionRange { id, start, end } => ops::marker::set_region_range(project, *id, *start, *end)?,
            Edit::RenameRegion { id, label } => ops::marker::rename_region(project, *id, label.clone())?,
        }
        Ok(())
    }
}

/// Exchange the state of the project with the one on the other side of an edit.
/// What is not an edit stays: the mode switches and the height of the tracks are
/// where the user last put them, and the name is that of the file.
fn swap_states(project: &mut Project, other: &mut Project) {
    std::mem::swap(project, other);
    std::mem::swap(&mut project.auto_ripple, &mut other.auto_ripple);
    std::mem::swap(&mut project.ripple_scope, &mut other.ripple_scope);
    std::mem::swap(&mut project.ignore_groups, &mut other.ignore_groups);
    std::mem::swap(&mut project.name, &mut other.name);
    for track in &mut project.tracks {
        let height = other.track(track.id).map_or(track.height, |current| current.height);
        if height != track.height {
            Arc::make_mut(track).height = height;
        }
    }
}

/// [`Command`] wrapping an [`Edit`].
#[derive(Debug)]
pub struct EditCommand {
    edit: Edit,
    /// The state on the other side of the edit: the "before" state once
    /// applied, the "after" state once undone.
    other_side: Option<Project>,
}

impl EditCommand {
    pub fn new(edit: Edit) -> Self {
        Self { edit, other_side: None }
    }

    fn swap(&mut self, project: &mut Project) {
        if let Some(other) = &mut self.other_side {
            swap_states(project, other);
        }
    }
}

impl Command for EditCommand {
    fn label(&self) -> String {
        self.edit.label().to_owned()
    }

    fn apply(&mut self, project: &mut Project) -> EditResult<()> {
        let before = project.clone();
        match self.edit.apply(project) {
            Ok(()) => {
                self.other_side = Some(before);
                Ok(())
            }
            Err(error) => {
                // An edit may fail half-way through: roll back.
                *project = before;
                Err(error)
            }
        }
    }

    fn undo(&mut self, project: &mut Project) {
        self.swap(project);
    }

    fn redo(&mut self, project: &mut Project) {
        self.swap(project);
    }
}

type Action = Box<dyn FnOnce(&mut Project) -> EditResult<()> + Send>;

/// [`Command`] running an arbitrary closure as a single undo step. Use it for
/// compound operations whose later steps depend on the ids created by the
/// earlier ones (for example "add two events, then group them").
pub struct FnCommand {
    label: String,
    action: Option<Action>,
    other_side: Option<Project>,
}

impl FnCommand {
    pub fn new(label: impl Into<String>, action: impl FnOnce(&mut Project) -> EditResult<()> + Send + 'static) -> Self {
        Self { label: label.into(), action: Some(Box::new(action)), other_side: None }
    }

    fn swap(&mut self, project: &mut Project) {
        if let Some(other) = &mut self.other_side {
            swap_states(project, other);
        }
    }
}

impl fmt::Debug for FnCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnCommand").field("label", &self.label).finish_non_exhaustive()
    }
}

impl Command for FnCommand {
    fn label(&self) -> String {
        self.label.clone()
    }

    fn apply(&mut self, project: &mut Project) -> EditResult<()> {
        let action = self.action.take().ok_or(EditError::NothingToDo("already applied"))?;
        let before = project.clone();
        match action(project) {
            Ok(()) => {
                self.other_side = Some(before);
                Ok(())
            }
            Err(error) => {
                *project = before;
                Err(error)
            }
        }
    }

    fn undo(&mut self, project: &mut Project) {
        self.swap(project);
    }

    fn redo(&mut self, project: &mut Project) {
        self.swap(project);
    }
}

/// A command, and how many events it keeps a copy of: those of the tracks it
/// changed.
type Step = (Box<dyn Command>, usize);

/// Undo and redo stacks.
#[derive(Debug)]
pub struct History {
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    limit: usize,
    /// How many events all the steps may keep a copy of.
    max_events: usize,
    /// Key of the continuous gesture the last command belongs to, if any.
    merge_key: Option<u64>,
}

impl Default for History {
    fn default() -> Self {
        Self::with_limit(500)
    }
}

impl History {
    /// A history remembering at most `limit` commands (at least one). It forgets
    /// the oldest ones sooner when they change thousands of events each: its copies
    /// never take much more than 500 MB.
    pub fn with_limit(limit: usize) -> Self {
        let (undo, redo) = (VecDeque::new(), Vec::new());
        Self { undo, redo, limit: limit.max(1), max_events: 1_000_000, merge_key: None }
    }

    /// Apply a command and record it. Recording a new command discards the
    /// redo stack. A failed command is not recorded.
    pub fn execute(&mut self, mut command: Box<dyn Command>, project: &mut Project) -> EditResult<()> {
        self.merge_key = None;
        let before = project.tracks.clone();
        command.apply(project)?;
        self.redo.clear();
        let changed = |track: &&Arc<Track>| !project.tracks.iter().any(|now| Arc::ptr_eq(now, track));
        let events = before.iter().filter(changed).map(|track| track.events.len()).sum();
        self.undo.push_back((command, events));
        let mut kept: usize = self.undo.iter().map(|(_, events)| events).sum();
        while self.undo.len() > self.limit || kept > self.max_events && self.undo.len() > 1 {
            kept -= self.undo.pop_front().map_or(0, |(_, events)| events);
        }
        Ok(())
    }

    /// Apply and record a built-in edit.
    pub fn apply(&mut self, project: &mut Project, edit: Edit) -> EditResult<()> {
        self.execute(Box::new(EditCommand::new(edit)), project)
    }

    /// Apply an edit that is part of a continuous gesture, such as dragging a
    /// slider. Consecutive edits with the same `key` collapse into the undo
    /// step of the first one, so the whole gesture is undone at once. Call
    /// [`History::end_merge`] when the gesture ends.
    pub fn apply_merged(&mut self, project: &mut Project, edit: Edit, key: u64) -> EditResult<()> {
        if self.merge_key == Some(key) && !self.undo.is_empty() {
            // The command on top already holds the state from before the
            // gesture: changing the project in place is all that is needed.
            let before = project.clone();
            return edit.apply(project).inspect_err(|_| *project = before);
        }
        self.apply(project, edit)?;
        self.merge_key = Some(key);
        Ok(())
    }

    /// End the current continuous gesture: the next edit starts a new undo step.
    pub fn end_merge(&mut self) {
        self.merge_key = None;
    }

    /// Apply and record a closure as a single undo step (see [`FnCommand`]).
    pub fn apply_with(
        &mut self,
        project: &mut Project,
        label: impl Into<String>,
        action: impl FnOnce(&mut Project) -> EditResult<()> + Send + 'static,
    ) -> EditResult<()> {
        self.execute(Box::new(FnCommand::new(label, action)), project)
    }

    /// Undo the last command (`Ctrl+Z`). Returns its label.
    pub fn undo(&mut self, project: &mut Project) -> EditResult<String> {
        self.merge_key = None;
        let (mut command, events) = self.undo.pop_back().ok_or(EditError::NothingToDo("nothing to undo"))?;
        command.undo(project);
        let label = command.label();
        self.redo.push((command, events));
        Ok(label)
    }

    /// Redo the last undone command (`Ctrl+Shift+Z`). Returns its label.
    pub fn redo(&mut self, project: &mut Project) -> EditResult<String> {
        self.merge_key = None;
        let (mut command, events) = self.redo.pop().ok_or(EditError::NothingToDo("nothing to redo"))?;
        command.redo(project);
        let label = command.label();
        self.undo.push_back((command, events));
        Ok(label)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<String> {
        self.undo.back().map(|(command, _)| command.label())
    }

    pub fn redo_label(&self) -> Option<String> {
        self.redo.last().map(|(command, _)| command.label())
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;

    #[test]
    fn undo_and_redo_restore_exact_states() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        let original = project.clone();
        let mut history = History::default();

        history.apply(&mut project, Edit::Split { at: secs(4.0), selection: vec![] }).unwrap();
        let after_split = project.clone();
        history.apply(&mut project, Edit::MoveEvents { ids: vec![event], delta: secs(20.0), track_delta: 0 }).unwrap();
        let after_move = project.clone();
        assert_ne!(after_split, original);

        assert_eq!(history.undo(&mut project).unwrap(), "Move Events");
        assert_eq!(project, after_split);
        assert_eq!(history.undo(&mut project).unwrap(), "Split");
        assert_eq!(project, original);
        assert!(!history.can_undo());

        assert_eq!(history.redo(&mut project).unwrap(), "Split");
        assert_eq!(project, after_split);
        assert_eq!(history.redo(&mut project).unwrap(), "Move Events");
        assert_eq!(project, after_move);
        assert!(!history.can_redo());
    }

    #[test]
    fn redone_split_reuses_the_same_event_ids() {
        let (mut project, track) = project_with_track();
        add(&mut project, track, 0.0, 10.0);
        let mut history = History::default();

        history.apply(&mut project, Edit::Split { at: secs(4.0), selection: vec![] }).unwrap();
        let ids: Vec<EventId> = project.all_events().map(|e| e.id).collect();
        history.undo(&mut project).unwrap();
        history.redo(&mut project).unwrap();

        assert_eq!(project.all_events().map(|e| e.id).collect::<Vec<_>>(), ids);
    }

    #[test]
    fn a_new_edit_discards_the_redo_stack() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        let mut history = History::default();

        history.apply(&mut project, Edit::SetFadeIn { id: event, length: secs(1.0) }).unwrap();
        history.undo(&mut project).unwrap();
        assert_eq!(history.redo_label().as_deref(), Some("Fade In"));

        history.apply(&mut project, Edit::SetFadeOut { id: event, length: secs(1.0) }).unwrap();
        assert!(!history.can_redo());
        assert!(matches!(history.redo(&mut project), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn failed_edits_are_not_recorded_and_leave_the_project_untouched() {
        let (mut project, track) = project_with_track();
        add(&mut project, track, 0.0, 10.0);
        let original = project.clone();
        let mut history = History::default();

        let result = history.apply(&mut project, Edit::Split { at: secs(50.0), selection: vec![] });

        assert!(matches!(result, Err(EditError::NothingToDo(_))));
        assert_eq!(project, original);
        assert!(!history.can_undo());
    }

    #[test]
    fn a_closure_is_a_single_undo_step_and_rolls_back_on_error() {
        let (mut project, track) = project_with_track();
        let original = project.clone();
        let mut history = History::default();

        history
            .apply_with(&mut project, "Add Pair", move |project| {
                let a = ops::insert_event(project, track, spec(0.0, 5.0))?;
                let b = ops::insert_event(project, track, spec(10.0, 5.0))?;
                ops::group_events(project, &[a, b]).map(|_| ())
            })
            .unwrap();
        assert_eq!(project.all_events().filter(|e| e.group.is_some()).count(), 2);
        let after = project.clone();

        assert_eq!(history.undo(&mut project).unwrap(), "Add Pair");
        assert_eq!(project, original);
        history.redo(&mut project).unwrap();
        assert_eq!(project, after);

        let failed = history.apply_with(&mut project, "Broken", move |project| {
            ops::insert_event(project, track, spec(20.0, 5.0))?;
            Err(EditError::InvalidRange)
        });
        assert_eq!(failed, Err(EditError::InvalidRange));
        assert_eq!(project, after);
        assert_eq!(history.undo_label().as_deref(), Some("Add Pair"));
    }

    #[test]
    fn a_continuous_gesture_is_one_undo_step() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        let original = project.clone();
        let mut history = History::default();
        let gain = |gain| Edit::SetEventGain { ids: vec![event], gain };

        for step in [0.9, 0.7, 0.4] {
            history.apply_merged(&mut project, gain(step), 1).unwrap();
        }
        assert_eq!(project.event(event).unwrap().gain, 0.4);
        // A different gesture, then the first one again after it ended.
        history.apply_merged(&mut project, Edit::SetFadeIn { id: event, length: secs(1.0) }, 2).unwrap();
        history.end_merge();
        history.apply_merged(&mut project, gain(0.2), 1).unwrap();

        history.undo(&mut project).unwrap();
        assert_eq!(project.event(event).unwrap().gain, 0.4);
        history.undo(&mut project).unwrap();
        assert_eq!(project.event(event).unwrap().fade_in.length, Time::ZERO);
        history.undo(&mut project).unwrap();
        assert_eq!(project, original);
        assert!(!history.can_undo());

        history.redo(&mut project).unwrap();
        assert_eq!(project.event(event).unwrap().gain, 0.4);
    }

    #[test]
    fn a_failed_merged_edit_leaves_the_project_untouched() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        let mut history = History::default();
        history.apply_merged(&mut project, Edit::Stretch { id: event, new_end: secs(5.0) }, 7).unwrap();
        let before = project.clone();

        let result = history.apply_merged(&mut project, Edit::Stretch { id: event, new_end: secs(0.1) }, 7);

        assert!(matches!(result, Err(EditError::InvalidRate(_))));
        assert_eq!(project, before);
    }

    #[test]
    fn history_is_bounded() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        let mut history = History::with_limit(3);

        for step in 1..=5 {
            history
                .apply(&mut project, Edit::MoveEvents { ids: vec![event], delta: secs(1.0), track_delta: 0 })
                .unwrap();
            assert_eq!(span(&project, event).0, f64::from(step));
        }
        let mut undone = 0;
        while history.undo(&mut project).is_ok() {
            undone += 1;
        }

        assert_eq!(undone, 3);
        assert_eq!(span(&project, event).0, 2.0);
    }

    #[test]
    fn long_projects_are_remembered_for_fewer_steps() {
        let (mut project, track) = project_with_track();
        let other = project.add_track(TrackKind::Audio, "Audio 1");
        let events = [0.0, 20.0, 40.0].map(|start| add(&mut project, track, start, 10.0));
        let sound = add(&mut project, other, 0.0, 10.0);
        let mut history = History { max_events: 7, ..History::default() };
        let mut undone = |id: EventId, history: &mut History| {
            for step in 1..=20 {
                history.apply(&mut project, Edit::SetFadeIn { id, length: secs(f64::from(step) / 10.0) }).unwrap();
            }
            std::iter::from_fn(|| history.undo(&mut project).ok()).count()
        };
        // Each step keeps the three events of the track, or the one of the other.
        assert_eq!(undone(events[1], &mut history), 2);
        assert_eq!(undone(sound, &mut history), 7);
        // The last step can always be undone.
        history.max_events = 1;
        assert_eq!(undone(events[1], &mut history), 1);
    }

    #[test]
    fn every_kind_of_edit_round_trips_through_undo() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 10.0);
        let b = add(&mut project, track, 20.0, 10.0);
        let marker = ops::add_marker(&mut project, secs(1.0), "").unwrap();
        let region = ops::add_region(&mut project, secs(1.0), secs(2.0), "").unwrap();
        let mut history = History::default();
        let mut states = vec![project.clone()];

        let edits = vec![
            Edit::AddTrack { kind: TrackKind::Audio, name: "Audio 1".into() },
            Edit::SetTrackMute { track, mute: true },
            Edit::SetTrackSolo { track, solo: true },
            Edit::SetTrackLevel { track, level: 0.5 },
            Edit::SetTrackPan { track, pan: -0.5 },
            Edit::SetProjectSettings { settings: ProjectSettings { width: 1280, height: 720, ..Default::default() } },
            Edit::RenameTrack { track, name: "Main".into() },
            Edit::SetTrackColor { track, color: [9, 9, 9] },
            Edit::DuplicateTrack { track },
            Edit::InsertEvent { track, spec: spec(40.0, 5.0) },
            Edit::InsertGenerated {
                track,
                name: "Fond".into(),
                start: secs(50.0),
                length: secs(5.0),
                content: EventContent::default_solid_color(),
            },
            Edit::ChangeEventFx {
                ids: vec![a],
                from: Box::default(),
                to: Box::new(VideoFx { contrast: 0.5, ..Default::default() }),
            },
            Edit::ChangeEventTransform {
                ids: vec![a],
                from: Transform2D::default(),
                to: Transform2D { scale: [2.0, 2.0], ..Default::default() },
            },
            Edit::SetTransformKey {
                id: a,
                key: TransformKey {
                    time: secs(1.0),
                    transform: Transform2D::default(),
                    interpolation: Default::default(),
                },
            },
            Edit::RemoveTransformKey { id: a, index: 0 },
            Edit::Group { ids: vec![a, b] },
            Edit::Ungroup { ids: vec![a] },
            Edit::TrimStart { id: a, new_start: secs(1.0) },
            Edit::TrimEnd { id: a, new_end: secs(9.0) },
            Edit::TrimStartTo { ids: vec![a], at: secs(2.0) },
            Edit::TrimEndTo { ids: vec![a], at: secs(8.0) },
            Edit::Stretch { id: b, new_end: secs(25.0) },
            Edit::StretchStart { id: b, new_start: secs(21.0) },
            Edit::SetFadeIn { id: a, length: secs(1.0) },
            Edit::SetFadeOut { id: a, length: secs(1.0) },
            Edit::SetFadeCurves { ids: vec![a], curve: FadeCurve::Sharp },
            Edit::SetEventGain { ids: vec![a], gain: 0.5 },
            Edit::SetEnvelopePoint {
                id: a,
                index: None,
                point: EnvelopePoint { time: secs(1.0), value: 0.3, curve: FadeCurve::Linear },
            },
            Edit::OffsetEnvelope { id: a, delta: 0.2 },
            Edit::RemoveEnvelopePoint { id: a, index: 0 },
            Edit::ResetLevel { ids: vec![a] },
            Edit::ReverseEvents { ids: vec![a] },
            Edit::Slip { ids: vec![a], delta: secs(1.0) },
            Edit::ResetRate { ids: vec![b] },
            Edit::SetPreservePitch { ids: vec![b], preserve: false },
            Edit::SetMuted { ids: vec![b], muted: true },
            Edit::SetChannels { ids: vec![b], channels: Channels::Left },
            Edit::AddMarker { time: secs(3.0), label: "intro".into() },
            Edit::AddRegion { start: secs(3.0), end: secs(6.0), label: "verse".into() },
            Edit::MoveMarker { id: marker, time: secs(8.0) },
            Edit::RenameMarker { id: marker, label: "outro".into() },
            Edit::RemoveMarker { id: marker },
            Edit::MoveRegion { id: region, start: secs(8.0) },
            Edit::SetRegionRange { id: region, start: secs(7.0), end: secs(12.0) },
            Edit::RenameRegion { id: region, label: "chorus".into() },
            Edit::RemoveRegion { id: region },
            Edit::DeleteEvents { ids: vec![b] },
            Edit::RemoveTrack { track },
        ];
        let count = edits.len();
        for edit in edits {
            history.apply(&mut project, edit).unwrap();
            assert_ne!(&project, states.last().unwrap());
            states.push(project.clone());
        }

        for index in (0..count).rev() {
            history.undo(&mut project).unwrap();
            assert_eq!(project, states[index]);
        }
        for state in states.iter().skip(1) {
            history.redo(&mut project).unwrap();
            assert_eq!(&project, state);
        }
    }
}
