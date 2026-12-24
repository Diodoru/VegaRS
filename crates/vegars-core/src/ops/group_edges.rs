//! Trims, stretches and fades of an event that take its group along, so that
//! the picture and the sounds of a clip stay together.

use crate::error::{EditError, EditResult};
use crate::event::{Event, MAX_RATE, MIN_RATE};
use crate::ids::EventId;
use crate::ops::edit::{resize_end, set_fade_in, set_fade_out, trim_event_start};
use crate::ops::ripple;
use crate::project::Project;
use crate::time::Time;

/// One of the two ends of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
}

impl Edge {
    fn of(self, event: &Event) -> Time {
        match self {
            Edge::Start => event.start,
            Edge::End => event.end(),
        }
    }
}

/// How far apart the edges of the picture and of the sound of a clip can be and
/// still belong together, one a little longer than the other. Beyond, the sound
/// goes on under the next pictures: it has nothing to do with this edge.
const OFFSET: Time = Time::from_secs(2);

/// Whether two edges can be those of the picture and of the sound of a clip.
pub(crate) fn near(a: Time, b: Time) -> bool {
    (a - b).max(b - a) <= OFFSET
}

/// `id`, then the events of its group whose edge goes with its own: those that
/// have it at the same place, and on each other track the other streams of the
/// same recording, even when their edge was put a little sooner or later.
/// A title over a part of the picture, or the next clip, stays as it is.
fn with_companions(project: &Project, id: EventId, edge: Edge) -> EditResult<Vec<EventId>> {
    let (own_track, dragged) = project.find_event(id).ok_or(EditError::EventNotFound(id))?;
    let mut ids = vec![id];
    let Some(group) = dragged.group.filter(|_| !project.ignore_groups) else { return Ok(ids) };
    let tolerance = Time::from_ticks(project.settings.frame_rate.frame_duration().ticks() / 2);
    let shared = |event: &Event| event.end().min(dragged.end()) - event.start.max(dragged.start);
    for track in &project.tracks {
        let members = || track.events.iter().filter(|event| event.group == Some(group) && event.id != id);
        let same_recording = |event: &&Event| event.media.is_some() && event.media == dragged.media;
        let distance = |event: &Event| {
            let distance = edge.of(event) - edge.of(dragged);
            distance.max(-distance)
        };
        let counterpart = members()
            .filter(|event| track.id != own_track.id && same_recording(event) && shared(event) > Time::ZERO)
            .max_by_key(|event| shared(event))
            .filter(|event| near(edge.of(event), edge.of(dragged)))
            .map(|event| event.id);
        let aligned = |event: &&Event| distance(event) <= tolerance;
        ids.extend(members().filter(|event| aligned(event) || counterpart == Some(event.id)).map(|event| event.id));
    }
    Ok(ids)
}

fn event(project: &Project, id: EventId) -> EditResult<&Event> {
    project.event(id).ok_or(EditError::EventNotFound(id))
}

/// Drag the left edge of an event, and those that go with it, to `new_start`.
/// See [`trim_event_start`]. Those that are too short to follow stay as they are.
pub fn trim_group_start(project: &mut Project, id: EventId, new_start: Time) -> EditResult<()> {
    let delta = new_start - event(project, id)?.start;
    let companions = with_companions(project, id, Edge::Start)?.split_off(1);
    trim_event_start(project, id, new_start)?;
    for id in companions {
        let companion = event(project, id)?;
        let start = (companion.start + delta).max(Time::ZERO);
        if start < companion.end() {
            trim_event_start(project, id, start)?;
        }
    }
    Ok(())
}

/// Drag the right edge of an event, and those that go with it, to `new_end`.
/// With auto-ripple on, what follows on their tracks follows the edge. Those
/// that are too short to follow stay as they are.
pub fn trim_group_end(project: &mut Project, id: EventId, new_end: Time) -> EditResult<()> {
    let delta = new_end - event(project, id)?.end();
    let mut ids = with_companions(project, id, Edge::End)?;
    let follows = |event: &Event| event.id == id || event.start < event.end() + delta;
    ids.retain(|id| project.event(*id).is_some_and(follows));
    let mut ends = Vec::with_capacity(ids.len());
    for id in &ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        ends.push((track.id, event.end()));
        let end = event.end() + delta;
        resize_end(project, *id, end, false)?;
    }
    ripple::follow_edge(project, &ends, delta, &ids);
    Ok(())
}

/// Stretch an event so that one of its edges goes to `at`, the other one
/// staying in place. Its whole group is stretched around that point, as a
/// single recording would be: everything stays in time with everything else.
/// The resulting rates must stay within 0.25x-4x.
pub fn stretch_group(project: &mut Project, id: EventId, edge: Edge, at: Time) -> EditResult<()> {
    let dragged = event(project, id)?;
    let old = edge.of(dragged);
    let fixed = if edge == Edge::Start { dragged.end() } else { dragged.start };
    let factor = (at - fixed).ratio(old - fixed);
    if factor <= 0.0 {
        return Err(EditError::InvalidLength);
    }
    let place = |time: Time| if time == old { at } else { fixed + (time - fixed).scale(factor) };
    let ids = project.expand_groups(&[id]);
    // What follows on the tracks of those that go with it comes after their edge.
    let companions = with_companions(project, id, edge)?;
    let mut tracks = Vec::new();
    for id in &ids {
        let track = project.track_of_event_mut(*id)?;
        let on = track.id;
        let event = track.event_mut(*id).ok_or(EditError::EventNotFound(*id))?;
        tracks.push((on, if companions.contains(id) { edge.of(event) } else { old }));
        let (start, end) = (place(event.start), place(event.end()));
        if start < Time::ZERO || end <= start {
            return Err(EditError::InvalidLength);
        }
        let rate = event.rate * event.length.ratio(end - start);
        if !(MIN_RATE..=MAX_RATE).contains(&rate) {
            return Err(EditError::InvalidRate(rate));
        }
        event.scale_envelope((end - start).ratio(event.length));
        (event.start, event.length, event.rate) = (start, end - start, rate);
        event.clamp_fades();
        track.sort_events();
    }
    if edge == Edge::End {
        ripple::follow_edge(project, &tracks, at - old, &ids);
    }
    Ok(())
}

/// Drag a fade handle: the fades of the events that go with it get the same
/// length, each within its event.
pub fn set_group_fade(project: &mut Project, id: EventId, edge: Edge, length: Time) -> EditResult<()> {
    for id in with_companions(project, id, edge)? {
        match edge {
            Edge::Start => set_fade_in(project, id, length)?,
            Edge::End => set_fade_out(project, id, length)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventSpec;
    use crate::ids::TrackId;
    use crate::ops::group::group_events;
    use crate::project::testutil::*;
    use crate::project::RippleScope;
    use crate::track::TrackKind;

    /// Two clips of the same recording, a picture and two sounds each, and a
    /// title grouped with the first one. The first sound of the first clip
    /// goes on for a second under the next picture.
    fn recording() -> (Project, [[EventId; 3]; 2], EventId) {
        let (mut project, video) = project_with_track();
        let titles = project.add_track(TrackKind::Video, "Titres");
        let sounds = ["Jeu", "Micro"].map(|name| project.add_track(TrackKind::Audio, name));
        let media = project.add_media("prise.mkv", secs(60.0), None, None);
        let mut clip = |track: TrackId, start: f64, end: f64| {
            let (start, length) = (secs(start), secs(end - start));
            let spec = EventSpec { name: "prise".into(), media: Some(media), start, length, source_offset: start };
            project.add_event(track, spec).unwrap()
        };
        let first = [clip(video, 0.0, 10.0), clip(sounds[0], 0.0, 11.0), clip(sounds[1], 0.0, 10.0)];
        let second = [clip(video, 10.0, 20.0), clip(sounds[0], 11.0, 20.0), clip(sounds[1], 10.0, 20.0)];
        let title = add(&mut project, titles, 2.0, 3.0);
        group_events(&mut project, &[first[0], first[1], first[2], title]).unwrap();
        group_events(&mut project, &second).unwrap();
        (project, [first, second], title)
    }

    fn spans(project: &Project, ids: [EventId; 3]) -> [(f64, f64); 3] {
        ids.map(|id| span(project, id))
    }

    #[test]
    fn a_trim_takes_the_sounds_along_but_not_the_title() {
        let (project, [first, second], title) = recording();
        // Whichever is dragged.
        for dragged in 0..3 {
            let mut project = project.clone();
            let end = project.event(first[dragged]).unwrap().end();
            trim_group_end(&mut project, first[dragged], end - secs(4.0)).unwrap();
            assert_eq!(spans(&project, first), [(0.0, 6.0), (0.0, 7.0), (0.0, 6.0)]);
            let start = project.event(second[dragged]).unwrap().start;
            trim_group_start(&mut project, second[dragged], start + secs(2.0)).unwrap();
            assert_eq!(spans(&project, second), [(12.0, 20.0), (13.0, 20.0), (12.0, 20.0)]);
            let offsets = second.map(|id| project.event(id).unwrap().source_offset);
            assert_eq!(offsets, [12.0, 13.0, 12.0].map(secs));
            assert_eq!(span(&project, title), (2.0, 5.0));
        }
    }

    #[test]
    fn what_follows_a_trimmed_group_stays_in_time() {
        let (mut project, [first, second], _) = recording();
        project.auto_ripple = true;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            project.ripple_scope = scope;
            for dragged in first {
                let mut project = project.clone();
                let end = project.event(dragged).unwrap().end();
                trim_group_end(&mut project, dragged, end - secs(4.0)).unwrap();
                assert_eq!(spans(&project, second), [(6.0, 16.0), (7.0, 16.0), (6.0, 16.0)], "{scope:?}");
            }
        }
    }

    #[test]
    fn a_group_is_stretched_as_a_whole() {
        let (project, [first, _], title) = recording();
        let mut faster = project.clone();
        stretch_group(&mut faster, first[0], Edge::End, secs(5.0)).unwrap();
        assert_eq!(spans(&faster, first), [(0.0, 5.0), (0.0, 5.5), (0.0, 5.0)]);
        assert_eq!(span(&faster, title), (1.0, 2.5));
        assert!(first.iter().all(|id| faster.event(*id).unwrap().rate == 2.0));
        // Around its end, a part would start before the timeline does.
        assert!(stretch_group(&mut project.clone(), first[0], Edge::Start, secs(-5.0)).is_err());
        // Too fast for one of them is too fast for all.
        assert!(stretch_group(&mut faster, first[0], Edge::End, secs(1.0)).is_err());
    }

    #[test]
    fn what_follows_a_clip_follows_the_edge_of_its_longer_sound() {
        let (mut project, [first, second], _) = recording();
        // The next picture is on its own.
        project.event_mut(second[0]).unwrap().group = None;
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            for delta in [2.0, -2.0] {
                let mut project = project.clone();
                (project.auto_ripple, project.ripple_scope) = (true, scope);
                stretch_group(&mut project, first[1], Edge::End, secs(11.0 + delta)).unwrap();
                let expected = [(10.0, 20.0), (11.0, 20.0), (10.0, 20.0)].map(|(a, b)| (a + delta, b + delta));
                assert_eq!(spans(&project, second), expected, "{scope:?} by {delta}");
            }
        }
    }

    #[test]
    fn fades_go_together_and_groups_can_be_ignored() {
        let (mut project, [first, _], title) = recording();
        set_group_fade(&mut project, first[0], Edge::End, secs(1.0)).unwrap();
        let fades = |project: &Project| first.map(|id| project.event(id).unwrap().fade_out.length);
        assert_eq!(fades(&project), [secs(1.0); 3]);
        assert_eq!(project.event(title).unwrap().fade_out.length, Time::ZERO);

        project.ignore_groups = true;
        set_group_fade(&mut project, first[0], Edge::End, secs(2.0)).unwrap();
        assert_eq!(fades(&project), [2.0, 1.0, 1.0].map(secs));
        trim_group_end(&mut project, first[2], secs(8.0)).unwrap();
        stretch_group(&mut project, first[0], Edge::End, secs(5.0)).unwrap();
        assert_eq!(spans(&project, first), [(0.0, 5.0), (0.0, 11.0), (0.0, 8.0)]);
    }

    #[test]
    fn a_sound_left_whole_under_two_pictures_is_not_cut_by_the_first() {
        let (mut project, video) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        let media = project.add_media("prise.mkv", secs(60.0), None, None);
        let [picture, sound] = [video, audio].map(|track| {
            let (start, length, source_offset) = (secs(0.0), secs(30.0), secs(0.0));
            let spec = EventSpec { name: "prise".into(), media: Some(media), start, length, source_offset };
            project.add_event(track, spec).unwrap()
        });
        group_events(&mut project, &[picture, sound]).unwrap();
        project.ignore_groups = true;
        crate::ops::split_at(&mut project, secs(10.0), &[picture]).unwrap();
        project.ignore_groups = false;

        trim_group_end(&mut project, picture, secs(8.0)).unwrap();
        set_group_fade(&mut project, picture, Edge::End, secs(1.0)).unwrap();
        assert_eq!([picture, sound].map(|id| span(&project, id)), [(0.0, 8.0), (0.0, 30.0)]);
        assert_eq!(project.event(sound).unwrap().fade_out.length, Time::ZERO);
        // Their starts do go together.
        trim_group_start(&mut project, sound, secs(1.0)).unwrap();
        assert_eq!([picture, sound].map(|id| span(&project, id)), [(1.0, 8.0), (1.0, 30.0)]);
    }

    #[test]
    fn a_short_companion_never_holds_the_edge_back() {
        let (mut project, video) = project_with_track();
        let titles = project.add_track(TrackKind::Video, "Titres");
        let picture = add(&mut project, video, 0.0, 10.0);
        let ends = [add(&mut project, titles, 0.0, 2.0), add(&mut project, titles, 8.0, 2.0)];
        group_events(&mut project, &[picture, ends[0], ends[1]]).unwrap();
        let spans = |project: &Project| [picture, ends[0], ends[1]].map(|id| span(project, id));
        let mut follows = project.clone();
        trim_group_start(&mut follows, picture, secs(1.0)).unwrap();
        trim_group_end(&mut follows, picture, secs(9.0)).unwrap();
        assert_eq!(spans(&follows), [(1.0, 9.0), (1.0, 2.0), (8.0, 9.0)]);
        trim_group_start(&mut project, picture, secs(3.0)).unwrap();
        trim_group_end(&mut project, picture, secs(7.0)).unwrap();
        assert_eq!(spans(&project), [(3.0, 7.0), (0.0, 2.0), (8.0, 10.0)]);
    }
}
