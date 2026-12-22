//! Subtitles on the timeline: one title per cue.

use std::collections::HashSet;
use std::sync::Arc;

use crate::error::{EditError, EditResult};
use crate::event::{Event, EventContent, EventSpec};
use crate::ids::{EventId, TrackId};
use crate::ops::edit::for_each_event;
use crate::project::Project;
use crate::subtitles::Cue;
use crate::time::Time;
use crate::track::{Track, TrackKind};

/// Place `cues` on new video tracks called `name`, above all the others: one
/// title each, looking like the title `look`. Cues that overlap go on
/// different tracks, or they would fade into each other.
pub fn insert_subtitles(
    project: &mut Project,
    name: &str,
    cues: &[Cue],
    look: &EventContent,
) -> EditResult<Vec<EventId>> {
    let mut lanes: Vec<Track> = Vec::new();
    let mut created = Vec::with_capacity(cues.len());
    for cue in cues.iter().filter(|cue| cue.start < cue.end) {
        let free = lanes.iter().position(|lane| lane.end() <= cue.start);
        let lane = free.unwrap_or_else(|| {
            let id = TrackId(project.alloc_id());
            lanes.push(Track::new(id, TrackKind::Video, name));
            lanes.len() - 1
        });
        let mut content = look.clone();
        let EventContent::Text { text, .. } = &mut content else {
            return Err(EditError::NothingToDo("subtitles are titles"));
        };
        text.clone_from(&cue.text);
        let spec = EventSpec {
            name: cue.text.lines().next().unwrap_or_default().to_owned(),
            media: None,
            start: cue.start,
            length: cue.end - cue.start,
            source_offset: Time::ZERO,
        };
        let id = EventId(project.alloc_id());
        lanes[lane].insert_event(Event { content, ..Event::new(id, spec) });
        created.push(id);
    }
    if created.is_empty() {
        return Err(EditError::NothingToDo("no subtitle"));
    }
    // The first one, which holds nearly everything, right above the rest.
    for lane in lanes {
        project.tracks.insert(0, Arc::new(lane));
    }
    Ok(created)
}

/// The titles of the given video tracks as subtitles, in order.
pub fn subtitles_of(project: &Project, tracks: &[TrackId]) -> Vec<Cue> {
    let events = project.tracks.iter().filter(|track| tracks.contains(&track.id)).flat_map(|track| &track.events);
    let cue = |event: &Event| match &event.content {
        EventContent::Text { text, .. } if !text.trim().is_empty() => {
            Some(Cue { start: event.start, end: event.end(), text: text.trim().to_owned() })
        }
        _ => None,
    };
    let mut cues: Vec<Cue> = events.filter_map(cue).collect();
    cues.sort_by_key(|cue| (cue.start, cue.end));
    cues
}

/// Give the titles of `ids` the look of the title `look`: everything but its
/// text. Events that are not titles are left alone.
pub fn set_title_look(project: &mut Project, ids: &[EventId], look: &EventContent) -> EditResult<()> {
    let EventContent::Text { size, color, position, style, .. } = look else {
        return Err(EditError::NothingToDo("not the look of a title"));
    };
    let titles: HashSet<EventId> = project
        .all_events()
        .filter(|event| matches!(event.content, EventContent::Text { .. }))
        .map(|event| event.id)
        .collect();
    let ids: Vec<EventId> = ids.iter().copied().filter(|id| titles.contains(id)).collect();
    for_each_event(project, &ids, |event| {
        if let EventContent::Text { text, .. } = &event.content {
            event.content = EventContent::Text {
                text: text.clone(),
                size: *size,
                color: *color,
                position: *position,
                style: style.clone(),
            };
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;

    fn cue(start: f64, end: f64, text: &str) -> Cue {
        Cue { start: secs(start), end: secs(end), text: text.to_owned() }
    }

    #[test]
    fn cues_become_titles_above_the_picture_and_back() {
        let (mut project, video) = project_with_track();
        add(&mut project, video, 0.0, 60.0);
        // The third one starts while the second is still there.
        let cues =
            [cue(1.0, 3.0, "Un"), cue(3.0, 6.0, "Deux\nlignes"), cue(5.0, 7.0, "Trois"), cue(7.0, 8.0, "Quatre")];
        let ids = insert_subtitles(&mut project, "film", &cues, &EventContent::subtitle(16.0 / 9.0)).unwrap();
        assert_eq!(ids.len(), 4);
        let counts: Vec<usize> = project.tracks.iter().map(|track| track.events.len()).collect();
        assert_eq!(counts, [1, 3, 1]);
        assert_eq!(project.tracks[2].id, video);
        assert_eq!(project.event(ids[1]).unwrap().name, "Deux");

        let tracks: Vec<TrackId> = project.tracks.iter().map(|track| track.id).collect();
        assert_eq!(subtitles_of(&project, &tracks), cues);
        assert_eq!(subtitles_of(&project, &tracks[1..2]).len(), 3);
        assert!(subtitles_of(&project, &[video]).is_empty());
        assert!(insert_subtitles(&mut project, "vide", &[], &EventContent::subtitle(1.0)).is_err());
    }

    #[test]
    fn titles_take_a_look_and_keep_their_text() {
        let (mut project, video) = project_with_track();
        let clip = add(&mut project, video, 0.0, 1.0);
        let cues = [cue(1.0, 3.0, "Un"), cue(3.0, 6.0, "Deux")];
        let ids = insert_subtitles(&mut project, "film", &cues, &EventContent::subtitle(1.0)).unwrap();
        let before = project.event(clip).unwrap().clone();
        set_title_look(&mut project, &[ids[0], ids[1], clip], &EventContent::default_text()).unwrap();
        for (id, expected) in ids.iter().zip(["Un", "Deux"]) {
            let EventContent::Text { text, size, .. } = &project.event(*id).unwrap().content else { panic!() };
            assert_eq!((text.as_str(), *size), (expected, 0.12));
        }
        assert_eq!(*project.event(clip).unwrap(), before);
        assert!(set_title_look(&mut project, &[clip], &EventContent::default_text()).is_err());
    }
}
