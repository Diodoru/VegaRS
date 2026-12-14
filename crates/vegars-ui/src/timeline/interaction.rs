//! Mouse gestures on the timeline, turned into undoable edits.
//!
//! While a drag is in progress the pending edit is applied to a *copy* of
//! the project (cheap, tracks are shared copy-on-write) which is what gets
//! painted. The real project and the undo history only change once, when
//! the mouse button is released.

use std::collections::HashSet;

use egui::{Modifiers, Pos2};
use vegars_core::{Edit, EventId, Project, Time};

use super::hit::{hit_test, Hit, Zone};
use super::layout::Layout;
use crate::editor::Editor;
use crate::snap;

#[derive(Clone, Debug)]
enum Drag {
    Move {
        ids: Vec<EventId>,
        /// The dragged events and their group members: they do not snap to themselves.
        moving: HashSet<EventId>,
        origin_start: Time,
        origin_track: usize,
        length: Time,
        /// Time between the start of the grabbed event and the grab point.
        grab_offset: Time,
    },
    Edge {
        id: EventId,
        left: bool,
    },
    Fade {
        id: EventId,
        fade_in: bool,
    },
    TimeSelect {
        anchor: Time,
    },
}

#[derive(Default)]
pub struct Interaction {
    drag: Option<Drag>,
    /// Edit that will be committed if the drag ends now.
    pending: Option<Edit>,
    /// Project with the pending edit applied, for painting.
    preview: Option<Project>,
    /// Position the pending edit is magnetically snapped to.
    pub snap_line: Option<Time>,
}

impl Interaction {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn is_moving_events(&self) -> bool {
        matches!(self.drag, Some(Drag::Move { .. }))
    }

    /// The project to paint: the drag preview if there is one.
    pub fn project<'a>(&'a self, editor: &'a Editor) -> &'a Project {
        self.preview.as_ref().unwrap_or(&editor.project)
    }

    /// Start a drag at `pos`.
    pub fn begin(&mut self, editor: &mut Editor, layout: &Layout, pos: Pos2, modifiers: Modifiers) {
        self.cancel();
        let Some(hit) = hit_test(&editor.project, layout, &editor.view, pos) else {
            let targets = editor.snap_targets(&HashSet::new(), true);
            let (anchor, _) = editor.snap_time(layout.x_to_time(&editor.view, pos.x), &targets);
            self.drag = Some(Drag::TimeSelect { anchor });
            return;
        };
        let Some(event) = editor.project.event(hit.event) else { return };
        let (start, length) = (event.start, event.length);
        self.drag = Some(match hit.zone {
            Zone::Body => {
                if !editor.is_selected(hit.event) {
                    if modifiers.command || modifiers.shift {
                        editor.add_to_selection(hit.event);
                    } else {
                        editor.select_only(hit.event);
                    }
                }
                let ids = editor.selection().to_vec();
                let moving = editor.project.expand_groups(&ids).into_iter().collect();
                Drag::Move {
                    ids,
                    moving,
                    origin_start: start,
                    origin_track: hit.track_index,
                    length,
                    grab_offset: layout.x_to_time(&editor.view, pos.x) - start,
                }
            }
            Zone::LeftEdge => Drag::Edge { id: hit.event, left: true },
            Zone::RightEdge => Drag::Edge { id: hit.event, left: false },
            Zone::FadeIn => Drag::Fade { id: hit.event, fade_in: true },
            Zone::FadeOut => Drag::Fade { id: hit.event, fade_in: false },
        });
    }

    /// Follow the pointer during a drag.
    pub fn update(&mut self, editor: &mut Editor, layout: &Layout, pos: Pos2, modifiers: Modifiers) {
        let Some(drag) = self.drag.clone() else { return };
        let pointer_time = layout.x_to_time(&editor.view, pos.x);
        self.snap_line = None;

        let edit = match drag {
            Drag::TimeSelect { anchor } => {
                let targets = editor.snap_targets(&HashSet::new(), false);
                let (time, snapped) = editor.snap_time(pointer_time, &targets);
                self.snap_line = snapped;
                editor.time_selection = (time != anchor).then_some((anchor.min(time), anchor.max(time)));
                editor.cursor = time;
                return;
            }
            Drag::Move { ids, moving, origin_start, origin_track, length, grab_offset } => {
                let desired = (pointer_time - grab_offset).max(Time::ZERO);
                let targets = editor.snap_targets(&moving, true);
                let start = match snap::snap_span(desired, length, &targets, editor.snap_threshold()) {
                    Some((start, target)) => {
                        self.snap_line = Some(target);
                        start
                    }
                    None => editor.quantize(desired),
                };
                let track_count = editor.project.tracks.len();
                let track_delta = layout
                    .track_at(&editor.view, pos.y, track_count)
                    .map_or(0, |index| index as i32 - origin_track as i32);
                let moved =
                    |track_delta| Edit::MoveEvents { ids: ids.clone(), delta: start - origin_start, track_delta };
                // A move to an incompatible track falls back to a move along the same track.
                let edit = moved(track_delta);
                if track_delta != 0 && edit.apply(&mut editor.project.clone()).is_err() {
                    moved(0)
                } else {
                    edit
                }
            }
            Drag::Edge { id, left } => {
                let targets = editor.snap_targets(&HashSet::from([id]), true);
                let (time, snapped) = editor.snap_time(pointer_time, &targets);
                self.snap_line = snapped;
                match (left, modifiers.command) {
                    (true, false) => Edit::TrimStart { id, new_start: time },
                    (true, true) => Edit::StretchStart { id, new_start: time },
                    (false, false) => Edit::TrimEnd { id, new_end: time },
                    (false, true) => Edit::Stretch { id, new_end: time },
                }
            }
            Drag::Fade { id, fade_in } => {
                let Some(event) = editor.project.event(id) else { return };
                let (start, end) = (event.start, event.end());
                let targets = editor.snap_targets(&HashSet::from([id]), true);
                let (time, snapped) = editor.snap_time(pointer_time.clamp(start, end), &targets);
                self.snap_line = snapped;
                if fade_in {
                    Edit::SetFadeIn { id, length: time - start }
                } else {
                    Edit::SetFadeOut { id, length: end - time }
                }
            }
        };

        let mut preview = editor.project.clone();
        if edit.apply(&mut preview).is_ok() {
            self.preview = Some(preview);
            self.pending = Some(edit);
        } else {
            // Not applicable right now (for instance a stretch beyond 4x):
            // keep showing the last valid state.
            self.snap_line = None;
        }
    }

    /// End the drag and commit its edit as a single undo step.
    pub fn finish(&mut self, editor: &mut Editor) {
        if let Some(edit) = self.pending.take() {
            editor.apply(edit);
        }
        self.cancel();
    }

    /// Abandon the drag without changing the project.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
}

/// What hovering `hit` would let the user drag, for the mouse cursor.
pub fn cursor_for(hit: Option<Hit>) -> egui::CursorIcon {
    match hit.map(|hit| hit.zone) {
        Some(Zone::LeftEdge | Zone::RightEdge) => egui::CursorIcon::ResizeHorizontal,
        Some(Zone::FadeIn) => egui::CursorIcon::ResizeNeSw,
        Some(Zone::FadeOut) => egui::CursorIcon::ResizeNwSe,
        Some(Zone::Body) | None => egui::CursorIcon::Default,
    }
}

#[cfg(test)]
mod tests {
    use egui::{pos2, vec2, Rect};
    use vegars_core::{EventSpec, OverlapKind, TrackKind};

    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// Two video tracks and an audio track at 10 px/s; lanes are 76 px high.
    fn fixture() -> (Editor, Layout) {
        let mut editor = Editor::default();
        editor.project.add_track(TrackKind::Video, "Vidéo 2");
        editor.view.pixels_per_second = 10.0;
        let layout = Layout::new(Rect::from_min_size(pos2(0.0, 0.0), vec2(1214.0, 600.0)));
        (editor, layout)
    }

    fn add(editor: &mut Editor, track_index: usize, start: f64, length: f64) -> EventId {
        let track = editor.project.tracks[track_index].id;
        let spec = EventSpec {
            name: "clip".into(),
            media: None,
            start: secs(start),
            length: secs(length),
            source_offset: Time::ZERO,
        };
        editor.project.add_event(track, spec).unwrap()
    }

    /// Screen position of a time (seconds) on a track, `y` pixels into its lane.
    fn at(layout: &Layout, editor: &Editor, seconds: f64, track_index: usize, y: f32) -> Pos2 {
        let lane = layout.lane(&editor.view, track_index);
        pos2(layout.time_to_x(&editor.view, secs(seconds)), lane.top() + y)
    }

    type Spot = (f64, usize, f32);

    fn begin(interaction: &mut Interaction, editor: &mut Editor, layout: &Layout, spot: Spot, modifiers: Modifiers) {
        let pos = at(layout, editor, spot.0, spot.1, spot.2);
        interaction.begin(editor, layout, pos, modifiers);
    }

    fn update(interaction: &mut Interaction, editor: &mut Editor, layout: &Layout, spot: Spot, modifiers: Modifiers) {
        let pos = at(layout, editor, spot.0, spot.1, spot.2);
        interaction.update(editor, layout, pos, modifiers);
    }

    fn span(project: &Project, id: EventId) -> (f64, f64) {
        let event = project.event(id).unwrap();
        (event.start.as_secs_f64(), event.end().as_secs_f64())
    }

    #[test]
    fn dragging_a_body_moves_the_event_on_release_only() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (22.0, 0, 40.0), NONE);

        assert!(editor.is_selected(id));
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
        assert_eq!(span(interaction.project(&editor), id), (17.0, 27.0));

        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (17.0, 27.0));
        assert_eq!(editor.undo_label().as_deref(), Some("Déplacer"));
        assert!(!interaction.is_dragging());
    }

    #[test]
    fn cancelling_a_drag_leaves_no_trace() {
        let (mut editor, layout) = fixture();
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (40.0, 0, 40.0), NONE);
        interaction.cancel();

        assert_eq!(span(interaction.project(&editor), id), (10.0, 20.0));
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn a_moved_event_snaps_to_its_neighbour_and_can_overlap_into_a_crossfade() {
        let (mut editor, layout) = fixture();
        let first = add(&mut editor, 0, 0.0, 10.0);
        let second = add(&mut editor, 0, 20.0, 10.0);
        let mut interaction = Interaction::default();

        // Dropped 0.4 s (4 px) short of the neighbour: magnetised onto its end.
        begin(&mut interaction, &mut editor, &layout, (25.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.4, 0, 40.0), NONE);
        assert_eq!(interaction.snap_line, Some(secs(10.0)));
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, second), (10.0, 20.0));
        assert!(editor.project.tracks[0].overlaps().is_empty());

        // Dragged further left, well past the snapping distance: automatic crossfade.
        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (12.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        let overlaps = editor.project.tracks[0].overlaps();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].kind, OverlapKind::Crossfade);
        assert_eq!((overlaps[0].outgoing, overlaps[0].incoming), (first, second));
        assert_eq!((overlaps[0].start, overlaps[0].end), (secs(7.0), secs(10.0)));
    }

    #[test]
    fn snapping_off_only_quantizes_to_frames() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        add(&mut editor, 0, 0.0, 10.0);
        let second = add(&mut editor, 0, 20.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (25.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.4, 0, 40.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(interaction.snap_line, None);
        assert_eq!(span(&editor.project, second), (10.4, 20.4));
    }

    #[test]
    fn events_move_to_another_track_of_the_same_kind_only() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.0, 1, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.track_index_of_event(id), Some(1));

        // Over the audio track: the event stays on its track but still follows horizontally.
        begin(&mut interaction, &mut editor, &layout, (15.0, 1, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (18.0, 2, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(editor.project.track_index_of_event(id), Some(1));
        assert_eq!(span(&editor.project, id), (13.0, 23.0));
    }

    #[test]
    fn edges_trim_and_ctrl_stretches() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (19.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (16.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (10.0, 16.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 1.0);

        begin(&mut interaction, &mut editor, &layout, (15.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (13.0, 0, 40.0), Modifiers::COMMAND);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (10.0, 13.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 2.0);

        begin(&mut interaction, &mut editor, &layout, (10.2, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (11.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);
        assert_eq!(span(&editor.project, id), (11.0, 13.0));
        assert_eq!(editor.project.event(id).unwrap().source_offset, secs(2.0));
    }

    #[test]
    fn a_stretch_beyond_the_limit_keeps_the_last_valid_preview() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (19.8, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), Modifiers::COMMAND);
        update(&mut interaction, &mut editor, &layout, (10.5, 0, 40.0), Modifiers::COMMAND);
        interaction.finish(&mut editor);

        assert_eq!(span(&editor.project, id), (10.0, 15.0));
        assert_eq!(editor.project.event(id).unwrap().rate, 2.0);
    }

    #[test]
    fn corner_handles_set_fades() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let id = add(&mut editor, 0, 10.0, 10.0);
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (10.3, 0, 5.0), NONE);
        update(&mut interaction, &mut editor, &layout, (13.0, 0, 30.0), NONE);
        interaction.finish(&mut editor);
        begin(&mut interaction, &mut editor, &layout, (19.7, 0, 5.0), NONE);
        update(&mut interaction, &mut editor, &layout, (18.0, 0, 30.0), NONE);
        interaction.finish(&mut editor);

        let event = editor.project.event(id).unwrap();
        assert_eq!((event.fade_in.length, event.fade_out.length), (secs(3.0), secs(2.0)));
        assert_eq!(span(&editor.project, id), (10.0, 20.0));
    }

    #[test]
    fn dragging_empty_space_makes_a_time_selection() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (30.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (12.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(editor.time_selection, Some((secs(12.0), secs(30.0))));
        assert_eq!(editor.cursor, secs(12.0));
        assert_eq!(editor.undo_label(), None);
    }

    #[test]
    fn grouped_events_follow_the_dragged_one() {
        let (mut editor, layout) = fixture();
        editor.snapping = false;
        let picture = add(&mut editor, 0, 10.0, 10.0);
        let sound = add(&mut editor, 2, 10.0, 10.0);
        editor.apply(Edit::Group { ids: vec![picture, sound] });
        let mut interaction = Interaction::default();

        begin(&mut interaction, &mut editor, &layout, (15.0, 0, 40.0), NONE);
        update(&mut interaction, &mut editor, &layout, (20.0, 0, 40.0), NONE);
        interaction.finish(&mut editor);

        assert_eq!(span(&editor.project, sound), (15.0, 25.0));
    }
}
