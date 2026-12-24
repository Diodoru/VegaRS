//! Auto-ripple (`Ctrl+L`): edits that change the duration of the timeline
//! drag the downstream events along so that no gap or collision appears.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::event::{Event, EventSpec};
use crate::ids::{EventId, GroupId, MediaId, TrackId};
use crate::ops::group_edges::near;
use crate::project::{Project, RippleScope};
use crate::time::Time;
use crate::track::TrackKind;

/// What a ripple edit moves.
pub(crate) struct RippleTargets {
    tracks: Vec<TrackId>,
    markers: bool,
}

/// Resolve the ripple targets for an edit touching `affected` tracks, or
/// `None` when auto-ripple is off.
pub(crate) fn targets(project: &Project, affected: &[TrackId]) -> Option<RippleTargets> {
    Some(match project.ripple()? {
        RippleScope::AffectedTracks => {
            // Several events of a track are edited together: it moves once.
            let mut tracks = affected.to_vec();
            tracks.sort();
            tracks.dedup();
            RippleTargets { tracks, markers: false }
        }
        RippleScope::AllTracks => {
            RippleTargets { tracks: project.tracks.iter().map(|t| t.id).collect(), markers: true }
        }
    })
}

/// Whether an edit of `ids` ripples when auto-ripple is on. Titles and other
/// generated events alone never do: they go over the footage, whose cut does not
/// depend on them.
pub(crate) fn holds_footage(project: &Project, ids: &[EventId]) -> bool {
    ids.iter().filter_map(|id| project.event(*id)).any(|event| !event.content.is_generated())
}

/// Shift by `delta` everything in `targets` that starts at or after `from`,
/// except the events in `exclude`. Positions never go below zero.
pub(crate) fn shift_after(
    project: &mut Project,
    targets: &RippleTargets,
    from: Time,
    delta: Time,
    exclude: &HashSet<EventId>,
) {
    shift(project, targets, from, delta, exclude, false);
}

/// Like [`shift_after`], along with the events of `moved`: they are about to go as
/// far on their own.
pub(crate) fn slide_after(
    project: &mut Project,
    targets: &RippleTargets,
    from: Time,
    delta: Time,
    moved: &HashSet<EventId>,
) {
    shift(project, targets, from, delta, moved, true);
}

fn shift(
    project: &mut Project,
    targets: &RippleTargets,
    from: Time,
    delta: Time,
    exclude: &HashSet<EventId>,
    exclude_moves: bool,
) {
    if delta == Time::ZERO {
        return;
    }
    let moves = |start: Time, id: EventId| start >= from && !exclude.contains(&id);
    for track_id in &targets.tracks {
        let touched = project
            .track(*track_id)
            .is_some_and(|t| t.events.iter().any(|e| moves(e.start, e.id)) || !t.envelopes.is_empty());
        if !touched {
            continue;
        }
        if let Ok(track) = project.track_mut(*track_id) {
            // What stays keeps its automation: that of the rest starts after it.
            let staying = track.events.iter().filter(|event| event.start < from && !exclude.contains(&event.id));
            let held = staying.map(Event::end).max().unwrap_or(Time::ZERO);
            // Those left out are moved on their own, along with these.
            let first = track.events.iter().map(|event| event.start).filter(|start| *start >= from).min();
            let is_over = |event: &Event| from <= event.start && event.start < held;
            let over = track.events.iter().any(|e| is_over(e) && (exclude_moves || !exclude.contains(&e.id)));
            for event in track.events.iter_mut().filter(|e| moves(e.start, e.id)) {
                event.start = (event.start + delta).max(Time::ZERO);
            }
            track.sort_events();
            for envelope in &mut track.envelopes {
                if delta < Time::ZERO && held <= from + delta {
                    // The time that goes takes its automation along.
                    envelope.remove_range((from + delta).max(Time::ZERO), from);
                } else if delta < Time::ZERO {
                    // Only what is empty goes. The rest of the way, what moves
                    // goes over what stays, with its automation.
                    let Some(first) = first else { continue };
                    let empty = (first - held).clamp(Time::ZERO, Time::ZERO - delta);
                    envelope.remove_range(first - empty, first);
                    envelope.shift_after(first - empty, delta + empty);
                } else if over {
                    // What moves was over what stays: no time is added between them,
                    // and the automation has to be the same once it is back.
                    envelope.shift_after(held, delta);
                } else {
                    envelope.insert_range(held.max(from), delta);
                }
            }
        }
    }
    if targets.markers {
        for marker in project.markers.iter_mut().filter(|m| m.time >= from) {
            marker.time = (marker.time + delta).max(Time::ZERO);
        }
        for region in &mut project.regions {
            if region.start >= from {
                let length = region.end - region.start;
                region.start = (region.start + delta).max(Time::ZERO);
                region.end = region.start + length;
            } else if region.end > from && region.end + delta > region.start {
                // Its end is that of something that moves.
                region.end += delta;
            }
        }
    }
}

/// An event of a group, where it was before a ripple moved it by `delta`.
struct Member {
    id: EventId,
    track: TrackId,
    media: Option<MediaId>,
    /// Whether it is footage on a video track.
    picture: bool,
    start: Time,
    end: Time,
    delta: Time,
}

/// Do `ripple`, which moves what comes after the events of `edited` on some tracks,
/// and have the rest of the clips it moves come along: some of their sounds can
/// be on tracks that the edit does not touch.
pub(crate) fn with_whole_clips<T>(
    project: &mut Project,
    edited: &[EventId],
    ripple: impl FnOnce(&mut Project) -> T,
) -> T {
    let before = project.tracks.clone();
    let done = ripple(project);
    if project.ignore_groups {
        return done;
    }
    let known: HashMap<EventId, &Event> =
        before.iter().flat_map(|track| &track.events).map(|event| (event.id, event)).collect();
    // `None` for the parts that were made meanwhile, and for what lost its
    // beginning in a crossfade: they are where they should, and their new start
    // does not tell how far they moved.
    let moved_by = |event: &Event| {
        let was = known.get(&event.id)?;
        let skipped = event.source_time_at(event.start) - was.source_time_at(was.start);
        // Up to a microsecond is only rounding.
        (skipped.ticks().abs() < 1000).then(|| event.start - was.start)
    };
    let mut first = Time::MAX;
    let mut moving: HashSet<GroupId> = HashSet::new();
    for event in project.tracks.iter().flat_map(|track| &track.events) {
        if let Some(delta) = moved_by(event).filter(|delta| *delta != Time::ZERO) {
            first = first.min(event.start - delta);
            moving.extend(event.group);
        }
    }
    // The events of the groups that something moved in, where they were.
    let mut clips: HashMap<GroupId, Vec<Member>> = HashMap::new();
    for track in &project.tracks {
        for event in &track.events {
            let Some(group) = event.group.filter(|group| moving.contains(group)) else { continue };
            let Some(delta) = moved_by(event) else { continue };
            let picture = track.kind == TrackKind::Video && !event.content.is_generated();
            let (start, end) = (event.start - delta, event.end() - delta);
            let member = Member { id: event.id, track: track.id, media: event.media, picture, start, end, delta };
            clips.entry(group).or_default().push(member);
        }
    }
    // What is edited is where the edit leaves it.
    let edited: HashSet<EventId> = edited.iter().copied().collect();
    // The start of an event left behind, or that did not go as far as the rest.
    let place = |track: TrackId, kind: TrackKind, event: &Event| {
        let (members, own) = (clips.get(&event.group?)?, moved_by(event).filter(|_| !edited.contains(&event.id))?);
        let (start, end) = (event.start - own, event.end() - own);
        // A group may hold clips that are far apart: only what is played along
        // with an event is a part of the same one.
        let along = || members.iter().filter(|other| other.id != event.id && start < other.end && other.start < end);
        let recording = || along().filter(|other| event.media.is_some() && other.media == event.media);
        let shared = |other: &Member| other.end.min(end) - other.start.max(start);
        // A sound can go on for a while under the next part of its recording: on
        // each track, the one it belongs to is the one it is played with the longest.
        let mut streams: BTreeMap<TrackId, &Member> = BTreeMap::new();
        for other in recording().filter(|other| other.track != track) {
            let longest = streams.entry(other.track).or_insert(other);
            if shared(other) > shared(longest) {
                *longest = other;
            }
        }
        let furthest = |deltas: &mut dyn Iterator<Item = Time>| deltas.max_by_key(|delta| delta.ticks().abs());
        // The other streams of its recording tell. Without any, what starts
        // before all that moved, such as music under several clips, stays, but
        // for the sound of another device: it starts a little before its picture,
        // and lasts about as long.
        let streams = furthest(&mut streams.into_values().map(|other| other.delta));
        // Two sounds that were left behind together tell nothing to each other.
        let has_picture = kind == TrackKind::Video || recording().any(|other| other.picture);
        let delta = match streams.filter(|delta| has_picture || *delta != Time::ZERO) {
            Some(delta) => delta,
            None if start < first => {
                let mostly =
                    |other: &Member| shared(other) + shared(other) > (end - start).max(other.end - other.start);
                let theirs = |other: &&Member| other.picture && mostly(other) && near(other.start, start);
                let deltas = along().filter(|_| kind == TrackKind::Audio).filter(theirs).map(|other| other.delta);
                deltas.min_by_key(|delta| delta.ticks().abs())?
            }
            None => furthest(&mut along().map(|other| other.delta))?,
        };
        (own.ticks().abs() < delta.ticks().abs()).then_some(start + delta)
    };
    for track in &mut project.tracks {
        let (id, kind) = (track.id, track.kind);
        if track.events.iter().any(|event| place(id, kind, event).is_some()) {
            let track = Arc::make_mut(track);
            for event in &mut track.events {
                let Some(start) = place(id, kind, event) else { continue };
                // A sound that would start before the timeline loses its
                // beginning, to stay in time with its picture.
                event.start = start;
                if start < Time::ZERO && event.end() > Time::ZERO {
                    event.cut_start(Time::ZERO);
                }
                event.start = event.start.max(Time::ZERO);
            }
            track.sort_events();
        }
    }
    done
}

/// Bring back by `end - start` everything in `targets` from `end` on, `start` to
/// `end` being empty now. Marks inside go to where it was.
pub(crate) fn pull_back(
    project: &mut Project,
    targets: &RippleTargets,
    start: Time,
    end: Time,
    exclude: &HashSet<EventId>,
) {
    if targets.markers {
        remove_time_from_marks(project, start, end);
    }
    let events_only = RippleTargets { tracks: targets.tracks.clone(), markers: false };
    shift_after(project, &events_only, end, start - end, exclude);
}

/// Cut the time from `start` to `end` out of the markers and the regions.
pub(crate) fn remove_time_from_marks(project: &mut Project, start: Time, end: Time) {
    let moved = |time: Time| if time >= end { time - (end - start) } else { time.min(start) };
    project.markers.iter_mut().for_each(|marker| marker.time = moved(marker.time));
    for region in &mut project.regions {
        (region.start, region.end) = (moved(region.start), moved(region.end));
    }
    // A region that was all in the gap has nothing left to show.
    project.regions.retain(|region| region.start < region.end);
}

/// A stretch of a track that an edit emptied.
pub(crate) struct Gap {
    pub track: TrackId,
    /// The group and the media of the event that was there.
    group: Option<GroupId>,
    media: Option<MediaId>,
    /// Whether that event was footage, rather than generated.
    footage: bool,
    start: Time,
    end: Time,
}

impl Gap {
    /// What `event` leaves empty from `start` to `end`.
    pub fn left_by(track: TrackId, event: &Event, start: Time, end: Time) -> Self {
        let (group, media) = (event.group, event.media);
        Self { track, group, media, footage: !event.content.is_generated(), start, end }
    }
}

/// The gaps to close: those of the footage, and of what was grouped with it. A
/// title alone leaves everything in place.
pub(crate) fn of_footage(gaps: Vec<Gap>) -> Vec<Gap> {
    let groups: HashSet<GroupId> = gaps.iter().filter(|gap| gap.footage).filter_map(|gap| gap.group).collect();
    let closes = |gap: &Gap| gap.footage || gap.group.is_some_and(|group| groups.contains(&group));
    gaps.into_iter().filter(closes).collect()
}

/// The tracks of the other streams of the recordings that `gaps` were cut from,
/// with the end of these streams: what follows on them has to stay in time as
/// well.
fn sibling_tracks(project: &Project, gaps: &[&Gap]) -> Vec<(TrackId, Time)> {
    let sibling = |event: &&Event| {
        event.media.is_some()
            && gaps.iter().any(|gap| gap.group.is_some() && (gap.group, gap.media) == (event.group, event.media))
    };
    let tracks = project.tracks.iter().filter(|_| !project.ignore_groups);
    tracks.filter_map(|track| Some((track.id, track.events.iter().filter(sibling).map(Event::end).max()?))).collect()
}

/// With auto-ripple on, bring back what follows `gaps`. Each stretch of time is
/// closed once, however many events were in it.
///
/// The picture and the sound of a clip do not always end together. Their tracks
/// are closed by the same amount, so that the clips that follow keep theirs in
/// time with each other: only what is now empty on all of them goes.
pub(crate) fn close_gaps(project: &mut Project, gaps: &[Gap]) {
    let Some(scope) = project.ripple() else { return };
    // Gaps to be closed by the same amount.
    let mut sets: Vec<Vec<&Gap>> = Vec::new();
    for gap in gaps {
        let together =
            |set: &&mut Vec<&Gap>| scope == RippleScope::AllTracks || gap.group.is_some() && gap.group == set[0].group;
        match sets.iter_mut().find(together) {
            Some(set) => set.push(gap),
            None => sets.push(vec![gap]),
        }
    }
    let mut spans: BTreeMap<Option<TrackId>, Vec<(Time, Time)>> = BTreeMap::new();
    for set in sets {
        let mut tracks: HashSet<TrackId> = set.iter().map(|gap| gap.track).collect();
        tracks.extend(sibling_tracks(project, &set).into_iter().map(|(track, _)| track));
        let mut empty = merge_spans(set.iter().map(|gap| (gap.start, gap.end)).collect());
        for event in project.tracks.iter().filter(|track| tracks.contains(&track.id)).flat_map(|track| &track.events) {
            empty = without(empty, event.start, event.end());
        }
        match scope {
            RippleScope::AllTracks => spans.entry(None).or_default().extend(empty),
            RippleScope::AffectedTracks => {
                tracks.iter().for_each(|track| spans.entry(Some(*track)).or_default().extend(&empty));
            }
        }
    }
    with_whole_clips(project, &[], |project| {
        for (track, spans) in spans {
            let affected: Vec<TrackId> = track.into_iter().collect();
            let Some(targets) = targets(project, &affected) else { continue };
            // From the last one to the first: earlier positions stay valid.
            for (start, end) in merge_spans(spans).into_iter().rev() {
                pull_back(project, &targets, start, end, &HashSet::new());
            }
        }
    });
}

/// Have what comes after `ends`, on their tracks, follow an edge of `edited`
/// that moved by `delta`, each time only once.
pub(crate) fn follow_edge(project: &mut Project, ends: &[(TrackId, Time)], delta: Time, edited: &[EventId]) {
    with_whole_clips(project, edited, |project| follow_edge_on_tracks(project, ends, delta, edited));
}

fn follow_edge_on_tracks(project: &mut Project, ends: &[(TrackId, Time)], delta: Time, edited: &[EventId]) {
    let Some(scope) = project.ripple().filter(|_| holds_footage(project, edited)) else { return };
    let gaps: Vec<Gap> = edited
        .iter()
        .zip(ends)
        .filter_map(|(id, (track, end))| {
            let (from, to) = if delta < Time::ZERO { (*end + delta, *end) } else { (*end, *end + delta) };
            Some(Gap::left_by(*track, project.event(*id)?, from, to))
        })
        .collect();
    let Some((first, last)) = gaps.iter().map(|gap| (gap.start, gap.end)).min() else { return };
    let exclude: HashSet<EventId> = edited.iter().copied().collect();
    let own: HashSet<TrackId> = gaps.iter().map(|gap| gap.track).collect();
    let mut siblings = sibling_tracks(project, &gaps.iter().collect::<Vec<_>>());
    siblings.retain(|(track, _)| !own.contains(track));
    let mut spans: Vec<(TrackId, Time, Time)> = gaps.iter().map(|gap| (gap.track, gap.start, gap.end)).collect();
    if delta > Time::ZERO {
        // The sound of the next clip may start before its picture, which moves.
        let events = || project.tracks.iter().flat_map(|track| &track.events);
        let moving: HashSet<GroupId> = events().filter(|e| e.start >= first).filter_map(|e| e.group).collect();
        let early = |track: TrackId, end: Time| {
            let events = project.track(track).into_iter().flat_map(|track| &track.events);
            let early = events.filter(|event| event.start >= end && event.start < first);
            early
                .filter(|event| event.group.is_some_and(|group| moving.contains(&group)))
                .map(|event| event.start)
                .min()
        };
        spans.extend(siblings.into_iter().map(|(track, end)| (track, early(track, end).unwrap_or(first), last)));
        if scope == RippleScope::AllTracks {
            spans.iter_mut().filter(|span| own.contains(&span.0)).for_each(|span| span.1 = first);
            spans.extend(project.tracks.iter().map(|track| (track.id, first, last)));
            shift_after(project, &RippleTargets { tracks: Vec::new(), markers: true }, first, delta, &exclude);
        }
        let mut from: BTreeMap<TrackId, Time> = BTreeMap::new();
        for (track, start, _) in spans {
            from.entry(track).and_modify(|from| *from = (*from).min(start)).or_insert(start);
        }
        let starts = edited.iter().map(|id| project.event(*id).map_or(Time::MAX, |event| event.start));
        let edges: Vec<(TrackId, Time, Time)> =
            starts.zip(ends).map(|(start, (track, end))| (*track, start, *end)).collect();
        let ours: HashSet<Option<GroupId>> = gaps.iter().map(|gap| gap.group).filter(Option::is_some).collect();
        for (track, from) in from {
            // What fades in over an edge comes after it as well, unless it is
            // grouped with it. The rest of what starts before the edge stays.
            let over = |event: &&Event| {
                let fades_in = |(on, start, end): &(TrackId, Time, Time)| {
                    *on == track && *start < event.start && event.start < *end && *end < event.end()
                };
                !exclude.contains(&event.id) && !ours.contains(&event.group) && edges.iter().any(fades_in)
            };
            let events = project.track(track).into_iter().flat_map(|track| &track.events);
            let fading: Vec<EventId> = events.filter(over).map(|event| event.id).collect();
            for id in &fading {
                let Ok(track) = project.track_mut(track) else { continue };
                track.events.iter_mut().filter(|event| event.id == *id).for_each(|event| event.start += delta);
                track.sort_events();
            }
            let exclude = exclude.iter().copied().chain(fading).collect();
            shift_after(project, &RippleTargets { tracks: vec![track], markers: false }, from, delta, &exclude);
        }
        return;
    }
    spans.extend(siblings.into_iter().map(|(track, _)| (track, first, last)));
    // Every track goes back as far as the one with the least room.
    let room = |(track, start, end): &(TrackId, Time, Time)| {
        let events = project.track(*track).into_iter().flat_map(|track| &track.events);
        let others = events.filter(|event| event.end() > *start && !exclude.contains(&event.id));
        others.map(|event| event.start.max(*start)).min().map_or(*end, |taken| taken.min(*end)) - *start
    };
    let pulled = spans.iter().map(room).min().unwrap_or_default();
    if pulled == Time::ZERO {
        return;
    }
    let mut starts: BTreeMap<Option<TrackId>, Time> = BTreeMap::new();
    for (track, start, _) in spans {
        let track = (scope == RippleScope::AffectedTracks).then_some(track);
        starts.entry(track).and_modify(|known| *known = (*known).min(start)).or_insert(start);
    }
    for (track, start) in starts {
        let affected: Vec<TrackId> = track.into_iter().collect();
        if let Some(targets) = targets(project, &affected) {
            pull_back(project, &targets, start, start + pulled, &exclude);
        }
    }
}

/// `spans` without what is between `start` and `end`.
fn without(spans: Vec<(Time, Time)>, start: Time, end: Time) -> Vec<(Time, Time)> {
    let cut = |(from, to): (Time, Time)| [(from, to.min(start)), (from.max(end), to)];
    spans.into_iter().flat_map(cut).filter(|(from, to)| from < to).collect()
}

/// Add an event to a track. With auto-ripple on, downstream events are
/// pushed right by the event length to make room for it.
pub fn insert_event(project: &mut Project, track: TrackId, spec: EventSpec) -> EditResult<EventId> {
    insert_events(project, vec![(track, spec)]).map(|ids| ids[0])
}

/// Add events that belong together, such as the picture and the sounds of a
/// file. With auto-ripple on, downstream events make room for them once, and
/// the new events stay aligned with each other.
pub fn insert_events(project: &mut Project, events: Vec<(TrackId, EventSpec)>) -> EditResult<Vec<EventId>> {
    let start = events.iter().map(|(_, spec)| spec.start).min();
    let end = events.iter().map(|(_, spec)| spec.start + spec.length).max();
    let (Some(start), Some(end)) = (start, end) else {
        return Err(EditError::NothingToDo("no event to insert"));
    };
    let mut tracks: Vec<TrackId> = events.iter().map(|(track, _)| *track).collect();
    // Each track is pushed once, however many events it receives.
    tracks.sort();
    tracks.dedup();
    let mut ids = Vec::with_capacity(events.len());
    for (track, spec) in events {
        ids.push(project.add_event(track, spec)?);
    }
    if let Some(targets) = targets(project, &tracks) {
        with_whole_clips(project, &ids, |project| {
            shift_after(project, &targets, start, end - start, &ids.iter().copied().collect());
        });
    }
    Ok(ids)
}

/// Delete events (`Delete`), together with the members of their groups. With
/// auto-ripple on, downstream events close the gaps.
///
/// Generated events that go without any footage leave everything in place, as
/// when they were added.
pub fn delete_events(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    delete(project, ids, false)
}

/// Like [`delete_events`], closing the gaps whatever was in them.
pub fn delete_events_and_close(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    let rippling = std::mem::replace(&mut project.auto_ripple, true);
    let deleted = delete(project, ids, true);
    project.auto_ripple = rippling;
    deleted
}

fn delete(project: &mut Project, ids: &[EventId], close_all: bool) -> EditResult<()> {
    let ids = project.expand_groups(ids);
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no event to delete"));
    }
    let mut gaps = Vec::with_capacity(ids.len());
    for id in &ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        gaps.push(Gap::left_by(track.id, event, event.start, event.end()));
    }
    let gaps = if close_all { gaps } else { of_footage(gaps) };
    for id in &ids {
        project.track_of_event_mut(*id)?.remove_event(*id);
    }
    close_gaps(project, &gaps);
    Ok(())
}

/// Merge overlapping or touching spans; the result is sorted by start.
pub fn merge_spans(mut spans: Vec<(Time, Time)>) -> Vec<(Time, Time)> {
    spans.sort();
    let mut merged: Vec<(Time, Time)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::group::group_events;
    use crate::ops::marker::add_marker;
    use crate::ops::{trim_end_to, trim_start_to};
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    #[test]
    fn events_inserted_together_stay_aligned_and_push_the_rest_once() {
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, video) = project_with_track();
            let audio = project.add_track(TrackKind::Audio, "Audio 1");
            let other = project.add_track(TrackKind::Audio, "Audio 2");
            let after = [video, audio, other].map(|track| add(&mut project, track, 4.0, 3.0));
            project.auto_ripple = true;
            project.ripple_scope = scope;

            let events = vec![
                (video, spec(2.0, 5.0)),
                (audio, spec(2.0, 5.0)),
                // Two events on one track: it is still pushed only once.
                (audio, spec(2.0, 1.0)),
            ];
            let created = insert_events(&mut project, events).unwrap();

            let spans: Vec<_> = created.iter().map(|id| span(&project, *id)).collect();
            assert_eq!(spans, [(2.0, 7.0), (2.0, 7.0), (2.0, 3.0)], "{scope:?}");
            assert_eq!(span(&project, after[0]), (9.0, 12.0));
            assert_eq!(span(&project, after[1]), (9.0, 12.0));
            let expected = if scope == RippleScope::AllTracks { (9.0, 12.0) } else { (4.0, 7.0) };
            assert_eq!(span(&project, after[2]), expected);
        }
        let (mut project, _) = project_with_track();
        assert!(matches!(insert_events(&mut project, vec![]), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn delete_without_ripple_leaves_a_gap() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 5.0);
        let b = add(&mut project, track, 5.0, 5.0);

        delete_events(&mut project, &[a]).unwrap();

        assert!(project.event(a).is_none());
        assert_eq!(span(&project, b), (5.0, 10.0));
    }

    #[test]
    fn delete_removes_the_whole_group() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 5.0);
        let a = add(&mut project, audio, 0.0, 5.0);
        group_events(&mut project, &[v, a]).unwrap();

        delete_events(&mut project, &[v]).unwrap();

        assert_eq!(project.all_events().count(), 0);
    }

    #[test]
    fn ripple_delete_closes_the_gap_on_affected_tracks_only() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let a = add(&mut project, video, 0.0, 5.0);
        let b = add(&mut project, video, 5.0, 5.0);
        let c = add(&mut project, video, 12.0, 3.0);
        let other = add(&mut project, audio, 8.0, 4.0);
        project.auto_ripple = true;

        delete_events(&mut project, &[b]).unwrap();

        assert_eq!(span(&project, a), (0.0, 5.0));
        assert_eq!(span(&project, c), (7.0, 10.0));
        assert_eq!(span(&project, other), (8.0, 12.0));
    }

    #[test]
    fn ripple_delete_of_several_events_closes_every_gap() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 2.0);
        let b = add(&mut project, track, 2.0, 3.0);
        let c = add(&mut project, track, 5.0, 2.0);
        let d = add(&mut project, track, 7.0, 4.0);
        let e = add(&mut project, track, 11.0, 1.0);
        project.auto_ripple = true;

        delete_events(&mut project, &[b, d]).unwrap();

        assert_eq!(span(&project, a), (0.0, 2.0));
        assert_eq!(span(&project, c), (2.0, 4.0));
        assert_eq!(span(&project, e), (4.0, 5.0));
    }

    #[test]
    fn ripple_all_tracks_moves_other_tracks_and_markers() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let a = add(&mut project, video, 2.0, 3.0);
        let other = add(&mut project, audio, 8.0, 4.0);
        let before = add_marker(&mut project, secs(1.0), "before").unwrap();
        let after = add_marker(&mut project, secs(9.0), "after").unwrap();
        project.auto_ripple = true;
        project.ripple_scope = RippleScope::AllTracks;

        delete_events(&mut project, &[a]).unwrap();

        assert_eq!(span(&project, other), (5.0, 9.0));
        let time = |id| project.markers.iter().find(|m| m.id == id).unwrap().time;
        assert_eq!(time(before), secs(1.0));
        assert_eq!(time(after), secs(6.0));
    }

    #[test]
    fn ripple_insert_pushes_downstream_events() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 5.0);
        let b = add(&mut project, track, 5.0, 5.0);
        project.auto_ripple = true;

        let inserted = insert_event(&mut project, track, spec(5.0, 2.0)).unwrap();

        assert_eq!(span(&project, a), (0.0, 5.0));
        assert_eq!(span(&project, inserted), (5.0, 7.0));
        assert_eq!(span(&project, b), (7.0, 12.0));
    }

    #[test]
    fn insert_without_ripple_overlaps_in_place() {
        let (mut project, track) = project_with_track();
        let b = add(&mut project, track, 5.0, 5.0);
        insert_event(&mut project, track, spec(5.0, 2.0)).unwrap();
        assert_eq!(span(&project, b), (5.0, 10.0));
    }

    /// Three tracks holding `clips`, `(start, end)` in seconds: the picture and
    /// two sounds of each are grouped.
    fn recording(clips: &[(f64, f64)]) -> (Project, Vec<[EventId; 3]>) {
        let (mut project, video) = project_with_track();
        let sounds = ["Jeu", "Micro"].map(|name| project.add_track(TrackKind::Audio, name));
        let ids = clips.iter().map(|(start, end)| {
            let ids = [video, sounds[0], sounds[1]].map(|track| add(&mut project, track, *start, end - start));
            group_events(&mut project, &ids).unwrap();
            ids
        });
        let ids = ids.collect();
        project.auto_ripple = true;
        (project, ids)
    }

    #[test]
    fn clips_that_are_kept_stay_in_order() {
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let clips = [(0.0, 10.0), (10.0, 20.0), (20.0, 30.0), (30.0, 40.0), (40.0, 50.0)];
            let (mut project, ids) = recording(&clips);
            project.ripple_scope = scope;
            delete_events(&mut project, &[ids[1][0], ids[3][0]]).unwrap();
            for (clip, expected) in [(0, (0.0, 10.0)), (2, (10.0, 20.0)), (4, (20.0, 30.0))] {
                assert!(ids[clip].iter().all(|id| span(&project, *id) == expected), "{scope:?}, clip {clip}");
            }
        }
    }

    #[test]
    fn trimming_a_group_moves_the_rest_once() {
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, ids) = recording(&[(0.0, 10.0), (10.0, 20.0), (20.0, 30.0)]);
            project.ripple_scope = scope;
            trim_end_to(&mut project, &[ids[0][0]], secs(8.0)).unwrap();
            trim_start_to(&mut project, &[ids[1][1]], secs(11.0)).unwrap();
            for (clip, expected) in [(0, (0.0, 8.0)), (1, (8.0, 15.0)), (2, (15.0, 25.0))] {
                assert!(ids[clip].iter().all(|id| span(&project, *id) == expected), "{scope:?}, clip {clip}");
            }
        }
    }

    #[test]
    fn a_sound_that_outlasts_its_picture_does_not_shift_the_next_clips() {
        // The first sound goes on for a second under the next picture, whose
        // own sound starts that much later.
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let first = [add(&mut project, video, 0.0, 10.0), add(&mut project, audio, 0.0, 11.0)];
        let second = [add(&mut project, video, 10.0, 10.0), add(&mut project, audio, 11.0, 9.0)];
        for clip in [first, second] {
            group_events(&mut project, &clip).unwrap();
        }
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            let mut deleted = project.clone();
            delete_events(&mut deleted, &first[..1]).unwrap();
            assert_eq!(second.map(|id| span(&deleted, id)), [(0.0, 10.0), (1.0, 10.0)], "{scope:?}");
            let mut trimmed = project.clone();
            trim_end_to(&mut trimmed, &first[..1], secs(6.0)).unwrap();
            assert_eq!(second.map(|id| span(&trimmed, id)), [(6.0, 16.0), (7.0, 16.0)], "{scope:?}");
        }
    }

    #[test]
    fn a_title_grouped_with_its_picture_does_not_hold_the_rest_back() {
        let (mut project, video) = project_with_track();
        let titles = project.add_track(TrackKind::Video, "Titres");
        let picture = add(&mut project, video, 0.0, 10.0);
        let title = add(&mut project, titles, 2.0, 3.0);
        let next = add(&mut project, video, 10.0, 5.0);
        group_events(&mut project, &[picture, title]).unwrap();
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            let mut deleted = project.clone();
            delete_events(&mut deleted, &[picture]).unwrap();
            assert_eq!(span(&deleted, next), (0.0, 5.0), "{scope:?}");
            let mut end = project.clone();
            trim_end_to(&mut end, &[picture], secs(4.0)).unwrap();
            assert_eq!([title, next].map(|id| span(&end, id)), [(2.0, 4.0), (4.0, 9.0)], "{scope:?}");
            // The title is over by then, and nothing is cut on its track.
            let mut start = project.clone();
            trim_start_to(&mut start, &[picture], secs(6.0)).unwrap();
            assert_eq!([picture, title, next].map(|id| span(&start, id)), [(0.0, 4.0), (2.0, 5.0), (4.0, 9.0)]);
        }
    }

    #[test]
    fn clips_deleted_together_leave_nothing_between_them() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let mut clips = Vec::new();
        for (picture, sound) in [((0.0, 10.0), (0.0, 11.0)), ((10.0, 10.0), (11.0, 9.0)), ((20.0, 5.0), (20.0, 5.0))] {
            let ids = [add(&mut project, video, picture.0, picture.1), add(&mut project, audio, sound.0, sound.1)];
            group_events(&mut project, &ids).unwrap();
            clips.push(ids);
        }
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            let mut deleted = project.clone();
            delete_events(&mut deleted, &[clips[0][0], clips[1][0]]).unwrap();
            assert_eq!(clips[2].map(|id| span(&deleted, id)), [(0.0, 5.0); 2], "{scope:?}");
        }
    }

    #[test]
    fn trimming_never_puts_a_sound_on_top_of_another() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let picture = add(&mut project, video, 0.0, 10.0);
        let sounds = [add(&mut project, audio, 0.0, 4.0), add(&mut project, audio, 4.0, 8.0)];
        group_events(&mut project, &[picture, sounds[0], sounds[1]]).unwrap();
        let next = add(&mut project, audio, 12.0, 5.0);
        project.auto_ripple = true;
        trim_end_to(&mut project, &[picture], secs(2.0)).unwrap();
        assert_eq!([sounds[0], sounds[1], next].map(|id| span(&project, id)), [(0.0, 2.0), (2.0, 10.0), (10.0, 15.0)]);
    }

    #[test]
    fn automation_goes_with_the_time_that_is_removed() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        use crate::fade::FadeCurve;
        let (mut project, _) = project_with_track();
        let track = project.add_track(TrackKind::Audio, "Audio 1");
        let clips = [0.0, 10.0, 20.0].map(|start| add(&mut project, track, start, 10.0));
        let envelope = project.track_mut(track).unwrap().envelope_mut(EnvelopeKind::Volume);
        for (time, value) in [(12.0, 0.2), (14.0, 1.0), (21.0, 1.0), (23.0, 0.0)] {
            envelope.set_point(EnvelopePoint { time: secs(time), value, curve: FadeCurve::Linear });
        }
        let level = |project: &Project, time: f64| {
            project.track(track).unwrap().envelope(EnvelopeKind::Volume).unwrap().value_at(secs(time)).unwrap()
        };
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            // Whatever takes ten seconds away, the last clip sounds as it did.
            let mut deleted = project.clone();
            delete_events(&mut deleted, &clips[1..2]).unwrap();
            for time in [10.5, 12.0, 14.0, 18.0] {
                assert!((level(&deleted, time) - level(&project, time + 10.0)).abs() < 1e-4, "{scope:?} at {time}");
            }
            let mut trimmed = project.clone();
            trim_end_to(&mut trimmed, &clips[1..2], secs(15.0)).unwrap();
            let mut dragged = project.clone();
            crate::ops::trim_group_end(&mut dragged, clips[1], secs(15.0)).unwrap();
            for project_after in [&trimmed, &dragged] {
                for time in [16.0, 17.0, 19.0] {
                    assert!(
                        (level(project_after, time) - level(&project, time + 5.0)).abs() < 1e-4,
                        "{scope:?} at {time}"
                    );
                }
                assert!((level(project_after, 13.0) - level(&project, 13.0)).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn marks_lose_the_time_that_is_removed() {
        use crate::ops::marker::add_region;
        let (mut project, track) = project_with_track();
        let clips = [0.0, 10.0, 20.0].map(|start| add(&mut project, track, start, 10.0));
        for time in [5.0, 15.0, 25.0] {
            add_marker(&mut project, secs(time), "").unwrap();
        }
        for (start, end) in [(5.0, 25.0), (12.0, 14.0), (22.0, 24.0)] {
            add_region(&mut project, secs(start), secs(end), "").unwrap();
        }
        (project.auto_ripple, project.ripple_scope) = (true, RippleScope::AllTracks);
        delete_events(&mut project, &clips[1..2]).unwrap();
        let markers: Vec<Time> = project.markers.iter().map(|marker| marker.time).collect();
        assert_eq!(markers, [5.0, 10.0, 15.0].map(secs));
        let regions: Vec<_> = project.regions.iter().map(|region| (region.start, region.end)).collect();
        assert_eq!(regions, [(secs(5.0), secs(15.0)), (secs(12.0), secs(14.0))]);
    }

    #[test]
    fn a_region_covers_what_is_added_in_it() {
        use crate::ops::marker::add_region;
        use crate::ops::move_events;
        let (mut project, track) = project_with_track();
        let clips = [0.0, 10.0, 20.0].map(|start| add(&mut project, track, start, 10.0));
        for (start, end) in [(0.0, 10.0), (2.0, 30.0), (10.0, 20.0)] {
            add_region(&mut project, secs(start), secs(end), "").unwrap();
        }
        (project.auto_ripple, project.ripple_scope) = (true, RippleScope::AllTracks);
        let before = project.clone();
        let regions = |project: &Project| -> Vec<_> {
            project.regions.iter().map(|region| (region.start.as_secs_f64(), region.end.as_secs_f64())).collect()
        };
        let added = insert_event(&mut project, track, spec(10.0, 5.0)).unwrap();
        assert_eq!(regions(&project), [(0.0, 10.0), (2.0, 35.0), (15.0, 25.0)]);
        delete_events(&mut project, &[added]).unwrap();
        assert_eq!(project.regions, before.regions);
        move_events(&mut project, &clips[1..2], secs(3.0), 0).unwrap();
        assert_eq!(regions(&project), [(0.0, 10.0), (2.0, 33.0), (13.0, 23.0)]);
        move_events(&mut project, &clips[1..2], secs(-3.0), 0).unwrap();
        assert_eq!(project.regions, before.regions);
    }

    #[test]
    fn a_title_alone_never_moves_the_footage() {
        use crate::event::EventContent;
        use crate::ops::{insert_generated, move_events, stretch_group, trim_group_end, Edge};
        let (mut project, titles) = project_with_track();
        let video = project.add_track(TrackKind::Video, "Vidéo 1");
        let footage = [0.0, 30.0].map(|start| add(&mut project, video, start, 30.0));
        let [title, later] = [12.0, 40.0].map(|start| {
            insert_generated(&mut project, titles, "Titre", secs(start), secs(5.0), EventContent::default_text())
                .unwrap()
        });
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            type Edit<'a> = &'a dyn Fn(&mut Project) -> EditResult<()>;
            let edits: [Edit; 6] = [
                &|project| delete_events(project, &[title]),
                &|project| trim_end_to(project, &[title], secs(14.0)),
                &|project| trim_start_to(project, &[title], secs(14.0)),
                &|project| trim_group_end(project, title, secs(20.0)),
                &|project| stretch_group(project, title, Edge::End, secs(14.0)),
                &|project| move_events(project, &[title], secs(2.0), 0),
            ];
            for (number, edit) in edits.iter().enumerate() {
                let mut edited = project.clone();
                edit(&mut edited).unwrap();
                assert_eq!(span(&edited, footage[1]), (30.0, 60.0), "{scope:?}, edit {number}");
                assert_eq!(span(&edited, later), (40.0, 45.0), "{scope:?}, edit {number}");
            }
            // Asked for, the gap is closed; and with its clip, a title goes along.
            let mut closed = project.clone();
            delete_events_and_close(&mut closed, &[title]).unwrap();
            assert_eq!(span(&closed, later), (35.0, 40.0), "{scope:?}");
            assert!(closed.auto_ripple);
            let mut grouped = project.clone();
            group_events(&mut grouped, &[footage[0], title]).unwrap();
            delete_events(&mut grouped, &[title]).unwrap();
            assert_eq!([footage[1], later].map(|id| span(&grouped, id)), [(0.0, 30.0), (10.0, 15.0)], "{scope:?}");
        }
    }

    #[test]
    fn what_stays_keeps_its_automation() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        use crate::fade::FadeCurve;
        use crate::ops::move_events;
        let (mut project, video) = project_with_track();
        let track = project.add_track(TrackKind::Audio, "Audio 1");
        add(&mut project, track, 0.0, 10.0);
        let next = add(&mut project, track, 10.0, 10.0);
        let envelope = project.track_mut(track).unwrap().envelope_mut(EnvelopeKind::Volume);
        for (time, value) in [(9.0, 1.0), (9.5, 0.3), (10.0, 1.0), (10.2, 0.8), (15.0, 0.5)] {
            envelope.set_point(EnvelopePoint { time: secs(time), value, curve: FadeCurve::Linear });
        }
        let level = |project: &Project, time: f64| {
            project.track(track).unwrap().envelope(EnvelopeKind::Volume).unwrap().value_at(secs(time)).unwrap()
        };
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        project.auto_ripple = true;
        let mut nudged = project.clone();
        move_events(&mut nudged, &[next], secs(-1.0), 0).unwrap();
        assert!(near(level(&nudged, 9.5), 0.3) && near(level(&nudged, 14.0), 0.5));
        assert!(near(level(&nudged, 9.2), 0.8), "that of what moves goes with it");
        move_events(&mut nudged, &[next], secs(1.0), 0).unwrap();
        assert!(near(level(&nudged, 9.5), 0.3) && near(level(&nudged, 15.0), 0.5));

        // Music that goes on while the picture closes a gap.
        project.ripple_scope = RippleScope::AllTracks;
        let clips = [0.0, 4.0].map(|start| add(&mut project, video, start, 4.0));
        delete_events(&mut project, &clips[..1]).unwrap();
        assert!(near(level(&project, 9.5), 0.3));
        assert_eq!(span(&project, clips[1]), (0.0, 4.0));
    }

    #[test]
    fn music_that_stays_keeps_its_fade_out() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        use crate::fade::FadeCurve;
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Musique");
        add(&mut project, audio, 0.0, 60.0);
        let next = add(&mut project, audio, 60.0, 10.0);
        let envelope = project.track_mut(audio).unwrap().envelope_mut(EnvelopeKind::Volume);
        for (time, value) in [(55.0, 1.0), (60.0, 0.0), (65.0, 0.8)] {
            envelope.set_point(EnvelopePoint { time: secs(time), value, curve: FadeCurve::Linear });
        }
        let level = |project: &Project, time: f64| project.track(audio).unwrap().level_at(secs(time));
        project.auto_ripple = true;
        // Under the music, or right after it on its own track.
        for (scope, track, at) in [(RippleScope::AllTracks, video, 20.0), (RippleScope::AffectedTracks, audio, 60.0)] {
            let mut project = project.clone();
            project.ripple_scope = scope;
            let before = project.clone();
            let inserted = insert_event(&mut project, track, spec(at, 10.0)).unwrap();
            assert_eq!(span(&project, next).0, 70.0);
            for (time, moved) in [(30.0, 0.0), (56.0, 0.0), (59.9, 0.0), (61.0, 10.0), (64.0, 10.0)] {
                let (expected, found) = (level(&before, time), level(&project, time + moved));
                assert!((expected - found).abs() < 1e-4, "{scope:?} at {time}: {found}, not {expected}");
            }
            if track == audio {
                delete_events(&mut project, &[inserted]).unwrap();
                assert_eq!(project.tracks, before.tracks);
            }
        }
    }

    #[test]
    fn a_title_under_the_cursor_is_trimmed_without_moving_the_others() {
        use crate::event::EventContent;
        use crate::ops::insert_generated;
        let (mut project, titles) = project_with_track();
        let video = project.add_track(TrackKind::Video, "Vidéo 1");
        let clips = [0.0, 10.0].map(|start| add(&mut project, video, start, 10.0));
        let ids = [(4.0, 8.0), (15.0, 3.0)].map(|(start, length)| {
            let content = EventContent::default_text();
            insert_generated(&mut project, titles, "T", secs(start), secs(length), content).unwrap()
        });
        project.auto_ripple = true;
        trim_end_to(&mut project, &[clips[0], ids[0]], secs(8.0)).unwrap();
        assert_eq!([clips[1], ids[0], ids[1]].map(|id| span(&project, id)), [(8.0, 18.0), (4.0, 8.0), (15.0, 18.0)]);
    }

    #[test]
    fn an_edge_closes_the_same_gap_as_the_keyboard() {
        use crate::ops::marker::add_region;
        use crate::ops::trim_group_end;
        let (mut project, track) = project_with_track();
        let clips =
            [(0.0, 10.0), (8.0, 10.0), (18.0, 10.0)].map(|(start, length)| add(&mut project, track, start, length));
        add_region(&mut project, secs(9.2), secs(9.8), "").unwrap();
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            // The next clip already covers what is freed at first.
            for (end, expected) in [(9.0, [(8.0, 18.0), (18.0, 28.0)]), (7.0, [(7.0, 17.0), (17.0, 27.0)])] {
                let (mut dragged, mut typed) = (project.clone(), project.clone());
                trim_group_end(&mut dragged, clips[0], secs(end)).unwrap();
                trim_end_to(&mut typed, &clips[..1], secs(end)).unwrap();
                assert_eq!([clips[1], clips[2]].map(|id| span(&dragged, id)), expected, "{scope:?} to {end}");
                assert_eq!(dragged.tracks, typed.tracks);
                assert_eq!(dragged.regions, typed.regions);
                assert_eq!(dragged.regions.len(), 1);
            }
        }
    }

    #[test]
    fn a_long_sound_keeps_the_next_clip_in_time() {
        use crate::ops::trim_group_end;
        let (mut project, video) = project_with_track();
        // Its sound goes on for four seconds under the next picture.
        let clips = [[(0.0, 10.0), (0.0, 14.0)], [(10.0, 20.0), (14.0, 20.0)]];
        let clips = recorded(&mut project, video, &clips);
        let (first, next) = (clips[0], clips[1]);
        project.auto_ripple = true;
        for (end, moved) in [(8.0, 0.0), (12.0, 2.0)] {
            let mut trimmed = project.clone();
            trim_group_end(&mut trimmed, first[0], secs(end)).unwrap();
            let spans: Vec<_> = next.iter().map(|id| span(&trimmed, *id)).collect();
            assert_eq!(spans, [(10.0 + moved, 20.0 + moved), (14.0 + moved, 20.0 + moved)], "to {end}");
        }
    }

    #[test]
    fn the_next_clip_of_an_edited_group_keeps_its_sound() {
        use crate::ops::{trim_group_end, trim_group_start};
        // A photo, then a clip and its sound, all in one group.
        let (mut project, video) = project_with_track();
        let photo = add(&mut project, video, 0.0, 5.0);
        let clip = recorded(&mut project, video, &[[(5.0, 20.0), (5.0, 20.0)]])[0];
        group_events(&mut project, &[photo, clip[0], clip[1]]).unwrap();
        project.auto_ripple = true;
        for end in [7.0, 3.0] {
            let mut project = project.clone();
            trim_group_end(&mut project, photo, secs(end)).unwrap();
            assert_eq!(clip.map(|id| span(&project, id)), [(end, end + 15.0); 2]);
            // What is edited stays where the edit leaves it.
            trim_group_start(&mut project, clip[0], secs(end + 1.0)).unwrap();
            trim_group_end(&mut project, clip[0], secs(end + 10.0)).unwrap();
            assert_eq!(clip.map(|id| span(&project, id)), [(end + 1.0, end + 10.0); 2]);
        }
    }

    #[test]
    fn a_sound_stays_with_its_own_part_of_a_recording() {
        use crate::ops::trim_group_end;
        // The sound of the first part goes on for a while under the second one,
        // which may be short, and all of it is a single group.
        for (cut, end) in [(11.0, 20.0), (13.0, 14.0)] {
            let (mut project, video) = project_with_track();
            let clips = recorded(&mut project, video, &[[(0.0, 10.0), (0.0, cut)], [(10.0, end), (cut, end)]]);
            group_events(&mut project, &clips.concat()).unwrap();
            project.auto_ripple = true;
            let mut longer = project.clone();
            trim_group_end(&mut longer, clips[0][0], secs(12.0)).unwrap();
            insert_event(&mut project, video, spec(10.0, 5.0)).unwrap();
            for (project, added) in [(&longer, 2.0), (&project, 5.0)] {
                assert_eq!(clips[0].map(|id| span(project, id).0), [0.0; 2], "sound until {cut}");
                assert_eq!(clips[1].map(|id| span(project, id).0), [10.0 + added, cut + added], "sound until {cut}");
            }
        }
    }

    #[test]
    fn a_picture_and_its_two_sounds_move_together() {
        // The sounds start long before the picture, or one of them long after it.
        for (sounds, edited) in [([(7.5, 11.5); 2], 0), ([(12.5, 16.0), (10.0, 15.0)], 1)] {
            let (mut project, video) = project_with_track();
            let [picture, sound] = recorded(&mut project, video, &[[(10.0, 14.0), sounds[0]]])[0];
            let audio = project.add_track(TrackKind::Audio, "Audio 2");
            let other = add(&mut project, audio, sounds[1].0, sounds[1].1 - sounds[1].0);
            project.event_mut(other).unwrap().media = project.event(picture).unwrap().media;
            let clip = [picture, sound, other];
            group_events(&mut project, &clip).unwrap();
            let starts = clip.map(|id| span(&project, id).0);
            project.auto_ripple = true;
            let track = project.find_event(clip[edited]).unwrap().0.id;
            insert_event(&mut project, track, spec(starts[edited], 5.0)).unwrap();
            assert_eq!(clip.map(|id| span(&project, id).0), starts.map(|start| start + 5.0));
        }
    }

    #[test]
    fn the_sound_of_a_recorder_follows_its_picture() {
        use crate::ops::trim_group_end;
        let (mut project, video) = project_with_track();
        let clips = recorded(&mut project, video, &[[(0.0, 10.0), (0.0, 10.0)], [(10.0, 50.0), (10.0, 50.0)]]);
        // Two sounds of another device, that was started half a second earlier,
        // and music that began long before.
        let recorder = project.add_media("recorder.wav", secs(60.0), None, None);
        let ids = [(9.5, 50.0), (9.5, 50.0), (4.0, 60.0)].map(|(start, end)| {
            let track = project.add_track(TrackKind::Audio, "Audio");
            let id = add(&mut project, track, start, end - start);
            project.event_mut(id).unwrap().media = Some(recorder);
            id
        });
        project.event_mut(ids[2]).unwrap().media = None;
        group_events(&mut project, &[clips[1].as_slice(), &ids].concat()).unwrap();
        project.auto_ripple = true;
        let mut longer = project.clone();
        trim_group_end(&mut longer, clips[0][0], secs(12.0)).unwrap();
        insert_event(&mut project, video, spec(10.0, 2.0)).unwrap();
        for project in [&longer, &project] {
            assert_eq!(clips[1].map(|id| span(project, id).0), [12.0; 2]);
            assert_eq!(ids.map(|id| span(project, id).0), [11.5, 11.5, 4.0]);
        }
    }

    #[test]
    fn a_longer_clip_leaves_no_hole_after_what_fades_in_over_its_end() {
        use crate::ops::trim_group_end;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, video) = project_with_track();
            let clips = recorded(&mut project, video, &[[(0.0, 10.0), (0.0, 10.0)], [(14.0, 30.0), (14.0, 30.0)]]);
            let titles = project.add_track(TrackKind::Video, "Titres");
            // A photo that dissolves over the first clip; a title over its end.
            let ids = [add(&mut project, video, 9.0, 5.0), add(&mut project, titles, 9.0, 2.0)];
            (project.auto_ripple, project.ripple_scope) = (true, scope);
            trim_group_end(&mut project, clips[0][1], secs(12.0)).unwrap();
            assert_eq!(clips[1].map(|id| span(&project, id)), [(16.0, 32.0); 2], "{scope:?}");
            assert_eq!(ids.map(|id| span(&project, id)), [(11.0, 16.0), (9.0, 11.0)], "{scope:?}");
        }
    }

    #[test]
    fn a_longer_clip_leaves_the_effects_before_its_end_in_place() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        let (mut project, video) = project_with_track();
        let clip = recorded(&mut project, video, &[[(0.0, 30.0), (0.0, 30.0)]])[0];
        // Music fades in over the voice on its track, where there are effects too.
        let audio = project.find_event(clip[1]).unwrap().0.id;
        let ids =
            [(10.0, 50.0), (12.0, 1.0), (20.0, 1.0)].map(|(start, length)| add(&mut project, audio, start, length));
        for (time, value) in [(5.0, 1.0), (25.0, 0.0)] {
            let point = EnvelopePoint { time: secs(time), value, curve: Default::default() };
            project.track_mut(audio).unwrap().envelope_mut(EnvelopeKind::Volume).set_point(point);
        }
        let before = project.track(audio).unwrap().envelopes.clone();
        project.auto_ripple = true;
        crate::ops::trim_group_end(&mut project, clip[0], secs(31.0)).unwrap();
        assert_eq!(ids.map(|id| span(&project, id).0), [11.0, 12.0, 20.0]);
        assert_eq!(project.track(audio).unwrap().envelopes, before);
    }

    /// Clips of one recording, each a picture and its sound, grouped.
    fn recorded(project: &mut Project, video: TrackId, clips: &[[(f64, f64); 2]]) -> Vec<[EventId; 2]> {
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(60.0), None, None);
        let mut clip = |spans: &[(f64, f64); 2]| {
            let ids = [(video, spans[0]), (audio, spans[1])].map(|(track, (start, end))| {
                let (start, length) = (secs(start), secs(end - start));
                let spec = EventSpec { name: "p".into(), media: Some(media), start, length, source_offset: start };
                project.add_event(track, spec).unwrap()
            });
            group_events(project, &ids).unwrap();
            ids
        };
        clips.iter().map(&mut clip).collect()
    }

    #[test]
    fn a_shorter_clip_closes_up_even_when_its_sound_ends_later() {
        use crate::ops::{stretch_group, Edge};
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, video) = project_with_track();
            let clips = [[(0.0, 10.0), (0.0, 11.0)], [(10.0, 20.0), (11.0, 20.0)]];
            let clips = recorded(&mut project, video, &clips);
            (project.auto_ripple, project.ripple_scope) = (true, scope);
            stretch_group(&mut project, clips[0][0], Edge::End, secs(8.0)).unwrap();
            assert_eq!(clips[1].map(|id| span(&project, id)), [(8.0, 18.0), (9.0, 18.0)], "{scope:?}");
        }
    }

    #[test]
    fn a_sound_that_starts_early_follows_its_picture() {
        use crate::ops::trim_group_end;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, video) = project_with_track();
            let clips = recorded(&mut project, video, &[[(0.0, 10.0), (0.0, 7.0)], [(10.0, 20.0), (7.0, 20.0)]]);
            // Over the first picture: it does not follow.
            let titles = project.add_track(TrackKind::Video, "Titres");
            let title = add(&mut project, titles, 8.0, 1.0);
            (project.auto_ripple, project.ripple_scope) = (true, scope);
            trim_group_end(&mut project, clips[0][0], secs(12.0)).unwrap();
            assert_eq!(clips[1].map(|id| span(&project, id)), [(12.0, 22.0), (9.0, 22.0)], "{scope:?}");
            assert_eq!(span(&project, title), (8.0, 9.0), "{scope:?}");
        }
    }

    #[test]
    fn a_sound_under_a_longer_clip_stays_where_it_is() {
        use crate::ops::trim_group_end;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, video) = project_with_track();
            // The sound of the first clip was cut short, for an effect.
            let clips = recorded(&mut project, video, &[[(0.0, 10.0), (0.0, 3.0)], [(10.0, 20.0), (10.0, 20.0)]]);
            let audio = project.tracks.iter().find(|track| track.kind == TrackKind::Audio).unwrap().id;
            let effect = add(&mut project, audio, 5.0, 1.0);
            (project.auto_ripple, project.ripple_scope) = (true, scope);
            trim_group_end(&mut project, clips[0][0], secs(12.0)).unwrap();
            assert_eq!(clips[1].map(|id| span(&project, id)), [(12.0, 22.0), (12.0, 22.0)], "{scope:?}");
            assert_eq!(span(&project, effect), (5.0, 6.0), "{scope:?}");
        }
    }

    #[test]
    fn what_moves_over_what_stays_takes_its_automation() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        use crate::fade::FadeCurve;
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let picture = add(&mut project, video, 10.0, 10.0);
        add(&mut project, audio, 0.0, 60.0);
        let outro = add(&mut project, audio, 60.0, 10.0);
        let envelope = project.track_mut(audio).unwrap().envelope_mut(EnvelopeKind::Volume);
        for (time, value) in [(30.0, 1.0), (65.0, 1.0), (70.0, 0.0)] {
            envelope.set_point(EnvelopePoint { time: secs(time), value, curve: FadeCurve::Linear });
        }
        (project.auto_ripple, project.ripple_scope) = (true, RippleScope::AllTracks);
        delete_events(&mut project, &[picture]).unwrap();
        assert_eq!(span(&project, outro), (50.0, 60.0));
        let envelope = project.track(audio).unwrap().envelope(EnvelopeKind::Volume).unwrap();
        let points: Vec<_> = envelope.points().iter().map(|point| (point.time.as_secs_f64(), point.value)).collect();
        assert_eq!(points, [(30.0, 1.0), (55.0, 1.0), (60.0, 0.0)]);
    }

    #[test]
    fn a_clip_moved_frame_by_frame_and_back_leaves_the_automation_alone() {
        use crate::envelope::{EnvelopeKind, EnvelopePoint};
        use crate::ops::move_events;
        // It comes right after another clip, or dissolves over it, in a fade.
        for start in [10.0, 8.0] {
            let (mut project, track) = project_with_track();
            add(&mut project, track, 0.0, 10.0);
            let next = add(&mut project, track, start, 12.0);
            for (time, value) in [(5.0, 1.0), (15.0, 0.0)] {
                let point = EnvelopePoint { time: secs(time), value, curve: Default::default() };
                project.track_mut(track).unwrap().envelope_mut(EnvelopeKind::Opacity).set_point(point);
            }
            project.auto_ripple = true;
            for frame in [0.04, -0.04] {
                let mut moved = project.clone();
                for step in [frame, -frame] {
                    (0..50).for_each(|_| move_events(&mut moved, &[next], secs(step), 0).unwrap());
                    assert!(moved.track(track).unwrap().envelopes[0].points().len() <= 4);
                }
                for time in 0..20 {
                    let [before, after] =
                        [&project, &moved].map(|p| p.track(track).unwrap().level_at(secs(f64::from(time))));
                    assert!((before - after).abs() < 1e-3, "from {start} by {frame}, at {time}: {after}, not {before}");
                }
            }
        }
    }

    #[test]
    fn a_clip_that_follows_keeps_all_its_sounds() {
        // A photo, then a recording with two sounds, then what was before it all
        // along on another track.
        let (mut project, video) = project_with_track();
        let audio = [1, 2].map(|number| project.add_track(TrackKind::Audio, format!("Audio {number}")));
        let photo = add(&mut project, video, 0.0, 5.0);
        let clip = [video, audio[0], audio[1]].map(|track| add(&mut project, track, 5.0, 10.0));
        group_events(&mut project, &clip).unwrap();
        let music = add(&mut project, audio[1], 20.0, 5.0);
        project.auto_ripple = true;
        let mut deleted = project.clone();
        delete_events(&mut deleted, &[photo]).unwrap();
        assert_eq!(clip.map(|id| span(&deleted, id)), [(0.0, 10.0); 3]);
        assert_eq!(span(&deleted, music), (20.0, 25.0), "on its own, on a track that is not touched");
        let mut trimmed = project.clone();
        crate::ops::trim_group_end(&mut trimmed, photo, secs(7.0)).unwrap();
        assert_eq!(clip.map(|id| span(&trimmed, id)), [(7.0, 17.0); 3]);
        // Grouped with a clip from before, that one stays.
        let earlier = add(&mut project, audio[0], 1.0, 2.0);
        project.event_mut(earlier).unwrap().group = project.event(clip[0]).unwrap().group;
        delete_events(&mut project, &[photo]).unwrap();
        assert_eq!(span(&project, earlier), (1.0, 3.0));
        assert_eq!(clip.map(|id| span(&project, id)), [(0.0, 10.0); 3]);
    }

    #[test]
    fn a_sound_that_started_early_is_cut_at_the_beginning_of_the_timeline() {
        let (mut project, video) = project_with_track();
        let photo = add(&mut project, video, 0.0, 5.0);
        // Its sound starts a second before it, under the photo.
        let clip = recorded(&mut project, video, &[[(5.0, 15.0), (4.0, 15.0)]])[0];
        project.auto_ripple = true;
        delete_events(&mut project, &[photo]).unwrap();
        assert_eq!(clip.map(|id| span(&project, id)), [(0.0, 10.0); 2]);
        let shown = clip.map(|id| project.event(id).unwrap().source_time_at(secs(3.0)));
        assert_eq!(shown, [secs(8.0); 2]);
    }

    #[test]
    fn what_started_before_the_edit_stays() {
        let (mut project, video) = project_with_track();
        let titles = project.add_track(TrackKind::Video, "Titres");
        (project.auto_ripple, project.ripple_scope) = (true, RippleScope::AllTracks);
        // A clip and a title that comes later on it, together.
        let ids = [add(&mut project, video, 5.0, 10.0), add(&mut project, titles, 9.0, 3.0)];
        group_events(&mut project, &ids).unwrap();
        let mut inserted = project.clone();
        insert_event(&mut inserted, titles, spec(8.0, 2.0)).unwrap();
        assert_eq!(ids.map(|id| span(&inserted, id).0), [5.0, 11.0]);

        // Music under two clips, all together.
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Musique");
        let clips = [0.0, 10.0].map(|start| add(&mut project, video, start, 10.0));
        let music = add(&mut project, audio, 0.0, 20.0);
        group_events(&mut project, &[clips[0], clips[1], music]).unwrap();
        project.auto_ripple = true;
        insert_event(&mut project, video, spec(10.0, 5.0)).unwrap();
        assert_eq!(clips.map(|id| span(&project, id).0), [0.0, 15.0]);
        assert_eq!(span(&project, music), (0.0, 20.0));

        // Music that starts under a photo and goes on under several clips, together
        // with the first one.
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Musique");
        let [photo, clip, _] =
            [(0.0, 3.0), (3.0, 10.0), (13.0, 40.0)].map(|(start, length)| add(&mut project, video, start, length));
        let music = add(&mut project, audio, 1.5, 50.0);
        group_events(&mut project, &[clip, music]).unwrap();
        project.auto_ripple = true;
        delete_events(&mut project, &[photo]).unwrap();
        assert_eq!([clip, music].map(|id| span(&project, id)), [(0.0, 10.0), (1.5, 51.5)]);
    }

    #[test]
    fn gaps_of_several_clips_are_all_closed() {
        // A picture and a sound that are not grouped, a clip, then a lone sound.
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let gone = [video, audio].map(|track| add(&mut project, track, 0.0, 5.0));
        let clip = [video, audio].map(|track| add(&mut project, track, 5.0, 10.0));
        group_events(&mut project, &clip).unwrap();
        let lone = add(&mut project, audio, 20.0, 2.0);
        project.auto_ripple = true;
        delete_events(&mut project, &gone).unwrap();
        assert_eq!(clip.map(|id| span(&project, id).0), [0.0; 2]);
        assert_eq!(span(&project, lone).0, 15.0);

        // Two clips of a group far apart, and one between them.
        let (mut project, track) = project_with_track();
        let ids = [(0.0, 5.0), (5.0, 15.0), (20.0, 5.0), (25.0, 25.0), (50.0, 5.0), (55.0, 5.0)]
            .map(|(start, length)| add(&mut project, track, start, length));
        group_events(&mut project, &[ids[0], ids[4]]).unwrap();
        project.auto_ripple = true;
        delete_events(&mut project, &[ids[0], ids[2]]).unwrap();
        assert_eq!([ids[1], ids[3], ids[5]].map(|id| span(&project, id).0), [0.0, 15.0, 40.0]);
    }
}
