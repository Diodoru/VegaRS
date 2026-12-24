//! Mouse-driven event edits: move, trim, time-stretch and fade handles.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::event::{Channels, Event, MAX_RATE, MIN_RATE};
use crate::fade::FadeCurve;
use crate::ids::{EventId, GroupId, MediaId, TrackId};
use crate::ops::group_edges::near;
use crate::ops::ripple::{self, Gap};
use crate::project::Project;
use crate::time::Time;

/// Move events by `delta` on the timeline and by `track_delta` tracks
/// (positive = down). Group members move together. The move is clamped so
/// that no event starts before zero.
///
/// Only the events of the kind of the first one change track: a picture goes to
/// another video track while its sounds stay on theirs.
///
/// Dropping an event over a neighbour needs no extra step: the overlap is
/// reported as an automatic crossfade by [`crate::crossfade`]. With
/// auto-ripple on, events downstream of the moved ones follow by `delta`.
pub fn move_events(project: &mut Project, ids: &[EventId], delta: Time, track_delta: i32) -> EditResult<()> {
    let ids = project.expand_groups(ids);
    let Some(first) = ids.first() else {
        return Err(EditError::NothingToDo("no event to move"));
    };
    let kind = project.find_event(*first).ok_or(EditError::EventNotFound(*first))?.0.kind;
    // (event, source track index, target track index, original start)
    let mut moves = Vec::with_capacity(ids.len());
    for id in &ids {
        let source = project.track_index_of_event(*id).ok_or(EditError::EventNotFound(*id))?;
        let track_delta = if project.tracks[source].kind == kind { track_delta } else { 0 };
        let target = usize::try_from(source as i64 + i64::from(track_delta))
            .ok()
            .filter(|index| *index < project.tracks.len())
            .ok_or(EditError::TrackOutOfRange)?;
        if project.tracks[source].kind != project.tracks[target].kind {
            return Err(EditError::TrackKindMismatch);
        }
        let start = project.tracks[source].event(*id).map(|e| e.start).unwrap_or_default();
        moves.push((*id, source, target, start));
    }
    let pivot = moves.iter().map(|m| m.3).min().unwrap_or_default();
    let delta = delta.max(-pivot);
    if delta == Time::ZERO && track_delta == 0 {
        return Err(EditError::NothingToDo("the events are already there"));
    }

    let affected: Vec<TrackId> = moves.iter().map(|m| project.tracks[m.1].id).collect();
    if let Some(targets) = ripple::targets(project, &affected).filter(|_| ripple::holds_footage(project, &ids)) {
        let moved: HashSet<EventId> = ids.iter().copied().collect();
        ripple::with_whole_clips(project, &ids, |project| {
            ripple::slide_after(project, &targets, pivot, delta, &moved);
        });
    }

    for (id, source, target, start) in moves {
        let source_track = Arc::make_mut(&mut project.tracks[source]);
        let Some(mut event) = source_track.remove_event(id) else { continue };
        event.start = start + delta;
        Arc::make_mut(&mut project.tracks[target]).insert_event(event);
    }
    Ok(())
}

/// Drag the left edge of an event to `new_start`. The content stays in
/// place on the timeline: the source offset advances with the edge.
pub fn trim_event_start(project: &mut Project, id: EventId, new_start: Time) -> EditResult<()> {
    let track = project.track_of_event_mut(id)?;
    let event = track.event_mut(id).ok_or(EditError::EventNotFound(id))?;
    if new_start < Time::ZERO || new_start >= event.end() {
        return Err(EditError::InvalidLength);
    }
    event.cut_start(new_start);
    track.sort_events();
    Ok(())
}

/// Drag the right edge of an event to `new_end`. With auto-ripple on,
/// downstream events follow the edge.
pub fn trim_event_end(project: &mut Project, id: EventId, new_end: Time) -> EditResult<()> {
    resize_end_with_ripple(project, id, new_end, false)
}

/// `Ctrl` + drag the right edge: the event keeps the same source material
/// and plays it faster or slower to fit its new length. The resulting rate
/// must stay within 0.25x-4x.
pub fn stretch_event_end(project: &mut Project, id: EventId, new_end: Time) -> EditResult<()> {
    resize_end_with_ripple(project, id, new_end, true)
}

/// `Ctrl` + drag the left edge: like [`stretch_event_end`], but the end of
/// the event stays in place and its start moves.
pub fn stretch_event_start(project: &mut Project, id: EventId, new_start: Time) -> EditResult<()> {
    let track = project.track_of_event_mut(id)?;
    let event = track.event_mut(id).ok_or(EditError::EventNotFound(id))?;
    let new_length = event.end() - new_start;
    if new_start < Time::ZERO || new_length <= Time::ZERO {
        return Err(EditError::InvalidLength);
    }
    let rate = event.rate * event.length.ratio(new_length);
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(EditError::InvalidRate(rate));
    }
    event.scale_envelope(new_length.ratio(event.length));
    event.start = new_start;
    event.length = new_length;
    event.rate = rate;
    event.clamp_fades();
    track.sort_events();
    Ok(())
}

fn resize_end_with_ripple(project: &mut Project, id: EventId, new_end: Time, stretch: bool) -> EditResult<()> {
    let (track, old_end) =
        project.find_event(id).map(|(track, event)| (track.id, event.end())).ok_or(EditError::EventNotFound(id))?;
    resize_end(project, id, new_end, stretch)?;
    ripple::follow_edge(project, &[(track, old_end)], new_end - old_end, &[id]);
    Ok(())
}

pub(crate) fn resize_end(project: &mut Project, id: EventId, new_end: Time, stretch: bool) -> EditResult<()> {
    let event = project.event(id).ok_or(EditError::EventNotFound(id))?;
    let old_length = event.length;
    let new_length = new_end - event.start;
    if new_length <= Time::ZERO {
        return Err(EditError::InvalidLength);
    }
    let rate = if stretch { event.rate * old_length.ratio(new_length) } else { event.rate };
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(EditError::InvalidRate(rate));
    }

    let event = project.event_mut(id)?;
    if event.reversed && !stretch {
        // The right edge of a reversed event shows the start of its source range.
        event.source_offset += (old_length - new_length).scale(rate);
    }
    if stretch {
        event.scale_envelope(new_length.ratio(old_length));
    } else {
        event.slice_envelope(Time::ZERO, new_length);
    }
    event.length = new_length;
    event.rate = rate;
    event.clamp_fades();
    Ok(())
}

/// Drag the fade-in handle (top-left corner). The length is clamped so the
/// two fades of an event never cross.
pub fn set_fade_in(project: &mut Project, id: EventId, length: Time) -> EditResult<()> {
    let event = project.event_mut(id)?;
    event.fade_in.length = length.clamp(Time::ZERO, event.length - event.fade_out.length);
    Ok(())
}

/// Drag the fade-out handle (top-right corner). The length is clamped so
/// the two fades of an event never cross.
pub fn set_fade_out(project: &mut Project, id: EventId, length: Time) -> EditResult<()> {
    let event = project.event_mut(id)?;
    event.fade_out.length = length.clamp(Time::ZERO, event.length - event.fade_in.length);
    Ok(())
}

/// Give both fades of the given events the same curve. The curves also shape
/// the automatic crossfades the events take part in.
pub fn set_fade_curves(project: &mut Project, ids: &[EventId], curve: FadeCurve) -> EditResult<()> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no event selected"));
    }
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    for id in ids {
        let event = project.event_mut(*id)?;
        event.fade_in.curve = curve;
        event.fade_out.curve = curve;
    }
    Ok(())
}

/// The events among `ids` (and their group members) that `at` falls
/// strictly inside, latest first.
fn events_around(project: &Project, ids: &[EventId], at: Time) -> EditResult<Vec<EventId>> {
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    let mut around: Vec<(Time, EventId)> = project
        .expand_groups(ids)
        .into_iter()
        .filter_map(|id| {
            project.event(id).filter(|event| event.start < at && at < event.end()).map(|event| (event.start, id))
        })
        .collect();
    if around.is_empty() {
        return Err(EditError::NothingToDo("the cursor is not inside a selected event"));
    }
    around.sort();
    around.reverse();
    Ok(around.into_iter().map(|(_, id)| id).collect())
}

/// Trim the start of the events up to `at` (`Alt+[`): what is before the
/// cursor is removed. With auto-ripple on, each trimmed event and what
/// follows it move back to close the gap.
pub fn trim_start_to(project: &mut Project, ids: &[EventId], at: Time) -> EditResult<()> {
    let mut gaps = Vec::new();
    for id in events_around(project, ids, at)? {
        let (track, event) = project.find_event(id).ok_or(EditError::EventNotFound(id))?;
        gaps.push(Gap::left_by(track.id, event, event.start, at));
        trim_event_start(project, id, at)?;
    }
    ripple::close_gaps(project, &ripple::of_footage(gaps));
    Ok(())
}

/// Trim the end of the events back to `at` (`Alt+]`): what is after the
/// cursor is removed. With auto-ripple on, what follows closes the gap.
pub fn trim_end_to(project: &mut Project, ids: &[EventId], at: Time) -> EditResult<()> {
    let mut gaps = Vec::new();
    for id in events_around(project, ids, at)? {
        let (track, event) = project.find_event(id).ok_or(EditError::EventNotFound(id))?;
        gaps.push(Gap::left_by(track.id, event, at, event.end()));
        resize_end(project, id, at, false)?;
    }
    ripple::close_gaps(project, &ripple::of_footage(gaps));
    Ok(())
}

/// Toggle reverse playback of the given events. The rest of their groups goes
/// the same way as them, each at its own speed.
pub fn reverse_events(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    let clips = clips_of(project, ids);
    for_each_event(project, ids, |event| event.reversed = !event.reversed)?;
    play_as_one(project, &clips, ids, |event, model| event.reversed = model.reversed);
    Ok(())
}

/// Bring the given events, and their groups, back to normal speed. Their length
/// is kept, so they show more or less of their source.
pub fn reset_rate(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    let clips = clips_of(project, ids);
    for_each_event(project, ids, |event| event.rate = 1.0)?;
    play_as_one(project, &clips, ids, |event, model| event.rate = model.rate);
    Ok(())
}

/// The footage of the groups of `ids`, with their tracks, before its speed or its
/// direction changes. Each group begins with the first of its events in `ids`.
pub(crate) fn clips_of(project: &Project, ids: &[EventId]) -> Vec<Vec<(TrackId, Event)>> {
    let footage = |id: EventId| {
        let (track, event) = project.find_event(id).filter(|(_, event)| !event.content.is_generated())?;
        Some((track.id, event.clone()))
    };
    let mut seen = HashSet::new();
    let first = ids.iter().filter_map(|id| footage(*id)?.1.group.filter(|group| seen.insert(*group)).map(|_| *id));
    let first: Vec<EventId> = first.collect();
    first.into_iter().map(|id| project.expand_groups(&[id]).into_iter().filter_map(footage).collect()).collect()
}

/// Where the source would be at the time zero of the timeline, for events that
/// play it at the same rate in the same direction: what two of them have to
/// keep between them to stay in time.
pub(crate) fn anchor(event: &Event) -> Time {
    if event.reversed {
        event.source_offset + event.end().scale(event.rate)
    } else {
        event.source_offset - event.start.scale(event.rate)
    }
}

/// How long two events are played together, if they are.
pub(crate) fn shared(a: &Event, b: &Event) -> Time {
    a.end().min(b.end()) - a.start.max(b.start)
}

/// Whether two events of a group are played along with each other, in the same way.
pub(crate) fn are_in_time(a: &Event, b: &Event) -> bool {
    // The same recording, or that of another device made at the same time.
    let together = a.media == b.media || near(a.start, b.start) && near(a.end(), b.end());
    // Stretched to lengths in whole ticks, their rates differ by a hair.
    let alike = a.reversed == b.reversed && (a.rate - b.rate).abs() < 1e-6;
    a.media.is_some() && b.media.is_some() && together && alike && shared(a, b) > Time::ZERO
}

/// Have the events grouped with one whose speed or direction changed do the
/// same: the picture and the sounds of a clip play as one. `clips` is how they
/// were, and `ids` those that were changed on their own; `follow` gives an event
/// what changed in another one.
///
/// A group may hold several clips one after the other. Those on the track of the
/// first event keep the part of the source they show, and so does the first event
/// of a clip that has none there. The others go with the one they are played along
/// with: they keep the lead or the delay they had on it, even when they do not
/// start or end together. What is from another file, such as a jingle, keeps the
/// part it shows when its file does not go that far.
pub(crate) fn play_as_one(
    project: &mut Project,
    clips: &[Vec<(TrackId, Event)>],
    ids: &[EventId],
    follow: impl Fn(&mut Event, &Event),
) {
    for clip in clips {
        let Some((first, others)) = clip.split_first() else { continue };
        let Some(model) = project.event(first.1.id).cloned() else { continue };
        let (mut leading, following): (Vec<_>, Vec<_>) = others.iter().partition(|(track, _)| *track == first.0);
        for (_, other) in &leading {
            if let Some(event) = project.event_mut(other.id).ok().filter(|_| !ids.contains(&other.id)) {
                follow(event, &model);
            }
        }
        leading.insert(0, first);
        for placed in following {
            let (track, other) = placed;
            // What overlaps on a track is not played as one.
            let played = leading.iter().filter(|(on, leader)| on != track && are_in_time(leader, other));
            let leader = played.map(|(_, leader)| leader).max_by_key(|leader| shared(leader, other));
            let changed = leader.and_then(|leader| Some((leader, project.event(leader.id)?.clone())));
            leading.push(placed);
            let duration = other.media.and_then(|media| project.media(media)).map_or(Time::MAX, |media| media.duration);
            let Ok(event) = project.event_mut(other.id) else { continue };
            let Some((before, after)) = changed else {
                if !ids.contains(&other.id) {
                    follow(event, &model);
                }
                continue;
            };
            (event.rate, event.reversed) = (after.rate, after.reversed);
            let offset = event.source_offset + anchor(&after) - anchor(event) + anchor(other) - anchor(before);
            let is_in_file = offset >= Time::ZERO && offset + event.source_reach() <= duration;
            if event.media == before.media || is_in_file {
                event.source_offset = offset;
            }
        }
    }
}

/// Choose whether the given events keep their pitch when time-stretched.
pub fn set_preserve_pitch(project: &mut Project, ids: &[EventId], preserve: bool) -> EditResult<()> {
    for_each_event(project, ids, |event| event.preserve_pitch = preserve)
}

/// Silence the given audio events, or have them heard again.
pub fn set_muted(project: &mut Project, ids: &[EventId], muted: bool) -> EditResult<()> {
    for_each_event(project, ids, |event| event.muted = muted)
}

/// Choose which channels of their sound the given audio events play.
pub fn set_channels(project: &mut Project, ids: &[EventId], channels: Channels) -> EditResult<()> {
    for_each_event(project, ids, |event| event.channels = channels)
}

/// Slip: move the content of the events (and of their group members) by
/// `delta` on the timeline without moving or resizing the events. The source
/// never slips before its beginning or, when the media is known, past its end:
/// the picture and the sounds of a clip all stop with the first of them.
pub fn slip_events(project: &mut Project, ids: &[EventId], delta: Time) -> EditResult<()> {
    let ids = project.expand_groups(ids);
    if delta == Time::ZERO {
        return Err(EditError::NothingToDo("no slip"));
    }
    // How far each can go, both ways. A photo has nothing to slip.
    let mut limits: HashMap<EventId, (Time, Time)> = HashMap::new();
    let mut clips: HashMap<GroupId, (Time, Time)> = HashMap::new();
    let mut recordings: HashMap<(GroupId, MediaId), usize> = HashMap::new();
    for event in ids.iter().filter_map(|id| project.event(*id)) {
        if let (Some(group), Some(media)) = (event.group, event.media) {
            *recordings.entry((group, media)).or_default() += 1;
        }
    }
    for id in &ids {
        let event = project.event(*id).ok_or(EditError::EventNotFound(*id))?;
        let duration = event.media.and_then(|media| project.media(media)).map(|media| media.duration);
        if event.content.is_generated() || duration == Some(Time::ZERO) {
            continue;
        }
        let latest = duration.map_or(Time::MAX, |duration| duration - event.source_reach()).max(event.source_offset);
        let before = event.source_offset.max(Time::ZERO).scale(1.0 / event.rate);
        let after = (latest - event.source_offset).scale(1.0 / event.rate);
        let limit = if event.reversed { (-before, after) } else { (-after, before) };
        limits.insert(*id, limit);
        // Music laid whole under a clip has nowhere to go: it does not hold it.
        let is_whole = limit == (Time::ZERO, Time::ZERO);
        let alone = event.group.zip(event.media).is_some_and(|key| recordings.get(&key) == Some(&1));
        if let Some(group) = event.group.filter(|_| !project.ignore_groups && !(is_whole && alone)) {
            let clip = clips.entry(group).or_insert(limit);
            *clip = (clip.0.max(limit.0), clip.1.min(limit.1));
        }
    }
    let mut slipped = false;
    for (id, own) in limits {
        let event = project.event_mut(id)?;
        let (least, most) = event.group.and_then(|group| clips.get(&group)).copied().unwrap_or(own);
        let (least, most) = (least.max(own.0), most.min(own.1));
        let shift = delta.clamp(least, most).scale(event.rate);
        slipped |= shift != Time::ZERO;
        event.source_offset += if event.reversed { shift } else { -shift };
    }
    if slipped {
        Ok(())
    } else {
        Err(EditError::NothingToDo("the content cannot go any further"))
    }
}

pub(crate) fn for_each_event(
    project: &mut Project,
    ids: &[EventId],
    mut change: impl FnMut(&mut Event),
) -> EditResult<()> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no event selected"));
    }
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    for id in ids {
        change(project.event_mut(*id)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crossfade::OverlapKind;
    use crate::ops::group::group_events;
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    #[test]
    fn moving_onto_a_neighbour_creates_a_crossfade() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 10.0);
        let b = add(&mut project, track, 12.0, 10.0);
        assert!(project.track(track).unwrap().overlaps().is_empty());

        move_events(&mut project, &[b], secs(-4.0), 0).unwrap();

        let overlaps = project.track(track).unwrap().overlaps();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].kind, OverlapKind::Crossfade);
        assert_eq!((overlaps[0].outgoing, overlaps[0].incoming), (a, b));
        assert_eq!((overlaps[0].start, overlaps[0].end), (secs(8.0), secs(10.0)));

        // Moving it away again removes the crossfade.
        move_events(&mut project, &[b], secs(6.0), 0).unwrap();
        assert!(project.track(track).unwrap().overlaps().is_empty());
    }

    #[test]
    fn moving_past_a_neighbour_keeps_the_track_sorted() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 2.0);
        let b = add(&mut project, track, 5.0, 2.0);

        move_events(&mut project, &[a], secs(10.0), 0).unwrap();

        let order: Vec<EventId> = project.track(track).unwrap().events.iter().map(|e| e.id).collect();
        assert_eq!(order, vec![b, a]);
    }

    #[test]
    fn move_is_clamped_at_the_timeline_start() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 2.0, 2.0);
        let b = add(&mut project, track, 6.0, 2.0);

        move_events(&mut project, &[a, b], secs(-5.0), 0).unwrap();

        // Both moved by the same clamped amount, keeping their spacing.
        assert_eq!(span(&project, a), (0.0, 2.0));
        assert_eq!(span(&project, b), (4.0, 6.0));
        assert!(matches!(move_events(&mut project, &[a], secs(-1.0), 0), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn grouped_events_move_together() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 5.0);
        let a = add(&mut project, audio, 0.0, 5.0);
        group_events(&mut project, &[v, a]).unwrap();

        move_events(&mut project, &[v], secs(3.0), 0).unwrap();

        assert_eq!(span(&project, a), (3.0, 8.0));
    }

    #[test]
    fn events_change_track_within_the_same_kind() {
        let (mut project, video_1) = project_with_track();
        let video_2 = project.add_track(TrackKind::Video, "Video 2");
        project.add_track(TrackKind::Audio, "Audio 1");
        let event = add(&mut project, video_1, 0.0, 5.0);

        move_events(&mut project, &[event], Time::ZERO, 1).unwrap();
        assert_eq!(project.find_event(event).unwrap().0.id, video_2);

        assert_eq!(move_events(&mut project, &[event], Time::ZERO, 1), Err(EditError::TrackKindMismatch));
        assert_eq!(move_events(&mut project, &[event], Time::ZERO, -5), Err(EditError::TrackOutOfRange));
        assert_eq!(project.find_event(event).unwrap().0.id, video_2);
    }

    #[test]
    fn ripple_move_drags_downstream_events() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 2.0);
        let b = add(&mut project, track, 4.0, 2.0);
        let c = add(&mut project, track, 8.0, 2.0);
        project.auto_ripple = true;

        move_events(&mut project, &[b], secs(1.0), 0).unwrap();

        assert_eq!(span(&project, a), (0.0, 2.0));
        assert_eq!(span(&project, b), (5.0, 7.0));
        assert_eq!(span(&project, c), (9.0, 11.0));
    }

    #[test]
    fn trim_start_keeps_content_in_place() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 6.0);

        trim_event_start(&mut project, event, secs(12.0)).unwrap();

        let trimmed = project.event(event).unwrap();
        assert_eq!(span(&project, event), (12.0, 16.0));
        assert_eq!(trimmed.source_offset, secs(2.0));
        assert_eq!(trim_event_start(&mut project, event, secs(16.0)), Err(EditError::InvalidLength));
    }

    #[test]
    fn trim_end_changes_length_only() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 6.0);
        let next = add(&mut project, track, 20.0, 2.0);

        trim_event_end(&mut project, event, secs(13.0)).unwrap();

        assert_eq!(span(&project, event), (10.0, 13.0));
        assert_eq!(project.event(event).unwrap().rate, 1.0);
        assert_eq!(span(&project, next), (20.0, 22.0));
        assert_eq!(trim_event_end(&mut project, event, secs(10.0)), Err(EditError::InvalidLength));
    }

    #[test]
    fn ripple_trim_end_drags_downstream_events() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 6.0);
        let next = add(&mut project, track, 6.0, 2.0);
        project.auto_ripple = true;

        trim_event_end(&mut project, event, secs(4.0)).unwrap();

        assert_eq!(span(&project, next), (4.0, 6.0));
    }

    #[test]
    fn stretch_changes_rate_and_keeps_source_span() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);

        stretch_event_end(&mut project, event, secs(5.0)).unwrap();
        let stretched = project.event(event).unwrap();
        assert_eq!(stretched.rate, 2.0);
        assert_eq!(stretched.source_span(), secs(10.0));

        stretch_event_end(&mut project, event, secs(20.0)).unwrap();
        let stretched = project.event(event).unwrap();
        assert_eq!(stretched.rate, 0.5);
        assert_eq!(stretched.source_span(), secs(10.0));
    }

    #[test]
    fn stretch_from_the_left_edge_keeps_the_end_and_the_source_span() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 10.0);

        stretch_event_start(&mut project, event, secs(15.0)).unwrap();

        let stretched = project.event(event).unwrap();
        assert_eq!(span(&project, event), (15.0, 20.0));
        assert_eq!(stretched.rate, 2.0);
        assert_eq!(stretched.source_offset, Time::ZERO);
        assert_eq!(stretched.source_span(), secs(10.0));
        assert!(matches!(stretch_event_start(&mut project, event, secs(19.5)), Err(EditError::InvalidRate(_))));
    }

    #[test]
    fn stretch_is_limited_to_the_supported_rates() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);

        assert!(matches!(stretch_event_end(&mut project, event, secs(1.0)), Err(EditError::InvalidRate(_))));
        assert!(matches!(stretch_event_end(&mut project, event, secs(100.0)), Err(EditError::InvalidRate(_))));
        assert_eq!(span(&project, event), (0.0, 10.0));
    }

    #[test]
    fn fades_cannot_cross_each_other() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);

        set_fade_in(&mut project, event, secs(4.0)).unwrap();
        set_fade_out(&mut project, event, secs(9.0)).unwrap();
        let faded = project.event(event).unwrap();
        assert_eq!((faded.fade_in.length, faded.fade_out.length), (secs(4.0), secs(6.0)));

        set_fade_in(&mut project, event, secs(-1.0)).unwrap();
        assert_eq!(project.event(event).unwrap().fade_in.length, Time::ZERO);
    }

    #[test]
    fn reverse_toggles_and_rate_resets() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        stretch_event_end(&mut project, event, secs(5.0)).unwrap();

        reverse_events(&mut project, &[event]).unwrap();
        reset_rate(&mut project, &[event]).unwrap();
        let changed = project.event(event).unwrap();
        assert!(changed.reversed);
        assert_eq!((changed.rate, changed.length), (1.0, secs(5.0)));

        reverse_events(&mut project, &[event]).unwrap();
        assert!(!project.event(event).unwrap().reversed);
        assert!(matches!(reverse_events(&mut project, &[]), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn trimming_a_reversed_event_keeps_its_content_in_place() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        reverse_events(&mut project, &[event]).unwrap();
        let shown_at_five = project.event(event).unwrap().source_time_at(secs(5.0));

        trim_event_start(&mut project, event, secs(2.0)).unwrap();
        assert_eq!(project.event(event).unwrap().source_time_at(secs(5.0)), shown_at_five);
        trim_event_end(&mut project, event, secs(8.0)).unwrap();
        assert_eq!(project.event(event).unwrap().source_time_at(secs(5.0)), shown_at_five);
    }

    #[test]
    fn slip_moves_content_but_not_the_event() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 5.0);
        project.event_mut(event).unwrap().source_offset = secs(8.0);

        // Dragging the content 2 s to the right shows earlier source material.
        slip_events(&mut project, &[event], secs(2.0)).unwrap();
        assert_eq!(project.event(event).unwrap().source_offset, secs(6.0));
        assert_eq!(span(&project, event), (10.0, 15.0));

        // The source cannot slip before its beginning.
        slip_events(&mut project, &[event], secs(60.0)).unwrap();
        assert_eq!(project.event(event).unwrap().source_offset, Time::ZERO);
    }

    #[test]
    fn slip_stops_at_the_end_of_known_media() {
        let (mut project, track) = project_with_track();
        let media = project.add_media("clip.mp4", secs(12.0), None, None);
        let event = add(&mut project, track, 0.0, 5.0);
        project.event_mut(event).unwrap().media = Some(media);

        slip_events(&mut project, &[event], secs(-60.0)).unwrap();

        assert_eq!(project.event(event).unwrap().source_offset, secs(7.0));
    }

    #[test]
    fn pitch_is_preserved_by_default_and_can_be_released() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        assert!(project.event(event).unwrap().preserve_pitch);

        set_preserve_pitch(&mut project, &[event], false).unwrap();
        assert!(!project.event(event).unwrap().preserve_pitch);
        // The setting follows the event through a split.
        let right = crate::ops::split_event(&mut project, event, secs(4.0)).unwrap();
        assert!(!project.event(right).unwrap().preserve_pitch);

        // Events saved before the option existed keep their pitch.
        let mut json = serde_json::to_value(project.event(event).unwrap()).unwrap();
        json.as_object_mut().unwrap().remove("preserve_pitch");
        let old: Event = serde_json::from_value(json).unwrap();
        assert!(old.preserve_pitch);
    }

    #[test]
    fn trimming_to_the_cursor_cuts_what_is_before_or_after_it() {
        let (mut project, track) = project_with_track();
        let first = add(&mut project, track, 0.0, 10.0);
        let second = add(&mut project, track, 12.0, 6.0);

        trim_start_to(&mut project, &[first], secs(3.0)).unwrap();
        assert_eq!(span(&project, first), (3.0, 10.0));
        assert_eq!(project.event(first).unwrap().source_offset, secs(3.0));
        trim_end_to(&mut project, &[first], secs(8.0)).unwrap();
        assert_eq!(span(&project, first), (3.0, 8.0));
        assert_eq!(span(&project, second), (12.0, 18.0));

        // The cursor has to be inside a selected event.
        assert!(matches!(trim_start_to(&mut project, &[first], secs(9.0)), Err(EditError::NothingToDo(_))));
        assert!(matches!(trim_end_to(&mut project, &[first, second], secs(3.0)), Err(EditError::NothingToDo(_))));
        assert_eq!(
            trim_start_to(&mut project, &[EventId(999)], secs(4.0)),
            Err(EditError::EventNotFound(EventId(999)))
        );
    }

    #[test]
    fn trimming_to_the_cursor_ripples_what_follows() {
        let (mut project, track) = project_with_track();
        let first = add(&mut project, track, 2.0, 8.0);
        let second = add(&mut project, track, 10.0, 5.0);
        project.auto_ripple = true;

        // The start is cut and everything moves back: the event starts where it did.
        trim_start_to(&mut project, &[first], secs(5.0)).unwrap();
        assert_eq!(span(&project, first), (2.0, 7.0));
        assert_eq!(project.event(first).unwrap().source_offset, secs(3.0));
        assert_eq!(span(&project, second), (7.0, 12.0));

        trim_end_to(&mut project, &[first], secs(4.0)).unwrap();
        assert_eq!(span(&project, first), (2.0, 4.0));
        assert_eq!(span(&project, second), (4.0, 9.0));
    }

    #[test]
    fn trimming_to_the_cursor_keeps_grouped_events_together() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let picture = add(&mut project, video, 0.0, 10.0);
        let sound = add(&mut project, audio, 0.0, 10.0);
        group_events(&mut project, &[picture, sound]).unwrap();

        trim_start_to(&mut project, &[picture], secs(4.0)).unwrap();
        trim_end_to(&mut project, &[sound], secs(9.0)).unwrap();

        assert_eq!(span(&project, picture), (4.0, 9.0));
        assert_eq!(span(&project, sound), (4.0, 9.0));
    }

    #[test]
    fn fade_curves_apply_to_both_ends() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);

        set_fade_curves(&mut project, &[event], FadeCurve::Smooth).unwrap();

        let event = project.event(event).unwrap();
        assert_eq!((event.fade_in.curve, event.fade_out.curve), (FadeCurve::Smooth, FadeCurve::Smooth));
        assert!(matches!(set_fade_curves(&mut project, &[], FadeCurve::Fast), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn trimming_shrinks_fades_to_fit() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        set_fade_in(&mut project, event, secs(3.0)).unwrap();
        set_fade_out(&mut project, event, secs(3.0)).unwrap();

        trim_event_end(&mut project, event, secs(4.0)).unwrap();

        let trimmed = project.event(event).unwrap();
        assert_eq!((trimmed.fade_in.length, trimmed.fade_out.length), (secs(3.0), secs(1.0)));
    }

    /// Two video tracks, two audio tracks, and a clip with two sounds.
    fn clip_with_sounds() -> (Project, [EventId; 3]) {
        let (mut project, _) = project_with_track();
        let video = project.add_track(TrackKind::Video, "Vidéo 1");
        let sounds = ["Jeu", "Micro"].map(|name| project.add_track(TrackKind::Audio, name));
        let ids = [video, sounds[0], sounds[1]].map(|track| add(&mut project, track, 0.0, 10.0));
        group_events(&mut project, &ids).unwrap();
        (project, ids)
    }

    #[test]
    fn a_picture_changes_track_without_its_sounds() {
        let (project, ids) = clip_with_sounds();
        let tracks = |project: &Project| ids.map(|id| project.track_index_of_event(id).unwrap());
        assert_eq!(tracks(&project), [1, 2, 3]);
        let mut up = project.clone();
        move_events(&mut up, &ids[..1], secs(2.0), -1).unwrap();
        assert_eq!(tracks(&up), [0, 2, 3]);
        assert!(ids.iter().all(|id| span(&up, *id) == (2.0, 12.0)));
        // Below, there are only audio tracks; and its sounds have no room to move.
        for (first, delta) in [(0, 1), (1, 1), (2, 1)] {
            assert!(move_events(&mut project.clone(), &ids[first..first + 1], secs(0.0), delta).is_err());
        }
    }

    #[test]
    fn speed_and_direction_are_those_of_the_whole_clip() {
        let (mut project, ids) = clip_with_sounds();
        let states =
            |project: &Project| ids.map(|id| project.event(id).map(|event| (event.rate, event.reversed)).unwrap());
        for id in ids {
            project.event_mut(id).unwrap().rate = 2.0;
        }
        reverse_events(&mut project, &ids[..1]).unwrap();
        assert_eq!(states(&project), [(2.0, true); 3]);
        reset_rate(&mut project, &ids[1..2]).unwrap();
        assert_eq!(states(&project), [(1.0, true); 3]);
        reverse_events(&mut project, &ids).unwrap();
        assert_eq!(states(&project), [(1.0, false); 3]);
        project.ignore_groups = true;
        reverse_events(&mut project, &ids[..1]).unwrap();
        assert_eq!(states(&project), [(1.0, true), (1.0, false), (1.0, false)]);
    }

    #[test]
    fn streams_that_do_not_end_together_stay_in_time() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(100.0), None, None);
        // The sound starts a second before the picture and ends two after it,
        // and was moved by 0.2 s on purpose.
        let ids = [(video, 10.0, 20.0, 30.0), (audio, 9.0, 22.0, 28.2)].map(|(track, start, end, source)| {
            let (start, length, source_offset) = (secs(start), secs(end - start), secs(source));
            let spec = crate::EventSpec { name: "p".into(), media: Some(media), start, length, source_offset };
            project.add_event(track, spec).unwrap()
        });
        group_events(&mut project, &ids).unwrap();
        for id in ids {
            project.event_mut(id).unwrap().rate = 2.0;
        }
        let gap = |project: &Project, time: f64| {
            let [picture, sound] = ids.map(|id| project.event(id).unwrap().source_time_at(secs(time)));
            (sound - picture).as_secs_f64()
        };
        let before = gap(&project, 15.0);
        assert!((before - 0.2).abs() < 1e-6, "{before}");
        // From the picture, from the sound, or with both selected.
        for selected in [&ids[..1], &ids[1..], &ids[..]] {
            let mut project = project.clone();
            for edit in [reverse_events, reset_rate, reverse_events] {
                edit(&mut project, selected).unwrap();
                for time in [10.0, 14.0, 19.0] {
                    assert!((gap(&project, time) - before).abs() < 1e-6, "{} at {time}", gap(&project, time));
                }
            }
        }
    }

    #[test]
    fn the_other_clips_of_a_group_keep_what_they_show() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(100.0), None, None);
        let mut clip = |track, start: f64, end: f64, source: f64| {
            let (start, length, source_offset) = (secs(start), secs(end - start), secs(source));
            let spec = crate::EventSpec { name: "p".into(), media: Some(media), start, length, source_offset };
            project.add_event(track, spec).unwrap()
        };
        // Two takes; the sound of the second one starts under the first one.
        let pictures = [clip(video, 0.0, 5.0, 10.0), clip(video, 5.0, 10.0, 40.0)];
        let sounds = [clip(audio, 0.0, 4.0, 10.0), clip(audio, 4.0, 10.0, 39.0)];
        group_events(&mut project, &[pictures, sounds].concat()).unwrap();
        for selected in [&pictures[..1], &pictures[..]] {
            for edit in [reverse_events, reset_rate] {
                let mut project = project.clone();
                for id in pictures.iter().chain(&sounds) {
                    project.event_mut(*id).unwrap().rate = 2.0;
                }
                let at = |project: &Project, id: EventId, time: f64| {
                    project.event(id).unwrap().source_time_at(secs(time)).as_secs_f64()
                };
                let before = project.clone();
                edit(&mut project, selected).unwrap();
                assert_eq!(project.event(pictures[1]).unwrap().source_offset, secs(40.0));
                for (picture, sound, time) in [(pictures[0], sounds[0], 2.0), (pictures[1], sounds[1], 7.0)] {
                    let lead = |project: &Project| at(project, sound, time) - at(project, picture, time);
                    assert!((lead(&project) - lead(&before)).abs() < 1e-6, "at {time}: {}", lead(&project));
                }
            }
        }
    }

    /// A group of events, `(track, media, start, end, source)`, on a video track
    /// and two audio ones.
    fn group_of<const N: usize>(events: [(usize, usize, f64, f64, f64); N]) -> (Project, [EventId; N]) {
        let (mut project, video) = project_with_track();
        let audio = ["Audio 1", "Audio 2"].map(|name| project.add_track(TrackKind::Audio, name));
        let media = ["one.mkv", "two.mkv"].map(|name| project.add_media(name, secs(600.0), None, None));
        let ids = events.map(|(track, file, start, end, source)| {
            let id = add(&mut project, [video, audio[0], audio[1]][track], start, end - start);
            let event = project.event_mut(id).unwrap();
            (event.media, event.source_offset) = (Some(media[file]), secs(source));
            id
        });
        group_events(&mut project, &ids).unwrap();
        (project, ids)
    }

    /// How far ahead of the event `a` the event `b` is in its source.
    fn lead(project: &Project, a: EventId, b: EventId, time: f64) -> f64 {
        let [a, b] = [a, b].map(|id| project.event(id).unwrap().source_time_at(secs(time)).as_secs_f64());
        b - a
    }

    #[test]
    fn only_what_changes_goes_to_the_rest_of_the_group() {
        let (mut project, ids) = group_of([(0, 0, 0.0, 10.0, 0.0), (1, 0, 0.0, 10.0, 0.0), (2, 1, 0.0, 10.0, 0.0)]);
        for id in &ids[..2] {
            project.event_mut(*id).unwrap().rate = 2.0;
        }
        let rates = |project: &Project| ids.map(|id| project.event(id).unwrap().rate);
        let directions = |project: &Project| ids.map(|id| project.event(id).unwrap().reversed);
        reverse_events(&mut project, &ids[..1]).unwrap();
        assert_eq!((rates(&project), directions(&project)), ([2.0, 2.0, 1.0], [true; 3]));
        project.event_mut(ids[2]).unwrap().reversed = false;
        reset_rate(&mut project, &ids[..1]).unwrap();
        assert_eq!((rates(&project), directions(&project)), ([1.0; 3], [true, true, false]));
    }

    #[test]
    fn a_sound_that_starts_early_stays_in_time_whatever_its_rate_was_rounded_to() {
        use crate::ops::{stretch_group, Edge};
        for frames in 60..140 {
            let [end, shorter] = [frames, frames / 3].map(|frames| 10.0 + f64::from(frames) / 60.0);
            let (mut project, ids) = group_of([(0, 0, 10.0, end, 40.0), (1, 0, 9.75, end, 39.75)]);
            stretch_group(&mut project, ids[0], Edge::End, secs(shorter)).unwrap();
            for edit in [reset_rate, reverse_events] {
                edit(&mut project, &ids[..1]).unwrap();
                assert!(lead(&project, ids[0], ids[1], 10.1).abs() < 1e-3, "{frames} frames");
            }
        }
    }

    #[test]
    fn the_sound_of_another_device_stays_in_time() {
        // The second one, a recorder, was started a second before the camera.
        let (mut project, ids) = group_of([(0, 0, 10.0, 50.0, 100.0), (2, 1, 9.0, 50.0, 200.0)]);
        for id in ids {
            project.event_mut(id).unwrap().rate = 2.0;
        }
        let before = lead(&project, ids[0], ids[1], 20.0);
        for selected in [&ids[..1], &ids[1..]] {
            let mut project = project.clone();
            reset_rate(&mut project, selected).unwrap();
            assert!((lead(&project, ids[0], ids[1], 20.0) - before).abs() < 1e-6);
            reverse_events(&mut project, selected).unwrap();
            assert!((lead(&project, ids[0], ids[1], 20.0) - before).abs() < 1e-6);
        }
    }

    #[test]
    fn a_jingle_grouped_with_a_clip_is_played_whole() {
        // A little shorter than the clip, at its end or at its start.
        for (start, end) in [(11.0, 20.0), (10.0, 19.0)] {
            let (mut project, ids) = group_of([(0, 0, 10.0, 20.0, 100.0), (1, 1, start, end, 0.0)]);
            let jingle = project.add_media("jingle.wav", secs(9.0), None, None);
            project.event_mut(ids[1]).unwrap().media = Some(jingle);
            for (edit, rate) in [(reverse_events as fn(&mut Project, &[EventId]) -> _, 1.0), (reset_rate, 0.5)] {
                let mut project = project.clone();
                for id in ids {
                    project.event_mut(id).unwrap().rate = rate;
                }
                edit(&mut project, &ids[..1]).unwrap();
                assert_eq!(project.event(ids[1]).unwrap().source_offset, Time::ZERO, "until {end}");
            }
        }
    }

    #[test]
    fn sounds_that_overlap_on_a_track_keep_their_parts() {
        // Two pictures, and three parts of a voice that go over their cut.
        let (mut project, ids) = group_of([
            (0, 0, 0.0, 10.0, 0.0),
            (0, 0, 10.0, 20.0, 50.0),
            (1, 1, 0.0, 6.0, 100.0),
            (1, 1, 5.8, 13.0, 110.0),
            (1, 1, 12.8, 20.0, 120.0),
        ]);
        reverse_events(&mut project, &ids[..1]).unwrap();
        let offsets = [2, 3, 4].map(|index| project.event(ids[index]).unwrap().source_offset);
        assert_eq!(offsets, [secs(100.0), secs(110.0), secs(120.0)]);
    }

    #[test]
    fn a_take_without_the_track_that_is_selected_stays_in_time() {
        // Only the second take has a second sound; that of the first one is short.
        let (project, ids) = group_of([
            (0, 0, 0.0, 10.0, 30.0),
            (1, 0, 0.0, 9.0, 30.0),
            (0, 1, 10.0, 20.0, 50.0),
            (1, 1, 10.0, 20.0, 50.0),
            (2, 1, 10.0, 20.0, 50.0),
        ]);
        for selected in &ids[2..] {
            let mut project = project.clone();
            reverse_events(&mut project, &[*selected]).unwrap();
            assert_eq!([lead(&project, ids[0], ids[1], 5.0), lead(&project, ids[2], ids[3], 15.0)], [0.0; 2]);
        }
    }

    #[test]
    fn a_clip_slips_as_one() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(12.0), None, None);
        // The sound starts two seconds earlier, two seconds from the beginning.
        let ids = [(video, 10.0, 5.0), (audio, 8.0, 3.0)].map(|(track, start, source)| {
            let (start, length, source_offset) = (secs(start), secs(17.0) - secs(start), secs(source));
            let spec = crate::EventSpec { name: "p".into(), media: Some(media), start, length, source_offset };
            project.add_event(track, spec).unwrap()
        });
        group_events(&mut project, &ids).unwrap();
        let offsets = |project: &Project| ids.map(|id| project.event(id).unwrap().source_offset.as_secs_f64());
        for (delta, expected) in [(4.0, [2.0, 0.0]), (1.0, [4.0, 2.0]), (-9.0, [5.0, 3.0])] {
            let mut project = project.clone();
            let slipped = slip_events(&mut project, &ids[..1], secs(delta));
            assert_eq!(offsets(&project), expected, "by {delta}");
            assert_eq!(slipped.is_ok(), expected != [5.0, 3.0]);
        }
        // Music laid whole under them does not hold them.
        let mut scored = project.clone();
        let song = scored.add_media("musique.wav", secs(9.0), None, None);
        let (start, length, source_offset) = (secs(8.0), secs(9.0), Time::ZERO);
        let spec = crate::EventSpec { name: "m".into(), media: Some(song), start, length, source_offset };
        let music = scored.add_event(audio, spec).unwrap();
        scored.event_mut(music).unwrap().group = scored.event(ids[0]).unwrap().group;
        slip_events(&mut scored, &ids[..1], secs(1.0)).unwrap();
        assert_eq!(offsets(&scored), [4.0, 2.0]);
        assert_eq!(scored.event(music).unwrap().source_offset, Time::ZERO);
        // Backwards, and on their own.
        let mut reversed = project.clone();
        reversed.event_mut(ids[0]).unwrap().reversed = true;
        reversed.event_mut(ids[1]).unwrap().reversed = true;
        slip_events(&mut reversed, &ids[..1], secs(-4.0)).unwrap();
        assert_eq!(offsets(&reversed), [2.0, 0.0]);
        project.ignore_groups = true;
        slip_events(&mut project, &ids[..1], secs(4.0)).unwrap();
        assert_eq!(offsets(&project), [1.0, 3.0]);
    }

    #[test]
    fn a_velocity_envelope_does_not_put_the_sound_out_of_time() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(60.0), None, None);
        let ids = [(video, 10.0, 5.0), (audio, 8.0, 3.0)].map(|(track, start, source)| {
            let (start, length, source_offset) = (secs(start), secs(20.0) - secs(start), secs(source));
            let spec = crate::EventSpec { name: "p".into(), media: Some(media), start, length, source_offset };
            project.add_event(track, spec).unwrap()
        });
        group_events(&mut project, &ids).unwrap();
        crate::ops::velocity::add_velocity(&mut project, &ids[..1]).unwrap();
        reverse_events(&mut project, &ids[..1]).unwrap();
        for time in [10.0, 15.0, 19.0] {
            let [picture, sound] = ids.map(|id| project.event(id).unwrap().source_time_at(secs(time)).as_secs_f64());
            assert!((picture - sound).abs() < 1e-3, "{picture} and {sound} at {time}");
        }
    }

    #[test]
    fn what_follows_several_clips_moved_together_moves_once() {
        let (mut project, track) = project_with_track();
        let clips = [0.0, 5.0, 10.0].map(|start| add(&mut project, track, start, 5.0));
        project.auto_ripple = true;
        move_events(&mut project, &clips[..2], secs(2.0), 0).unwrap();
        assert_eq!(clips.map(|id| span(&project, id).0), [2.0, 7.0, 12.0]);
    }
}
