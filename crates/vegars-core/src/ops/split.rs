//! Splitting events (`S`). There is no razor tool: a split always happens at
//! the cursor position.

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::event::Event;
use crate::ids::{EventId, GroupId};
use crate::project::Project;
use crate::time::Time;

/// Split one event at `at`, which must fall strictly inside it. The original
/// event keeps the left part; the id of the new right part is returned.
///
/// The fade-in stays on the left part and the fade-out moves to the right
/// part. The right part continues the source media exactly where the left
/// part stops, taking the playback rate into account.
pub fn split_event(project: &mut Project, id: EventId, at: Time) -> EditResult<EventId> {
    let original = project.event(id).ok_or(EditError::EventNotFound(id))?;
    if !(original.start < at && at < original.end()) {
        return Err(EditError::SplitOutsideEvent(id));
    }
    let new_id = EventId(project.alloc_id());
    let track = project.track_of_event_mut(id)?;
    let left = track.event_mut(id).ok_or(EditError::EventNotFound(id))?;

    let mut right = left.clone();
    right.id = new_id;
    right.start = at;
    right.length = left.end() - at;
    // Both parts keep showing what they did: the right one skips what comes
    // before the cut, and the left one, when it is reversed, what comes after.
    right.skip_source(at - left.start);
    if left.reversed {
        left.source_offset += right.length.scale(left.rate);
    }
    right.fade_in.length = Time::ZERO;
    right.transition = None;
    right.clamp_fades();
    let (cut, whole) = (at - left.start, left.length);
    right.slice_envelope(cut, whole);
    left.slice_envelope(Time::ZERO, cut);

    left.length = at - left.start;
    left.fade_out.length = Time::ZERO;
    left.clamp_fades();

    track.insert_event(right);
    Ok(new_id)
}

/// One side of a cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// The part of an event that a cut inside a crossfade would leave wholly over
/// the other event: it would hide it, where both were mixed until then.
pub fn covered_part(project: &Project, id: EventId, at: Time) -> Option<Side> {
    let crossfade = project.tracks.iter().find_map(|track| track.crossfade_of(id, at))?;
    Some(if crossfade.outgoing == id { Side::Right } else { Side::Left })
}

/// Split at the cursor (`S`): the selected events, or every event under the
/// cursor when the selection is empty. Grouped events are split together and
/// their right parts form a new group, so linked audio/video stays linked on
/// both sides of the cut. Returns the ids of the new right parts.
///
/// Inside a crossfade, the cut takes its place: the outgoing event ends there
/// and the incoming one starts there, with no new event.
pub fn split_at(project: &mut Project, at: Time, selection: &[EventId]) -> EditResult<Vec<EventId>> {
    let candidates = if selection.is_empty() {
        project.events_at(at)
    } else {
        if let Some(missing) = selection.iter().find(|id| project.event(**id).is_none()) {
            return Err(EditError::EventNotFound(*missing));
        }
        project.expand_groups(selection)
    };
    let targets: Vec<EventId> =
        candidates.into_iter().filter(|id| project.event(*id).is_some_and(|e| e.start < at && at < e.end())).collect();
    if targets.is_empty() {
        return Err(EditError::NothingToDo("no event to split at the cursor"));
    }

    // All of them before the first cut, which changes the crossfades.
    let targets: Vec<_> = targets.into_iter().map(|id| (id, covered_part(project, id, at))).collect();

    let mut right_groups: HashMap<GroupId, GroupId> = HashMap::new();
    let mut created = Vec::with_capacity(targets.len());
    for (id, covered) in targets {
        let right = split_event(project, id, at)?;
        if let Some(side) = covered {
            keep_one_part(project, id, right, side)?;
            continue;
        }
        if let Some(group) = project.event(right).and_then(|e| e.group) {
            let new_group = match right_groups.get(&group) {
                Some(existing) => *existing,
                None => {
                    let fresh = GroupId(project.alloc_id());
                    right_groups.insert(group, fresh);
                    fresh
                }
            };
            project.event_mut(right)?.group = Some(new_group);
        }
        created.push(right);
    }
    // Those of the group that only start later are on the right side too.
    for track in project.tracks.iter_mut().filter(|_| !project.ignore_groups) {
        let side = |event: &Event| right_groups.get(&event.group?).copied().filter(|_| event.start >= at);
        if track.events.iter().any(|event| side(event).is_some()) {
            for event in &mut Arc::make_mut(track).events {
                event.group = side(event).or(event.group);
            }
        }
    }
    Ok(created)
}

/// Remove the part on one side of a cut: the other one is the event `left`.
fn keep_one_part(project: &mut Project, left: EventId, right: EventId, removed: Side) -> EditResult<()> {
    let track = project.track_of_event_mut(left)?;
    if removed == Side::Right {
        track.remove_event(right);
        return Ok(());
    }
    let transition = track.remove_event(left).and_then(|event| event.transition);
    let event = track.event_mut(right).ok_or(EditError::EventNotFound(right))?;
    (event.id, event.transition) = (left, transition);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crossfade::OverlapKind;
    use crate::ops::group::group_events;
    use crate::project::testutil::*;
    use crate::track::TrackKind;
    use crate::transition::{Transition, TransitionKind};

    #[test]
    fn split_produces_two_contiguous_parts() {
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 10.0, 6.0);

        let right = split_event(&mut project, left, secs(12.0)).unwrap();

        assert_eq!(span(&project, left), (10.0, 12.0));
        assert_eq!(span(&project, right), (12.0, 16.0));
        assert_eq!(project.track(track).unwrap().events.len(), 2);
    }

    #[test]
    fn right_part_continues_the_source_media() {
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 10.0, 6.0);
        {
            let event = project.event_mut(left).unwrap();
            event.source_offset = secs(3.0);
            event.rate = 2.0;
        }

        let right = split_event(&mut project, left, secs(12.0)).unwrap();

        // 2 s of timeline at 2x consumed 4 s of source.
        let right = project.event(right).unwrap();
        assert_eq!(right.source_offset, secs(7.0));
        assert_eq!(right.rate, 2.0);
        assert_eq!(project.event(left).unwrap().source_offset, secs(3.0));
    }

    #[test]
    fn splitting_a_reversed_event_keeps_playback_continuous() {
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 0.0, 10.0);
        project.event_mut(left).unwrap().reversed = true;
        let before: Vec<Time> =
            [0.0, 3.9, 4.0, 9.0].map(|t| project.event(left).unwrap().source_time_at(secs(t))).to_vec();

        let right = split_event(&mut project, left, secs(4.0)).unwrap();

        let (l, r) = (project.event(left).unwrap(), project.event(right).unwrap());
        let after = vec![
            l.source_time_at(secs(0.0)),
            l.source_time_at(secs(3.9)),
            r.source_time_at(secs(4.0)),
            r.source_time_at(secs(9.0)),
        ];
        assert_eq!(after, before);
    }

    #[test]
    fn envelopes_are_shared_out_between_both_parts() {
        use crate::envelope::EnvelopePoint;
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 10.0, 10.0);
        let point = |at, value| EnvelopePoint { time: secs(at), value, curve: Default::default() };
        project.event_mut(left).unwrap().envelope = vec![point(0.0, 0.0), point(10.0, 1.0)];
        let levels = |project: &Project, id| -> Vec<f32> {
            [10.0, 12.0, 14.0, 16.0, 19.0]
                .iter()
                .filter_map(|t| {
                    let event = project.event(id)?;
                    event.contains(secs(*t)).then(|| event.level_at(secs(*t)))
                })
                .collect()
        };
        let before = levels(&project, left);

        let right = split_event(&mut project, left, secs(14.0)).unwrap();

        let after = [levels(&project, left), levels(&project, right)].concat();
        assert_eq!(after, before);
    }

    #[test]
    fn a_cut_inside_a_crossfade_takes_its_place() {
        // Cut in the middle, then right where the second event starts.
        for at in [9.0, 8.0] {
            let (mut project, track) = project_with_track();
            let first = add(&mut project, track, 0.0, 10.0);
            let second = add(&mut project, track, 8.0, 10.0);
            let source = project.event(second).unwrap().source_time_at(secs(9.0));

            assert_eq!(split_at(&mut project, secs(at), &[]).unwrap(), vec![]);

            assert_eq!((span(&project, first), span(&project, second)), ((0.0, at), (at, 18.0)));
            assert_eq!(project.event(second).unwrap().source_time_at(secs(9.0)), source);
            let track = project.track(track).unwrap();
            assert_eq!((track.events.len(), track.overlaps().len()), (2, 0));
        }
    }

    #[test]
    fn cutting_one_event_of_a_crossfade_shortens_it() {
        let cut = |second_only: bool| {
            let (mut project, track) = project_with_track();
            let events = [(0.0, 10.0), (8.0, 10.0)].map(|(start, length)| add(&mut project, track, start, length));
            project.event_mut(events[1]).unwrap().transition =
                Some(Transition { kind: TransitionKind::Wipe, direction: Default::default() });
            split_at(&mut project, secs(9.0), &[events[usize::from(second_only)]]).unwrap();
            assert!(project.event(events[1]).unwrap().transition.is_some());
            let overlaps = project.track(track).unwrap().overlaps();
            assert_eq!(overlaps.iter().map(|o| o.kind).collect::<Vec<_>>(), vec![OverlapKind::Crossfade]);
            (overlaps[0].start, overlaps[0].end)
        };
        assert_eq!(cut(false), (secs(8.0), secs(9.0)));
        assert_eq!(cut(true), (secs(9.0), secs(10.0)));
    }

    #[test]
    fn sounds_without_a_crossfade_are_split_with_their_picture() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let first = add(&mut project, video, 0.0, 10.0);
        // The sound of the second event starts well before its picture.
        let picture = add(&mut project, video, 8.0, 10.0);
        let sound = add(&mut project, audio, 2.0, 16.0);
        group_events(&mut project, &[picture, sound]).unwrap();

        let right = split_at(&mut project, secs(9.0), &[]).unwrap();

        let group = |id| project.event(id).unwrap().group;
        assert_eq!((right.len(), span(&project, picture), span(&project, first)), (1, (9.0, 18.0), (0.0, 9.0)));
        assert_eq!((span(&project, sound), span(&project, right[0])), ((2.0, 9.0), (9.0, 18.0)));
        assert!(group(picture).is_some() && group(picture) == group(right[0]) && group(sound) != group(picture));
    }

    #[test]
    fn fades_stay_on_the_outer_edges() {
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 0.0, 10.0);
        {
            let event = project.event_mut(left).unwrap();
            event.fade_in.length = secs(1.0);
            event.fade_out.length = secs(2.0);
        }

        let right = split_event(&mut project, left, secs(5.0)).unwrap();

        let (left, right) = (project.event(left).unwrap(), project.event(right).unwrap());
        assert_eq!((left.fade_in.length, left.fade_out.length), (secs(1.0), Time::ZERO));
        assert_eq!((right.fade_in.length, right.fade_out.length), (Time::ZERO, secs(2.0)));
    }

    #[test]
    fn fades_longer_than_a_part_are_clamped() {
        let (mut project, track) = project_with_track();
        let left = add(&mut project, track, 0.0, 10.0);
        project.event_mut(left).unwrap().fade_in.length = secs(4.0);

        split_event(&mut project, left, secs(1.0)).unwrap();

        assert_eq!(project.event(left).unwrap().fade_in.length, secs(1.0));
    }

    #[test]
    fn split_requires_a_position_strictly_inside() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 10.0, 6.0);
        for at in [10.0, 16.0, 2.0, 30.0] {
            assert_eq!(split_event(&mut project, event, secs(at)), Err(EditError::SplitOutsideEvent(event)));
        }
        assert_eq!(project.track(track).unwrap().events.len(), 1);
    }

    #[test]
    fn split_at_without_selection_cuts_everything_under_the_cursor() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 10.0);
        let a = add(&mut project, audio, 2.0, 10.0);
        let untouched = add(&mut project, audio, 20.0, 5.0);

        let created = split_at(&mut project, secs(5.0), &[]).unwrap();

        assert_eq!(created.len(), 2);
        assert_eq!(span(&project, v), (0.0, 5.0));
        assert_eq!(span(&project, a), (2.0, 5.0));
        assert_eq!(span(&project, untouched), (20.0, 25.0));
    }

    #[test]
    fn split_at_with_selection_only_cuts_the_selection() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 10.0);
        let a = add(&mut project, audio, 0.0, 10.0);

        let created = split_at(&mut project, secs(5.0), &[v]).unwrap();

        assert_eq!(created.len(), 1);
        assert_eq!(span(&project, v), (0.0, 5.0));
        assert_eq!(span(&project, a), (0.0, 10.0));
    }

    #[test]
    fn split_at_keeps_grouped_halves_linked() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 10.0);
        let a = add(&mut project, audio, 0.0, 10.0);
        let left_group = group_events(&mut project, &[v, a]).unwrap();

        // Selecting only the video still cuts its grouped audio.
        let created = split_at(&mut project, secs(4.0), &[v]).unwrap();

        assert_eq!(created.len(), 2);
        let right_group = project.event(created[0]).unwrap().group.unwrap();
        assert_ne!(right_group, left_group);
        assert_eq!(project.group_members(left_group), vec![v, a]);
        assert_eq!(project.group_members(right_group).len(), 2);
    }

    #[test]
    fn split_at_reports_when_nothing_is_under_the_cursor() {
        let (mut project, track) = project_with_track();
        let event = add(&mut project, track, 0.0, 10.0);
        assert!(matches!(split_at(&mut project, secs(50.0), &[]), Err(EditError::NothingToDo(_))));
        assert!(matches!(split_at(&mut project, secs(50.0), &[event]), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn what_starts_after_the_cut_goes_with_the_right_part() {
        let (mut project, video) = project_with_track();
        let titles = project.add_track(TrackKind::Video, "Titres");
        let picture = add(&mut project, video, 0.0, 10.0);
        let [early, late] = [(1.0, 1.0), (6.0, 3.0)].map(|(start, length)| add(&mut project, titles, start, length));
        group_events(&mut project, &[picture, early, late]).unwrap();
        let mut alone = project.clone();
        let right = split_at(&mut project, secs(3.0), &[picture]).unwrap()[0];
        let group = |project: &Project, id| project.event(id).unwrap().group;
        assert_eq!(group(&project, picture), group(&project, early));
        assert_eq!(group(&project, right), group(&project, late));
        assert_ne!(group(&project, picture), group(&project, late));
        // One by one, the others keep their group.
        alone.ignore_groups = true;
        split_at(&mut alone, secs(3.0), &[picture]).unwrap();
        assert_eq!(group(&alone, picture), group(&alone, late));
    }
}
