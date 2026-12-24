//! Precomposing: events rendered to a file, which then takes their place.

use std::sync::Arc;

use crate::envelope::Envelope;
use crate::error::{EditError, EditResult};
use crate::event::{Event, EventSpec};
use crate::ids::{EventId, MediaId, TrackId};
use crate::master::{MasterBus, MasterLimiter};
use crate::ops::group_events;
use crate::project::Project;
use crate::time::{FrameRate, Time};
use crate::track::{Track, TrackKind};
use crate::transition::BlendMode;

/// Where the picture or the sound of the file goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    On(TrackId),
    /// On a new track, right above this one.
    Above(TrackId),
}

/// Events to be rendered to a file and replaced with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Precomposition {
    /// What to render: the events alone.
    pub project: Project,
    /// The part of the timeline they take, in whole frames.
    pub range: (Time, Time),
    /// The events as they were, and their tracks.
    replaced: Vec<(TrackId, Event)>,
    /// Where the picture goes, and the part of the range it takes: the picture
    /// and the sounds do not always start and end together.
    picture: Option<(Destination, (Time, Time))>,
    sound: Option<(Destination, (Time, Time))>,
}

/// The part of the timeline that `events` take, in whole frames.
fn whole_frames<'a>(events: impl Iterator<Item = &'a Event>, rate: FrameRate) -> Option<(Time, Time)> {
    let (start, end) = events.map(|event| (event.start, event.end())).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))?;
    let last = end.to_frames(rate);
    let last = if Time::from_frames(last, rate) < end { last + 1 } else { last };
    Some((Time::from_frames(start.to_frames(rate), rate), Time::from_frames(last, rate)))
}

/// Whether a track lets its events through unchanged.
fn is_neutral(track: &Track) -> bool {
    let empty = |envelope: &Envelope| envelope.points().is_empty();
    let as_is = track.level == 1.0 && track.pan == 0.0 && track.blend == BlendMode::Normal && !track.mute;
    as_is && track.envelopes.iter().all(empty) && !track.audio_fx.is_active()
}

/// Have `track` let its events through unchanged.
fn neutralise(track: &mut Track) {
    let fresh = Track::new(track.id, track.kind, "");
    track.envelopes.clear();
    (track.level, track.pan, track.blend, track.mute) = (fresh.level, fresh.pan, fresh.blend, fresh.mute);
    track.audio_fx = fresh.audio_fx;
}

/// Prepare the events of `ids`, and the members of their groups, for being
/// rendered to a file.
///
/// The settings of the tracks must apply once. When the pictures (or the
/// sounds) are all on one track, its settings are left out of the file, which
/// goes on that track. Otherwise those of every track are in the file, and it
/// goes on a track that changes nothing: one of them, or a new one. It is an error
/// if sounds that are not among the events turn down one of these tracks: they
/// would not in the file.
pub fn precompose(project: &Project, ids: &[EventId]) -> EditResult<Precomposition> {
    let ids = project.expand_groups(ids);
    let mut replaced = Vec::with_capacity(ids.len());
    for id in &ids {
        let (track, event) = project.find_event(*id).ok_or(EditError::EventNotFound(*id))?;
        replaced.push((track.id, event.clone()));
    }
    let rate = project.settings.frame_rate;
    let Some(range) = whole_frames(replaced.iter().map(|(_, event)| event), rate) else {
        return Err(EditError::NothingToDo("no event to precompose"));
    };
    // What stays on a track during a part of the timeline.
    let left_on = |track: TrackId, (start, end): (Time, Time)| {
        let events = project.track(track).into_iter().flat_map(|track| &track.events);
        let ids = &ids;
        events.filter(move |event| !ids.contains(&event.id) && event.start < end && start < event.end())
    };

    let mut alone = project.clone();
    alone.master = MasterBus { limiter: MasterLimiter { enabled: true, ceiling_db: 0.0 }, loudness: None };
    for track in &mut alone.tracks {
        let track = Arc::make_mut(track);
        track.events.retain(|event| ids.contains(&event.id));
        track.solo = false;
    }
    let sounds = || alone.tracks.iter().filter(|track| track.kind == TrackKind::Audio && !track.events.is_empty());
    // Whether something that is left out turns a track down.
    let ducked = |track: &Arc<Track>| {
        let source = track.audio_fx.ducking.source.filter(|_| track.audio_fx.ducking.enabled);
        let source = source.and_then(|source| project.track(source)).filter(|source| !source.mute);
        let heard = |source: &Track, event: &Event| left_on(source.id, (event.start, event.end())).any(|e| !e.muted);
        source.is_some_and(|source| track.events.iter().any(|event| heard(source, event)))
    };
    if sounds().count() > 1 && sounds().any(ducked) {
        return Err(EditError::DuckedFromOutside);
    }
    let mut destination = |kind: TrackKind| {
        let used = |track: &&mut Arc<Track>| track.kind == kind && !track.events.is_empty();
        let mut used: Vec<&mut Arc<Track>> = alone.tracks.iter_mut().filter(used).collect();
        let taken = whole_frames(used.iter().flat_map(|track| &track.events), rate)?;
        let on = match used.as_mut_slice() {
            [only] => {
                neutralise(Arc::make_mut(only));
                Destination::On(only.id)
            }
            several => {
                // What stays on the track would hide the file, or fade it. What
                // touched its events is over it by less than a frame.
                let frame = rate.frame_duration();
                let is_free = |track: &Track| left_on(track.id, (taken.0 + frame, taken.1 - frame)).next().is_none();
                let neutral = several.iter().find(|track| is_neutral(track) && is_free(track));
                neutral.map_or(Destination::Above(several[0].id), |track| Destination::On(track.id))
            }
        };
        Some((on, taken))
    };
    let (picture, sound) = (destination(TrackKind::Video), destination(TrackKind::Audio));

    Ok(Precomposition { project: alone, range, replaced, picture, sound })
}

impl Precomposition {
    /// Put the rendered file, now `media`, in place of the events. `stream`
    /// is its audio stream. Returns the new events, grouped.
    ///
    /// It is an error if the events changed since: the file does not show them
    /// as they are.
    pub fn replace(
        &self,
        project: &mut Project,
        name: &str,
        media: MediaId,
        stream: Option<usize>,
    ) -> EditResult<Vec<EventId>> {
        for (track, event) in &self.replaced {
            if project.track(*track).and_then(|track| track.event(event.id)) != Some(event) {
                return Err(EditError::EventNotFound(event.id));
            }
        }
        for (_, event) in &self.replaced {
            project.track_of_event_mut(event.id)?.remove_event(event.id);
        }
        let mut created = Vec::new();
        for (destination, kind) in [(self.picture, TrackKind::Video), (self.sound, TrackKind::Audio)] {
            let Some((destination, (start, end))) = destination else { continue };
            let track = match destination {
                Destination::On(track) => track,
                Destination::Above(track) => {
                    let index = project.track_index(track).ok_or(EditError::TrackNotFound(track))?;
                    let id = TrackId(project.alloc_id());
                    project.tracks.insert(index, Arc::new(Track::new(id, kind, name)));
                    id
                }
            };
            let spec = EventSpec {
                name: name.to_owned(),
                media: Some(media),
                start,
                length: end - start,
                source_offset: start - self.range.0,
            };
            let id = project.add_event(track, spec)?;
            let event = project.event_mut(id)?;
            if kind == TrackKind::Audio {
                event.audio_stream = stream;
            }
            // How it goes from and to its neighbours is not in the file.
            let on_track = || self.replaced.iter().filter(|(on, _)| *on == track).map(|(_, event)| event);
            // The range was rounded to whole frames.
            let frame = Time::from_frames(1, project.settings.frame_rate);
            let near = |a: Time, b: Time| (a - b).ticks().abs() < frame.ticks();
            let event = project.event_mut(id)?;
            if let Some(first) = on_track().find(|event| near(event.start, start)) {
                (event.transition, event.fade_in.curve) = (first.transition, first.fade_in.curve);
            }
            if let Some(last) = on_track().find(|event| near(event.end(), end)) {
                event.fade_out.curve = last.fade_out.curve;
            }
            created.push(id);
        }
        if created.len() > 1 {
            group_events(project, &created)?;
        }
        Ok(created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;

    /// Two video tracks and an audio one; a grouped clip from 2 to 6 s, a
    /// title above it from 5 to 8 s, and a clip that is not to be touched.
    fn fixture() -> (Project, [TrackId; 3], [EventId; 4]) {
        let (mut project, titles) = project_with_track();
        project.settings.frame_rate = FrameRate::FPS_25;
        let clips = project.add_track(TrackKind::Video, "Clips");
        let sounds = project.add_track(TrackKind::Audio, "Audio 1");
        let title = add(&mut project, titles, 5.0, 3.01);
        let clip = add(&mut project, clips, 2.0, 4.0);
        let sound = add(&mut project, sounds, 2.0, 4.0);
        let other = add(&mut project, clips, 10.0, 4.0);
        group_events(&mut project, &[clip, sound]).unwrap();
        (project, [titles, clips, sounds], [title, clip, sound, other])
    }

    #[test]
    fn a_file_takes_the_place_of_the_events() {
        let (mut project, [titles, clips, sounds], [title, clip, _, other]) = fixture();
        project.track_mut(sounds).unwrap().level = 0.5;
        project.track_mut(titles).unwrap().solo = true;
        let plan = precompose(&project, &[title, clip]).unwrap();
        // The end is brought to a whole frame.
        assert_eq!(plan.range, (secs(2.0), secs(8.04)));
        assert_eq!(plan.project.all_events().count(), 3);
        assert!(plan.project.tracks.iter().all(|track| !track.solo));
        // A single audio track: its level stays on the timeline.
        assert_eq!(plan.project.track(sounds).unwrap().level, 1.0);

        let media = project.add_media("precomp.mp4", secs(6.04), None, []);
        let created = plan.replace(&mut project, "Intro", media, Some(1)).unwrap();
        assert_eq!(created.len(), 2);
        let track_of = |id| project.find_event(id).unwrap().0.id;
        assert_eq!([track_of(created[0]), track_of(created[1])], [titles, sounds]);
        // The sound ends with the last of the sounds.
        assert_eq!([span(&project, created[0]), span(&project, created[1])], [(2.0, 8.04), (2.0, 6.0)]);
        assert_eq!(project.event(created[1]).unwrap().audio_stream, Some(1));
        assert_eq!(project.expand_groups(&created[..1]).len(), 2);
        assert_eq!(project.track(sounds).unwrap().level, 0.5);
        assert_eq!(project.track(clips).unwrap().events[0].id, other);
    }

    #[test]
    fn track_settings_apply_once() {
        let (mut project, [titles, clips, _], [title, clip, ..]) = fixture();
        // On its own, the track keeps its settings and the file has none.
        project.track_mut(titles).unwrap().blend = BlendMode::Multiply;
        let plan = precompose(&project, &[title]).unwrap();
        assert_eq!(plan.project.track(titles).unwrap().blend, BlendMode::Normal);
        assert_eq!((plan.picture.unwrap().0, plan.sound), (Destination::On(titles), None));

        // Among several, they are in the file, which goes on the neutral one.
        let plan = precompose(&project, &[title, clip]).unwrap();
        assert_eq!(plan.project.track(titles).unwrap().blend, BlendMode::Multiply);
        assert_eq!(plan.picture.unwrap().0, Destination::On(clips));

        // Without a neutral one, a track is made for it.
        project.track_mut(clips).unwrap().level = 0.3;
        let plan = precompose(&project, &[title, clip]).unwrap();
        let media = project.add_media("precomp.mp4", secs(6.0), None, []);
        let created = plan.replace(&mut project, "Intro", media, None).unwrap();
        assert_eq!((project.tracks[0].name.as_str(), project.tracks[0].events[0].id), ("Intro", created[0]));
        assert_eq!((project.tracks.len(), project.tracks[0].level), (4, 1.0));
    }

    #[test]
    fn each_part_of_the_file_is_as_long_as_what_it_replaces() {
        let (mut project, video) = project_with_track();
        project.settings.frame_rate = FrameRate::FPS_25;
        let audio = project.add_track(TrackKind::Audio, "Audio 1");
        // The sound starts a second before its picture and ends one after it.
        let clip = [add(&mut project, video, 10.0, 10.0), add(&mut project, audio, 9.0, 12.0)];
        group_events(&mut project, &clip).unwrap();
        add(&mut project, video, 20.0, 10.0);
        add(&mut project, audio, 21.0, 9.0);
        let plan = precompose(&project, &clip[..1]).unwrap();
        let media = project.add_media("precomp.mp4", secs(12.0), None, []);
        let created = plan.replace(&mut project, "Intro", media, None).unwrap();
        assert_eq!([0, 1].map(|index| span(&project, created[index])), [(10.0, 20.0), (9.0, 21.0)]);
        let shown = [0, 1].map(|index| project.event(created[index]).unwrap().source_time_at(secs(15.0)));
        assert_eq!(shown, [secs(6.0); 2]);
        assert!(project.tracks.iter().all(|track| track.overlaps().is_empty()));
    }

    #[test]
    fn a_file_never_goes_where_something_else_is_shown() {
        let (project, [titles, clips, _], [title, clip, ..]) = fixture();
        for (start, on) in [(7.0, None), (8.01, Some(titles)), (9.0, Some(titles))] {
            let mut project = project.clone();
            project.track_mut(clips).unwrap().level = 0.5;
            // Another title, over the end of the file, right after it, or later.
            add(&mut project, titles, start, 3.0);
            let plan = precompose(&project, &[title, clip]).unwrap();
            assert_eq!(plan.picture.unwrap().0, on.map_or(Destination::Above(titles), Destination::On));
        }
    }

    #[test]
    fn sounds_turned_down_by_one_that_is_left_out_are_not_precomposed() {
        let (mut project, _) = project_with_track();
        let tracks = ["Voix", "Musique", "Ambiance"].map(|name| project.add_track(TrackKind::Audio, name));
        let [voice, music, other] = tracks.map(|track| add(&mut project, track, 0.0, 10.0));
        let ducking = &mut project.track_mut(tracks[1]).unwrap().audio_fx.ducking;
        (ducking.enabled, ducking.source) = (true, Some(tracks[0]));
        assert_eq!(precompose(&project, &[music, other]), Err(EditError::DuckedFromOutside));
        // With the voice, or on its own track, it still goes down.
        assert!(precompose(&project, &[voice, music, other]).is_ok());
        assert!(precompose(&project, &[music]).is_ok());
        let mut silent = project.clone();
        silent.event_mut(voice).unwrap().muted = true;
        assert!(precompose(&silent, &[music, other]).is_ok());
        // Once the music is over, the voice changes nothing.
        project.event_mut(voice).unwrap().start = secs(10.0);
        project.event_mut(other).unwrap().length = secs(20.0);
        assert!(precompose(&project, &[music, other]).is_ok());
    }

    #[test]
    fn events_changed_meanwhile_are_left_alone() {
        let (mut project, _, [title, clip, ..]) = fixture();
        let plan = precompose(&project, &[title, clip]).unwrap();
        let media = project.add_media("precomp.mp4", secs(6.0), None, []);
        project.event_mut(title).unwrap().gain = 0.5;
        let before = project.clone();
        assert_eq!(plan.replace(&mut project, "Intro", media, None), Err(EditError::EventNotFound(title)));
        assert_eq!(project, before);
        assert!(precompose(&project, &[]).is_err());
    }
}
