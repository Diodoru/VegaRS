//! What a render is made of: the whole project, the loop region, or a file for
//! each region.

use std::path::{Path, PathBuf};

use vegars_core::{Region, Time};

use crate::editor::Editor;
use crate::snapshot::clean_name;

/// Longest label of a region in the name of its file, in characters.
const LONGEST_LABEL: usize = 80;

/// What the user wants rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Project,
    /// The time selection.
    Loop,
    /// Each region, to its own file.
    Regions,
}

impl Scope {
    /// What it comes to now: without a selection or a region, the project.
    pub fn now(self, editor: &Editor) -> Self {
        match self {
            Scope::Loop if editor.time_selection.is_none() => Scope::Project,
            Scope::Regions if editor.project.regions.is_empty() => Scope::Project,
            scope => scope,
        }
    }
}

/// A file to render, with the part of the timeline it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub path: PathBuf,
    pub range: (Time, Time),
}

/// The files to render for `scope`, when the user chose `path`: next to it and
/// named after it for regions, in the order of the timeline.
pub fn parts(editor: &Editor, scope: Scope, path: &Path) -> Vec<Part> {
    let whole = |range| vec![Part { path: path.to_owned(), range }];
    let parts = match scope.now(editor) {
        Scope::Project => whole((Time::ZERO, editor.project.duration())),
        Scope::Loop => whole(editor.time_selection.unwrap_or_default()),
        Scope::Regions => {
            let mut regions: Vec<&Region> = editor.project.regions.iter().collect();
            regions.sort_by_key(|region| (region.start, region.end));
            let named = |(index, region): (usize, &Region)| Part {
                path: path.with_file_name(region_file(path, index + 1, &region.label)),
                range: (region.start, region.end),
            };
            regions.into_iter().enumerate().map(named).collect()
        }
    };
    parts.into_iter().filter(|part| part.range.0 < part.range.1).collect()
}

fn region_file(path: &Path, number: usize, label: &str) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let label: String = clean_name(label).chars().take(LONGEST_LABEL).collect();
    let label = match label.trim_matches([' ', '.']) {
        "" => String::new(),
        label => format!(" {label}"),
    };
    format!("{stem} - {number:02}{label}.mp4")
}

#[cfg(test)]
mod tests {
    use vegars_core::ops::add_region;

    use super::*;

    fn secs(seconds: i64) -> Time {
        Time::from_secs(seconds)
    }

    #[test]
    fn the_range_is_the_project_or_the_loop_region() {
        let mut editor = Editor::default();
        let path = Path::new("C:/rendus/film.mp4");
        assert_eq!(parts(&editor, Scope::Project, path), []);

        editor.generate_test_clips();
        let part = |range| vec![Part { path: path.to_owned(), range }];
        let whole = part((Time::ZERO, editor.project.duration()));
        assert_eq!(parts(&editor, Scope::Project, path), whole);
        // Without a selection or a region, it is the whole project.
        assert_eq!(parts(&editor, Scope::Loop, path), whole);
        assert_eq!(parts(&editor, Scope::Regions, path), whole);

        editor.time_selection = Some((secs(2), secs(5)));
        assert_eq!(parts(&editor, Scope::Loop, path), part((secs(2), secs(5))));
        assert_eq!(parts(&editor, Scope::Project, path), whole);
    }

    #[test]
    fn each_region_has_its_file() {
        let mut editor = Editor::default();
        for (start, end, label) in [(20, 30, "Fin : \"merci\" ?"), (0, 5, ""), (5, 20, " Le trajet. ")] {
            add_region(&mut editor.project, secs(start), secs(end), label).unwrap();
        }
        let parts = parts(&editor, Scope::Regions, Path::new("C:/rendus/film.mp4"));
        let names: Vec<_> = parts.iter().map(|part| part.path.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["film - 01.mp4", "film - 02 Le trajet.mp4", "film - 03 Fin - -merci- -.mp4"]);
        assert!(parts.iter().all(|part| part.path.parent() == Some(Path::new("C:/rendus"))));
        let ranges: Vec<_> = parts.iter().map(|part| part.range).collect();
        assert_eq!(ranges, [(secs(0), secs(5)), (secs(5), secs(20)), (secs(20), secs(30))]);
    }
}
