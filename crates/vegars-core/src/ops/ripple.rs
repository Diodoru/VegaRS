//! Auto-ripple (`Ctrl+L`): edits that change the duration of the timeline
//! drag the downstream events along so that no gap or collision appears.

use std::collections::{BTreeMap, HashSet};

use crate::error::{EditError, EditResult};
use crate::event::EventSpec;
use crate::ids::{EventId, TrackId};
use crate::project::{Project, RippleScope};
use crate::time::Time;

/// What a ripple edit moves.
pub(crate) struct RippleTargets {
    tracks: Vec<TrackId>,
    markers: bool,
}

/// Resolve the ripple targets for an edit touching `affected` tracks, or
/// `None` when auto-ripple is off.
pub(crate) fn targets(project: &Project, affected: &[TrackId]) -> Option<RippleTargets> {
    Some(match project.ripple()? {
        RippleScope::AffectedTracks => RippleTargets { tracks: affected.to_vec(), markers: false },
        RippleScope::AllTracks => {
            RippleTargets { tracks: project.tracks.iter().map(|t| t.id).collect(), markers: true }
        }
    })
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
            for event in track.events.iter_mut().filter(|e| moves(e.start, e.id)) {
                event.start = (event.start + delta).max(Time::ZERO);
            }
            track.sort_events();
            for envelope in &mut track.envelopes {
                envelope.shift_after(from, delta);
            }
        }
    }
    if targets.markers {
        for marker in project.markers.iter_mut().filter(|m| m.time >= from) {
            marker.time = (marker.time + delta).max(Time::ZERO);
        }
        for region in project.regions.iter_mut().filter(|r| r.start >= from) {
            let length = region.end - region.start;
            region.start = (region.start + delta).max(Time::ZERO);
            region.end = region.start + length;
        }
    }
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
        shift_after(project, &targets, start, end - start, &ids.iter().copied().collect());
    }
    Ok(ids)
}

/// Delete events (`Delete`), together with the members of their groups. With
/// auto-ripple on, downstream events close the gaps.
pub fn delete_events(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    let ids = project.expand_groups(ids);
    if ids.is_empty() {
        return Err(EditError::NothingToDo("no event to delete"));
    }
    // (start, end) of the removed events, per track.
    let mut removed: BTreeMap<TrackId, Vec<(Time, Time)>> = BTreeMap::new();
    for id in &ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        removed.entry(track.id).or_default().push((event.start, event.end()));
    }
    for id in &ids {
        project.track_of_event_mut(*id)?.remove_event(*id);
    }

    let none = HashSet::new();
    match project.ripple() {
        None => {}
        Some(RippleScope::AffectedTracks) => {
            for (track, spans) in removed {
                let Some(targets) = targets(project, &[track]) else { continue };
                // Close the gaps from the last one to the first so that
                // earlier positions stay valid while shifting.
                for (start, end) in merge_spans(spans).into_iter().rev() {
                    shift_after(project, &targets, end, start - end, &none);
                }
            }
        }
        Some(RippleScope::AllTracks) => {
            let spans = removed.into_values().flatten();
            let (start, end) = spans.fold((Time::MAX, Time::ZERO), |(start, end), (s, e)| (start.min(s), end.max(e)));
            if let Some(targets) = targets(project, &[]) {
                shift_after(project, &targets, end, start - end, &none);
            }
        }
    }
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
}
