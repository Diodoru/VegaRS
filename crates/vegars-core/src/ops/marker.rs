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
    let index =
        project.markers.iter().position(|m| m.id == id).ok_or(EditError::MarkerNotFound(id))?;
    Ok(project.markers.remove(index))
}

/// Create a region over a time selection (`R`). It receives the lowest free
/// number.
pub fn add_region(
    project: &mut Project,
    start: Time,
    end: Time,
    label: impl Into<String>,
) -> EditResult<RegionId> {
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
    let index =
        project.regions.iter().position(|r| r.id == id).ok_or(EditError::RegionNotFound(id))?;
    Ok(project.regions.remove(index))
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
    fn regions_need_a_positive_range() {
        let mut project = Project::new("test");
        assert_eq!(
            add_region(&mut project, secs(5.0), secs(5.0), ""),
            Err(EditError::InvalidRange)
        );
        let id = add_region(&mut project, secs(5.0), secs(8.0), "chorus").unwrap();
        assert_eq!(project.regions[0].number, 1);
        assert_eq!(remove_region(&mut project, id).unwrap().label, "chorus");
        assert!(project.regions.is_empty());
    }
}
