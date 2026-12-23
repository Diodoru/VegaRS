//! The files a project refers to, and where they are from its own file.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::event::{Event, EventContent};
use crate::project::Project;

/// The font file of a title, if it has one of its own.
fn font_of(event: &Event) -> Option<&PathBuf> {
    match &event.content {
        EventContent::Text { style, .. } => style.font.as_ref(),
        _ => None,
    }
}

impl Project {
    /// Every file the project needs: media, LUTs and fonts, once each.
    pub fn files(&self) -> Vec<&Path> {
        let media = self.media.iter().map(|media| &media.path);
        let luts = self.luts.iter().map(|lut| &lut.path);
        let mut files: Vec<&Path> = Vec::new();
        for path in media.chain(luts).chain(self.all_events().filter_map(font_of)) {
            if !files.contains(&path.as_path()) {
                files.push(path);
            }
        }
        files
    }

    /// Refer to the files where `place` says they are; `None` for those that
    /// stay where they were.
    pub fn move_files(&mut self, place: impl Fn(&Path) -> Option<PathBuf>) {
        for media in &mut self.media {
            if let Some(path) = place(&media.path) {
                Arc::make_mut(media).path = path;
            }
        }
        for lut in &mut self.luts {
            if let Some(path) = place(&lut.path) {
                lut.path = path;
            }
        }
        let moves = |event: &Event| font_of(event).and_then(|font| place(font));
        // Only the tracks that change are copied.
        for track in self.tracks.iter_mut().filter(|track| track.events.iter().any(|event| moves(event).is_some())) {
            for event in &mut Arc::make_mut(track).events {
                let moved = moves(event);
                if let (EventContent::Text { style, .. }, Some(font)) = (&mut event.content, moved) {
                    style.font = Some(font);
                }
            }
        }
    }
}

/// The way from `folder` to `file`, with `/` between folders. `None` when there
/// is none, from a drive to another.
pub fn way_to(folder: &Path, file: &Path) -> Option<String> {
    let parts = |path: &Path| -> Vec<String> {
        path.components()
            .filter(|part| !matches!(part, Component::RootDir | Component::CurDir))
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    // Windows does not tell capitals apart.
    let same = |a: &&String, b: &&String| if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b };
    if !folder.is_absolute() || !file.is_absolute() {
        return None;
    }
    let (from, to) = (parts(folder), parts(file));
    let shared = from.iter().zip(&to).take_while(|(a, b)| same(a, b)).count();
    if cfg!(windows) && shared == 0 {
        return None;
    }
    let up = std::iter::repeat_n("..", from.len() - shared);
    Some(up.chain(to[shared..].iter().map(String::as_str)).collect::<Vec<_>>().join("/"))
}

/// Follow a [way](way_to) from `folder`.
pub fn follow(folder: &Path, way: &str) -> PathBuf {
    let mut path = folder.to_owned();
    for part in way.split('/') {
        if part == ".." {
            path.pop();
        } else {
            path.push(part);
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::*;
    use crate::Time;

    #[test]
    fn every_file_is_listed_once_and_can_be_moved() {
        let (mut project, track) = project_with_track();
        project.add_media("a.mp4", Time::from_secs(1), None, None);
        project.add_lut("b.cube".into());
        for start in [0.0, 5.0] {
            let id = add(&mut project, track, start, 5.0);
            let mut content = EventContent::default_text();
            let EventContent::Text { style, .. } = &mut content else { unreachable!() };
            style.font = Some("c.ttf".into());
            project.event_mut(id).unwrap().content = content;
        }
        assert_eq!(project.files(), ["a.mp4", "b.cube", "c.ttf"].map(Path::new));
        project.move_files(|path| (path != Path::new("b.cube")).then(|| Path::new("there").join(path)));
        let there = |name: &str| Path::new("there").join(name);
        assert_eq!(project.files(), [there("a.mp4"), "b.cube".into(), there("c.ttf")]);
    }

    #[test]
    fn ways_lead_back_to_the_files() {
        let root = if cfg!(windows) { "D:/" } else { "/" };
        let at = |path: &str| Path::new(root).join(path);
        for (folder, file, way) in [
            ("films/voyage", "films/voyage/medias/a.mp4", "medias/a.mp4"),
            ("films/voyage", "rushes/a.mp4", "../../rushes/a.mp4"),
            ("films", "films/a.mp4", "a.mp4"),
        ] {
            assert_eq!(way_to(&at(folder), &at(file)).as_deref(), Some(way));
            let followed = follow(&at(folder), way);
            assert!(followed.components().eq(at(file).components()), "{followed:?}");
        }
        assert_eq!(way_to(&at("films"), Path::new("a.mp4")), None);
        if cfg!(windows) {
            assert_eq!(way_to(Path::new("D:/films"), Path::new("E:/a.mp4")), None);
            assert_eq!(way_to(Path::new("D:/Films"), Path::new("d:\\films\\a.mp4")).as_deref(), Some("a.mp4"));
        }
    }
}
