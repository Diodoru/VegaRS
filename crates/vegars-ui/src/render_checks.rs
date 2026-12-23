//! What a render would lose, to be told before it starts.

use std::path::Path;

use vegars_core::{Project, Time, TrackKind};
use vegars_render::Cube;

use crate::editor::{active_tracks, Editor};

/// Files named in a message.
const NAMES_SHOWN: usize = 3;

/// Files `project` needs from `range.0` to `range.1` that cannot be read, in words.
pub fn missing_files(editor: &Editor, project: &Project, range: (Time, Time)) -> Vec<String> {
    let (mut media, mut luts): (Vec<&Path>, Vec<&Path>) = (Vec::new(), Vec::new());
    let tracks = [TrackKind::Video, TrackKind::Audio].into_iter().flat_map(|kind| active_tracks(project, kind));
    for track in tracks {
        for event in track.events.iter().filter(|event| event.start < range.1 && range.0 < event.end()) {
            media.extend(event.media.and_then(|id| project.media(id)).map(|media| media.path.as_path()));
            if track.kind == TrackKind::Video {
                let lut = event.fx.lut.and_then(|used| project.lut(used.id));
                luts.extend(lut.map(|lut| lut.path.as_path()));
            }
        }
    }
    // The file may have gone since it was imported.
    let media = missing(media, |path| editor.library.get(path).is_some() && path.is_file());
    let luts = missing(luts, |path| Cube::read(path).is_ok());
    let media = media.map(|files| format!("Médias introuvables, rendus en noir ou en silence : {files}"));
    let luts = luts.map(|files| format!("LUT introuvables, ignorées : {files}"));
    media.into_iter().chain(luts).collect()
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
        let last = told(&editor, 20, 30);
        assert!(last.len() == 1 && last[0].ends_with(": a.mp4"), "{last:?}");
        editor.project.tracks.iter_mut().for_each(|track| std::sync::Arc::make_mut(track).mute = true);
        assert!(told(&editor, 0, 30).is_empty());
    }
}
