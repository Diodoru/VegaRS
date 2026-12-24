//! Clips without media, for the tests of the interface.

use vegars_core::{ops, EditResult, EventSpec, Project, Time, TrackId, TrackKind};

use crate::editor::Editor;

/// `(offset, length)` in seconds of each generated clip, relative to the
/// first one. Clips 1 and 2 butt together, a gap precedes clip 3, and clips
/// 3 and 4 overlap so that a crossfade is visible straight away.
const CLIPS: [(f64, f64); 4] = [(0.0, 6.0), (6.0, 4.0), (11.0, 8.0), (17.5, 5.0)];

/// Add four video clips with their grouped audio after the last event of the
/// project, creating a video and an audio track if needed.
pub fn generate_test_clips(project: &mut Project) -> EditResult<()> {
    let video = first_track(project, TrackKind::Video, "Vidéo 1");
    let audio = first_track(project, TrackKind::Audio, "Audio 1");
    let existing = project.track(video).map_or(0, |track| track.events.len());
    let base = match project.duration() {
        Time::ZERO => Time::ZERO,
        end => end + Time::from_secs(1),
    };

    for (index, (offset, length)) in CLIPS.into_iter().enumerate() {
        let spec = EventSpec {
            name: format!("Clip {}", existing + index + 1),
            media: None,
            start: base + Time::from_secs_f64(offset),
            length: Time::from_secs_f64(length),
            source_offset: Time::ZERO,
        };
        let picture = project.add_event(video, spec.clone())?;
        let sound = project.add_event(audio, spec)?;
        ops::group_events(project, &[picture, sound])?;
    }
    Ok(())
}

impl Editor {
    /// Add a few grouped video/audio placeholder clips after the last event.
    pub fn generate_test_clips(&mut self) {
        self.apply_with("Générer des clips de test", generate_test_clips);
    }
}

fn first_track(project: &mut Project, kind: TrackKind, name: &str) -> TrackId {
    match project.tracks.iter().find(|track| track.kind == kind) {
        Some(track) => track.id,
        None => project.add_track(kind, name),
    }
}

mod tests {
    use vegars_core::{History, OverlapKind};

    use super::*;

    #[test]
    fn generates_grouped_pairs_with_a_crossfade() {
        let mut project = Project::new("test");

        generate_test_clips(&mut project).unwrap();

        assert_eq!(project.tracks.len(), 2);
        let (video, audio) = (&project.tracks[0], &project.tracks[1]);
        assert_eq!((video.events.len(), audio.events.len()), (4, 4));
        for (picture, sound) in video.events.iter().zip(&audio.events) {
            assert!(picture.group.is_some());
            assert_eq!(picture.group, sound.group);
            assert_eq!((picture.start, picture.length), (sound.start, sound.length));
        }
        let overlaps = video.overlaps();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].kind, OverlapKind::Crossfade);
    }

    #[test]
    fn a_second_batch_goes_after_the_first() {
        let mut project = Project::new("test");
        generate_test_clips(&mut project).unwrap();
        let end = project.duration();

        generate_test_clips(&mut project).unwrap();

        let video = &project.tracks[0];
        assert_eq!(video.events.len(), 8);
        assert_eq!(video.events[4].start, end + Time::from_secs(1));
        assert_eq!(video.events[7].name, "Clip 8");
    }

    #[test]
    fn the_whole_batch_is_one_undo_step() {
        let mut project = Project::new("test");
        let mut history = History::default();

        history.apply_with(&mut project, "clips", generate_test_clips).unwrap();
        history.undo(&mut project).unwrap();

        assert_eq!(project, Project::new("test"));
    }
}
