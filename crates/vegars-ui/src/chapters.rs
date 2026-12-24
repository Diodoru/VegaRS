//! The markers as the chapters of a YouTube video, ready for its description.

use vegars_core::{Project, Time};

use crate::editor::Editor;

/// What YouTube asks for, or it ignores all the chapters.
const FEWEST: usize = 3;
const SHORTEST: i64 = 10;

/// Chapters of a video, with the second each starts at.
fn chapters(project: &Project) -> Vec<(i64, String)> {
    let end = project.duration();
    let mut markers: Vec<_> = project.markers.iter().filter(|marker| marker.time < end).collect();
    markers.sort_by_key(|marker| marker.time);
    let mut chapters: Vec<(i64, String)> = Vec::new();
    for marker in markers {
        let second = marker.time.as_secs_f64() as i64;
        // The first one has to be at the very beginning.
        if chapters.is_empty() && second > 0 {
            chapters.push((0, "Introduction".to_owned()));
        }
        let title = match marker.label.trim() {
            "" => format!("Chapitre {}", chapters.len() + 1),
            label => label.to_owned(),
        };
        chapters.push((second, title));
    }
    chapters
}

/// `1:02:03`, or `2:03` in the first hour.
fn timestamp(second: i64) -> String {
    let (hours, minutes, seconds) = (second / 3600, second / 60 % 60, second % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Why YouTube would ignore `chapters` of a video of `duration`, if it would.
fn refusal(chapters: &[(i64, String)], duration: Time) -> Option<String> {
    if chapters.len() < FEWEST {
        return Some(format!("YouTube en demande au moins {FEWEST}"));
    }
    let ends = chapters[1..].iter().map(|(second, _)| *second).chain([duration.as_secs_f64() as i64]);
    let short = chapters.iter().zip(ends).find(|((start, _), end)| end - start < SHORTEST);
    short.map(|((_, title), _)| format!("« {title} » dure moins de {SHORTEST} s, YouTube les ignorerait"))
}

impl Editor {
    /// Copy the markers as chapters. Times are those of a render of the whole
    /// project.
    pub fn copy_chapters(&mut self) {
        let chapters = chapters(&self.project);
        if chapters.is_empty() {
            self.status = "Aucun chapitre : posez des marqueurs sur la timeline".to_owned();
            return;
        }
        let lines: Vec<String> =
            chapters.iter().map(|(second, title)| format!("{} {title}", timestamp(*second))).collect();
        self.system_clipboard = Some(lines.join("\n"));
        self.status = match refusal(&chapters, self.project.duration()) {
            Some(reason) => format!("Chapitres copiés, mais {reason}"),
            None => format!("{} chapitres copiés : collez-les dans la description de la vidéo", chapters.len()),
        };
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::ops::add_marker;

    use super::*;

    /// The test clips, with markers.
    fn editor(markers: &[(f64, &str)]) -> Editor {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        for (time, label) in markers {
            add_marker(&mut editor.project, Time::from_secs_f64(*time), *label).unwrap();
        }
        editor
    }

    #[test]
    fn times_are_written_as_youtube_reads_them() {
        assert_eq!(
            [0, 9, 75, 3599, 3600, 7384].map(timestamp),
            ["0:00", "0:09", "1:15", "59:59", "1:00:00", "2:03:04"]
        );
    }

    #[test]
    fn the_first_chapter_starts_at_zero() {
        let mut later = editor(&[(12.7, ""), (5.0, "Départ")]);
        later.copy_chapters();
        assert_eq!(later.system_clipboard.as_deref(), Some("0:00 Introduction\n0:05 Départ\n0:12 Chapitre 3"));
        assert!(later.status.contains("« Introduction » dure moins de 10 s"), "{}", later.status);

        // A marker in the very first second is the first chapter.
        let mut first = editor(&[(0.4, "Départ")]);
        first.copy_chapters();
        assert_eq!(first.system_clipboard.as_deref(), Some("0:00 Départ"));
        assert!(first.status.contains("au moins 3"), "{}", first.status);
    }

    #[test]
    fn markers_past_the_end_are_not_chapters() {
        let mut editor = editor(&[(100_000.0, "Notes")]);
        editor.copy_chapters();
        assert!(editor.system_clipboard.is_none() && editor.status.contains("Aucun chapitre"));
    }

    #[test]
    fn enough_long_chapters_are_not_refused() {
        let titles = |seconds: &[i64]| seconds.iter().map(|second| (*second, "x".to_owned())).collect::<Vec<_>>();
        assert_eq!(refusal(&titles(&[0, 10, 20]), Time::from_secs(30)), None);
        // The last one counts too.
        assert!(refusal(&titles(&[0, 10, 20]), Time::from_secs(29)).is_some());
        assert!(refusal(&titles(&[0, 9, 20]), Time::from_secs(60)).is_some());
    }
}
