//! Edits of the velocity envelopes of video events.

use std::collections::HashMap;

use crate::envelope::{self, EnvelopePoint};
use crate::error::{EditError, EditResult};
use crate::event::{Event, EventContent};
use crate::ids::EventId;
use crate::ops::edit::{anchor, are_in_time, shared};
use crate::project::Project;
use crate::time::{Time, TICKS_PER_SECOND};
use crate::track::TrackKind;
use crate::velocity::{self, MAX_VELOCITY, MIN_VELOCITY};

/// The point of an envelope at `time`, followed by a straight line.
fn point_at(points: &[EnvelopePoint], time: Time) -> EnvelopePoint {
    EnvelopePoint { time, value: envelope::value_at(points, time).unwrap_or(1.0), curve: Default::default() }
}

/// Points that stand for a part of a curved segment, strictly between its ends.
/// The source goes exactly as far.
fn straight_between(points: &[EnvelopePoint], start: Time, end: Time) -> Vec<EnvelopePoint> {
    let mut straight = envelope::straightened(points, start, end);
    let line = [&[point_at(points, start)], straight.as_slice(), &[point_at(points, end)]].concat();
    // Each point counts for the time to the next one.
    let missing = velocity::travelled(points, start, end) - velocity::travelled(&line, start, end);
    let each = (end - start).as_secs_f64() * straight.len() as f64 / (straight.len() + 1) as f64;
    for point in &mut straight {
        point.value += (missing / each) as f32;
    }
    straight
}

/// Freeze the picture shown at `at` until the end of each video event `at`
/// falls inside. Nothing moves: the sound goes on, and so does what follows.
pub fn freeze_frame(project: &mut Project, ids: &[EventId], at: Time) -> EditResult<()> {
    let under = |id: &EventId| project.event(*id).is_some_and(|event| event.contains(at));
    let ids: Vec<EventId> = ids.iter().copied().filter(under).collect();
    for_each_picture(project, &ids, |event| {
        let local = at - event.start;
        let speed = event.velocity_at(at);
        let curved = envelope::curved_around(&event.velocity, local);
        let straight = curved.map(|first| {
            let (points, from) = (&event.velocity, event.velocity[first].time);
            if from >= Time::ZERO || local == Time::ZERO {
                return straight_between(points, from, local);
            }
            // The picture depends on what comes after the start of the event only,
            // which has to be right on its own.
            let start = vec![point_at(points, Time::ZERO)];
            [straight_between(points, from, Time::ZERO), start, straight_between(points, Time::ZERO, local)].concat()
        });
        event.velocity.retain(|point| point.time < local);
        if let Some((last, straight)) = event.velocity.last_mut().zip(straight) {
            last.curve = Default::default();
            event.velocity.extend(straight);
        }
        let point = |time, value| EnvelopePoint { time, value, curve: Default::default() };
        if event.velocity.is_empty() && local > Time::ZERO {
            event.velocity.push(point(Time::ZERO, speed));
        }
        // The speed falls to zero in a microsecond, too short to change the
        // picture, right after `at`: rounding can only lead further in the frame
        // being frozen, and never to the one before.
        let instant = Time::from_ticks(TICKS_PER_SECOND / 1_000_000);
        event.velocity.push(point(local, speed));
        event.velocity.push(point(local + instant, 0.0));
    })
}

/// Whether an event on a track of `kind` can have a velocity envelope.
pub fn takes_velocity(kind: TrackKind, event: &Event) -> bool {
    kind == TrackKind::Video && event.content == EventContent::Media
}

/// Change the events of `ids` that can have a velocity envelope. The sounds
/// grouped with them go on at their own speed.
fn for_each_picture(project: &mut Project, ids: &[EventId], change: impl Fn(&mut Event)) -> EditResult<()> {
    let mut pictures = Vec::new();
    for id in ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        if takes_velocity(track.kind, event) {
            pictures.push(*id);
        }
    }
    if pictures.is_empty() {
        return Err(EditError::NothingToDo("no video event selected"));
    }
    for id in pictures {
        change(project.event_mut(id)?);
    }
    Ok(())
}

/// Give events a velocity envelope: flat, at their current speed. Those that
/// already have one keep it.
pub fn add_velocity(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    for_each_picture(project, ids, |event| {
        if event.velocity.is_empty() {
            event.velocity.push(EnvelopePoint { time: Time::ZERO, value: 1.0, curve: Default::default() });
        }
    })
}

/// Take their velocity envelope away from events. A picture grouped with its sound,
/// that went on at a constant speed, is in time with it again.
pub fn clear_velocity(project: &mut Project, ids: &[EventId]) -> EditResult<()> {
    let sound_of = |id: &EventId| {
        let picture = project.event(*id).filter(|event| event.group.is_some() && !project.ignore_groups)?;
        let sounds = project.tracks.iter().filter(|track| track.kind == TrackKind::Audio);
        let own = |sound: &&Event| (sound.group, sound.media) == (picture.group, picture.media);
        let sounds = sounds.flat_map(|track| &track.events).filter(own).filter(|sound| are_in_time(picture, sound));
        Some((*id, anchor(sounds.max_by_key(|sound| shared(picture, sound))?)))
    };
    let sounds: HashMap<EventId, Time> = ids.iter().filter_map(sound_of).collect();
    for_each_picture(project, ids, |event| {
        let first = event.velocity.first().map_or(Time::ZERO, |point| point.time);
        if let Some(sound) = sounds.get(&event.id).filter(|_| first < Time::ZERO) {
            // The part that a cut left out changed where the picture is as well,
            // before or after the event was reversed. It did not when the envelope
            // was pasted from another event: the sound tells.
            let forward = Time::from_secs_f64(velocity::travelled(&event.velocity, first, Time::ZERO));
            let late = (-first - forward).scale(event.rate);
            let gap = anchor(event) - *sound;
            let changes = [Time::ZERO, late, -late].into_iter();
            event.source_offset += changes.min_by_key(|change| (gap + *change).ticks().abs()).unwrap_or_default();
        }
        event.velocity.clear();
    })
}

/// The event `id`, which must have a velocity envelope.
fn animated(project: &mut Project, id: EventId) -> EditResult<&mut Event> {
    let event = project.event_mut(id)?;
    if event.velocity.is_empty() {
        return Err(EditError::NothingToDo("the event has no velocity envelope"));
    }
    Ok(event)
}

/// Add a point (`index` is `None`) or move the one at `index`. Its time is
/// relative to the start of the event and kept inside of it, unless a cut left the
/// point outside and it stays where it was.
pub fn set_velocity_point(
    project: &mut Project,
    id: EventId,
    index: Option<usize>,
    point: EnvelopePoint,
) -> EditResult<()> {
    let event = animated(project, id)?;
    let mut time = point.time.clamp(Time::ZERO, event.length);
    if let Some(index) = index {
        if index >= event.velocity.len() {
            return Err(EditError::NothingToDo("no such keyframe"));
        }
        if event.velocity.remove(index).time == point.time {
            time = point.time;
        }
    }
    let value = point.value.clamp(MIN_VELOCITY, MAX_VELOCITY);
    envelope::insert_point(&mut event.velocity, EnvelopePoint { time, value, ..point });
    Ok(())
}

/// Remove a point; the envelope goes away with its last one.
pub fn remove_velocity_point(project: &mut Project, id: EventId, index: usize) -> EditResult<()> {
    let event = animated(project, id)?;
    if index >= event.velocity.len() {
        return Err(EditError::NothingToDo("no such keyframe"));
    }
    event.velocity.remove(index);
    Ok(())
}

/// Speed up or slow down a whole envelope.
pub fn offset_velocity(project: &mut Project, id: EventId, delta: f32) -> EditResult<()> {
    for point in &mut animated(project, id)?.velocity {
        point.value = (point.value + delta).clamp(MIN_VELOCITY, MAX_VELOCITY);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fade::FadeCurve;
    use crate::ops::{
        reverse_events, slip_events, split_event, stretch_event_end, stretch_event_start, trim_event_end,
        trim_event_start,
    };
    use crate::project::testutil::*;

    fn point(time: f64, value: f32) -> EnvelopePoint {
        EnvelopePoint { time: secs(time), value, curve: FadeCurve::Linear }
    }

    /// An event from 10 s to 20 s, 30 s into its source: normal speed for two
    /// seconds, slowing down to a freeze at 4 s, backwards from 6 s to 8 s,
    /// then three times faster.
    fn fixture(reversed: bool) -> (Project, EventId) {
        let (mut project, track) = project_with_track();
        let media = project.add_media("C:/footage/take.mp4", secs(100.0), None, None);
        let id = add(&mut project, track, 10.0, 10.0);
        let event = project.event_mut(id).unwrap();
        (event.media, event.source_offset, event.rate) = (Some(media), secs(30.0), 2.0);
        add_velocity(&mut project, &[id]).unwrap();
        let points = [point(2.0, 1.0), point(4.0, 0.0), point(5.0, 0.0), point(6.0, -1.0), point(8.0, -1.0)];
        for new in points.into_iter().chain([EnvelopePoint { curve: FadeCurve::Smooth, ..point(8.5, 3.0) }]) {
            set_velocity_point(&mut project, id, None, new).unwrap();
        }
        if reversed {
            reverse_events(&mut project, &[id]).unwrap();
        }
        (project, id)
    }

    fn source_at(project: &Project, id: EventId, time: f64) -> f64 {
        project.event(id).unwrap().source_time_at(secs(time)).as_secs_f64()
    }

    /// Every tenth of a second of the timeline from `from` to `to`.
    fn instants(from: f64, to: f64) -> impl Iterator<Item = f64> {
        (0..((to - from) * 10.0).round() as i32).map(move |step| from + f64::from(step) / 10.0)
    }

    #[test]
    fn the_source_follows_the_velocity() {
        let (project, id) = fixture(false);
        // At twice the normal rate: 2 s, then 1 s while slowing down.
        for (time, expected) in [(10.0, 30.0), (12.0, 34.0), (14.0, 36.0), (15.0, 36.0), (16.0, 35.0), (18.0, 31.0)] {
            let source = source_at(&project, id, time);
            assert!((source - expected).abs() < 1e-6, "at {time}: {source}");
        }
        let event = project.event(id).unwrap();
        assert!(!event.is_backwards_at(secs(11.0)) && event.is_backwards_at(secs(17.0)));
        assert_eq!(event.velocity_at(secs(14.5)), 0.0);
    }

    #[test]
    fn a_frozen_event_holds_the_picture_under_the_cursor() {
        let exact = |project: &Project, id, time| project.event(id).unwrap().source_time_at(secs(time)).ticks();
        for (reversed, animated) in [(false, false), (false, true), (true, false), (true, true)] {
            // Before the event slows down, while it does, and as it goes backwards.
            for at in [10.0, 11.0, 13.0, 17.0, 18.24, 18.4] {
                let (mut project, id) = fixture(reversed);
                if animated {
                    // The last seconds follow a curve.
                    project.event_mut(id).unwrap().velocity[5].curve = FadeCurve::Smooth;
                } else {
                    clear_velocity(&mut project, &[id]).unwrap();
                }
                let before = project.clone();
                freeze_frame(&mut project, &[id], secs(at)).unwrap();
                assert_eq!(span(&project, id), (10.0, 20.0));
                for time in instants(10.0, at) {
                    let moved = exact(&project, id, time) - exact(&before, id, time);
                    // A curve that is cut is followed by straight lines.
                    let tolerance = if animated && time > 18.0 { Time::from_millis(5).ticks() } else { 800 };
                    assert!(moved.abs() <= tolerance, "at {time}: {moved}");
                }
                let backwards = before.event(id).unwrap().is_backwards_at(secs(at));
                for time in instants(at, 20.0) {
                    // Never the frame before: what the decoder forgives, a
                    // millionth of a frame, is 11 ticks at 60 frames per second.
                    let moved = exact(&project, id, time) - exact(&before, id, at);
                    let further = if backwards { -moved } else { moved };
                    assert!((-10..=2200).contains(&further), "reversed {reversed}, frozen at {at}, at {time}: {moved}");
                    // At the edge of a frame too.
                    let frame = |project: &Project, time| {
                        let picture = project.event(id).unwrap().picture_time_at(secs(time));
                        (picture.as_secs_f64() * 25.0 + 1e-6).floor()
                    };
                    assert_eq!(frame(&project, time), frame(&before, at), "reversed {reversed}, frozen at {at}");
                }
            }
        }
    }

    #[test]
    fn a_curve_that_was_split_is_frozen_on_the_right_picture() {
        for (curve, at) in [(FadeCurve::Smooth, 13.0), (FadeCurve::Sharp, 18.0), (FadeCurve::Fast, 12.0)] {
            let (mut project, track) = project_with_track();
            let id = add(&mut project, track, 10.0, 12.0);
            // From three times faster to a stop, in ten seconds.
            project.event_mut(id).unwrap().velocity =
                vec![EnvelopePoint { curve, ..point(0.0, 3.0) }, point(10.0, 0.0)];
            let before = project.clone();
            let right = split_event(&mut project, id, secs(12.0)).unwrap();
            freeze_frame(&mut project, &[right], secs(at)).unwrap();
            for time in [at, at + 1.0] {
                let moved = source_at(&project, right, time) - source_at(&before, id, at);
                assert!(moved.abs() < 1e-5, "{curve:?} frozen at {at}: {moved} s away");
            }
            // What the split left out comes back as it was.
            trim_event_start(&mut project, right, secs(10.0)).unwrap();
            for time in instants(10.0, at) {
                let moved = source_at(&project, right, time) - source_at(&before, id, time);
                assert!(moved.abs() < 0.02, "{curve:?} at {time}: {moved}");
            }
        }
    }

    #[test]
    fn only_pictures_under_the_cursor_are_frozen() {
        let (mut project, id) = fixture(false);
        clear_velocity(&mut project, &[id]).unwrap();
        let sounds = project.add_track(TrackKind::Audio, "Audio 1");
        let sound = add(&mut project, sounds, 10.0, 10.0);
        let before = project.clone();
        for at in [9.0, 20.0] {
            assert!(matches!(freeze_frame(&mut project, &[id, sound], secs(at)), Err(EditError::NothingToDo(_))));
        }
        assert_eq!(project, before);
        freeze_frame(&mut project, &[id, sound], secs(12.0)).unwrap();
        assert!(project.event(sound).unwrap().velocity.is_empty());
        assert_eq!(project.event(id).unwrap().velocity.len(), 3);
    }

    #[test]
    fn a_flat_envelope_changes_nothing() {
        for reversed in [false, true] {
            let (mut project, id) = fixture(reversed);
            clear_velocity(&mut project, &[id]).unwrap();
            let before: Vec<f64> = instants(10.0, 20.0).map(|time| source_at(&project, id, time)).collect();
            add_velocity(&mut project, &[id]).unwrap();
            let after: Vec<f64> = instants(10.0, 20.0).map(|time| source_at(&project, id, time)).collect();
            assert!(before.iter().zip(&after).all(|(a, b)| (a - b).abs() < 1e-6));
        }
    }

    #[test]
    fn trimming_and_splitting_never_change_what_is_shown_when() {
        for reversed in [false, true] {
            let (before, id) = fixture(reversed);
            let same = |after: &Project, part: EventId, from: f64, to: f64| {
                for time in instants(from, to) {
                    let (expected, actual) = (source_at(&before, id, time), source_at(after, part, time));
                    assert!(
                        (expected - actual).abs() < 1e-6,
                        "at {time}, reversed {reversed}: {actual}, not {expected}"
                    );
                }
            };
            let mut trimmed = before.clone();
            trim_event_start(&mut trimmed, id, secs(13.3)).unwrap();
            same(&trimmed, id, 13.3, 20.0);
            trim_event_end(&mut trimmed, id, secs(16.7)).unwrap();
            same(&trimmed, id, 13.3, 16.7);
            // Both edges back where they were: nothing was lost.
            trim_event_start(&mut trimmed, id, secs(10.0)).unwrap();
            trim_event_end(&mut trimmed, id, secs(20.0)).unwrap();
            same(&trimmed, id, 10.0, 20.0);

            let mut split = before.clone();
            let right = split_event(&mut split, id, secs(16.4)).unwrap();
            same(&split, id, 10.0, 16.4);
            same(&split, right, 16.4, 20.0);
        }
    }

    #[test]
    fn stretching_shows_the_same_over_another_length() {
        for reversed in [false, true] {
            let (before, id) = fixture(reversed);
            let mut longer = before.clone();
            stretch_event_end(&mut longer, id, secs(26.0)).unwrap();
            let mut earlier = before.clone();
            stretch_event_start(&mut earlier, id, secs(5.0)).unwrap();
            for step in 0..20 {
                let part = f64::from(step) / 20.0;
                let expected = source_at(&before, id, 10.0 + 10.0 * part);
                assert!((source_at(&longer, id, 10.0 + 16.0 * part) - expected).abs() < 1e-6);
                assert!((source_at(&earlier, id, 5.0 + 15.0 * part) - expected).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn a_picture_is_in_time_with_its_sound_once_its_velocity_is_gone() {
        for reversed in [false, true] {
            let (mut project, id) = fixture(reversed);
            let audio = project.add_track(TrackKind::Audio, "Audio 1");
            let sound = add(&mut project, audio, 10.0, 10.0);
            let picture = project.event(id).unwrap().clone();
            let event = project.event_mut(sound).unwrap();
            // Moved a little on purpose.
            (event.media, event.source_offset) = (picture.media, picture.source_offset + secs(0.2));
            (event.rate, event.reversed) = (picture.rate, picture.reversed);
            let alone = project.clone();
            crate::ops::group_events(&mut project, &[id, sound]).unwrap();
            // After a freeze, then whole.
            for cut in [15.0, 10.0] {
                let mut project = project.clone();
                let parts = crate::ops::split_at(&mut project, secs(cut), &[id]).unwrap_or(vec![id, sound]);
                clear_velocity(&mut project, &parts).unwrap();
                let [picture, sound] = [0, 1].map(|part| source_at(&project, parts[part], 17.0));
                assert!(
                    (sound - picture - 0.2).abs() < 1e-6,
                    "cut at {cut}, reversed {reversed}: {picture} and {sound}"
                );
            }
            // Reversed since the cut.
            let mut turned = project.clone();
            let parts = crate::ops::split_at(&mut turned, secs(15.0), &[id]).unwrap();
            let gap = |project: &Project, of: &[EventId]| {
                anchor(project.event(of[1]).unwrap()) - anchor(project.event(of[0]).unwrap())
            };
            reverse_events(&mut turned, &parts[..1]).unwrap();
            clear_velocity(&mut turned, &parts).unwrap();
            assert_eq!(gap(&turned, &parts), secs(0.2), "reversed {reversed}, then once more");
            // An envelope that was cut, but on another event.
            let mut pasted = project.clone();
            clear_velocity(&mut pasted, &[id]).unwrap();
            let whole = pasted.clone();
            pasted.event_mut(id).unwrap().velocity = vec![point(-7.0, 1.0), point(-5.0, 0.0), point(0.0, 0.0)];
            clear_velocity(&mut pasted, &[id]).unwrap();
            assert_eq!(pasted, whole);
            // Without a sound, it goes on from what it shows.
            let mut project = alone;
            let part = split_event(&mut project, id, secs(15.0)).unwrap();
            let offset = project.event(part).unwrap().source_offset;
            clear_velocity(&mut project, &[part]).unwrap();
            assert_eq!(project.event(part).unwrap().source_offset, offset);
        }
    }

    #[test]
    fn slipping_stops_at_the_furthest_the_event_goes() {
        let (mut project, id) = fixture(false);
        slip_events(&mut project, &[id], secs(-500.0)).unwrap();
        let furthest = instants(10.0, 20.0).map(|time| source_at(&project, id, time)).fold(0.0, f64::max);
        assert!((99.0..=100.0).contains(&furthest), "{furthest}");
        // Before the start of the media there is only its first frame.
        slip_events(&mut project, &[id], secs(500.0)).unwrap();
        set_velocity_point(&mut project, id, Some(0), point(0.0, -1.0)).unwrap();
        assert_eq!(source_at(&project, id, 10.5), 0.0);
    }

    #[test]
    fn a_point_that_a_cut_left_outside_stays_there_when_its_curve_changes() {
        let (mut project, id) = fixture(false);
        for (time, value) in [(1.0, 0.0), (5.0, 1.0)] {
            let point = EnvelopePoint { curve: FadeCurve::Smooth, ..point(time, value) };
            crate::ops::set_envelope_point(&mut project, id, None, point).unwrap();
        }
        // In the middle of a segment of both envelopes.
        let right = split_event(&mut project, id, secs(13.0)).unwrap();
        let event = project.event(right).unwrap().clone();
        let (speed, level) = (event.velocity[1], event.envelope[0]);
        assert_eq!([speed.time, level.time], [-1.0, -2.0].map(secs));
        let sharp = |point| EnvelopePoint { curve: FadeCurve::Sharp, ..point };
        set_velocity_point(&mut project, right, Some(1), sharp(speed)).unwrap();
        crate::ops::set_envelope_point(&mut project, right, Some(0), sharp(level)).unwrap();
        let changed = project.event(right).unwrap();
        assert_eq!((changed.velocity[1], changed.envelope[0]), (sharp(speed), sharp(level)));
    }

    #[test]
    fn points_stay_in_the_event_and_in_range() {
        let (mut project, id) = fixture(false);
        set_velocity_point(&mut project, id, Some(1), point(99.0, 9.0)).unwrap();
        let last = *project.event(id).unwrap().velocity.last().unwrap();
        assert_eq!((last.time, last.value), (secs(10.0), MAX_VELOCITY));
        offset_velocity(&mut project, id, -10.0).unwrap();
        assert!(project.event(id).unwrap().velocity.iter().all(|point| point.value == MIN_VELOCITY));
        while !project.event(id).unwrap().velocity.is_empty() {
            remove_velocity_point(&mut project, id, 0).unwrap();
        }
        assert!(offset_velocity(&mut project, id, 1.0).is_err());
        assert!(set_velocity_point(&mut project, id, None, point(1.0, 1.0)).is_err());
    }

    #[test]
    fn sounds_and_titles_keep_their_speed() {
        let (mut project, _) = project_with_track();
        let audio = project.add_track(TrackKind::Audio, "A");
        let sound = add(&mut project, audio, 0.0, 5.0);
        assert!(add_velocity(&mut project, &[sound]).is_err());
        let video = project.tracks[0].id;
        let title = crate::ops::insert_generated(
            &mut project,
            video,
            "titre",
            secs(20.0),
            secs(5.0),
            EventContent::default_text(),
        )
        .unwrap();
        assert!(add_velocity(&mut project, &[title]).is_err());
    }
}
