//! Replacing events with the file they were rendered to, once it has been read.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vegars_core::ops::precompose::Precomposition;
use vegars_core::EventId;
use vegars_media::MediaInfo;

use crate::editor::Editor;
use crate::import;

#[derive(Default)]
pub struct Precompositions {
    /// Set when the selected events should be precomposed.
    pub requested: bool,
    /// Files just rendered, and the events each is to replace.
    waiting: Vec<(PathBuf, Precomposition)>,
}

impl Precompositions {
    /// Whether events are about to be replaced.
    pub fn are_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// The file at `path` cannot be read: its events stay.
    pub fn forget(&mut self, path: &Path) {
        self.waiting.retain(|(rendered, _)| rendered != path);
    }
}

impl Editor {
    /// `path` was rendered from `events`: replace them with it as soon as it
    /// has been read.
    pub fn precomposed(&mut self, path: PathBuf, events: Precomposition) {
        self.library.import(path.clone());
        self.precompositions.waiting.push((path, events));
    }

    /// The file at `path` has been read: put it in place of its events.
    pub(crate) fn finish_precompositions(&mut self, path: &Path, info: &MediaInfo) {
        let (mine, others): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.precompositions.waiting).into_iter().partition(|(rendered, _)| rendered == path);
        self.precompositions.waiting = others;
        for (path, events) in mine {
            self.replace_precomposed(&path, info, events);
        }
    }

    fn replace_precomposed(&mut self, path: &Path, info: &MediaInfo, events: Precomposition) {
        let name = path.file_stem().map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
        let known: HashSet<EventId> = self.project.all_events().map(|event| event.id).collect();
        let (file, info) = (path.to_owned(), info.clone());
        let done = self.apply_with("Précomposer", move |project| {
            let media = import::register_media(project, &file, &info);
            let stream = info.audio.first().map(|stream| stream.index);
            events.replace(project, &name, media, stream).map(|_| ())
        });
        if done {
            let created = self.project.all_events().map(|event| event.id).filter(|id| !known.contains(id)).collect();
            self.set_selection(created);
        } else {
            let path = path.display();
            self.status = format!("Précomposition gardée dans {path}, sans remplacer les événements : ils ont changé");
        }
    }
}
