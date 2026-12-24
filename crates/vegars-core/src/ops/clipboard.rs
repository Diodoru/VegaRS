//! Copying events and pasting them, whole or only some of their attributes.
//!
//! A [`Clipboard`] owns full copies of the events and of the media they use:
//! it stays valid whatever happens to the project it was taken from, and can
//! be pasted in another one.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::event::{Event, EventContent};
use crate::ids::{EventId, GroupId, MediaId, TrackId};
use crate::lut::Lut;
use crate::media::MediaSource;
use crate::ops::edit::{clips_of, play_as_one};
use crate::ops::ripple;
use crate::project::Project;
use crate::time::Time;
use crate::track::TrackKind;

/// The copied events of one track.
#[derive(Clone, Debug, PartialEq)]
struct CopiedTrack {
    id: TrackId,
    kind: TrackKind,
    name: String,
    /// Position among the tracks of the same kind, from the top.
    rank: usize,
    events: Vec<Event>,
}

/// Events copied from a project, with the layout they had on its tracks.
#[derive(Clone, Debug, PartialEq)]
pub struct Clipboard {
    /// Top to bottom; tracks without any copied event are left out.
    tracks: Vec<CopiedTrack>,
    /// The media the events use.
    media: Vec<Arc<MediaSource>>,
    /// The LUTs of the project they come from.
    luts: Vec<Lut>,
    start: Time,
    end: Time,
    /// The event whose attributes [`paste_attributes`] copies, for each kind
    /// of track: the first one the user selected.
    video_model: Option<Event>,
    audio_model: Option<Event>,
    /// Another project than the one they come from is open now.
    elsewhere: bool,
}

impl Clipboard {
    /// Another project takes the place of the one the events come from.
    pub fn leave_project(&mut self) {
        self.elsewhere = true;
    }

    /// Copy events, together with the members of their groups.
    pub fn copy(project: &Project, ids: &[EventId]) -> EditResult<Self> {
        let ids = project.expand_groups(ids);
        if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
            return Err(EditError::EventNotFound(*missing));
        }
        let wanted: HashSet<EventId> = ids.iter().copied().collect();
        let copied = |event: &&Event| wanted.contains(&event.id);
        let mut ranks = HashMap::new();
        let mut tracks = Vec::new();
        for track in &project.tracks {
            let next_rank = ranks.entry(track.kind).or_insert(0);
            let rank = *next_rank;
            *next_rank += 1;
            let events: Vec<Event> = track.events.iter().filter(copied).cloned().collect();
            if !events.is_empty() {
                tracks.push(CopiedTrack { id: track.id, kind: track.kind, name: track.name.clone(), rank, events });
            }
        }
        let events = || tracks.iter().flat_map(|track| &track.events);
        let Some(start) = events().map(|event| event.start).min() else {
            return Err(EditError::NothingToDo("no event to copy"));
        };
        let end = events().map(Event::end).max().unwrap_or(start);
        let used: HashSet<MediaId> = events().filter_map(|event| event.media).collect();
        let media = project.media.iter().filter(|media| used.contains(&media.id)).cloned().collect();
        let model = |kind| {
            ids.iter()
                .filter_map(|id| project.find_event(*id))
                .find(|(track, _)| track.kind == kind)
                .map(|(_, e)| e.clone())
        };
        let (video_model, audio_model) = (model(TrackKind::Video), model(TrackKind::Audio));
        Ok(Self { tracks, media, luts: project.luts.clone(), start, end, video_model, audio_model, elsewhere: false })
    }

    /// Number of copied events.
    pub fn len(&self) -> usize {
        self.tracks.iter().map(|track| track.events.len()).sum()
    }

    /// Never true: copying nothing is an error.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Time from the start of the first copied event to the end of the last one.
    pub fn duration(&self) -> Time {
        self.end - self.start
    }

    /// Where the copied events ended on their timeline.
    pub fn end(&self) -> Time {
        self.end
    }

    /// Names of the copied events, without duplicates.
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for event in self.tracks.iter().flat_map(|track| &track.events) {
            if !names.contains(&event.name.as_str()) {
                names.push(&event.name);
            }
        }
        names
    }

    /// The event attributes are copied from, for tracks of `kind`.
    pub fn model(&self, kind: TrackKind) -> Option<&Event> {
        match kind {
            TrackKind::Video => self.video_model.as_ref(),
            TrackKind::Audio => self.audio_model.as_ref(),
        }
    }
}

/// Paste events with the first one starting at `at`. Everything they hold is
/// kept; they get fresh ids, and those that were grouped form new groups.
///
/// They go back to the tracks they were copied from. With `onto`, the first
/// copied track of the same kind goes there instead and the others of that
/// kind keep their distance to it. Missing tracks are created. With
/// auto-ripple on, downstream events are pushed right to make room.
///
/// Returns the pasted events, top track first.
pub fn paste_events(
    project: &mut Project,
    clipboard: &Clipboard,
    at: Time,
    onto: Option<TrackId>,
) -> EditResult<Vec<EventId>> {
    let at = at.max(Time::ZERO);
    let targets = target_tracks(project, clipboard, onto);
    let media: HashMap<MediaId, MediaId> =
        clipboard.media.iter().map(|media| (media.id, adopt_media(project, media, clipboard.elsewhere))).collect();

    let mut groups: HashMap<GroupId, GroupId> = HashMap::new();
    let mut pasted = Vec::with_capacity(clipboard.len());
    for (copied, target) in clipboard.tracks.iter().zip(&targets) {
        for original in &copied.events {
            let mut event = original.clone();
            event.id = EventId(project.alloc_id());
            event.start = at + (original.start - clipboard.start);
            event.media = original.media.map(|id| media.get(&id).copied().unwrap_or(id));
            adopt_luts(project, clipboard, &mut event);
            event.group =
                original.group.map(|group| *groups.entry(group).or_insert_with(|| GroupId(project.alloc_id())));
            pasted.push(event.id);
            project.track_mut(*target)?.insert_event(event);
        }
    }

    // Once everything is in place: rippling after each event would push the
    // ones pasted before it.
    if let Some(ripple) = ripple::targets(project, &targets).filter(|_| ripple::holds_footage(project, &pasted)) {
        ripple::with_whole_clips(project, &pasted, |project| {
            ripple::shift_after(project, &ripple, at, clipboard.duration(), &pasted.iter().copied().collect());
        });
    }
    Ok(pasted)
}

/// The track each copied track is pasted on, all different.
fn target_tracks(project: &mut Project, clipboard: &Clipboard, onto: Option<TrackId>) -> Vec<TrackId> {
    let of_kind = |project: &Project, kind: TrackKind| -> Vec<TrackId> {
        project.tracks.iter().filter(|track| track.kind == kind).map(|track| track.id).collect()
    };
    let onto = onto.and_then(|id| project.track(id)).map(|track| (track.kind, track.id));
    let still_there = |copied: &CopiedTrack| project.track(copied.id).is_some_and(|track| track.kind == copied.kind);
    if onto.is_none() && clipboard.tracks.iter().all(still_there) {
        return clipboard.tracks.iter().map(|copied| copied.id).collect();
    }

    let mut targets = Vec::with_capacity(clipboard.tracks.len());
    for copied in &clipboard.tracks {
        let first = clipboard.tracks.iter().find(|track| track.kind == copied.kind).unwrap_or(copied);
        let candidates = of_kind(project, copied.kind);
        let anchor = match onto {
            Some((kind, id)) if kind == copied.kind => id,
            _ => first.id,
        };
        let anchor = candidates.iter().position(|id| *id == anchor).unwrap_or(first.rank);
        // Ranks grow from one copied track to the next, and a track created
        // here is the last of its kind: no target is ever used twice.
        targets.push(match candidates.get(anchor + copied.rank - first.rank) {
            Some(id) => *id,
            None => project.add_track(copied.kind, copied.name.clone()),
        });
    }
    targets
}

/// The entry of the project media for a copied media, added if it has none
/// (the events come from another project).
///
/// `elsewhere` tells that they do come from another project.
fn adopt_media(project: &mut Project, copied: &Arc<MediaSource>, elsewhere: bool) -> MediaId {
    // The path may have changed since the copy. In another project, the ids are
    // those of other files, whose names cameras give again and again.
    let same = |media: &&Arc<MediaSource>| !elsewhere && media.id == copied.id && media.name == copied.name;
    let known = project.media.iter().find(|media| media.path == copied.path).or(project.media.iter().find(same));
    if let Some(known) = known {
        return known.id;
    }
    let id = MediaId(project.alloc_id());
    project.media.push(Arc::new(MediaSource { id, ..MediaSource::clone(copied) }));
    id
}

/// Have the effects of an event of the clipboard refer to the LUTs of `project`,
/// which may be another project than theirs.
fn adopt_luts(project: &mut Project, clipboard: &Clipboard, event: &mut Event) {
    let effects = std::iter::once(&mut event.fx).chain(event.fx_keys.iter_mut().map(|key| &mut key.fx));
    for lut in effects.filter_map(|fx| fx.lut.as_mut()) {
        if let Some(copied) = clipboard.luts.iter().find(|copied| copied.id == lut.id) {
            lut.id = project.add_lut(copied.path.clone());
        }
    }
}

/// Which attributes [`paste_attributes`] applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttributeSet {
    /// Colour grading and blur (video).
    pub fx: bool,
    /// Position, scale and rotation, with their keyframes (video).
    pub pan_crop: bool,
    /// Flat level and level envelope: opacity or volume.
    pub level: bool,
    /// Playback rate, velocity envelope, and whether the pitch is kept.
    pub speed: bool,
}

impl Default for AttributeSet {
    fn default() -> Self {
        Self { fx: true, pan_crop: true, level: true, speed: true }
    }
}

/// Give the events of `ids` the chosen attributes of the copied event of
/// their kind, leaving alone what does not apply to them: a sound has no
/// picture effects, a title has no speed.
///
/// Events keep their position and length. Keyframes and envelopes are
/// stretched to the length of the event that receives them, so that an
/// animation covers it whole; a new speed shows more or less of the source.
pub fn paste_attributes(
    project: &mut Project,
    ids: &[EventId],
    clipboard: &Clipboard,
    attributes: AttributeSet,
) -> EditResult<()> {
    if let Some(missing) = ids.iter().find(|id| project.event(**id).is_none()) {
        return Err(EditError::EventNotFound(*missing));
    }
    // Those that get a speed of their own; the rest of their groups follows.
    let has_model = |id: &EventId| {
        let kind = project.find_event(*id).map(|(track, _)| track.kind);
        kind.and_then(|kind| clipboard.model(kind)).is_some_and(|model| !model.content.is_generated())
    };
    let given: Vec<EventId> = ids.iter().copied().filter(|id| attributes.speed && has_model(id)).collect();
    let clips = clips_of(project, &given);
    let mut changed = false;
    for id in ids {
        let Some((track, event)) = project.find_event(*id) else { continue };
        let Some(model) = clipboard.model(track.kind) else { continue };
        let (before, kind) = (event.clone(), track.kind);
        let mut updated = with_attributes(&before, model, kind, attributes);
        if attributes.fx {
            adopt_luts(project, clipboard, &mut updated);
        }
        if updated != before {
            *project.event_mut(*id)? = updated;
            changed = true;
        }
    }
    play_as_one(project, &clips, &given, |event, model| event.rate = model.rate);
    if !changed {
        return Err(EditError::NothingToDo("no attribute to paste on these events"));
    }
    Ok(())
}

/// `event` with the chosen attributes of `model`, both on tracks of `kind`.
fn with_attributes(event: &Event, model: &Event, kind: TrackKind, attributes: AttributeSet) -> Event {
    let mut updated = event.clone();
    let stretch = event.length.ratio(model.length);
    let is_video = kind == TrackKind::Video;
    let has_picture = |event: &Event| is_video && event.content != EventContent::Adjustment;
    if attributes.fx && is_video {
        updated.fx = model.fx;
        updated.fx_keys = model.fx_keys.clone();
        for key in &mut updated.fx_keys {
            key.time = key.time.scale(stretch);
        }
    }
    if attributes.pan_crop && has_picture(event) && has_picture(model) {
        updated.transform = model.transform;
        updated.transform_keys = model.transform_keys.clone();
        for key in &mut updated.transform_keys {
            key.time = key.time.scale(stretch);
        }
    }
    if attributes.level {
        updated.gain = model.gain;
        updated.envelope = model.envelope.clone();
        for point in &mut updated.envelope {
            point.time = point.time.scale(stretch);
        }
    }
    if attributes.speed && !event.content.is_generated() && !model.content.is_generated() {
        updated.rate = model.rate;
        updated.preserve_pitch = model.preserve_pitch;
        if is_video {
            updated.velocity = model.velocity.clone();
            for point in &mut updated.velocity {
                point.time = point.time.scale(stretch);
            }
        }
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::EnvelopePoint;
    use crate::fade::FadeCurve;
    use crate::fx::VideoFx;
    use crate::ops::{add_marker, group_events, insert_generated};
    use crate::project::testutil::*;
    use crate::project::RippleScope;
    use crate::transform::{Transform2D, TransformKey};

    /// Two video tracks and one audio track.
    fn three_tracks() -> (Project, TrackId, TrackId, TrackId) {
        let (mut project, v1) = project_with_track();
        let v2 = project.add_track(TrackKind::Video, "Video 2");
        let a1 = project.add_track(TrackKind::Audio, "Audio 1");
        (project, v1, v2, a1)
    }

    fn track_of(project: &Project, id: EventId) -> TrackId {
        project.find_event(id).unwrap().0.id
    }

    /// An event with nothing left at its default value.
    fn dress_up(project: &mut Project, id: EventId) {
        let event = project.event_mut(id).unwrap();
        event.name = "dressed".into();
        event.source_offset = secs(3.0);
        event.rate = 2.0;
        event.reversed = true;
        event.preserve_pitch = false;
        event.fade_in.length = secs(1.0);
        event.fade_out.curve = FadeCurve::Sharp;
        event.gain = 0.5;
        event.envelope = vec![EnvelopePoint { time: secs(2.0), value: 0.3, curve: FadeCurve::Slow }];
        event.fx = VideoFx { exposure: 1.0, blur: 3.0, ..Default::default() };
        event.transform = Transform2D { rotation: 12.0, ..Default::default() };
        let key = Transform2D { scale: [2.0, 1.0], ..Default::default() };
        event.transform_keys =
            vec![TransformKey { time: secs(4.0), transform: key, interpolation: Default::default() }];
    }

    #[test]
    fn luts_follow_the_events_to_another_project() {
        let (mut project, track) = project_with_track();
        let id = add(&mut project, track, 0.0, 5.0);
        project.add_lut("autre.cube".into());
        let lut = project.add_lut("film.cube".into());
        assert_eq!(project.add_lut("film.cube".into()), lut);
        project.event_mut(id).unwrap().fx.lut = Some(crate::LutUse { id: lut, amount: 0.5 });
        let clipboard = Clipboard::copy(&project, &[id]).unwrap();

        let (mut other, track) = project_with_track();
        let target = add(&mut other, track, 20.0, 5.0);
        let pasted = paste_events(&mut other, &clipboard, secs(0.0), None).unwrap()[0];
        paste_attributes(&mut other, &[target], &clipboard, AttributeSet::default()).unwrap();
        assert_eq!(other.luts.len(), 1);
        for id in [pasted, target] {
            let used = other.event(id).unwrap().fx.lut.unwrap();
            assert_eq!((other.lut(used.id).unwrap().path.to_str(), used.amount), (Some("film.cube"), 0.5));
        }
    }

    #[test]
    fn a_pasted_event_keeps_everything_but_its_place_and_identity() {
        let (mut project, track) = project_with_track();
        let media = project.add_media("C:/footage/take.mp4", secs(60.0), None, None);
        let id = add(&mut project, track, 5.0, 10.0);
        dress_up(&mut project, id);
        project.event_mut(id).unwrap().media = Some(media);
        let clipboard = Clipboard::copy(&project, &[id]).unwrap();
        assert_eq!((clipboard.len(), clipboard.names()), (1, vec!["dressed"]));

        // Changing or deleting the original afterwards does not matter.
        let original = project.event(id).unwrap().clone();
        project.event_mut(id).unwrap().gain = 0.1;
        let pasted = paste_events(&mut project, &clipboard, secs(30.0), None).unwrap();

        assert_eq!(pasted.len(), 1);
        assert_ne!(pasted[0], id);
        let copy = project.event(pasted[0]).unwrap().clone();
        assert_eq!(copy, Event { id: pasted[0], start: secs(30.0), ..original });
        assert_eq!(project.media.len(), 1);
    }

    #[test]
    fn several_tracks_keep_their_layout_and_groups_are_new() {
        let (mut project, v1, v2, a1) = three_tracks();
        let picture = add(&mut project, v1, 2.0, 5.0);
        let sound = add(&mut project, a1, 2.0, 5.0);
        let title = add(&mut project, v2, 4.0, 1.0);
        let group = group_events(&mut project, &[picture, sound]).unwrap();

        // The sound comes along with its group, although it is not selected.
        let clipboard = Clipboard::copy(&project, &[picture, title]).unwrap();
        assert_eq!((clipboard.len(), clipboard.duration(), clipboard.end()), (3, secs(5.0), secs(7.0)));
        let first = paste_events(&mut project, &clipboard, secs(10.0), None).unwrap();
        let second = paste_events(&mut project, &clipboard, secs(20.0), None).unwrap();

        let tracks: Vec<TrackId> = first.iter().map(|id| track_of(&project, *id)).collect();
        assert_eq!(tracks, vec![v1, v2, a1]);
        let spans: Vec<_> = first.iter().map(|id| span(&project, *id)).collect();
        assert_eq!(spans, vec![(10.0, 15.0), (12.0, 13.0), (10.0, 15.0)]);
        // Each paste is linked on its own.
        let group_of = |id| project.event(id).unwrap().group;
        assert_eq!(group_of(picture), Some(group));
        assert_eq!(group_of(first[0]), group_of(first[2]));
        assert_eq!(group_of(first[1]), None);
        assert!(group_of(first[0]).is_some() && group_of(first[0]) != Some(group));
        assert_ne!(group_of(first[0]), group_of(second[0]));
    }

    #[test]
    fn pasting_onto_a_track_moves_the_events_of_its_kind() {
        let (mut project, v1, v2, a1) = three_tracks();
        let top = add(&mut project, v1, 0.0, 2.0);
        let bottom = add(&mut project, v2, 0.0, 2.0);
        let sound = add(&mut project, a1, 0.0, 2.0);
        let clipboard = Clipboard::copy(&project, &[top, bottom, sound]).unwrap();

        let pasted = paste_events(&mut project, &clipboard, secs(5.0), Some(v2)).unwrap();

        // One track down: the second one needs a new track, named like its original.
        assert_eq!(track_of(&project, pasted[0]), v2);
        let created = project.find_event(pasted[1]).unwrap().0;
        assert!(created.id != v1 && created.id != v2 && created.kind == TrackKind::Video);
        assert_eq!(created.name, "Video 2");
        assert_eq!(track_of(&project, pasted[2]), a1);
        assert_eq!(project.tracks.len(), 4);
    }

    #[test]
    fn events_can_be_pasted_after_their_tracks_are_gone_or_in_another_project() {
        let (mut project, v1, v2, a1) = three_tracks();
        let media = project.add_media("C:/footage/take.mp4", secs(60.0), None, None);
        let picture = add(&mut project, v2, 0.0, 2.0);
        let sound = add(&mut project, a1, 0.0, 2.0);
        project.event_mut(picture).unwrap().media = Some(media);
        let clipboard = Clipboard::copy(&project, &[picture, sound]).unwrap();

        // Deleted tracks are created again.
        project.remove_track(v2).unwrap();
        project.remove_track(a1).unwrap();
        let pasted = paste_events(&mut project, &clipboard, secs(1.0), None).unwrap();
        let names: Vec<&str> = pasted.iter().map(|id| project.find_event(*id).unwrap().0.name.as_str()).collect();
        assert_eq!(names, vec!["Video 2", "Audio 1"]);
        assert!(project.track(v1).unwrap().events.is_empty());

        // Another project, whose first media happens to have the same id.
        let mut other = Project::new("other");
        for _ in 0..3 {
            other.add_track(TrackKind::Video, "V");
        }
        let foreign = other.add_media("D:/music/song.wav", secs(9.0), None, None);
        assert_eq!(foreign, media);
        let pasted = paste_events(&mut other, &clipboard, Time::ZERO, None).unwrap();
        let used = other.event(pasted[0]).unwrap().media.unwrap();
        assert_ne!(used, foreign);
        assert_eq!(other.media(used).unwrap().path, std::path::Path::new("C:/footage/take.mp4"));
        // Pasting again finds it there.
        paste_events(&mut other, &clipboard, secs(9.0), None).unwrap();
        assert_eq!(other.media.len(), 2);
    }

    #[test]
    fn ripple_makes_room_once_for_the_whole_paste() {
        for scope in [RippleScope::AffectedTracks, RippleScope::AllTracks] {
            let (mut project, v1, v2, a1) = three_tracks();
            let picture = add(&mut project, v1, 0.0, 4.0);
            let sound = add(&mut project, a1, 0.0, 4.0);
            group_events(&mut project, &[picture, sound]).unwrap();
            let next = add(&mut project, v1, 4.0, 4.0);
            let elsewhere = add(&mut project, v2, 4.0, 4.0);
            add_marker(&mut project, secs(6.0), "").unwrap();
            project.auto_ripple = true;
            project.ripple_scope = scope;

            let clipboard = Clipboard::copy(&project, &[picture]).unwrap();
            let pasted = paste_events(&mut project, &clipboard, secs(4.0), None).unwrap();

            // Both halves of the pair stay together, right at the cursor.
            assert_eq!(pasted.iter().map(|id| span(&project, *id)).collect::<Vec<_>>(), vec![(4.0, 8.0); 2]);
            assert_eq!(span(&project, next), (8.0, 12.0));
            let everything = scope == RippleScope::AllTracks;
            assert_eq!(span(&project, elsewhere), if everything { (8.0, 12.0) } else { (4.0, 8.0) });
            assert_eq!(project.markers[0].time, if everything { secs(10.0) } else { secs(6.0) });
        }
    }

    #[test]
    fn copying_nothing_or_unknown_events_is_refused() {
        let (project, _) = project_with_track();
        assert!(matches!(Clipboard::copy(&project, &[]), Err(EditError::NothingToDo(_))));
        assert_eq!(Clipboard::copy(&project, &[EventId(99)]), Err(EditError::EventNotFound(EventId(99))));
    }

    #[test]
    fn chosen_attributes_are_pasted_and_the_others_left_alone() {
        let (mut project, track) = project_with_track();
        let model = add(&mut project, track, 0.0, 10.0);
        dress_up(&mut project, model);
        let target = add(&mut project, track, 20.0, 5.0);
        let before = project.event(target).unwrap().clone();
        let clipboard = Clipboard::copy(&project, &[model]).unwrap();
        let source = clipboard.model(TrackKind::Video).unwrap().clone();
        let none = AttributeSet { fx: false, pan_crop: false, level: false, speed: false };
        let paste = |attributes| {
            let mut project = project.clone();
            paste_attributes(&mut project, &[target], &clipboard, attributes).unwrap();
            project.event(target).unwrap().clone()
        };

        assert_eq!(paste(AttributeSet { fx: true, ..none }), Event { fx: source.fx, ..before.clone() });
        let speed = Event { rate: 2.0, preserve_pitch: false, ..before.clone() };
        assert_eq!(paste(AttributeSet { speed: true, ..none }), speed);
        // Half as long: the keyframes come twice as fast, at the same place of the event.
        let moved = paste(AttributeSet { pan_crop: true, ..none });
        assert_eq!(moved.transform, source.transform);
        assert_eq!(moved.transform_keys, vec![TransformKey { time: secs(2.0), ..source.transform_keys[0] }]);
        let level = paste(AttributeSet { level: true, ..none });
        assert_eq!((level.gain, level.envelope[0].time, level.envelope[0].value), (0.5, secs(1.0), 0.3));
        assert_eq!((level.fx, level.rate, level.transform_keys), (before.fx, before.rate, vec![]));

        // Position, length, name, fades and direction are never touched.
        let all = paste(AttributeSet::default());
        assert_eq!((all.start, all.length, all.name.as_str()), (before.start, before.length, "clip"));
        assert_eq!((all.fade_in, all.reversed, all.source_offset), (before.fade_in, false, before.source_offset));
    }

    #[test]
    fn attributes_go_to_events_of_the_same_kind_and_skip_what_makes_no_sense() {
        let (mut project, video, _, audio) = three_tracks();
        let picture = add(&mut project, video, 0.0, 4.0);
        let sound = add(&mut project, audio, 0.0, 4.0);
        dress_up(&mut project, picture);
        project.event_mut(sound).unwrap().gain = 1.5;
        let title = insert_generated(&mut project, video, "Titre", secs(10.0), secs(4.0), EventContent::default_text())
            .unwrap();
        let adjustment =
            insert_generated(&mut project, video, "R", secs(20.0), secs(4.0), EventContent::Adjustment).unwrap();
        let other_sound = add(&mut project, audio, 10.0, 4.0);

        // Only the picture was copied: sounds are left alone.
        let clipboard = Clipboard::copy(&project, &[picture]).unwrap();
        assert!(clipboard.model(TrackKind::Audio).is_none());
        let all = AttributeSet::default();
        let result = paste_attributes(&mut project.clone(), &[other_sound], &clipboard, all);
        assert!(matches!(result, Err(EditError::NothingToDo(_))));

        let clipboard = Clipboard::copy(&project, &[picture, sound]).unwrap();
        paste_attributes(&mut project, &[title, adjustment, other_sound], &clipboard, all).unwrap();
        let event = |id| project.event(id).unwrap();
        // A title moves and is graded, but has no speed; an adjustment event has no place.
        assert_eq!((event(title).rate, event(title).transform.rotation, event(title).fx.exposure), (1.0, 12.0, 1.0));
        assert_eq!((event(adjustment).fx.exposure, event(adjustment).transform_keys.len()), (1.0, 0));
        assert_eq!((event(other_sound).gain, event(other_sound).fx.is_neutral()), (1.5, true));

        assert_eq!(
            paste_attributes(&mut project, &[EventId(999)], &clipboard, all),
            Err(EditError::EventNotFound(EventId(999)))
        );
    }

    #[test]
    fn a_pasted_speed_goes_to_the_whole_clip() {
        let (mut project, v1, _, a1) = three_tracks();
        let model = add(&mut project, v1, 0.0, 5.0);
        project.event_mut(model).unwrap().rate = 2.0;
        let clip = [v1, a1].map(|track| add(&mut project, track, 10.0, 5.0));
        group_events(&mut project, &clip).unwrap();
        let clipboard = Clipboard::copy(&project, &[model]).unwrap();
        // The sound selected or not, there is no model for it.
        for selected in [&clip[..1], &clip[..]] {
            let mut project = project.clone();
            paste_attributes(&mut project, selected, &clipboard, AttributeSet::default()).unwrap();
            assert_eq!(clip.map(|id| project.event(id).unwrap().rate), [2.0, 2.0]);
        }
    }

    #[test]
    fn a_file_of_the_same_name_elsewhere_is_another_file() {
        let clip = |folder: &str| {
            let (mut project, track) = project_with_track();
            let media = project.add_media(
                format!("D:/{folder}/MVI_0001.mp4"),
                secs(if folder == "a" { 10.0 } else { 99.0 }),
                None,
                None,
            );
            let id = add(&mut project, track, 0.0, 5.0);
            project.event_mut(id).unwrap().media = Some(media);
            (project, id)
        };
        let ((from, id), (mut to, _)) = (clip("a"), clip("b"));
        let clipboard = Clipboard::copy(&from, &[id]).unwrap();
        let mut carried = clipboard.clone();
        carried.leave_project();
        let pasted = paste_events(&mut to, &carried, secs(20.0), None).unwrap()[0];
        let path =
            |project: &Project, id| project.media(project.event(id).unwrap().media.unwrap()).unwrap().path.clone();
        assert_eq!(path(&to, pasted), path(&from, id));
        // In its own project, even renamed on the way, it is the same entry.
        let mut same = from.clone();
        let moved = std::sync::Arc::make_mut(&mut same.media[0]);
        (moved.path, moved.duration) = ("E:/a/MVI_0001.mp4".into(), secs(10.04));
        let pasted = paste_events(&mut same, &clipboard, secs(20.0), None).unwrap()[0];
        assert_eq!((same.media.len(), path(&same, pasted)), (1, "E:/a/MVI_0001.mp4".into()));
    }
}
