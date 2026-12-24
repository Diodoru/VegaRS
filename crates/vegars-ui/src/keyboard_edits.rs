//! Editing from the keyboard: removing a stretch of time, going from cut to
//! cut, nudging, selecting what follows.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use vegars_core::{ops, Edit, Time};

use crate::editor::Editor;

/// Merges the nudges of the same events into a single undo step.
const NUDGE: u64 = 0x4E55_4447_4500_0000;

impl Editor {
    /// `Delete` on a time selection: remove what it holds on every track. With
    /// `close`, what follows comes back.
    pub(crate) fn remove_time_selection(&mut self, close: bool) {
        let Some((from, to)) = self.time_selection else { return };
        let label = if close { "Supprimer la plage et refermer" } else { "Supprimer la plage" };
        if self.apply_with(label, move |project| ops::remove_range(project, from, to, close)) && close {
            // That time is no more.
            self.time_selection = None;
            self.cursor = from;
        }
    }

    /// `Ctrl+Delete`: delete the selection and close the gap, whatever the state
    /// of auto-ripple.
    pub fn delete_and_close(&mut self) {
        if self.is_range_chosen() {
            self.remove_time_selection(true);
            return;
        }
        let ids = self.selection().to_vec();
        self.apply_with("Supprimer et refermer", move |project| ops::delete_events_and_close(project, &ids));
    }

    /// Go to the next place where an event starts or ends, or the previous one.
    pub fn go_to_cut(&mut self, now: Instant, forward: bool) {
        let from = self.playhead(now);
        // The ends of a picture and of its sound can be a hair apart.
        let near = self.half_a_frame();
        let edges = self.project.all_events().flat_map(|event| [event.start, event.end()]).chain([Time::ZERO]);
        let found = if forward {
            edges.filter(|edge| *edge > from + near).min()
        } else {
            edges.filter(|edge| *edge < from - near).max()
        };
        match found {
            Some(edge) => self.seek(now, edge),
            None => self.status = "Aucune coupe de ce côté".to_owned(),
        }
    }

    fn half_a_frame(&self) -> Time {
        Time::from_ticks(self.project.settings.frame_rate.frame_duration().ticks() / 2)
    }

    /// Move the selected events by a number of frames.
    pub fn nudge(&mut self, frames: i64) {
        let ids = self.selection().to_vec();
        if ids.is_empty() {
            self.status = "Aucun événement sélectionné".to_owned();
            return;
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        let mut hasher = DefaultHasher::new();
        (NUDGE, sorted).hash(&mut hasher);
        // Rounded down: an event that starts a tick after its frame is missing in it.
        let delta = -Time::from_frames(-frames, self.project.settings.frame_rate);
        self.apply_live(Edit::MoveEvents { ids, delta, track_delta: 0 }, hasher.finish());
    }

    /// Select every event that starts at the cursor or after it.
    pub fn select_to_end(&mut self, now: Instant) {
        // Whole files end between two frames: the cursor can be on the first
        // picture of an event that starts a hair before.
        let from = self.playhead(now) - self.half_a_frame();
        let ids: Vec<_> = self.project.all_events().filter(|event| event.start >= from).map(|event| event.id).collect();
        self.status = format!("{} événement(s) sélectionné(s) jusqu'à la fin", ids.len());
        self.set_selection(ids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// The test clips: pictures and sounds at 0-6, 6-10, 11-19 and 17.5 s on.
    fn editor() -> Editor {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor
    }

    #[test]
    fn in_out_and_delete_remove_a_range_in_one_step() {
        let now = Instant::now();
        for (close, starts) in [(false, vec![0.0, 4.0]), (true, vec![0.0, 2.0])] {
            let mut editor = editor();
            let before = editor.project.clone();
            // A clip was selected, as clicking on the timeline does.
            editor.select_all();
            editor.cursor = secs(2.0);
            editor.mark_in(now);
            editor.cursor = secs(4.0);
            editor.mark_out(now);
            if close {
                editor.delete_and_close();
            } else {
                editor.delete_selection();
            }
            let events = &editor.project.tracks[0].events;
            assert_eq!(
                events[..2].iter().map(|event| event.start).collect::<Vec<_>>(),
                [secs(starts[0]), secs(starts[1])]
            );
            assert_eq!(editor.time_selection.is_none(), close);
            editor.undo();
            assert_eq!(editor.project, before);
        }
    }

    #[test]
    fn a_nudged_event_is_shown_from_its_first_frame_at_any_rate() {
        // Rates whose frames are not a whole number of ticks.
        for rate in [vegars_core::FrameRate::new(283, 10), vegars_core::FrameRate::new(165, 1)] {
            let mut editor = editor();
            editor.project.settings.frame_rate = rate;
            let last = editor.project.tracks[0].events[3].id;
            editor.project.event_mut(last).unwrap().start = Time::from_frames(1000, rate);
            editor.select_only(last);
            for (frames, now_at) in [(1, 1001), (-1, 1000), (10, 1010), (-3, 1007)] {
                editor.nudge(frames);
                let event = editor.project.event(last).unwrap();
                let first = Time::from_frames(now_at, rate);
                assert!(event.contains(first) && first - event.start < Time::from_ticks(10), "{rate:?} at {now_at}");
            }
        }
    }

    #[test]
    fn a_selected_clip_is_what_is_deleted() {
        let mut editor = editor();
        editor.time_selection = Some((secs(2.0), secs(4.0)));
        let first = editor.project.tracks[0].events[0].id;
        editor.select_only(first);
        editor.delete_and_close();
        assert_eq!(editor.project.all_events().count(), 6);
        assert_eq!(editor.project.tracks[0].events[0].start, Time::ZERO, "the next clip took its place");
        assert!(!editor.project.auto_ripple && editor.time_selection.is_some());
        // A key held a little too long takes nothing more away.
        editor.delete_selection();
        editor.delete_and_close();
        assert_eq!(editor.project.all_events().count(), 6);
    }

    #[test]
    fn the_cursor_goes_from_cut_to_cut() {
        let now = Instant::now();
        let mut editor = editor();
        let mut visited = Vec::new();
        for forward in [true, true, true, false] {
            editor.go_to_cut(now, forward);
            visited.push(editor.cursor.as_secs_f64());
        }
        let edge = |event: usize| editor.project.tracks[0].events[event].start.as_secs_f64();
        let end = editor.project.tracks[0].events[1].end().as_secs_f64();
        assert_eq!(visited, [edge(1), end, edge(2), end]);
    }

    #[test]
    fn nudges_of_the_same_events_are_undone_together() {
        let mut editor = editor();
        let last = editor.project.tracks[0].events[3].id;
        let start = |editor: &Editor| editor.project.event(last).unwrap().start;
        let before = start(&editor);
        editor.select_only(last);
        for frames in [1, 1, 10, -1] {
            editor.nudge(frames);
        }
        assert_eq!(start(&editor), before + Time::from_frames(11, editor.project.settings.frame_rate));
        editor.undo();
        assert_eq!(start(&editor), before);
    }

    #[test]
    fn nudges_of_another_selection_are_another_undo_step() {
        let mut editor = editor();
        let ids: Vec<_> = editor.project.tracks[0].events.iter().map(|event| event.id).collect();
        // As many events, and the same first one.
        editor.set_selection(vec![ids[0], ids[2]]);
        editor.nudge(10);
        let nudged = editor.project.clone();
        editor.set_selection(vec![ids[3], ids[0]]);
        editor.nudge(1);
        // The same ones, selected in another order.
        editor.set_selection(vec![ids[0], ids[3]]);
        editor.nudge(1);
        editor.undo();
        assert_eq!(editor.project, nudged);
    }

    #[test]
    fn nudges_are_one_step_with_the_effects_in_sight_too() {
        let mut editor = editor();
        let last = editor.project.tracks[0].events[3].id;
        editor.select_only(last);
        let before = editor.project.clone();
        let ctx = egui::Context::default();
        for _ in 0..5 {
            editor.nudge(1);
            let shown = ctx.run_ui(Default::default(), |ui| {
                crate::panels::video_fx::show(ui, &mut editor, Instant::now());
            });
            shown.drop_without_applying_deltas();
        }
        editor.undo();
        assert_eq!(editor.project, before);
    }

    #[test]
    fn everything_from_the_cursor_on_is_selected() {
        let mut editor = editor();
        editor.cursor = editor.project.tracks[0].events[1].start;
        editor.select_to_end(Instant::now());
        assert_eq!(editor.selection().len(), 6);
    }

    #[test]
    fn the_clip_at_the_cursor_is_selected_even_between_two_frames() {
        let mut editor = Editor::default();
        let track = editor.project.tracks[0].id;
        let mut add = |start: f64, length: f64| {
            let (start, length) = (secs(start), secs(length));
            let spec =
                vegars_core::EventSpec { name: "clip".into(), media: None, start, length, source_offset: Time::ZERO };
            editor.project.add_event(track, spec).unwrap()
        };
        let ids = [add(0.0, 12.345), add(12.345, 10.0), add(22.345, 10.0)];
        // Right on the cut, then on the first picture of the clip.
        for cursor in [12.345, 12.36] {
            editor.cursor = secs(cursor);
            editor.select_to_end(Instant::now());
            assert_eq!(editor.selection(), &ids[1..], "from {cursor}");
        }
        editor.cursor = secs(12.4);
        editor.select_to_end(Instant::now());
        assert_eq!(editor.selection(), &ids[2..]);
    }
}
