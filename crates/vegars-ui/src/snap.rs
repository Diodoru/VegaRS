//! Magnetic snapping (`F8`): positions stick to the cursor, event edges,
//! markers and region bounds.

use std::collections::HashSet;

use vegars_core::{EventId, Project, Time};

/// Every position an edit can snap to, sorted. Events in `exclude` (the ones
/// being dragged) do not attract themselves.
pub fn collect_targets(project: &Project, exclude: &HashSet<EventId>, cursor: Option<Time>) -> Vec<Time> {
    let mut targets = vec![Time::ZERO];
    targets.extend(cursor);
    for event in project.all_events().filter(|e| !exclude.contains(&e.id)) {
        targets.extend([event.start, event.end()]);
    }
    targets.extend(project.markers.iter().map(|m| m.time));
    targets.extend(project.regions.iter().flat_map(|r| [r.start, r.end]));
    targets.sort();
    targets.dedup();
    targets
}

/// Nearest target within `threshold` of `time`.
pub fn snap(time: Time, targets: &[Time], threshold: Time) -> Option<Time> {
    let next = targets.partition_point(|t| *t < time);
    let candidates = [next.checked_sub(1), Some(next)];
    candidates
        .into_iter()
        .flatten()
        .filter_map(|index| targets.get(index).copied())
        .map(|target| (distance(target, time), target))
        .filter(|(gap, _)| *gap <= threshold)
        .min()
        .map(|(_, target)| target)
}

/// Snap a moving span of `length` starting at `start`: whichever of its two
/// edges is closest to a target wins. Returns the snapped start and the
/// target position that attracted it.
pub fn snap_span(start: Time, length: Time, targets: &[Time], threshold: Time) -> Option<(Time, Time)> {
    let by_start = snap(start, targets, threshold).map(|target| (distance(target, start), target, target));
    let end = start + length;
    let by_end = snap(end, targets, threshold).map(|target| (distance(target, end), target - length, target));
    [by_start, by_end]
        .into_iter()
        .flatten()
        .filter(|(_, snapped_start, _)| *snapped_start >= Time::ZERO)
        .min()
        .map(|(_, snapped_start, target)| (snapped_start, target))
}

fn distance(a: Time, b: Time) -> Time {
    if a >= b {
        a - b
    } else {
        b - a
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::{ops, EventSpec, TrackKind};

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn spec(start: f64, length: f64) -> EventSpec {
        EventSpec {
            name: "clip".into(),
            media: None,
            start: secs(start),
            length: secs(length),
            source_offset: Time::ZERO,
        }
    }

    #[test]
    fn targets_gather_edges_markers_regions_and_cursor() {
        let mut project = Project::new("test");
        let track = project.add_track(TrackKind::Video, "Video 1");
        let dragged = project.add_event(track, spec(1.0, 1.0)).unwrap();
        project.add_event(track, spec(4.0, 2.0)).unwrap();
        ops::add_marker(&mut project, secs(9.0), "").unwrap();
        ops::add_region(&mut project, secs(12.0), secs(15.0), "").unwrap();

        let targets = collect_targets(&project, &HashSet::from([dragged]), Some(secs(7.0)));

        let expected: Vec<Time> = [0.0, 4.0, 6.0, 7.0, 9.0, 12.0, 15.0].map(secs).to_vec();
        assert_eq!(targets, expected);
    }

    #[test]
    fn snaps_to_the_nearest_target_within_the_threshold() {
        let targets = [secs(0.0), secs(5.0), secs(10.0)];
        let threshold = secs(0.5);
        assert_eq!(snap(secs(5.3), &targets, threshold), Some(secs(5.0)));
        assert_eq!(snap(secs(4.6), &targets, threshold), Some(secs(5.0)));
        assert_eq!(snap(secs(5.0), &targets, threshold), Some(secs(5.0)));
        assert_eq!(snap(secs(7.0), &targets, threshold), None);
        assert_eq!(snap(secs(30.0), &targets, threshold), None);
        assert_eq!(snap(secs(1.0), &[], threshold), None);
    }

    #[test]
    fn a_span_snaps_by_its_closest_edge() {
        let targets = [secs(0.0), secs(10.0)];
        let threshold = secs(0.5);
        // Start edge near 10.
        assert_eq!(snap_span(secs(10.2), secs(3.0), &targets, threshold), Some((secs(10.0), secs(10.0))));
        // End edge near 10: the span butts up against the target.
        assert_eq!(snap_span(secs(6.8), secs(3.0), &targets, threshold), Some((secs(7.0), secs(10.0))));
        assert_eq!(snap_span(secs(3.0), secs(3.0), &targets, threshold), None);
    }

    #[test]
    fn a_span_prefers_the_closer_of_its_two_edges() {
        let targets = [secs(5.0), secs(8.2)];
        // Start is 0.3 from 5, end (8.3) is 0.1 from 8.2.
        let snapped = snap_span(secs(5.3), secs(3.0), &targets, secs(0.5));
        assert_eq!(snapped, Some((secs(5.2), secs(8.2))));
    }
}
