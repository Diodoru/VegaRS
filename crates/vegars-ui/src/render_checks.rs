//! What a render would lose, to be told before it starts.

use std::path::Path;

use vegars_core::{Event, EventContent, MediaSource, Project, Time, TrackKind};
use vegars_media::PCM_RATE;
use vegars_render::Cube;

use crate::editor::{active_tracks, Editor};

/// Files named in a message.
const NAMES_SHOWN: usize = 3;

/// Files `project` needs from `range.0` to `range.1` that cannot be read, in words.
pub fn missing_files(editor: &Editor, project: &Project, range: (Time, Time)) -> Vec<String> {
    let (mut media, mut luts, mut fonts): (Vec<&Path>, Vec<&Path>, Vec<&Path>) = Default::default();
    let tracks = [TrackKind::Video, TrackKind::Audio].into_iter().flat_map(|kind| active_tracks(project, kind));
    for track in tracks {
        // A muted sound is not missed.
        let needed = |event: &&Event| !event.muted && event.start < range.1 && range.0 < event.end();
        for event in track.events.iter().filter(needed) {
            media.extend(event.media.and_then(|id| project.media(id)).map(|media| media.path.as_path()));
            if track.kind == TrackKind::Video {
                let lut = event.fx.lut.and_then(|used| project.lut(used.id));
                luts.extend(lut.map(|lut| lut.path.as_path()));
                if let EventContent::Text { style, .. } = &event.content {
                    fonts.extend(style.font.as_deref());
                }
            }
        }
    }
    // The file may have gone since it was imported.
    let media = missing(media, |path| editor.library.get(path).is_some() && path.is_file());
    let luts = missing(luts, |path| Cube::read(path).is_ok());
    let media = media.map(|files| format!("Médias introuvables, rendus en noir ou en silence : {files}"));
    let luts = luts.map(|files| format!("LUT introuvables, ignorées : {files}"));
    let fonts = missing(fonts, Path::is_file);
    let fonts = fonts.map(|files| format!("Polices introuvables, remplacées par celle de VegaRS : {files}"));
    media.into_iter().chain(luts).chain(fonts).collect()
}

/// Whether a sound heard in `project` from `range.0` to `range.1` goes past what
/// could be read of its file.
pub fn needs_unread_sound(editor: &Editor, project: &Project, range: (Time, Time)) -> bool {
    needs_more_than(project, range, |media, stream| {
        if !editor.library.is_incomplete(&media.path) {
            return None;
        }
        let asset = editor.library.get(&media.path);
        let frames = asset.and_then(|asset| Some(asset.audio_stream(stream)?.pcm.frames())).unwrap_or(0);
        Some(Time::from_secs_f64(frames as f64 / f64::from(PCM_RATE)))
    })
}

/// See [`needs_unread_sound`]. `read` gives how much of a stream was read, when
/// it is not all of it.
fn needs_more_than(
    project: &Project,
    range: (Time, Time),
    read: impl Fn(&MediaSource, Option<usize>) -> Option<Time>,
) -> bool {
    active_tracks(project, TrackKind::Audio).flat_map(|track| &track.events).filter(|event| !event.muted).any(|event| {
        let (from, to) = (event.start.max(range.0), event.end().min(range.1));
        let Some(media) = event.media.and_then(|id| project.media(id)).filter(|_| from < to) else { return false };
        // Reversed, the furthest is played first.
        let furthest = event.source_time_at(from).max(event.source_time_at(to));
        read(media, event.audio_stream).is_some_and(|read| furthest > read)
    })
}

/// The names of the files that are not there, if any.
fn missing(mut paths: Vec<&Path>, is_there: impl Fn(&Path) -> bool) -> Option<String> {
    paths.sort_unstable();
    paths.dedup();
    paths.retain(|path| !is_there(path));
    let name = |path: &&Path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let mut names: Vec<String> = paths.iter().take(NAMES_SHOWN).map(name).collect();
    if paths.len() > NAMES_SHOWN {
        names.push(format!("et {} de plus", paths.len() - NAMES_SHOWN));
    }
    (!names.is_empty()).then(|| names.join(", "))
}

#[cfg(test)]
mod tests {
    use vegars_core::{EventSpec, LutUse};

    use super::*;

    #[test]
    fn only_what_the_render_needs_is_missed() {
        let mut editor = Editor::default();
        editor.add_track(TrackKind::Video);
        let track = editor.project.tracks[0].id;
        let secs = Time::from_secs;
        let mut ids = Vec::new();
        for (index, name) in ["a.mp4", "b.mp4", "a.mp4"].into_iter().enumerate() {
            let media = editor.project.add_media(format!("Z:/rushes/{name}"), secs(10), None, []);
            let spec = EventSpec {
                name: name.into(),
                media: Some(media),
                start: secs(index as i64 * 10),
                length: secs(10),
                source_offset: Time::ZERO,
            };
            ids.push(editor.project.add_event(track, spec).unwrap());
        }
        let lut = editor.project.add_lut("Z:/luts/chaud.cube".into());
        editor.project.event_mut(ids[1]).unwrap().fx.lut = Some(LutUse { id: lut, amount: 1.0 });
        let told = |editor: &Editor, from, to| missing_files(editor, &editor.project, (secs(from), secs(to)));

        let all = told(&editor, 0, 30);
        assert!(all[0].ends_with(": a.mp4, b.mp4") && all[1].ends_with(": chaud.cube"), "{all:?}");
        let mut content = EventContent::default_text();
        if let EventContent::Text { style, .. } = &mut content {
            style.font = Some("Z:/polices/Affiche.ttf".into());
        }
        let title = vegars_core::ops::insert_generated(&mut editor.project, track, "t", secs(30), secs(5), content);
        assert!(told(&editor, 30, 35)[0].ends_with(": Affiche.ttf"), "{title:?}");
        let last = told(&editor, 20, 30);
        assert!(last.len() == 1 && last[0].ends_with(": a.mp4"), "{last:?}");
        editor.project.tracks.iter_mut().for_each(|track| std::sync::Arc::make_mut(track).mute = true);
        assert!(told(&editor, 0, 30).is_empty());
    }

    #[test]
    fn a_sound_read_in_part_only_matters_where_it_is_heard() {
        let mut editor = Editor::default();
        let track = editor.project.add_track(TrackKind::Audio, "Audio 1");
        let secs = Time::from_secs;
        let media = editor.project.add_media("Z:/rushes/coupe.wav", secs(60), None, []);
        // From 40 s to 50 s of the file.
        let spec = EventSpec {
            name: "s".into(),
            media: Some(media),
            start: secs(5),
            length: secs(10),
            source_offset: secs(40),
        };
        let id = editor.project.add_event(track, spec).unwrap();
        let needs = |project: &Project, range: (i64, i64), read: Option<i64>| {
            needs_more_than(project, (secs(range.0), secs(range.1)), |_, _| read.map(secs))
        };
        assert!(!needs(&editor.project, (0, 20), None), "all of it was read");
        assert!(needs(&editor.project, (0, 20), Some(45)));
        // What is heard was read, or nothing of it is rendered.
        assert!(!needs(&editor.project, (0, 20), Some(50)));
        assert!(!needs(&editor.project, (0, 9), Some(45)));
        assert!(!needs(&editor.project, (15, 20), Some(0)));
        // Backwards, the end of it comes first.
        editor.project.event_mut(id).unwrap().reversed = true;
        assert!(needs(&editor.project, (0, 9), Some(45)));
        editor.project.event_mut(id).unwrap().muted = true;
        assert!(!needs(&editor.project, (0, 9), Some(45)));
        editor.project.event_mut(id).unwrap().muted = false;
        editor.project.track_mut(track).unwrap().mute = true;
        assert!(!needs(&editor.project, (0, 20), Some(0)));
    }
}
