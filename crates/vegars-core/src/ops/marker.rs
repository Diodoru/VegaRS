//! Markers (`M`) and regions (`R`).

use crate::error::{EditError, EditResult};
use crate::ids::{MarkerId, RegionId};
use crate::marker::{next_free_number, Marker, Region};
use crate::project::Project;
use crate::time::Time;

/// Drop a marker at `time` (`M`). It receives the lowest free number.
pub fn add_marker(project: &mut Project, time: Time, label: impl Into<String>) -> EditResult<MarkerId> {
    if time < Time::ZERO {
        return Err(EditError::InvalidRange);
    }
    let id = MarkerId(project.alloc_id());
    let number = next_free_number(project.markers.iter().map(|m| m.number));
    project.markers.push(Marker { id, number, time, label: label.into() });
    project.markers.sort_by_key(|m| (m.time, m.number));
    Ok(id)
}

pub fn remove_marker(project: &mut Project, id: MarkerId) -> EditResult<Marker> {
    let index = project.markers.iter().position(|m| m.id == id).ok_or(EditError::MarkerNotFound(id))?;
    Ok(project.markers.remove(index))
}

/// Create a region over a time selection (`R`). It receives the lowest free
/// number.
pub fn add_region(project: &mut Project, start: Time, end: Time, label: impl Into<String>) -> EditResult<RegionId> {
    if start < Time::ZERO || end <= start {
        return Err(EditError::InvalidRange);
    }
    let id = RegionId(project.alloc_id());
    let number = next_free_number(project.regions.iter().map(|r| r.number));
    project.regions.push(Region { id, number, start, end, label: label.into() });
    project.regions.sort_by_key(|r| (r.start, r.number));
    Ok(id)
}

pub fn remove_region(project: &mut Project, id: RegionId) -> EditResult<Region> {
    let index = project.regions.iter().position(|r| r.id == id).ok_or(EditError::RegionNotFound(id))?;
    Ok(project.regions.remove(index))
}

/// Move a marker. It keeps its number, even when it jumps over another one.
pub fn move_marker(project: &mut Project, id: MarkerId, time: Time) -> EditResult<()> {
    if time < Time::ZERO {
        return Err(EditError::InvalidRange);
    }
    marker_mut(project, id)?.time = time;
    project.markers.sort_by_key(|m| (m.time, m.number));
    Ok(())
}

/// Rename a marker; an empty label leaves only its number.
pub fn rename_marker(project: &mut Project, id: MarkerId, label: impl Into<String>) -> EditResult<()> {
    marker_mut(project, id)?.label = label.into();
    Ok(())
}

/// Move a region as a whole: it keeps its length and its number.
pub fn move_region(project: &mut Project, id: RegionId, start: Time) -> EditResult<()> {
    let region = region_mut(project, id)?;
    let end = start + (region.end - region.start);
    set_region_range(project, id, start, end)
}

/// Move the bounds of a region.
pub fn set_region_range(project: &mut Project, id: RegionId, start: Time, end: Time) -> EditResult<()> {
    let region = region_mut(project, id)?;
    if start < Time::ZERO || end <= start {
        return Err(EditError::InvalidRange);
    }
    (region.start, region.end) = (start, end);
    project.regions.sort_by_key(|r| (r.start, r.number));
    Ok(())
}

/// Rename a region; an empty label leaves only its number.
pub fn rename_region(project: &mut Project, id: RegionId, label: impl Into<String>) -> EditResult<()> {
    region_mut(project, id)?.label = label.into();
    Ok(())
}

fn marker_mut(project: &mut Project, id: MarkerId) -> EditResult<&mut Marker> {
    project.markers.iter_mut().find(|m| m.id == id).ok_or(EditError::MarkerNotFound(id))
}

fn region_mut(project: &mut Project, id: RegionId) -> EditResult<&mut Region> {
    project.regions.iter_mut().find(|r| r.id == id).ok_or(EditError::RegionNotFound(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::secs;

    #[test]
    fn markers_are_numbered_in_creation_order_and_sorted_by_time() {
        let mut project = Project::new("test");
        let late = add_marker(&mut project, secs(10.0), "late").unwrap();
        let early = add_marker(&mut project, secs(2.0), "early").unwrap();

        assert_eq!(project.markers[0].id, early);
        assert_eq!(project.marker_by_number(1).unwrap().id, late);
        assert_eq!(project.marker_by_number(2).unwrap().time, secs(2.0));
    }

    #[test]
    fn removed_marker_numbers_are_reused() {
        let mut project = Project::new("test");
        let first = add_marker(&mut project, secs(1.0), "").unwrap();
        add_marker(&mut project, secs(2.0), "").unwrap();

        remove_marker(&mut project, first).unwrap();
        add_marker(&mut project, secs(3.0), "").unwrap();

        assert_eq!(project.marker_by_number(1).unwrap().time, secs(3.0));
        assert_eq!(remove_marker(&mut project, first), Err(EditError::MarkerNotFound(first)));
    }

    #[test]
    fn moved_and_renamed_markers_keep_their_number() {
        let mut project = Project::new("test");
        let first = add_marker(&mut project, secs(1.0), "intro").unwrap();
        let second = add_marker(&mut project, secs(2.0), "").unwrap();

        move_marker(&mut project, first, secs(5.0)).unwrap();
        rename_marker(&mut project, first, "outro").unwrap();

        let order: Vec<_> = project.markers.iter().map(|m| (m.id, m.number, m.time)).collect();
        assert_eq!(order, vec![(second, 2, secs(2.0)), (first, 1, secs(5.0))]);
        assert_eq!(project.marker_by_number(1).unwrap().label, "outro");
        assert_eq!(move_marker(&mut project, first, secs(-1.0)), Err(EditError::InvalidRange));
        remove_marker(&mut project, first).unwrap();
        assert_eq!(move_marker(&mut project, first, secs(1.0)), Err(EditError::MarkerNotFound(first)));
        assert_eq!(rename_marker(&mut project, first, ""), Err(EditError::MarkerNotFound(first)));
    }

    #[test]
    fn regions_move_as_a_whole_and_resize_by_their_bounds() {
        let mut project = Project::new("test");
        let verse = add_region(&mut project, secs(2.0), secs(6.0), "verse").unwrap();
        let chorus = add_region(&mut project, secs(6.0), secs(9.0), "chorus").unwrap();
        let bounds = |project: &Project, id| {
            project.regions.iter().find(|r| r.id == id).map(|r| (r.start.as_secs_f64(), r.end.as_secs_f64())).unwrap()
        };

        move_region(&mut project, verse, secs(10.0)).unwrap();
        assert_eq!(bounds(&project, verse), (10.0, 14.0));
        assert_eq!(project.regions[0].id, chorus);
        set_region_range(&mut project, verse, secs(5.0), secs(14.0)).unwrap();
        assert_eq!((bounds(&project, verse), project.regions[0].id), ((5.0, 14.0), verse));
        rename_region(&mut project, verse, "").unwrap();
        assert_eq!((project.regions[0].label.as_str(), project.regions[0].number), ("", 1));

        // Refused changes leave the region as it was.
        assert_eq!(move_region(&mut project, verse, secs(-1.0)), Err(EditError::InvalidRange));
        assert_eq!(set_region_range(&mut project, verse, secs(7.0), secs(7.0)), Err(EditError::InvalidRange));
        assert_eq!(bounds(&project, verse), (5.0, 14.0));
        remove_region(&mut project, verse).unwrap();
        assert_eq!(move_region(&mut project, verse, secs(1.0)), Err(EditError::RegionNotFound(verse)));
        assert_eq!(rename_region(&mut project, verse, ""), Err(EditError::RegionNotFound(verse)));
    }

    #[test]
    fn regions_need_a_positive_range() {
        let mut project = Project::new("test");
        assert_eq!(add_region(&mut project, secs(5.0), secs(5.0), ""), Err(EditError::InvalidRange));
        let id = add_region(&mut project, secs(5.0), secs(8.0), "chorus").unwrap();
        assert_eq!(project.regions[0].number, 1);
        assert_eq!(remove_region(&mut project, id).unwrap().label, "chorus");
        assert!(project.regions.is_empty());
    }
}
