//! Grouping (`G`) and ungrouping (`U`) of events.

use std::collections::HashSet;

use crate::error::{EditError, EditResult};
use crate::ids::{EventId, GroupId};
use crate::project::Project;

/// Put the given events into a new group (`G`). Events leave any group they
/// previously belonged to.
pub fn group_events(project: &mut Project, ids: &[EventId]) -> EditResult<GroupId> {
    let unique: HashSet<EventId> = ids.iter().copied().collect();
    if unique.len() < 2 {
        return Err(EditError::NothingToDo("grouping needs at least two events"));
    }
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    let previous: HashSet<GroupId> =
        ids.iter().filter_map(|id| project.event(*id)?.group).collect();

    let group = GroupId(project.alloc_id());
    for id in &unique {
        project.event_mut(*id)?.group = Some(group);
    }
    dissolve_singletons(project, previous);
    Ok(group)
}

/// Remove the given events from their groups (`U`). A group left with a
/// single member is dissolved.
pub fn ungroup_events(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    let groups: HashSet<GroupId> =
        ids.iter().filter_map(|id| project.event(*id)?.group).collect();
    if groups.is_empty() {
        return Err(EditError::NothingToDo("no selected event is grouped"));
    }
    for id in ids {
        if project.event(*id).is_some_and(|e| e.group.is_some()) {
            project.event_mut(*id)?.group = None;
        }
    }
    dissolve_singletons(project, groups);
    Ok(())
}

/// Clear groups that no longer link at least two events.
fn dissolve_singletons(project: &mut Project, groups: impl IntoIterator<Item = GroupId>) {
    for group in groups {
        let members = project.group_members(group);
        if let [lonely] = members[..] {
            if let Ok(event) = project.event_mut(lonely) {
                event.group = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    #[test]
    fn group_links_events_across_tracks() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 5.0);
        let a = add(&mut project, audio, 0.0, 5.0);
        let other = add(&mut project, video, 10.0, 5.0);

        let group = group_events(&mut project, &[v, a]).unwrap();
        assert_eq!(project.group_members(group), vec![v, a]);
        assert_eq!(project.expand_groups(&[a]), vec![a, v]);
        assert_eq!(project.event(other).unwrap().group, None);
    }

    #[test]
    fn grouping_needs_two_existing_events() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 5.0);
        assert!(matches!(group_events(&mut project, &[a, a]), Err(EditError::NothingToDo(_))));
        assert_eq!(
            group_events(&mut project, &[a, EventId(999)]),
            Err(EditError::EventNotFound(EventId(999)))
        );
    }

    #[test]
    fn ungroup_detaches_audio_from_video() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let v = add(&mut project, video, 0.0, 5.0);
        let a = add(&mut project, audio, 0.0, 5.0);
        group_events(&mut project, &[v, a]).unwrap();

        ungroup_events(&mut project, &[a]).unwrap();
        // The remaining single member is released too.
        assert_eq!(project.event(a).unwrap().group, None);
        assert_eq!(project.event(v).unwrap().group, None);
        assert!(matches!(ungroup_events(&mut project, &[a]), Err(EditError::NothingToDo(_))));
    }

    #[test]
    fn ungrouping_one_of_three_keeps_the_group() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 1.0);
        let b = add(&mut project, track, 2.0, 1.0);
        let c = add(&mut project, track, 4.0, 1.0);
        let group = group_events(&mut project, &[a, b, c]).unwrap();

        ungroup_events(&mut project, &[c]).unwrap();
        assert_eq!(project.group_members(group), vec![a, b]);
    }

    #[test]
    fn regrouping_moves_events_out_of_their_old_group() {
        let (mut project, track) = project_with_track();
        let a = add(&mut project, track, 0.0, 1.0);
        let b = add(&mut project, track, 2.0, 1.0);
        let c = add(&mut project, track, 4.0, 1.0);
        group_events(&mut project, &[a, b]).unwrap();

        let new_group = group_events(&mut project, &[b, c]).unwrap();
        assert_eq!(project.group_members(new_group), vec![b, c]);
        assert_eq!(project.event(a).unwrap().group, None);
    }
}
