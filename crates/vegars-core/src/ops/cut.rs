//! Cutting stretches of time out of the timeline, such as the silences of a
//! recording.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::ids::{EventId, TrackId};
use crate::ops::edit::resize_end;
use crate::ops::ripple::{merge_spans, remove_time_from_marks, with_whole_clips};
use crate::ops::split::split_at;
use crate::project::{Project, RippleScope};
use crate::time::Time;

/// Cut `ranges` out of the events of `track` and of those grouped with them,
/// then close the gaps.
///
/// With [`RippleScope::AffectedTracks`], the gaps are closed on the tracks of
/// these events, all in the same way so that they stay in time with each
/// other; with [`RippleScope::AllTracks`], everywhere, markers and regions
/// included. What started inside a gap then starts where the gap was.
pub fn cut_ranges(
    project: &mut Project,
    track: TrackId,
    ranges: &[(Time, Time)],
    scope: RippleScope,
) -> EditResult<()> {
    let source = project.track(track).ok_or(EditError::TrackNotFound(track))?;
    let ranges = merge_spans(ranges.iter().copied().filter(|(start, end)| start < end).collect());
    // What each of them cuts, told before anything is: a cut in a crossfade can
    // take away the start of a sound, whose picture is still to be cut.
    let cuts: Vec<(Time, Time, Vec<EventId>)> = ranges
        .into_iter()
        .map(|(from, to)| {
            let events = source.events.iter().filter(|event| event.start < to && event.end() > from);
            (from, to, project.whole_groups(&events.map(|event| event.id).collect::<Vec<_>>()))
        })
        .collect();
    let touched: HashSet<EventId> = cuts.iter().flat_map(|(_, _, ids)| ids).copied().collect();
    if touched.is_empty() {
        return Err(EditError::NothingToDo("no event to cut"));
    }
    let moved: HashSet<TrackId> = match scope {
        RippleScope::AllTracks => project.tracks.iter().map(|track| track.id).collect(),
        RippleScope::AffectedTracks => {
            let holds =
                |track: &&Arc<crate::track::Track>| track.events.iter().any(|event| touched.contains(&event.id));
            project.tracks.iter().filter(holds).map(|track| track.id).collect()
        }
    };
    // How long each part of a clip fades in over what it follows. What is laid
    // over a longer event does not follow it.
    let mut fades: HashMap<EventId, Time> = HashMap::new();
    for events in project.tracks.iter().filter(|track| moved.contains(&track.id)).map(|track| &track.events) {
        let mut reach = Time::ZERO;
        for event in events {
            if event.group.is_some() && event.start <= reach && reach <= event.end() {
                fades.insert(event.id, reach - event.start);
            }
            reach = reach.max(event.end());
        }
    }
    with_whole_clips(project, &[], |project| {
        // From the last one to the first: what is left to cut does not move.
        for (from, to, ids) in cuts.into_iter().rev() {
            remove_events_between(project, ids, from, to)?;
            close_gap(project, &moved, from, to, scope == RippleScope::AllTracks);
        }
        Ok(())
    })?;
    // The picture over what was cut may be that of the next clip. It came along
    // with its own sound, over the end of the picture before, which gives way.
    let mut ends = Vec::new();
    for events in project.tracks.iter().filter(|track| moved.contains(&track.id)).map(|track| &track.events) {
        for (event, next) in events.iter().zip(events.iter().skip(1)) {
            let end = fades.get(&next.id).map(|fade| next.start + *fade);
            ends.extend(end.filter(|end| event.start < *end && *end < event.end()).map(|end| (event.id, end)));
        }
    }
    ends.into_iter().try_for_each(|(id, end)| resize_end(project, id, end, false))
}

/// Remove what every track shows between two instants. With `close`, all that
/// follows is brought back, markers and regions included: the time itself is
/// removed. Otherwise a hole is left.
pub fn remove_range(project: &mut Project, from: Time, to: Time, close: bool) -> EditResult<()> {
    let overlaps = |project: &Project| project.all_events().any(|event| event.start < to && event.end() > from);
    let follows = |project: &Project| project.all_events().any(|event| event.start >= to);
    if from >= to || !overlaps(project) && !(close && follows(project)) {
        return Err(EditError::NothingToDo("nothing in this range"));
    }
    for at in [to, from] {
        if project.all_events().any(|event| event.start < at && at < event.end()) {
            split_at(project, at, &[])?;
        }
    }
    for track in &mut project.tracks {
        let inside = |event: &crate::event::Event| from <= event.start && event.end() <= to;
        if track.events.iter().any(inside) {
            Arc::make_mut(track).events.retain(|event| !inside(event));
        }
    }
    if close {
        let tracks = project.tracks.iter().map(|track| track.id).collect();
        close_gap(project, &tracks, from, to, true);
    }
    Ok(())
}

/// Remove what the events of `ids` show between two instants.
fn remove_events_between(project: &mut Project, mut ids: Vec<EventId>, from: Time, to: Time) -> EditResult<()> {
    ids.retain(|id| project.event(*id).is_some_and(|event| event.start < to && event.end() > from));
    for at in [to, from] {
        let cut = |id: &EventId| project.event(*id).is_some_and(|event| event.start < at && at < event.end());
        let cut: Vec<EventId> = ids.iter().copied().filter(cut).collect();
        if !cut.is_empty() {
            ids.extend(split_at(project, at, &cut)?);
        }
    }
    for id in ids {
        if project.event(id).is_some_and(|event| event.start >= from && event.end() <= to) {
            project.track_of_event_mut(id)?.remove_event(id);
        }
    }
    Ok(())
}

/// Bring back what comes after a gap.
fn close_gap(project: &mut Project, tracks: &HashSet<TrackId>, from: Time, to: Time, marks: bool) {
    let moved = |time: Time| if time >= to { time - (to - from) } else { time.min(from) };
    for track in project.tracks.iter_mut().filter(|track| tracks.contains(&track.id)) {
        let track = Arc::make_mut(track);
        track.events.iter_mut().for_each(|event| event.start = moved(event.start));
        track.sort_events();
        track.envelopes.iter_mut().for_each(|envelope| envelope.remove_range(from, to));
    }
    if marks {
        remove_time_from_marks(project, from, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{EnvelopeKind, EnvelopePoint};
    use crate::ops::{add_marker, add_region, group_events};
    use crate::project::testutil::*;
    use crate::track::TrackKind;

    /// A picture and its two sounds, 5 s into their file, from 0 to 20 s; a
    /// title at 9 s on a track of its own.
    fn fixture() -> (Project, [TrackId; 4]) {
        let (mut project, video) = project_with_track();
        let [voice, game] = ["Micro", "Jeu"].map(|name| project.add_track(TrackKind::Audio, name));
        let titles = project.add_track(TrackKind::Video, "Titres");
        let ids = [video, voice, game].map(|track| add(&mut project, track, 0.0, 20.0));
        for id in ids {
            project.event_mut(id).unwrap().source_offset = secs(5.0);
        }
        group_events(&mut project, &ids).unwrap();
        add(&mut project, titles, 9.0, 3.0);
        (project, [video, voice, game, titles])
    }

    /// Start, end and source offset of the events of a track.
    fn parts(project: &Project, track: TrackId) -> Vec<(f64, f64, f64)> {
        let seconds = |time: Time| (time.as_secs_f64() * 1000.0).round() / 1000.0;
        let events = &project.track(track).unwrap().events;
        events.iter().map(|e| (seconds(e.start), seconds(e.end()), seconds(e.source_offset))).collect()
    }

    #[test]
    fn the_whole_group_is_cut_and_the_gaps_are_closed() {
        let (mut project, [video, voice, game, titles]) = fixture();
        // At the start, twice in the middle (in disorder), and at the end.
        let ranges = [(0.0, 1.0), (8.0, 10.0), (4.0, 5.0), (19.0, 20.0)].map(|(a, b)| (secs(a), secs(b)));
        cut_ranges(&mut project, voice, &ranges, RippleScope::AffectedTracks).unwrap();
        let expected = [(0.0, 3.0, 6.0), (3.0, 6.0, 10.0), (6.0, 15.0, 15.0)];
        for track in [video, voice, game] {
            assert_eq!(parts(&project, track), expected);
        }
        // Each part is a group of its own.
        for index in 0..3 {
            let of_part = |track| project.track(track).unwrap().events[index].id;
            assert_eq!(project.expand_groups(&[of_part(voice)]).len(), 3);
            assert!(project.expand_groups(&[of_part(voice)]).contains(&of_part(video)));
        }
        // The title is not part of it.
        assert_eq!(parts(&project, titles), [(9.0, 12.0, 0.0)]);
    }

    #[test]
    fn everything_follows_when_asked_to() {
        let (mut project, [_, voice, _, titles]) = fixture();
        for time in [2.0, 8.5, 15.0] {
            add_marker(&mut project, secs(time), String::new()).unwrap();
        }
        add_region(&mut project, secs(8.2), secs(9.0), "vide").unwrap();
        add_region(&mut project, secs(7.0), secs(12.0), "scène").unwrap();
        let track = Arc::make_mut(&mut project.tracks[0]);
        for (time, value) in [(0.0, 1.0), (10.0, 0.0)] {
            let point = EnvelopePoint { time: secs(time), value, curve: Default::default() };
            track.envelope_mut(EnvelopeKind::Opacity).set_point(point);
        }

        cut_ranges(&mut project, voice, &[(secs(8.0), secs(10.0))], RippleScope::AllTracks).unwrap();

        // The title started in the gap: it starts where it was.
        assert_eq!(parts(&project, titles), [(8.0, 11.0, 0.0)]);
        let marks: Vec<f64> = project.markers.iter().map(|marker| marker.time.as_secs_f64()).collect();
        assert_eq!(marks, [2.0, 8.0, 13.0]);
        let regions: Vec<_> = project.regions.iter().map(|region| (region.start, region.end)).collect();
        assert_eq!(regions, [(secs(7.0), secs(10.0))]);
        let level = |time| project.tracks[0].level_at(secs(time));
        assert!((level(4.0) - 0.6).abs() < 1e-5 && (level(7.99) - 0.201).abs() < 1e-3, "{}", level(7.99));
        assert_eq!(level(8.01), 0.0);
    }

    #[test]
    fn cutting_nothing_is_an_error() {
        let (mut project, [_, voice, ..]) = fixture();
        let before = project.clone();
        for ranges in [vec![], vec![(secs(30.0), secs(40.0))], vec![(secs(5.0), secs(5.0))]] {
            let result = cut_ranges(&mut project, voice, &ranges, RippleScope::AllTracks);
            assert!(matches!(result, Err(EditError::NothingToDo(_))));
        }
        assert_eq!(project, before);
    }

    #[test]
    fn long_recordings_are_cut_quickly() {
        let (mut project, [video, voice, game, _]) = fixture();
        for track in [video, voice, game] {
            Arc::make_mut(project.tracks.iter_mut().find(|t| t.id == track).unwrap()).events[0].length = secs(7200.0);
        }
        let ranges: Vec<_> =
            (0..1500).map(|i| (secs(f64::from(i) * 4.0 + 2.0), secs(f64::from(i) * 4.0 + 3.0))).collect();
        let start = std::time::Instant::now();
        cut_ranges(&mut project, voice, &ranges, RippleScope::AffectedTracks).unwrap();
        println!("1500 cuts in {:?}", start.elapsed());
        assert_eq!(project.track(voice).unwrap().events.len(), 1501);
        assert_eq!(project.track(video).unwrap().end(), secs(5700.0));
    }

    #[test]
    fn a_range_that_ends_inside_crossfades_leaves_clean_cuts() {
        let (mut project, track) = project_with_track();
        // Crossfades from 8 to 10 s, and from 18 to 20 s.
        for start in [0.0, 8.0, 18.0] {
            add(&mut project, track, start, if start == 8.0 { 12.0 } else { 10.0 });
        }
        remove_range(&mut project, secs(9.0), secs(19.0), false).unwrap();
        assert_eq!(parts(&project, track), [(0.0, 9.0, 0.0), (19.0, 28.0, 1.0)]);
    }

    /// Clips of one recording, each a picture and its sound, grouped.
    fn recorded(clips: [[(f64, f64); 2]; 2]) -> (Project, [TrackId; 2]) {
        let (mut project, video) = project_with_track();
        let voice = project.add_track(TrackKind::Audio, "Voix");
        let media = project.add_media("prise.mkv", secs(60.0), None, None);
        for [picture, sound] in clips {
            let ids = [(video, picture), (voice, sound)].map(|(track, (start, end))| {
                let id = add(&mut project, track, start, end - start);
                let event = project.event_mut(id).unwrap();
                (event.media, event.source_offset) = (Some(media), secs(start));
                id
            });
            group_events(&mut project, &ids).unwrap();
        }
        (project, [video, voice])
    }

    #[test]
    fn a_silence_that_ends_in_a_dissolve_leaves_the_sound_in_time() {
        // The sound of the second clip starts before its picture, or after it.
        for start in [8.2, 9.2] {
            for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
                let (mut project, tracks) = recorded([[(0.0, 10.0); 2], [(9.0, 20.0), (start, 20.0)]]);
                cut_ranges(&mut project, tracks[1], &[(secs(8.5), secs(9.5))], scope).unwrap();
                for track in tracks {
                    assert_eq!(parts(&project, track), [(0.0, 8.5, 0.0), (8.5, 19.0, 9.5)], "{start}, {scope:?}");
                }
            }
        }
    }

    #[test]
    fn two_silences_in_one_dissolve_of_the_sounds_cut_the_picture_twice() {
        // The pictures are cut straight at 10 s, the sounds dissolve from 6 to 14 s.
        let (mut project, tracks) = recorded([[(0.0, 10.0), (0.0, 14.0)], [(10.0, 20.0), (6.0, 20.0)]]);
        let ranges = [(9.0, 11.0), (12.0, 13.0)].map(|(from, to)| (secs(from), secs(to)));
        cut_ranges(&mut project, tracks[1], &ranges, RippleScope::AffectedTracks).unwrap();
        for track in tracks {
            assert_eq!(parts(&project, track), [(0.0, 9.0, 0.0), (9.0, 10.0, 11.0), (10.0, 17.0, 13.0)]);
        }
    }

    #[test]
    fn a_silence_next_to_a_cut_leaves_the_pictures_joined_as_they_were() {
        // The sound of the first clip goes on under the next one, or that of the
        // next one starts early; the pictures are cut straight, or dissolve.
        for (cut, silence) in [(12.0, 10.5), (8.0, 8.5)] {
            for dissolve in [0.0, 0.4] {
                let clips = [[(0.0, 10.0), (0.0, cut)], [(10.0 - dissolve, 20.0), (cut, 20.0)]];
                let (mut project, [video, voice]) = recorded(clips);
                // Another silence before it cuts the first picture in two.
                let ranges = [(4.0, 5.0), (silence, silence + 1.0)].map(|(from, to)| (secs(from), secs(to)));
                cut_ranges(&mut project, voice, &ranges, RippleScope::AffectedTracks).unwrap();
                let next = 8.0 - dissolve;
                let pictures: Vec<_> = parts(&project, video).iter().map(|(start, end, _)| (*start, *end)).collect();
                assert_eq!(pictures, [(0.0, 4.0), (4.0, 8.0), (next, 18.0)], "sound until {cut}");
                let shown = |track| project.track(track).unwrap().events.last().unwrap().source_time_at(secs(15.0));
                assert_eq!([video, voice].map(shown), [secs(17.0); 2]);
            }
        }
    }

    #[test]
    fn what_is_laid_over_a_clip_takes_nothing_from_it() {
        let (mut project, video) = project_with_track();
        let [voice, music] = ["Voix", "Musique"].map(|name| project.add_track(TrackKind::Audio, name));
        // Two clips that dissolve into each other, two photos over the first one,
        // and effects a little after the end of the music.
        for (start, end) in [(0.0, 40.0), (38.0, 50.0)] {
            let ids = [video, voice].map(|track| add(&mut project, track, start, end - start));
            group_events(&mut project, &ids).unwrap();
        }
        for start in [5.0, 20.0] {
            add(&mut project, video, start, 3.0);
        }
        add(&mut project, music, 0.0, 32.0);
        let effects = [33.0, 45.0].map(|start| add(&mut project, music, start, 4.0));
        group_events(&mut project, &effects).unwrap();

        let ranges = [(10.0, 11.0), (30.0, 32.0)].map(|(from, to)| (secs(from), secs(to)));
        cut_ranges(&mut project, voice, &ranges, RippleScope::AllTracks).unwrap();

        let spans = |track| parts(&project, track).iter().map(|(start, end, _)| (*start, *end)).collect::<Vec<_>>();
        assert_eq!(spans(voice), [(0.0, 10.0), (10.0, 29.0), (29.0, 37.0), (35.0, 47.0)]);
        assert_eq!(spans(video), [(0.0, 10.0), (5.0, 8.0), (10.0, 29.0), (19.0, 22.0), (29.0, 37.0), (35.0, 47.0)]);
        assert_eq!(spans(music), [(0.0, 32.0), (30.0, 34.0), (42.0, 46.0)]);
    }

    #[test]
    fn a_range_is_removed_from_every_track() {
        let (project, [video, voice, _, titles]) = fixture();
        let mut hole = project.clone();
        remove_range(&mut hole, secs(8.0), secs(10.0), false).unwrap();
        assert_eq!(parts(&hole, video), [(0.0, 8.0, 5.0), (10.0, 20.0, 15.0)]);
        assert_eq!(parts(&hole, titles), [(10.0, 12.0, 1.0)]);
        assert!(remove_range(&mut hole, secs(8.0), secs(10.0), false).is_err(), "nothing is left there");

        // The hole itself, or everything at once: the same result.
        add_marker(&mut hole, secs(15.0), "").unwrap();
        remove_range(&mut hole, secs(8.0), secs(10.0), true).unwrap();
        let mut closed = project.clone();
        remove_range(&mut closed, secs(8.0), secs(10.0), true).unwrap();
        for project in [&hole, &closed] {
            assert_eq!(parts(project, video), [(0.0, 8.0, 5.0), (8.0, 18.0, 15.0)]);
            assert_eq!(parts(project, video), parts(project, voice));
            assert_eq!(parts(project, titles), [(8.0, 10.0, 1.0)]);
        }
        assert_eq!(hole.markers[0].time, secs(13.0));
        // Both sides are still a picture and its sounds.
        let last = closed.track(video).unwrap().events[1].id;
        assert_eq!(closed.expand_groups(&[last]).len(), 3);
        assert!(remove_range(&mut closed, secs(30.0), secs(40.0), true).is_err());
    }
}
