//! Hit testing: which event, and which part of it, lies under the pointer.

use egui::Pos2;
use vegars_core::{Event, EventId, Project, Time, Track};

use super::envelope::{self, EnvelopeHit};
use super::layout::Layout;
use super::velocity;
use super::view::TimelineView;

/// Width of the trim zone at each end of an event.
const EDGE_PIXELS: f32 = 6.0;
/// Height of the strip at the top of an event where fade handles live.
const FADE_STRIP_HEIGHT: f32 = 14.0;
/// Half-width of a fade handle.
const HANDLE_PIXELS: f32 = 9.0;

/// Part of an event, each with its own drag gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Move.
    Body,
    /// Trim, or time-stretch with `Ctrl`.
    LeftEdge,
    RightEdge,
    /// Fade handles in the top corners.
    FadeIn,
    FadeOut,
    /// A keyframe of the level envelope: drag to move, double-click to delete.
    EnvelopePoint(usize),
    /// The level line: drag to change the level, double-click to add a keyframe.
    EnvelopeLine,
    /// The velocity envelope: drag to move, double-click to add or delete keyframes.
    Velocity(EnvelopeHit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub event: EventId,
    pub track_index: usize,
    pub zone: Zone,
}

/// Events in painting order: by start, the longer first when they start
/// together, so that a punched-in event always ends up on top.
pub fn draw_order(track: &Track) -> Vec<&Event> {
    let mut events: Vec<&Event> = track.events.iter().collect();
    events.sort_by_key(|event| (event.start, std::cmp::Reverse(event.length)));
    events
}

/// The topmost event under `pos`, if any, ignoring level envelopes.
pub fn hit_test(project: &Project, layout: &Layout, view: &TimelineView, pos: Pos2) -> Option<Hit> {
    hit_test_with(project, layout, view, pos, false)
}

/// The topmost event under `pos`, if any. With `envelopes`, the level line
/// and its keyframes are zones of their own.
pub fn hit_test_with(
    project: &Project,
    layout: &Layout,
    view: &TimelineView,
    pos: Pos2,
    envelopes: bool,
) -> Option<Hit> {
    if !layout.tracks.contains(pos) {
        return None;
    }
    let track_index = layout.track_at(view, pos.y)?;
    let track = &project.tracks[track_index];
    let event =
        draw_order(track).into_iter().rev().find(|event| layout.event_rect(view, track_index, event).contains(pos))?;
    let rect = layout.event_rect(view, track_index, event);

    let fade_in_x = layout.time_to_x(view, event.start + event.fade_in.length);
    let fade_out_x = layout.time_to_x(view, event.end() - event.fade_out.length);
    let (to_fade_in, to_fade_out) = ((pos.x - fade_in_x).abs(), (pos.x - fade_out_x).abs());
    let envelopes = envelopes && envelope::is_drawn(rect);
    let edge = EDGE_PIXELS.min(rect.width() / 4.0);
    let on_envelope = envelopes
        .then(|| envelope::hit(layout, view, event, envelope::area(rect), track.kind.max_level(), pos))
        .flatten();

    let on_velocity = envelopes.then(|| velocity::hit(layout, view, event, rect, pos)).flatten();

    let zone = if pos.y <= rect.top() + FADE_STRIP_HEIGHT && to_fade_in.min(to_fade_out) <= HANDLE_PIXELS {
        // Both are at the start under a fade-out as long as the event: there is
        // no fade-in to take back.
        let only_out = event.fade_in.length == Time::ZERO && event.fade_out.length > Time::ZERO;
        if to_fade_in < to_fade_out || (to_fade_in == to_fade_out && !only_out) {
            Zone::FadeIn
        } else {
            Zone::FadeOut
        }
    } else if let Some(EnvelopeHit::Point(index)) = on_envelope {
        Zone::EnvelopePoint(index)
    } else if let Some(point @ EnvelopeHit::Point(_)) = on_velocity {
        Zone::Velocity(point)
    } else if pos.x <= rect.left() + edge {
        Zone::LeftEdge
    } else if pos.x >= rect.right() - edge {
        Zone::RightEdge
    } else if on_envelope == Some(EnvelopeHit::Line) {
        Zone::EnvelopeLine
    } else if let Some(line) = on_velocity {
        Zone::Velocity(line)
    } else {
        Zone::Body
    };
    Some(Hit { event: event.id, track_index, zone })
}

#[cfg(test)]
mod tests {
    use egui::{pos2, vec2, Rect};
    use vegars_core::{EventSpec, TrackKind};

    use super::*;

    /// One video track, 10 px/s, lanes starting at x = 214, y = 40.
    fn fixture() -> (Project, Layout, TimelineView) {
        let mut project = Project::new("test");
        project.add_track(TrackKind::Video, "Video 1");
        let layout = Layout::for_project(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 400.0)), &project);
        let view = TimelineView { pixels_per_second: 10.0, ..Default::default() };
        (project, layout, view)
    }

    fn add(project: &mut Project, start: i64, length: i64) -> EventId {
        let track = project.tracks[0].id;
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: Time::from_secs(start),
            length: Time::from_secs(length),
            source_offset: Time::ZERO,
        };
        project.add_event(track, spec).unwrap()
    }

    fn zone_at(project: &Project, layout: &Layout, view: &TimelineView, x: f32, y: f32) -> Option<Zone> {
        let origin = layout.tracks.min;
        hit_test(project, layout, view, pos2(origin.x + x, origin.y + y)).map(|hit| hit.zone)
    }

    #[test]
    fn zones_of_an_event() {
        let (mut project, layout, view) = fixture();
        add(&mut project, 10, 20); // x from 100 to 300

        assert_eq!(zone_at(&project, &layout, &view, 200.0, 40.0), Some(Zone::Body));
        assert_eq!(zone_at(&project, &layout, &view, 102.0, 40.0), Some(Zone::LeftEdge));
        assert_eq!(zone_at(&project, &layout, &view, 298.0, 40.0), Some(Zone::RightEdge));
        assert_eq!(zone_at(&project, &layout, &view, 103.0, 5.0), Some(Zone::FadeIn));
        assert_eq!(zone_at(&project, &layout, &view, 297.0, 5.0), Some(Zone::FadeOut));
        assert_eq!(zone_at(&project, &layout, &view, 50.0, 40.0), None);
        assert_eq!(zone_at(&project, &layout, &view, 200.0, 300.0), None);
    }

    #[test]
    fn fade_handles_follow_the_fade_length() {
        let (mut project, layout, view) = fixture();
        let id = add(&mut project, 10, 20);
        project.event_mut(id).unwrap().fade_in.length = Time::from_secs(5); // handle at x = 150

        assert_eq!(zone_at(&project, &layout, &view, 150.0, 5.0), Some(Zone::FadeIn));
        // The corner itself is back to being a plain edge.
        assert_eq!(zone_at(&project, &layout, &view, 102.0, 5.0), Some(Zone::LeftEdge));

        // As long as the event, both handles are in the same corner.
        project.event_mut(id).unwrap().fade_in.length = Time::from_secs(20);
        assert_eq!(zone_at(&project, &layout, &view, 297.0, 5.0), Some(Zone::FadeIn));
        let event = project.event_mut(id).unwrap();
        (event.fade_in.length, event.fade_out.length) = (Time::ZERO, Time::from_secs(20));
        for x in [101.0, 104.0] {
            assert_eq!(zone_at(&project, &layout, &view, x, 5.0), Some(Zone::FadeOut));
        }
    }

    #[test]
    fn envelope_zones_exist_only_when_envelopes_are_shown() {
        use vegars_core::EnvelopePoint;
        let (mut project, layout, view) = fixture();
        let id = add(&mut project, 10, 20);
        let origin = layout.tracks.min;
        // A video event at full opacity: its level line runs along the top of the plot area.
        let on_line = pos2(origin.x + 200.0, origin.y + 20.0);
        assert_eq!(hit_test_with(&project, &layout, &view, on_line, true).unwrap().zone, Zone::EnvelopeLine);
        assert_eq!(hit_test_with(&project, &layout, &view, on_line, false).unwrap().zone, Zone::Body);

        let point = EnvelopePoint { time: Time::from_secs(10), value: 1.0, curve: Default::default() };
        project.event_mut(id).unwrap().envelope = vec![point];
        assert_eq!(hit_test_with(&project, &layout, &view, on_line, true).unwrap().zone, Zone::EnvelopePoint(0));
    }

    #[test]
    fn an_envelope_that_is_not_drawn_is_not_grabbed() {
        use vegars_core::{ops, EnvelopePoint, FadeCurve};
        let (mut project, layout, mut view) = fixture();
        let id = add(&mut project, 0, 60);
        let origin = layout.tracks.min;
        let zone = |project: &Project, view: &TimelineView, x: f32, y: f32| {
            hit_test_with(project, &layout, view, origin + vec2(x, y), true).unwrap().zone
        };
        // The end of a curve that was cut stays outside of the event. The lane is
        // 76 px high, and its level 0 is 5 px above the bottom.
        let point = |time, value| EnvelopePoint { time: Time::from_secs(time), value, curve: FadeCurve::Smooth };
        project.event_mut(id).unwrap().envelope = vec![point(0, 1.0), point(60, 0.0)];
        let right = ops::split_event(&mut project, id, Time::from_millis(59_500)).unwrap();
        ops::delete_events(&mut project, &[right]).unwrap();
        assert_eq!(project.event(id).unwrap().envelope[1].time, Time::from_secs(60));
        assert_eq!(zone(&project, &view, 594.5, 69.0), Zone::RightEdge);

        // Nor is there room for a line in three pixels.
        project.event_mut(id).unwrap().envelope.clear();
        for (pixels_per_second, expected) in [(0.05, Zone::Body), (0.1, Zone::EnvelopeLine)] {
            view.pixels_per_second = pixels_per_second;
            assert_eq!(zone(&project, &view, 30.0 * pixels_per_second as f32, 20.0), expected);
        }
    }

    #[test]
    fn the_later_event_is_on_top_in_an_overlap() {
        let (mut project, layout, view) = fixture();
        let first = add(&mut project, 0, 20);
        let second = add(&mut project, 15, 20);
        let origin = layout.tracks.min;

        let hit = hit_test(&project, &layout, &view, pos2(origin.x + 175.0, origin.y + 40.0)).unwrap();
        assert_eq!(hit.event, second);
        let hit = hit_test(&project, &layout, &view, pos2(origin.x + 100.0, origin.y + 40.0)).unwrap();
        assert_eq!((hit.event, hit.track_index), (first, 0));
    }
}
