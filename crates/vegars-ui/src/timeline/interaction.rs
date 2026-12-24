//! Mouse gestures on the timeline, turned into undoable edits.
//!
//! While a drag is in progress the pending edit is applied to a *copy* of
//! the project (cheap, tracks are shared copy-on-write) which is what gets
//! painted. The real project and the undo history only change once, when
//! the mouse button is released.

use std::collections::HashSet;

use egui::{Modifiers, Pos2, Vec2};
use vegars_core::{Edit, EditError, EnvelopePoint, Event, EventId, Project, Time, TrackKind};

use super::envelope::{self, EnvelopeHit};
use super::headers::format_level;
use super::hit::{hit_test_with, Hit, Zone};
use super::layout::Layout;
use super::markers::{self, MarkHit, Part};
use super::track_envelope;
use super::velocity;
use crate::editor::{same_content, Editor, Peek};
use crate::snap;

#[derive(Clone, Debug)]
enum Drag {
    Move {
        ids: Vec<EventId>,
        /// The dragged events and their group members: they do not snap to themselves.
        moving: HashSet<EventId>,
        origin_start: Time,
        origin_track: usize,
        length: Time,
        /// Time between the start of the grabbed event and the grab point.
        grab_offset: Time,
    },
    Edge {
        id: EventId,
        left: bool,
    },
    Fade {
        id: EventId,
        fade_in: bool,
    },
    TimeSelect {
        anchor: Time,
    },
    /// `Alt` + drag: slip the content inside the selected events.
    Slip {
        ids: Vec<EventId>,
        /// Time under the pointer when the drag started.
        grab_time: Time,
    },
    /// Rubber-band selection of every event the rectangle touches.
    Marquee {
        /// Time and height in the list of tracks where it starts: the view can
        /// scroll meanwhile.
        origin: (Time, f32),
        /// Selection to extend (`Ctrl` held when the drag started).
        base: Vec<EventId>,
    },
    /// Dragging the level line of an event.
    Level {
        id: EventId,
        track_index: usize,
        /// Level under the pointer when the drag started. The line can be a few
        /// pixels away.
        grab_level: f32,
    },
    /// Dragging a keyframe of the level envelope.
    EnvelopePoint {
        id: EventId,
        track_index: usize,
        index: usize,
    },
    /// Dragging the velocity envelope of an event, or one of its keyframes.
    Velocity {
        id: EventId,
        track_index: usize,
        part: EnvelopeHit,
        /// Velocity under the pointer when the drag started.
        grab_value: f32,
        /// Height from a constant velocity to the pointer when the drag started.
        grab_offset: f32,
    },
    /// Dragging the envelope of a track, or one of its points.
    TrackEnvelope {
        hit: track_envelope::Hit,
        /// Value under the pointer when the drag started.
        grab_value: f32,
    },
    /// Dragging a marker, a region or one of its edges.
    Mark {
        hit: MarkHit,
        start: Time,
        end: Time,
        /// Time between what was grabbed and the grab point.
        grab_offset: Time,
    },
}

impl Drag {
    /// Whether it only selects events or a time: it edits nothing.
    fn only_selects(&self) -> bool {
        matches!(self, Drag::Marquee { .. } | Drag::TimeSelect { .. })
    }

    /// Whether what is held is the same, at the same place, in both projects.
    fn holds_the_same(&self, before: &Project, now: &Project) -> bool {
        let ids = match self {
            Drag::Move { moving, .. } => moving.clone(),
            Drag::Slip { ids, .. } => ids.iter().copied().collect(),
            Drag::Edge { id, .. }
            | Drag::Fade { id, .. }
            | Drag::Level { id, .. }
            | Drag::EnvelopePoint { id, .. }
            | Drag::Velocity { id, .. } => HashSet::from([*id]),
            Drag::TrackEnvelope { hit, .. } => {
                let [before, now] = [before, now].map(|project| {
                    let envelope = project.track(hit.track).and_then(|track| track.envelope(hit.kind));
                    (project.track_index(hit.track), envelope)
                });
                return before == now;
            }
            Drag::Mark { hit, .. } => return hit.mark.span(before) == hit.mark.span(now),
            Drag::Marquee { .. } | Drag::TimeSelect { .. } => return true,
        };
        placed_events(before, &ids).eq(placed_events(now, &ids))
    }
}

/// The events of `ids`, each with the position of its track.
fn placed_events<'a>(project: &'a Project, ids: &'a HashSet<EventId>) -> impl Iterator<Item = (usize, &'a Event)> + 'a {
    let events =
        project.tracks.iter().enumerate().flat_map(|(index, track)| track.events.iter().map(move |e| (index, e)));
    events.filter(|(_, event)| ids.contains(&event.id))
}

#[derive(Default)]
pub struct Interaction {
    drag: Option<Drag>,
    /// The project as it was when the drag began.
    began_on: Option<Project>,
    /// Where the button was pressed, until the pointer moves.
    pressed_at: Option<Pos2>,
    /// From the keyframe being dragged to the pointer. It is kept: a keyframe
    /// grabbed beside its centre must not jump.
    keyframe_offset: Vec2,
    /// Edit that will be committed if the drag ends now.
    pending: Option<Edit>,
    /// Project with the pending edit applied, for painting.
    preview: Option<Project>,
    /// Position the pending edit is magnetically snapped to.
    pub snap_line: Option<Time>,
    /// Selection rectangle being dragged, in screen coordinates.
    pub marquee: Option<egui::Rect>,
    /// Level being set by the drag, to display next to the pointer.
    pub level_readout: Option<String>,
}

impl Interaction {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn is_moving_events(&self) -> bool {
        matches!(self.drag, Some(Drag::Move { .. }))
    }

    pub fn is_slipping(&self) -> bool {
        matches!(self.drag, Some(Drag::Slip { .. }))
    }

    /// The part of a marker or region being dragged.
    pub fn dragged_mark(&self) -> Option<Part> {
        match self.drag {
            Some(Drag::Mark { hit, .. }) => Some(hit.part),
            _ => None,
        }
    }

    /// The project to paint: the drag preview if there is one.
    pub fn project<'a>(&'a self, editor: &'a Editor) -> &'a Project {
        self.preview.as_ref().unwrap_or(&editor.project)
    }

    /// While an edge is dragged, the first or the last picture of the event, on
    /// its own: neither its fades nor its neighbours hide where it is cut. While
    /// its content slips, the first one. For a sound, that of the picture it is
    /// grouped with, if it follows.
    pub fn peek(&self) -> Option<Peek> {
        let project = self.preview.as_ref()?;
        let (id, left) = match self.drag.as_ref()? {
            Drag::Edge { id, left } => (*id, *left),
            Drag::Slip { ids, .. } => (*ids.first()?, true),
            _ => return None,
        };
        let dragged = project.event(id)?;
        let edge = |event: &Event| if left { event.start } else { event.end() };
        let pictures = project.tracks.iter().filter(|track| track.kind == TrackKind::Video);
        let mut events = pictures.flat_map(|track| &track.events);
        let same = |event: &&Event| {
            event.id == id || event.group.is_some() && event.group == dragged.group && edge(event) == edge(dragged)
        };
        let picture = events.find(same)?;
        let last = picture.end() - project.settings.frame_rate.frame_duration();
        let time = if left { picture.start } else { last.max(picture.start) };
        let alone = Event {
            fade_in: Default::default(),
            fade_out: Default::default(),
            envelope: Vec::new(),
            gain: 1.0,
            transition: None,
            ..picture.clone()
        };
        let mut shown = project.clone();
        shown.tracks.clear();
        let track = shown.add_track(TrackKind::Video, "");
        shown.track_mut(track).ok()?.insert_event(alone);
        Some(Peek { project: shown, time })
    }

    /// Start a drag at `pos`.
    ///
    /// - on a marker or a region of the marker bar: move it, or resize the region by its edges;
    /// - elsewhere in the marker bar and in the ruler: time selection;
    /// - on an empty spot of the lanes, or anywhere with `Shift`: selection rectangle;
    /// - on an event: move, trim, fade or level, depending on the zone.
    pub fn begin(&mut self, editor: &mut Editor, layout: &Layout, pos: Pos2, modifiers: Modifiers) {
        self.cancel();
        self.began_on = Some(editor.project.clone());
        self.pressed_at = Some(pos);
        if let Some(hit) = markers::hit(&editor.project, layout, &editor.view, pos) {
            let Some((start, end)) = hit.mark.span(&editor.project) else { return };
            let grabbed = if hit.part == Part::End { end } else { start };
            let grab_offset = layout.x_to_time(&editor.view, pos.x) - grabbed;
            self.drag = Some(Drag::Mark { hit, start, end, grab_offset });
            return;
        }
        if !layout.tracks.contains(pos) {
            let targets = editor.snap_targets(&HashSet::new(), true);
            let (anchor, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
            self.drag = Some(Drag::TimeSelect { anchor });
            return;
        }
        let envelope = track_envelope::hit(&editor.project, layout, &editor.view, pos);
        if let Some(hit) = envelope.filter(|_| editor.show_envelopes && !modifiers.shift) {
            let grab_value = track_envelope::value_under(editor, layout, hit.track, hit.kind, pos.y).unwrap_or(0.0);
            let keyframe = track_envelope::point_position(editor, layout, hit);
            self.keyframe_offset = keyframe.map_or(Vec2::ZERO, |at| pos - at);
            self.drag = Some(Drag::TrackEnvelope { hit, grab_value });
            return;
        }
        let grab_time = layout.x_to_time(&editor.view, pos.x);
        let hit = hit_test_with(&editor.project, layout, &editor.view, pos, editor.show_envelopes);
        let Some(hit) = hit.filter(|_| !modifiers.shift) else {
            let base = if modifiers.command { editor.selection().to_vec() } else { Vec::new() };
            editor.set_selection(base.clone());
            let origin = (grab_time, pos.y - layout.tracks.top() + editor.view.scroll_y);
            self.drag = Some(Drag::Marquee { origin, base });
            return;
        };
        let Some(event) = editor.project.event(hit.event) else { return };
        let (start, length) = (event.start, event.length);
        self.drag = Some(match hit.zone {
            Zone::Body => {
                if !editor.is_selected(hit.event) {
                    if modifiers.command {
                        editor.add_to_selection(hit.event);
                    } else {
                        editor.select_only(hit.event);
                    }
                }
                // The one that is held first: it tells which tracks are for it.
                let others = editor.selection().iter().copied().filter(|id| *id != hit.event);
                let ids: Vec<EventId> = std::iter::once(hit.event).chain(others).collect();
                if modifiers.alt {
                    Drag::Slip { ids, grab_time }
                } else {
                    let moving = editor.project.expand_groups(&ids).into_iter().collect();
                    Drag::Move {
                        ids,
                        moving,
                        origin_start: start,
                        origin_track: hit.track_index,
                        length,
                        grab_offset: grab_time - start,
                    }
                }
            }
            Zone::LeftEdge => Drag::Edge { id: hit.event, left: true },
            Zone::RightEdge => Drag::Edge { id: hit.event, left: false },
            Zone::FadeIn => Drag::Fade { id: hit.event, fade_in: true },
            Zone::FadeOut => Drag::Fade { id: hit.event, fade_in: false },
            Zone::EnvelopePoint(index) => {
                let Some((area, max_level, event)) = plot(editor, layout, hit.event, hit.track_index) else { return };
                let keyframes = envelope::point_positions(layout, &editor.view, event, area, max_level);
                self.keyframe_offset = keyframes.get(index).map_or(Vec2::ZERO, |at| pos - *at);
                Drag::EnvelopePoint { id: hit.event, track_index: hit.track_index, index }
            }
            Zone::Velocity(part) => {
                let Some((area, _, event)) = plot(editor, layout, hit.event, hit.track_index) else { return };
                let grab_value = velocity::y_to_value(area, pos.y);
                let line = event.velocity.first().map_or(pos.y, |first| velocity::value_to_y(area, first.value));
                let grab_offset = pos.y - line;
                let keyframe = velocity::points(layout, &editor.view, event, area)
                    .find(|(index, _)| part == EnvelopeHit::Point(*index));
                self.keyframe_offset = keyframe.map_or(Vec2::ZERO, |(_, at)| pos - at);
                Drag::Velocity { id: hit.event, track_index: hit.track_index, part, grab_value, grab_offset }
            }
            Zone::EnvelopeLine => {
                let grab_level = plot(editor, layout, hit.event, hit.track_index)
                    .map_or(1.0, |(area, max_level, _)| envelope::unclamped_level(area, pos.y, max_level));
                Drag::Level { id: hit.event, track_index: hit.track_index, grab_level }
            }
        });
    }

    /// Follow the pointer during a drag.
    pub fn update(&mut self, editor: &mut Editor, layout: &Layout, pos: Pos2, modifiers: Modifiers) {
        let Some(drag) = self.drag.clone() else { return };
        if self.is_outdated(&drag, editor) {
            self.cancel();
            return;
        }
        // A long press is a drag for egui, even if the pointer does not move:
        // what was pressed a few pixels off its line or its edge must not jump.
        if self.pressed_at == Some(pos) && !drag.only_selects() {
            return;
        }
        self.pressed_at = None;
        let pos = pos - self.keyframe_offset;
        let pointer_time = layout.x_to_time(&editor.view, pos.x);
        self.snap_line = None;
        self.level_readout = None;

        let edit = match drag {
            Drag::Level { id, track_index, grab_level } => {
                let Some((area, max_level, event)) = plot(editor, layout, id, track_index) else { return };
                let level = envelope::unclamped_level(area, pos.y, max_level);
                if event.envelope.is_empty() {
                    // The line stays as far from the pointer as it was grabbed.
                    let gain = (event.gain + (level - grab_level)).clamp(0.0, max_level);
                    self.level_readout = Some(format_level(editor.project.tracks[track_index].kind, gain));
                    Edit::SetEventGain { ids: vec![id], gain }
                } else {
                    let delta = level.clamp(0.0, max_level) - grab_level.clamp(0.0, max_level);
                    Edit::OffsetEnvelope { id, delta }
                }
            }
            Drag::EnvelopePoint { id, track_index, index } => {
                let Some((area, max_level, event)) = plot(editor, layout, id, track_index) else { return };
                let Some(curve) = event.envelope.get(index).map(|point| point.curve) else { return };
                let time = editor.quantize(pointer_time).clamp(event.start, event.end()) - event.start;
                let value = envelope::y_to_level(area, pos.y, max_level);
                self.level_readout = Some(format_level(editor.project.tracks[track_index].kind, value));
                Edit::SetEnvelopePoint { id, index: Some(index), point: EnvelopePoint { time, value, curve } }
            }
            Drag::Velocity { id, track_index, part, grab_value, grab_offset } => {
                let Some((area, _, event)) = plot(editor, layout, id, track_index) else { return };
                let value = velocity::y_to_value(area, pos.y);
                match part {
                    EnvelopeHit::Point(index) => {
                        let Some(curve) = event.velocity.get(index).map(|point| point.curve) else { return };
                        let time = editor.quantize(pointer_time).clamp(event.start, event.end()) - event.start;
                        self.level_readout = Some(velocity::value_text(value));
                        Edit::SetVelocityPoint { id, index: Some(index), point: EnvelopePoint { time, value, curve } }
                    }
                    EnvelopeHit::Line => {
                        let delta = if let [only] = event.velocity.as_slice() {
                            // A constant speed stays as far from the pointer as it
                            // was grabbed, and goes to the remarkable ones.
                            let value = velocity::y_to_value(area, pos.y - grab_offset);
                            self.level_readout = Some(velocity::value_text(value));
                            value - only.value
                        } else {
                            value - grab_value
                        };
                        Edit::OffsetVelocity { id, delta }
                    }
                }
            }
            Drag::TrackEnvelope { hit, grab_value } => {
                let track_envelope::Hit { track, kind, part } = hit;
                let Some(value) = track_envelope::value_under(editor, layout, track, kind, pos.y) else { return };
                let envelope = editor.project.track(track).and_then(|track| track.envelope(kind));
                let points = envelope.map_or(&[][..], |envelope| envelope.points());
                match part {
                    EnvelopeHit::Point(index) => {
                        let Some(curve) = points.get(index).map(|point| point.curve) else { return };
                        let time = editor.quantize(pointer_time).max(Time::ZERO);
                        self.level_readout = Some(track_envelope::value_text(kind, value));
                        let point = EnvelopePoint { time, value, curve };
                        Edit::SetTrackEnvelopePoint { track, kind, index: Some(index), point }
                    }
                    EnvelopeHit::Line => {
                        let delta = value - grab_value;
                        if let [only] = points {
                            let (low, high) = kind.range();
                            let value = (only.value + delta).clamp(low, high);
                            self.level_readout = Some(track_envelope::value_text(kind, value));
                        }
                        Edit::OffsetTrackEnvelope { track, kind, delta }
                    }
                }
            }
            Drag::Slip { ids, grab_time } => {
                let rate = editor.project.settings.frame_rate;
                Edit::Slip { ids, delta: (pointer_time - grab_time).snap_to_frame(rate) }
            }
            Drag::Marquee { origin: (time, height), base } => {
                let origin = Pos2::new(
                    layout.time_to_x(&editor.view, time),
                    layout.tracks.top() - editor.view.scroll_y + height,
                );
                // Nothing behind the headers or the ruler: it could not be seen.
                let rect = egui::Rect::from_two_pos(origin, layout.tracks.clamp(pos));
                self.marquee = Some(rect.intersect(layout.tracks));
                // An undo may have taken away some of those selected before.
                let mut others: HashSet<EventId> = editor.project.all_events().map(|event| event.id).collect();
                let mut selected: Vec<EventId> = base.into_iter().filter(|id| others.remove(id)).collect();
                for (index, track) in editor.project.tracks.iter().enumerate() {
                    for event in &track.events {
                        let touched = layout.event_rect(&editor.view, index, event).intersects(rect);
                        if touched && others.contains(&event.id) {
                            selected.push(event.id);
                        }
                    }
                }
                editor.set_selection(selected);
                return;
            }
            Drag::TimeSelect { anchor } => {
                let targets = editor.snap_targets(&HashSet::new(), false);
                let (time, snapped) = editor.snap_time(pointer_time, &targets);
                self.snap_line = snapped;
                if time == anchor {
                    editor.time_selection = None;
                } else {
                    editor.choose_range(anchor.min(time), anchor.max(time));
                }
                editor.cursor = time;
                return;
            }
            Drag::Move { ids, moving, origin_start, origin_track, length, grab_offset } => {
                let desired = (pointer_time - grab_offset).max(Time::ZERO);
                let targets = editor.snap_targets(&moving, true);
                let start = self.snap_start(editor, desired, length, &targets);
                let track_delta =
                    layout.track_at(&editor.view, pos.y).map_or(0, |index| index as i32 - origin_track as i32);
                let moved =
                    |track_delta| Edit::MoveEvents { ids: ids.clone(), delta: start - origin_start, track_delta };
                // A move to an incompatible track falls back to a move along the same track.
                let edit = moved(track_delta);
                if track_delta != 0 && edit.apply(&mut editor.project.clone()).is_err() {
                    moved(0)
                } else {
                    edit
                }
            }
            Drag::Mark { hit, start, end, grab_offset } => {
                let desired = (pointer_time - grab_offset).max(Time::ZERO);
                let targets = editor.snap_targets_for_mark(hit.mark);
                let moved = match hit.part {
                    Part::Body => {
                        let new_start = self.snap_start(editor, desired, end - start, &targets);
                        (new_start, new_start + (end - start))
                    }
                    Part::Start | Part::End => {
                        // An edge stops one frame before the other one.
                        let frame = editor.project.settings.frame_rate.frame_duration();
                        let (time, snapped) = editor.snap_time(desired, &targets);
                        let (new_start, new_end) = match hit.part {
                            Part::End => (start, time.max(start + frame)),
                            _ => (time.min(end - frame), end),
                        };
                        self.snap_line = snapped.filter(|_| time == new_start || time == new_end);
                        (new_start, new_end)
                    }
                };
                if moved == (start, end) {
                    // Back where it was: nothing to undo.
                    self.pending = None;
                    self.preview = None;
                    return;
                }
                hit.place_at(moved.0, moved.1)
            }
            Drag::Edge { id, left } => {
                // The events that follow the edge must not hold it back.
                let moving = editor.project.expand_groups(&[id]).into_iter().collect();
                let targets = editor.snap_targets(&moving, true);
                let (time, snapped) = editor.snap_time(pointer_time, &targets);
                self.snap_line = snapped;
                let edge = editor.project.event(id).map(|event| if left { event.start } else { event.end() });
                if edge == Some(time) {
                    // Back where it was: nothing to undo.
                    (self.pending, self.preview) = (None, None);
                    return;
                }
                match (left, modifiers.command) {
                    (true, false) => Edit::TrimStart { id, new_start: time },
                    (true, true) => Edit::StretchStart { id, new_start: time },
                    (false, false) => Edit::TrimEnd { id, new_end: time },
                    (false, true) => Edit::Stretch { id, new_end: time },
                }
            }
            Drag::Fade { id, fade_in } => {
                let Some(event) = editor.project.event(id) else { return };
                let (start, end) = (event.start, event.end());
                let targets = editor.snap_targets(&HashSet::from([id]), true);
                let (time, snapped) = editor.snap_time(pointer_time.clamp(start, end), &targets);
                self.snap_line = snapped;
                if fade_in {
                    Edit::SetFadeIn { id, length: time - start }
                } else {
                    Edit::SetFadeOut { id, length: end - time }
                }
            }
        };

        let mut preview = editor.project.clone();
        match edit.apply(&mut preview) {
            Ok(()) => {
                self.preview = Some(preview);
                self.pending = Some(edit);
            }
            // Back where it started.
            Err(EditError::NothingToDo(_)) => {
                self.preview = None;
                self.pending = None;
            }
            // Not applicable right now (for instance a stretch beyond 4x):
            // keep showing the last valid state.
            Err(_) => self.snap_line = None,
        }
    }

    /// Whether the project changed under the drag, which must be given up: what
    /// it holds is no longer where it was, or an undo was made that its own edit
    /// would keep from being redone. The rest can change meanwhile: files are
    /// imported, markers are added...
    fn is_outdated(&self, drag: &Drag, editor: &Editor) -> bool {
        let changed = self.began_on.as_ref().filter(|before| !same_content(before, &editor.project));
        let Some(before) = changed.filter(|_| !drag.only_selects()) else { return false };
        editor.redo_label().is_some() || !drag.holds_the_same(before, &editor.project)
    }

    /// Where something of `length` dragged to `desired` starts: whichever of
    /// its ends is the closest to a target sticks to it.
    fn snap_start(&mut self, editor: &Editor, desired: Time, length: Time, targets: &[Time]) -> Time {
        match snap::snap_span(desired, length, targets, editor.snap_threshold()) {
            Some((start, target)) => {
                self.snap_line = Some(target);
                start
            }
            None => editor.quantize(desired),
        }
    }

    /// End the drag and commit its edit as a single undo step.
    pub fn finish(&mut self, editor: &mut Editor) {
        let changes = self.preview.as_ref().is_some_and(|preview| *preview != editor.project);
        if let Some(edit) = self.pending.take().filter(|_| changes) {
            editor.apply(edit);
        }
        self.cancel();
    }

    /// Abandon the drag without changing the project.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
}

/// Plot area, maximum level and event for the envelope of `id`.
fn plot<'a>(
    editor: &'a Editor,
    layout: &Layout,
    id: EventId,
    track_index: usize,
) -> Option<(egui::Rect, f32, &'a Event)> {
    let track = editor.project.tracks.get(track_index)?;
    let event = track.event(id)?;
    let area = envelope::area(layout.event_rect(&editor.view, track_index, event));
    Some((area, track.kind.max_level(), event))
}

/// What hovering `hit` would let the user drag, for the mouse cursor.
pub fn cursor_for(hit: Option<Hit>) -> egui::CursorIcon {
    match hit.map(|hit| hit.zone) {
        Some(Zone::LeftEdge | Zone::RightEdge) => egui::CursorIcon::ResizeHorizontal,
        Some(Zone::FadeIn) => egui::CursorIcon::ResizeNeSw,
        Some(Zone::FadeOut) => egui::CursorIcon::ResizeNwSe,
        Some(Zone::EnvelopeLine | Zone::Velocity(EnvelopeHit::Line)) => egui::CursorIcon::ResizeVertical,
        Some(Zone::EnvelopePoint(_) | Zone::Velocity(EnvelopeHit::Point(_))) => egui::CursorIcon::Move,
        Some(Zone::Body) | None => egui::CursorIcon::Default,
    }
}

#[cfg(test)]
mod tests {
    use egui::{pos2, vec2, Rect};
    use vegars_core::{EventSpec, OverlapKind};

    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// Two video tracks and an audio track at 10 px/s; lanes are 76 px high.
    fn fixture() -> (Editor, Layout) {
        let mut editor = Editor::default();
        editor.project.add_track(TrackKind::Video, "Vidéo 2");
        editor.view.pixels_per_second = 10.0;
        let layout = Layout::for_project(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 600.0)), &editor.project);
        (editor, layout)
    }

    fn spec(start: f64, length: f64) -> EventSpec {
        let (start, length) = (secs(start), secs(length));
        EventSpec { name: "clip".into(), media: None, start, length, source_offset: Time::ZERO }
    }

    fn add(editor: &mut Editor, track_index: usize, start: f64, length: f64) -> EventId {
        let track = editor.project.tracks[track_index].id;
        editor.project.add_event(track, spec(start, length)).unwrap()
    }

    /// Screen position of a time (seconds) on a track, `y` pixels into its lane.
    fn at(layout: &Layout, editor: &Editor, seconds: f64, track_index: usize, y: f32) -> Pos2 {
        let lane = layout.lane(&editor.view, track_index);
        pos2(layout.time_to_x(&editor.view, secs(seconds)), lane.top() + y)
    }

    type Spot = (f64, usize, f32);

    fn begin(interaction: &mut Interaction, editor: &mut Editor, layout: &Layout, spot: Spot, modifiers: Modifiers) {
        let pos = at(layout, editor, spot.0, spot.1, spot.2);
        interaction.begin(editor, layout, pos, modifiers);
    }

    fn update(interaction: &mut Interaction, editor: &mut Editor, layout: &Layout, spot: Spot, modifiers: Modifiers) {
        let pos = at(layout, editor, spot.0, spot.1, spot.2);
        interaction.update(editor, layout, pos, modifiers);
    }

    fn span(project: &Project, id: EventId) -> (f64, f64) {
        let event = project.event(id).unwrap();
        (event.start.as_secs_f64(), event.end().as_secs_f64())
    }

    #[test]
    fn a_clip_is_dragged_to_another_track_without_its_sound() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let ids = [1, 2].map(|track| add(&mut editor, track, 10.0, 10.0));
        // The sound was selected first: the picture is what is held.
        editor.set_selection(vec![ids[1], ids[0]]);
        editor.group_selection();
        let mut interaction = Interaction::default();
        begin(&mut interaction, &mut editor, &layout, (15.0, 1, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (17.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(ids.map(|id| editor.project.track_index_of_event(id).unwrap()), [0, 2]);
        assert_eq!(ids.map(|id| span(&editor.project, id)), [(12.0, 22.0); 2]);
    }

    #[test]
    fn dragging_a_body_moves_the_event_on_release_only() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (22.0, 0, 40.0), NONE);

        assert!(editor.is_selected(id));
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
        assert_eq!(span(interaction.project(&editor), id), (17.0, 27.0));

        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (17.0, 27.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Déplacer"));
        assert!(!interaction.is_dragging());
    }

    #[test]
    fn cancelling_a_drag_leaves_no_trace() {
        let (mut editor, layout) = fixture();
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (40.0, 0, 40.0), NONE);
        interaction.cancel();

        assert_eq!(span(interaction.project(&editor), id), (10.0, 20.0));
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn a_drag_is_given_up_when_what_it_holds_changes() {
        use vegars_core::{Envelope, EnvelopeKind};
        let shift = |id| Edit::MoveEvents { ids: vec![id], delta: secs(10.0), track_delta: 0 };
        type Change<'a> = &'a dyn Fn(&mut Editor, EventId);
        let on_clip = (23.0, 0, 50.0);
        let cases: [(Spot, Change); 7] = [
            (on_clip, &|editor, _| (0..2).for_each(|_| editor.undo())),
            // About another clip, but it can be redone.
            (on_clip, &|editor, _| editor.undo()),
            // An import can push what follows.
            (on_clip, &|editor, id| _ = editor.apply(shift(id))),
            ((20.2, 0, 50.0), &|editor, id| _ = editor.apply(Edit::DeleteEvents { ids: vec![id] })),
            // The second keyframe is now the first one.
            ((25.0, 0, 19.0), &|editor, id| _ = editor.apply(Edit::RemoveEnvelopePoint { id, index: 0 })),
            // The sound track goes down, with the envelope that is held.
            ((25.0, 2, 38.0), &|editor, _| editor.add_track(TrackKind::Video)),
            // In the marker bar.
            ((50.5, 0, -32.0), &|editor, _| {
                editor.apply(Edit::MoveMarker { id: editor.project.markers[0].id, time: secs(70.0) });
            }),
        ];
        for (case, (spot, change)) in cases.into_iter().enumerate() {
            let (mut editor, layout) = fixture();
            editor.snapping = false;
            let [id, other] = [0, 1].map(|track| add(&mut editor, track, 10.0, 10.0));
            let point = |at: f64| EnvelopePoint { time: secs(at), value: 1.0, curve: Default::default() };
            editor.project.event_mut(id).unwrap().envelope = vec![point(1.5), point(5.0), point(9.0)];
            vegars_core::ops::add_marker(&mut editor.project, secs(50.0), "").unwrap();
            let mut volume = Envelope::new(EnvelopeKind::Volume);
            volume.set_point(point(25.0));
            let sound = editor.project.tracks[2].id;
            editor.project.track_mut(sound).unwrap().envelopes = vec![volume];
            editor.apply(shift(id));
            editor.apply(shift(other));
            let mut interaction = Interaction::default();
            let further = |seconds: f64| (spot.0 + seconds, spot.1, spot.2);
            begin(&mut interaction, &mut editor, &layout, spot, NONE);
            update(&mut interaction, &mut editor, &layout, further(1.0), NONE);
            assert!(*interaction.project(&editor) != editor.project, "case {case}");

            change(&mut editor, id);
            let (changed, redo) = (editor.project.clone(), editor.redo_label());
            update(&mut interaction, &mut editor, &layout, further(2.0), NONE);
            assert!(*interaction.project(&editor) == changed, "case {case}");
            update(&mut interaction, &mut editor, &layout, further(3.0), NONE);
            interaction.finish(&mut editor);
            assert!(editor.project == changed && editor.redo_label() == redo, "case {case}");
        }
    }

    #[test]
    fn a_drag_goes_on_while_the_rest_of_the_project_changes() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();
        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 50.0), NONE);
        let changes: [fn(&mut Editor); 6] = [
            |editor| editor.project.name = "Film".to_owned(),
            // A file is imported, then another one is placed.
            |editor| {
                editor.apply_with("Importer un média", |project| {
                    project.add_media("a.wav", secs(5.0), None, None);
                    Ok(())
                });
            },
            |editor| _ = add(editor, 0, 100.0, 10.0),
            |editor| editor.add_marker(std::time::Instant::now()),
            |editor| {
                let track = editor.project.tracks[0].id;
                editor.apply_live(Edit::SetTrackLevel { track, level: 0.5 }, 1);
            },
            |editor| {
                let track = editor.project.tracks[0].id;
                editor.project.track_mut(track).unwrap().set_height(150.0);
            },
        ];
        for (step, change) in changes.into_iter().enumerate() {
            change(&mut editor);
            let moved = 1.0 + step as f64;
            update(&mut interaction, &mut editor, &layout, (15.0 + moved, 0, 50.0), NONE);
            assert_eq!(span(interaction.project(&editor), id), (10.0 + moved, 20.0 + moved), "change {step}");
        }
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (16.0, 26.0));
        assert_eq!((editor.project.markers.len(), editor.project.tracks[0].events.len()), (1, 2));
    }

    #[test]
    fn a_rectangle_does_not_select_what_an_undo_took_away() {
        let (mut editor, layout) = fixture();
        let [kept, swept] = [10.0, 30.0].map(|start| add(&mut editor, 0, start, 5.0));
        let track = editor.project.tracks[0].id;
        editor.apply_with("Couper", move |project| project.add_event(track, spec(50.0, 5.0)).map(|_| ()));
        editor.select_all();
        editor.toggle_selected(swept);
        let mut interaction = Interaction::default();
        begin(&mut interaction, &mut editor, &layout, (28.0, 0, 30.0), Modifiers::COMMAND);
        editor.undo();
        update(&mut interaction, &mut editor, &layout, (32.0, 0, 50.0), Modifiers::COMMAND);
        assert_eq!(editor.selection(), [kept, swept]);
    }

    #[test]
    fn a_velocity_envelope_is_dragged_by_its_line_or_its_points() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 20.0);
        editor.apply(Edit::AddVelocity { ids: vec![id] });
        let velocity = |project: &Project| project.event(id).unwrap().velocity.clone();
        // Height, in the lane, of a speed: between the title and the bottom.
        let lane = layout.lane(&editor.view, 0);
        let rect = layout.event_rect(&editor.view, 0, editor.project.event(id).unwrap());
        let area = envelope::area(rect);
        let height = |value: f32| area.bottom() - area.height() * (value + 1.0) / 4.0 - lane.top();
        let mut interaction = Interaction::default();

        // The whole line, down to a freeze frame.
        begin(&mut interaction, &mut editor, &layout, (20.0, 0, height(1.0)), NONE);
        update(&mut interaction, &mut editor, &layout, (20.0, 0, height(0.02)), NONE);
        assert_eq!(interaction.level_readout.as_deref(), Some("0 % (image figée)"));
        interaction.finish(&mut editor);
        assert_eq!(velocity(&editor.project)[0].value, 0.0);
        assert_eq!(editor.undo_label().as_deref(), Some("Vélocité"));

        // A keyframe added by a double-click, then moved.
        velocity::double_click(&mut editor, id, EnvelopeHit::Line, secs(20.0));
        begin(&mut interaction, &mut editor, &layout, (20.0, 0, height(0.0)), NONE);
        update(&mut interaction, &mut editor, &layout, (25.0, 0, height(-1.0) + 40.0), NONE);
        interaction.finish(&mut editor);
        let points = velocity(&editor.project);
        assert_eq!((points.len(), points[1].time, points[1].value), (2, secs(15.0), -1.0));
        velocity::double_click(&mut editor, id, EnvelopeHit::Point(1), secs(25.0));
        assert_eq!(velocity(&editor.project).len(), 1);
    }

    #[test]
    fn a_track_envelope_is_dragged_by_its_line_or_its_points() {
        use vegars_core::EnvelopeKind;
        let (mut editor, layout) = fixture();
        let track = editor.project.tracks[2].id;
        add(&mut editor, 2, 0.0, 60.0);
        let kind = EnvelopeKind::Volume;
        editor.apply(Edit::AddTrackEnvelope { track, kind });
        let points = |project: &Project| project.track(track).unwrap().envelope(kind).unwrap().points().to_vec();
        // The middle of the lane is the neutral volume.
        let middle = layout.lane(&editor.view, 2).height() / 2.0;
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (20.0, 2, middle), NONE);
        update(&mut interaction, &mut editor, &layout, (20.0, 2, 0.0), NONE);
        assert_eq!(points(interaction.project(&editor))[0].value, 2.0);
        assert_eq!(points(&editor.project)[0].value, 1.0);
        interaction.cancel();

        let edit = Edit::SetTrackEnvelopePoint {
            track,
            kind,
            index: None,
            point: EnvelopePoint { time: secs(20.0), value: 1.0, curve: Default::default() },
        };
        editor.apply(edit);
        begin(&mut interaction, &mut editor, &layout, (20.0, 2, middle), NONE);
        update(&mut interaction, &mut editor, &layout, (30.0, 2, 500.0), NONE);
        interaction.finish(&mut editor);
        let moved = points(&editor.project);
        assert_eq!((moved.len(), moved[1].time, moved[1].value), (2, secs(30.0), 0.0));

        // Hidden, it leaves the events alone.
        editor.show_envelopes = false;
        begin(&mut interaction, &mut editor, &layout, (0.5, 2, middle), NONE);
        update(&mut interaction, &mut editor, &layout, (5.5, 2, middle), NONE);
        assert_eq!(points(interaction.project(&editor)), moved);
    }

    #[test]
    fn a_moved_event_snaps_to_its_neighbour_and_can_overlap_into_a_crossfade() {
        let (mut editor, layout) = fixture();
        let first = add(&mut editor, 0, 0.0, 10.0);
        let second = add(&mut editor, 0, 20.0, 10.0);
        let mut interaction = Interaction::default();

        // Dropped 0.4 s (4 px) short of the neighbour: magnetised onto its end.
        begin(&mut interaction, &mut editor, &layout, (25.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.4, 0, 40.0), NONE);
        assert_eq!(interaction.snap_line, Some(secs(10.0)));
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, second), (10.0, 20.0));
        assert!(editor.project.tracks[0].overlaps().is_empty());

        // Dragged further left, well past the snapping distance: automatic crossfade.
        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (12.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        let overlaps = editor.project.tracks[0].overlaps();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].kind, OverlapKind::Crossfade);
        assert_eq!((overlaps[0].outgoing, overlaps[0].incoming), (first, second));
        assert_eq!((overlaps[0].start, overlaps[0].end), (secs(7.0), secs(10.0)));
    }

    #[test]
    fn snapping_off_only_quantizes_to_frames() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        add(&mut editor, 0, 0.0, 10.0);
        let second = add(&mut editor, 0, 20.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (25.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.4, 0, 40.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(interaction.snap_line, None);
        assert_eq!(span(&editor.project, second), (10.4, 20.4));
    }

    #[test]
    fn events_move_to_another_track_of_the_same_kind_only() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.0, 1, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.track_index_of_event(id), Some(1));

        // Over the audio track: the event stays on its track but still follows horizontally.
        begin(&mut interaction, &mut editor, &layout, (15.0, 1, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (18.0, 2, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.track_index_of_event(id), Some(1));
        assert_eq!(span(&editor.project, id), (13.0, 23.0));
    }

    #[test]
    fn edges_trim_and_ctrl_stretches() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (19.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (16.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (10.0, 16.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 1.0);

        begin(&mut interaction, &mut editor, &layout, (15.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (13.0, 0, 40.0), Modifiers::COMMAND);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (10.0, 13.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 2.0);

        begin(&mut interaction, &mut editor, &layout, (10.2, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (11.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (11.0, 13.0));
        assert_eq!(editor.project.event(id).unwrap().source_offset, secs(2.0));
    }

    #[test]
    fn an_edge_takes_the_group_along_unless_groups_are_ignored() {
        let (mut editor, layout) = fixture();
        let ids = [0, 2].map(|track| add(&mut editor, track, 10.0, 10.0));
        editor.set_selection(ids.to_vec());
        editor.group_selection();
        let drag = |editor: &mut Editor, from: f64, to: f64| {
            let mut interaction = Interaction::default();
            begin(&mut interaction, editor, &layout, (from, 0, 40.0), NONE);
            update(&mut interaction, editor, &layout, (to, 0, 40.0), NONE);
            interaction.finish(editor);
            ids.map(|id| span(&editor.project, id))
        };
        // Snapping is on: the sound must not hold the picture back.
        assert_eq!(drag(&mut editor, 19.8, 19.2), [(10.0, 19.2); 2]);
        editor.undo();
        assert_eq!(ids.map(|id| span(&editor.project, id)), [(10.0, 20.0); 2]);
        editor.toggle_ignore_groups();
        assert_eq!(drag(&mut editor, 19.8, 16.0), [(10.0, 16.0), (10.0, 20.0)]);
        // Undo leaves the switch alone.
        editor.undo();
        assert!(editor.project.ignore_groups);
        // Now the sound is a mark to stick to.
        assert_eq!(drag(&mut editor, 10.2, 14.0), [(14.0, 20.0), (10.0, 20.0)]);
        assert_eq!(drag(&mut editor, 14.2, 10.3), [(10.0, 20.0); 2]);
    }

    #[test]
    fn the_picture_an_edge_falls_on_is_shown_while_it_is_dragged() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let ids = [0, 2].map(|track| add(&mut editor, track, 10.0, 10.0));
        let next = add(&mut editor, 0, 18.0, 10.0);
        editor.set_selection(ids.to_vec());
        editor.group_selection();
        let frame = editor.project.settings.frame_rate.frame_duration();
        let mut interaction = Interaction::default();
        // By the sound: it is the picture that is shown, without its crossfade.
        begin(&mut interaction, &mut editor, &layout, (19.8, 2, 40.0), NONE);
        assert!(interaction.peek().is_none(), "nothing has moved yet");
        update(&mut interaction, &mut editor, &layout, (21.0, 2, 40.0), NONE);
        let peek = interaction.peek().unwrap();
        assert_eq!(peek.time, secs(21.0) - frame);
        let shown: Vec<EventId> = peek.project.all_events().map(|event| event.id).collect();
        assert_eq!(shown, [ids[0]]);
        assert_eq!(peek.project.event(ids[0]).unwrap().end(), secs(21.0));
        interaction.finish(&mut editor);
        assert!(interaction.peek().is_none());

        begin(&mut interaction, &mut editor, &layout, (18.2, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (22.0, 0, 40.0), NONE);
        let peek = interaction.peek().unwrap();
        assert_eq!((peek.time, peek.project.event(next).is_some()), (secs(22.0), true));
        // Moving events shows the project as usual.
        interaction.cancel();
        begin(&mut interaction, &mut editor, &layout, (25.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (30.0, 0, 40.0), NONE);
        assert!(interaction.peek().is_none());
    }

    #[test]
    fn a_drag_brought_back_changes_nothing() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let point = EnvelopePoint { time: secs(5.0), value: 0.5, curve: Default::default() };
        editor.project.event_mut(id).unwrap().envelope = vec![point];
        // Its line would be what is held.
        editor.show_envelopes = false;
        let before = editor.project.clone();
        // By its body, slipping, and by an edge.
        for (from, modifiers) in [(15.0, NONE), (15.0, Modifiers::ALT), (19.8, NONE)] {
            let mut interaction = Interaction::default();
            begin(&mut interaction, &mut editor, &layout, (from, 0, 40.0), modifiers);
            let back = if from > 19.0 { 20.0 } else { from };
            for to in [from - 2.0, back] {
                update(&mut interaction, &mut editor, &layout, (to, 0, 40.0), modifiers);
            }
            interaction.finish(&mut editor);
            assert!(editor.project == before, "from {from}");
            assert_eq!(editor.undo_label(), None, "from {from}");
        }
    }

    #[test]
    fn a_stretch_beyond_the_limit_keeps_the_last_valid_preview() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (19.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), Modifiers::COMMAND);
        update(&mut interaction, &mut editor, &layout, (10.5, 0, 40.0), Modifiers::COMMAND);
        interaction.finish(&mut editor);

        assert_eq!(span(&editor.project, id), (10.0, 15.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 2.0);
    }

    /// Drag from one time to another along the marker bar.
    fn drag_mark(editor: &mut Editor, layout: &Layout, from: f64, to: f64) -> Option<Time> {
        let at = |editor: &Editor, seconds: f64| {
            pos2(layout.time_to_x(&editor.view, secs(seconds)), layout.marker_bar.center().y)
        };
        let mut interaction = Interaction::default();
        interaction.begin(editor, layout, at(editor, from), NONE);
        assert!(interaction.dragged_mark().is_some());
        interaction.update(editor, layout, at(editor, to), NONE);
        let snapped = interaction.snap_line;
        interaction.finish(editor);
        snapped
    }

    #[test]
    fn markers_are_dragged_with_snapping_in_one_undo_step() {
        let (mut editor, layout) = fixture();
        add(&mut editor, 0, 20.0, 10.0);
        let id = vegars_core::ops::add_marker(&mut editor.project, secs(10.0), "").unwrap();
        let time = |editor: &Editor| editor.project.markers.iter().find(|m| m.id == id).unwrap().time;

        // Grabbed half a second after its time, and dropped near the event.
        assert_eq!(drag_mark(&mut editor, &layout, 10.5, 20.9), Some(secs(20.0)));
        assert_eq!(time(&editor), secs(20.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Déplacer le marqueur"));
        editor.undo();
        assert_eq!((time(&editor), editor.undo_label()), (secs(10.0), None));

        // Without snapping: on the frame grid.
        editor.snapping = false;
        assert_eq!(drag_mark(&mut editor, &layout, 10.5, 20.9), None);
        assert_eq!(time(&editor), secs(20.4));
        // Dropped where it was: no undo step. Dragged too far left: stops at zero.
        editor.undo();
        drag_mark(&mut editor, &layout, 10.5, 10.5);
        assert_eq!(editor.undo_label(), None);
        drag_mark(&mut editor, &layout, 10.5, 0.0);
        assert_eq!(time(&editor), Time::ZERO);
    }

    #[test]
    fn regions_are_dragged_whole_or_by_an_edge() {
        let (mut editor, layout) = fixture();
        add(&mut editor, 0, 40.0, 10.0);
        let id = vegars_core::ops::add_region(&mut editor.project, secs(10.0), secs(20.0), "").unwrap();
        let bounds = |editor: &Editor| {
            let region = editor.project.regions.iter().find(|r| r.id == id).unwrap();
            (region.start.as_secs_f64(), region.end.as_secs_f64())
        };

        // Its end sticks to the start of the event.
        assert_eq!(drag_mark(&mut editor, &layout, 15.0, 34.7), Some(secs(40.0)));
        assert_eq!(bounds(&editor), (30.0, 40.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Déplacer la région"));

        assert_eq!(drag_mark(&mut editor, &layout, 39.8, 49.5), Some(secs(50.0)));
        assert_eq!(bounds(&editor), (30.0, 50.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Redimensionner la région"));
        editor.snapping = false;
        drag_mark(&mut editor, &layout, 30.0, 35.0);
        assert_eq!(bounds(&editor), (35.0, 50.0));
        // An edge never crosses the other one.
        drag_mark(&mut editor, &layout, 35.0, 60.0);
        assert_eq!(bounds(&editor), (49.96, 50.0));
        for _ in 0..4 {
            editor.undo();
        }
        assert_eq!((bounds(&editor), editor.undo_label()), ((10.0, 20.0), None));
    }

    #[test]
    fn corner_handles_set_fades() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (10.3, 0, 5.0), NONE);
        update(&mut interaction, &mut editor, &layout, (13.0, 0, 30.0), NONE);
        interaction.finish(&mut editor);
        begin(&mut interaction, &mut editor, &layout, (19.7, 0, 5.0), NONE);
        update(&mut interaction, &mut editor, &layout, (18.0, 0, 30.0), NONE);
        interaction.finish(&mut editor);

        let event = editor.project.event(id).unwrap();
        assert_eq!((event.fade_in.length, event.fade_out.length), (secs(3.0), secs(2.0)));
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
    }

    #[test]
    fn dragging_the_level_line_sets_the_gain() {
        let (mut editor, layout) = fixture();
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();
        // Lane of 76 px: the plot area spans y = 19 (100 %) to y = 71 (0 %).
        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 19.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.0, 0, 45.0), NONE);
        assert_eq!(interaction.level_readout.as_deref(), Some("50 %"));
        interaction.finish(&mut editor);

        assert_eq!(editor.project.event(id).unwrap().gain, 0.5);
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Niveau de l'événement"));
    }

    #[test]
    fn a_line_grabbed_beside_it_keeps_its_value_until_it_is_dragged_up_or_down() {
        let (mut editor, layout) = fixture();
        let [picture, slowed, sound] = [0, 1, 2].map(|track| add(&mut editor, track, 10.0, 20.0));
        let normal = EnvelopePoint { time: Time::ZERO, value: 1.0, curve: Default::default() };
        editor.project.event_mut(slowed).unwrap().velocity = vec![normal];
        editor.project.event_mut(picture).unwrap().gain = 0.5;
        let value = |editor: &Editor, id: EventId| {
            let event = editor.project.event(id).unwrap();
            event.velocity.first().map_or(event.gain, |only| only.value)
        };
        for (track, id, low, high) in [(0, picture, 0.0, 1.0), (1, slowed, -1.0, 3.0), (2, sound, 0.0, 2.0)] {
            let before = value(&editor, id);
            // The three lines are half-way up their plot area.
            for from in [42.0, 48.0] {
                let drag = |editor: &mut Editor, seconds: f64, y: f32| {
                    let mut interaction = Interaction::default();
                    begin(&mut interaction, editor, &layout, (20.0, track, from), NONE);
                    update(&mut interaction, editor, &layout, (seconds, track, y), NONE);
                    interaction.finish(editor);
                };
                drag(&mut editor, 26.0, from);
                assert_eq!((value(&editor, id), editor.undo_label()), (before, None));
                for (y, end) in [(500.0, low), (-500.0, high)] {
                    drag(&mut editor, 20.0, y);
                    assert_eq!(value(&editor, id), end);
                    editor.undo();
                }
            }
        }
    }

    #[test]
    fn a_long_press_without_a_move_edits_nothing() {
        let (mut editor, layout) = fixture();
        let point = EnvelopePoint { time: secs(5.0), value: 0.5, curve: Default::default() };
        let id = add(&mut editor, 0, 10.0, 10.0);
        editor.project.event_mut(id).unwrap().envelope = vec![point];
        // Close enough to stick to it.
        add(&mut editor, 1, 20.5, 10.0);
        let before = editor.project.clone();
        // An edge, a fade, a keyframe and the event, a few pixels off.
        for (seconds, y) in [(10.5, 60.0), (10.5, 5.0), (15.4, 48.0), (17.0, 60.0)] {
            let mut interaction = Interaction::default();
            begin(&mut interaction, &mut editor, &layout, (seconds, 0, y), NONE);
            update(&mut interaction, &mut editor, &layout, (seconds, 0, y), NONE);
            interaction.finish(&mut editor);
            assert!(editor.project == before && editor.undo_label().is_none(), "at {seconds} s, {y} px");
        }
        // On the ruler, it goes there as a click does.
        let mut interaction = Interaction::default();
        let pos = pos2(layout.time_to_x(&editor.view, secs(40.0)), layout.ruler.center().y);
        interaction.begin(&mut editor, &layout, pos, NONE);
        interaction.update(&mut editor, &layout, pos, NONE);
        assert_eq!(editor.cursor, secs(40.0));
    }

    #[test]
    fn keyframes_are_dragged_in_time_and_level() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let point = |at: f64, value| EnvelopePoint { time: secs(at), value, curve: Default::default() };
        editor.project.event_mut(id).unwrap().envelope = vec![point(2.0, 1.0), point(8.0, 1.0)];
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (12.0, 0, 19.0), NONE);
        update(&mut interaction, &mut editor, &layout, (14.0, 0, 71.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.event(id).unwrap().envelope, vec![point(4.0, 0.0), point(8.0, 1.0)]);

        // Dragging the line between keyframes moves the whole envelope.
        begin(&mut interaction, &mut editor, &layout, (19.0, 0, 19.0), NONE);
        update(&mut interaction, &mut editor, &layout, (19.0, 0, 32.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.event(id).unwrap().envelope, vec![point(4.0, 0.0), point(8.0, 0.75)]);
    }

    #[test]
    fn a_keyframe_grabbed_beside_its_centre_does_not_jump() {
        use vegars_core::{Envelope, EnvelopeKind};
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let [level, speed, _] = [0, 1, 2].map(|track| add(&mut editor, track, 10.0, 20.0));
        let kind = EnvelopeKind::Volume;
        // Each one is half-way up its plot area, 20 s from the start.
        let point = |at: f64, value| EnvelopePoint { time: secs(at), value, curve: Default::default() };
        editor.project.event_mut(level).unwrap().envelope = vec![point(10.0, 0.5)];
        editor.project.event_mut(speed).unwrap().velocity = vec![point(10.0, 1.0)];
        let track = editor.project.tracks[2].id;
        let mut volume = Envelope::new(kind);
        volume.set_point(point(20.0, 1.0));
        editor.project.track_mut(track).unwrap().envelopes = vec![volume];
        let keyframe = |editor: &Editor, index: usize| {
            let point = match index {
                0 => editor.project.event(level).unwrap().envelope[0],
                1 => editor.project.event(speed).unwrap().velocity[0],
                _ => editor.project.track(track).unwrap().envelope(kind).unwrap().points()[0],
            };
            // In thousandths: heights are not exact.
            (point.time, (point.value * 1000.0).round())
        };
        for (index, middle) in [(0, 45.0), (1, 45.0), (2, 38.0)] {
            let (time, value) = keyframe(&editor, index);
            for (x, y) in [(0.3, 4.0), (-0.3, -4.0)] {
                let from = (20.0 + x, index, middle + y);
                let drag = |editor: &mut Editor, seconds: f64, pixels: f32| {
                    let mut interaction = Interaction::default();
                    begin(&mut interaction, editor, &layout, from, NONE);
                    update(&mut interaction, editor, &layout, (from.0 + seconds, index, from.2 + pixels), NONE);
                    interaction.finish(editor);
                    let moved = keyframe(editor, index);
                    editor.undo();
                    moved
                };
                assert_eq!(drag(&mut editor, 5.0, 0.0), (time + secs(5.0), value), "sideways, {index}");
                let (same_time, lower) = drag(&mut editor, 0.0, 13.0);
                assert!(same_time == time && lower < value, "down, {index}");
            }
        }
    }

    #[test]
    fn hidden_envelopes_cannot_be_grabbed() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        editor.show_envelopes = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 19.0), NONE);
        update(&mut interaction, &mut editor, &layout, (17.0, 0, 45.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(editor.project.event(id).unwrap().gain, 1.0);
        assert_eq!(span(&editor.project, id), (12.0, 22.0));
    }

    #[test]
    fn alt_drag_slips_the_content_without_moving_the_event() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        editor.project.event_mut(id).unwrap().source_offset = secs(8.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), Modifiers::ALT);
        update(&mut interaction, &mut editor, &layout, (18.0, 0, 40.0), Modifiers::ALT);
        assert!(interaction.is_slipping());
        interaction.finish(&mut editor);

        let event = editor.project.event(id).unwrap();
        assert_eq!(event.source_offset, secs(5.0));
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Glisser le contenu"));
    }

    #[test]
    fn dragging_empty_space_selects_with_a_rectangle() {
        let (mut editor, layout) = fixture();
        let a = add(&mut editor, 0, 10.0, 5.0);
        let b = add(&mut editor, 1, 12.0, 5.0);
        let far = add(&mut editor, 0, 40.0, 5.0);
        let sound = add(&mut editor, 2, 11.0, 5.0);
        let mut interaction = Interaction::default();

        // From an empty spot of track 0 down to track 1, across both events.
        begin(&mut interaction, &mut editor, &layout, (8.0, 0, 30.0), NONE);
        update(&mut interaction, &mut editor, &layout, (13.0, 1, 30.0), NONE);
        assert!(interaction.marquee.is_some());
        interaction.finish(&mut editor);
        assert_eq!(editor.selection(), [a, b]);
        assert_eq!(editor.undo_label(), None);
        assert!(interaction.marquee.is_none());

        // Ctrl extends the selection; Shift starts a rectangle even over an event.
        begin(&mut interaction, &mut editor, &layout, (10.5, 2, 30.0), Modifiers::COMMAND.plus(Modifiers::SHIFT));
        update(&mut interaction, &mut editor, &layout, (11.5, 2, 40.0), Modifiers::COMMAND);
        interaction.finish(&mut editor);
        assert_eq!(editor.selection(), [a, b, sound]);
        assert!(!editor.is_selected(far));
        assert_eq!(span(&editor.project, sound), (11.0, 16.0));
    }

    #[test]
    fn the_rectangle_takes_what_it_covers_and_nothing_out_of_sight() {
        let (mut editor, layout) = fixture();
        let ids = [0, 10, 20, 30, 40, 50].map(|start| add(&mut editor, 0, f64::from(start), 5.0));
        let mut interaction = Interaction::default();
        editor.view.scroll = 38.0;
        // To the left from after the clip at 40 s, and on over the headers.
        begin(&mut interaction, &mut editor, &layout, (48.0, 0, 20.0), NONE);
        update(&mut interaction, &mut editor, &layout, (22.0, 0, 50.0), NONE);
        assert_eq!(editor.selection(), [ids[4]]);
        // The view goes on under the pointer: what was swept is still taken.
        let pointer = at(&layout, &editor, 38.0, 0, 50.0);
        editor.view.scroll = 8.0;
        interaction.update(&mut editor, &layout, pointer, NONE);
        assert_eq!(editor.selection(), &ids[1..5]);
        interaction.finish(&mut editor);

        // Down the list of tracks too.
        let below = add(&mut editor, 1, 10.0, 5.0);
        begin(&mut interaction, &mut editor, &layout, (8.5, 0, 20.0), NONE);
        update(&mut interaction, &mut editor, &layout, (12.0, 0, 50.0), NONE);
        assert_eq!(editor.selection(), [ids[1]]);
        let pointer = at(&layout, &editor, 12.0, 0, 50.0);
        editor.view.scroll_y = 60.0;
        interaction.update(&mut editor, &layout, pointer, NONE);
        assert_eq!(editor.selection(), [ids[1], below]);
    }

    #[test]
    fn dragging_in_the_ruler_makes_a_time_selection() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let mut interaction = Interaction::default();
        let in_ruler = |seconds: f64| pos2(layout.time_to_x(&editor.view, secs(seconds)), layout.ruler.center().y);
        let (from, to) = (in_ruler(30.0), in_ruler(12.0));

        interaction.begin(&mut editor, &layout, from, NONE);
        interaction.update(&mut editor, &layout, to, NONE);
        interaction.finish(&mut editor);

        assert_eq!(editor.time_selection, Some((secs(12.0), secs(30.0))));
        assert_eq!(editor.cursor, secs(12.0));
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn grouped_events_follow_the_dragged_one() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let picture = add(&mut editor, 0, 10.0, 10.0);
        let sound = add(&mut editor, 2, 10.0, 10.0);
        editor.apply(Edit::Group { ids: vec![picture, sound] });
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (20.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(span(&editor.project, sound), (15.0, 25.0));
    }
}
