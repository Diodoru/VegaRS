//! Markers and regions in the bar above the ruler: what the pointer is on,
//! their right-click menu and the field that renames them.

use std::collections::HashSet;
use std::time::Instant;

use egui::text::{CCursor, CCursorRange};
use egui::{pos2, vec2, FontId, Pos2, Rect, Ui};
use vegars_core::{Edit, Marker, MarkerId, Project, Region, RegionId, Time};

use super::layout::Layout;
use super::menus::entry;
use super::view::TimelineView;
use crate::editor::Editor;
use crate::snap;

/// Width of the numbered flag of a marker.
const FLAG_WIDTH: f32 = 14.0;
/// Text size of the numbers and labels.
pub const FONT_SIZE: f32 = 10.0;
/// Average width of a character at that size, to know where labels end.
const CHAR_WIDTH: f32 = 5.5;
/// How far inside a region its edges can be grabbed, and how far outside.
const EDGE_INSIDE: f32 = 5.0;
const EDGE_OUTSIDE: f32 = 3.0;
/// Width of the field that renames a marker or a region.
const FIELD_WIDTH: f32 = 150.0;

/// A marker or a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    Marker(MarkerId),
    Region(RegionId),
}

/// The part of a marker or region under the pointer. Markers only have a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Body,
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkHit {
    pub mark: Mark,
    pub part: Part,
}

impl Mark {
    /// Start and end; the same time twice for a marker.
    pub fn span(self, project: &Project) -> Option<(Time, Time)> {
        match self {
            Mark::Marker(id) => project.markers.iter().find(|m| m.id == id).map(|m| (m.time, m.time)),
            Mark::Region(id) => project.regions.iter().find(|r| r.id == id).map(|r| (r.start, r.end)),
        }
    }

    pub fn label(self, project: &Project) -> Option<&str> {
        match self {
            Mark::Marker(id) => project.markers.iter().find(|m| m.id == id).map(|m| m.label.as_str()),
            Mark::Region(id) => project.regions.iter().find(|r| r.id == id).map(|r| r.label.as_str()),
        }
    }

    fn rename(self, label: String) -> Edit {
        match self {
            Mark::Marker(id) => Edit::RenameMarker { id, label },
            Mark::Region(id) => Edit::RenameRegion { id, label },
        }
    }

    fn delete(self) -> Edit {
        match self {
            Mark::Marker(id) => Edit::RemoveMarker { id },
            Mark::Region(id) => Edit::RemoveRegion { id },
        }
    }
}

impl MarkHit {
    /// The edit that brings what was grabbed to a new place.
    pub fn place_at(self, start: Time, end: Time) -> Edit {
        match (self.mark, self.part) {
            (Mark::Marker(id), _) => Edit::MoveMarker { id, time: start },
            (Mark::Region(id), Part::Body) => Edit::MoveRegion { id, start },
            (Mark::Region(id), _) => Edit::SetRegionRange { id, start, end },
        }
    }
}

/// The numbered flag of a marker.
pub fn flag_rect(layout: &Layout, view: &TimelineView, marker: &Marker) -> Rect {
    let (bar, x) = (layout.marker_bar, layout.time_to_x(view, marker.time));
    Rect::from_min_max(pos2(x, bar.top() + 1.0), pos2(x + FLAG_WIDTH, bar.bottom() - 2.0))
}

pub fn region_rect(layout: &Layout, view: &TimelineView, region: &Region) -> Rect {
    let bar = layout.marker_bar;
    let (left, right) = (layout.time_to_x(view, region.start), layout.time_to_x(view, region.end));
    Rect::from_min_max(pos2(left, bar.top() + 1.0), pos2(right, bar.bottom() - 1.0))
}

/// The marker or region under `pos`, in the marker bar. Flags come first,
/// then the labels of the markers, then the regions they are painted over.
pub fn hit(project: &Project, layout: &Layout, view: &TimelineView, pos: Pos2) -> Option<MarkHit> {
    if !layout.marker_bar.contains(pos) {
        return None;
    }
    let on_flag = |marker: &&Marker| flag_rect(layout, view, marker).x_range().contains(pos.x);
    let on_label = |marker: &&Marker| {
        let flag = flag_rect(layout, view, marker);
        let width = marker.label.chars().count() as f32 * CHAR_WIDTH;
        !marker.label.is_empty() && flag.right() <= pos.x && pos.x <= flag.right() + 3.0 + width
    };
    let mut markers = project.markers.iter().rev();
    if let Some(marker) = markers.clone().find(on_flag).or_else(|| markers.find(on_label)) {
        return Some(MarkHit { mark: Mark::Marker(marker.id), part: Part::Body });
    }

    // Between two regions that touch, the one the pointer is inside of wins.
    let distance = |region: &Region| {
        let span = region_rect(layout, view, region).x_range();
        (span.min - pos.x).max(pos.x - span.max).max(0.0)
    };
    let region = project
        .regions
        .iter()
        .rev()
        .filter(|region| distance(region) <= EDGE_OUTSIDE)
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
    let rect = region_rect(layout, view, region);
    // Short regions keep room in the middle to be moved.
    let edge = EDGE_INSIDE.min(rect.width() / 4.0);
    let part = if pos.x < rect.left() + edge {
        Part::Start
    } else if pos.x > rect.right() - edge {
        Part::End
    } else {
        Part::Body
    };
    Some(MarkHit { mark: Mark::Region(region.id), part })
}

/// Mouse cursor over (or while dragging) a part of a marker or region.
pub fn cursor_for(part: Part, dragging: bool) -> egui::CursorIcon {
    match part {
        Part::Start | Part::End => egui::CursorIcon::ResizeHorizontal,
        Part::Body if dragging => egui::CursorIcon::Grabbing,
        Part::Body => egui::CursorIcon::Grab,
    }
}

impl Editor {
    /// Snap targets for a drag of `mark`, which does not attract itself.
    pub fn snap_targets_for_mark(&self, mark: Mark) -> Vec<Time> {
        if !self.snapping {
            return Vec::new();
        }
        let mut others = self.project.clone();
        // A mark that is already gone attracts nothing either.
        mark.delete().apply(&mut others).ok();
        snap::collect_targets(&others, &HashSet::new(), Some(self.cursor))
    }

    /// Give `mark` a new label, unless it already has it. An empty label
    /// leaves only the number.
    pub fn rename_mark(&mut self, mark: Mark, label: &str) {
        let label = label.trim();
        if mark.label(&self.project).is_some_and(|current| current != label) {
            self.apply(mark.rename(label.to_owned()));
        }
    }

    pub fn delete_mark(&mut self, mark: Mark) {
        self.apply(mark.delete());
    }
}

/// Right-click menu of a marker or region. Returns whether it is to be renamed.
pub fn menu(ui: &mut Ui, editor: &mut Editor, mark: Mark, now: Instant) -> bool {
    let Some((start, end)) = mark.span(&editor.project) else {
        ui.close();
        return false;
    };
    let rename = entry(ui, "Renommer...", "");
    match mark {
        Mark::Marker(_) => {
            if entry(ui, "Aller au marqueur", "") {
                editor.seek(now, start);
            }
        }
        Mark::Region(_) => {
            if entry(ui, "Aller au début de la région", "") {
                editor.seek(now, start);
            }
            if entry(ui, "Aller à la fin de la région", "") {
                editor.seek(now, end);
            }
        }
    }
    ui.separator();
    let delete = match mark {
        Mark::Marker(_) => "Supprimer le marqueur",
        Mark::Region(_) => "Supprimer la région",
    };
    if entry(ui, delete, "") {
        editor.delete_mark(mark);
    }
    rename
}

/// A marker or region being renamed in place.
pub struct Rename {
    mark: Mark,
    text: String,
    /// The field got the keyboard, on its first frame.
    focused: bool,
}

impl Rename {
    pub fn new(project: &Project, mark: Mark) -> Option<Self> {
        mark.label(project).map(|label| Self { mark, text: label.to_owned(), focused: false })
    }

    /// Show the field over the label. Enter or a click elsewhere validates,
    /// Escape gives up. Returns whether it is still open.
    pub fn show(&mut self, ui: &mut Ui, editor: &mut Editor, layout: &Layout) -> bool {
        // Deleted meanwhile, for instance by an undo.
        let Some((start, _)) = self.mark.span(&editor.project) else { return false };
        let bar = layout.marker_bar;
        let after_number = layout.time_to_x(&editor.view, start) + FLAG_WIDTH;
        let left = after_number.clamp(bar.left(), (bar.right() - FIELD_WIDTH).max(bar.left()));
        let rect = Rect::from_min_size(pos2(left, bar.top()), vec2(FIELD_WIDTH, bar.height()));
        let field = egui::TextEdit::singleline(&mut self.text)
            .id_salt(self.mark)
            .font(FontId::proportional(FONT_SIZE + 1.0))
            .margin(egui::Margin::symmetric(3, 1))
            .desired_width(FIELD_WIDTH)
            .hint_text("Nom");
        let response = ui.put(rect, field);
        if !self.focused {
            response.request_focus();
            // Typing replaces the current label.
            let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
            let end = CCursor::new(self.text.chars().count());
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::default(), end)));
            state.store(ui.ctx(), response.id);
            self.focused = true;
            return true;
        }
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            return false;
        }
        if response.lost_focus() {
            editor.rename_mark(self.mark, &self.text);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use vegars_core::ops;

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    /// 10 px/s, the time axis starting at x = 214.
    fn fixture() -> (Editor, Layout) {
        let mut editor = Editor::default();
        editor.view.pixels_per_second = 10.0;
        let layout = Layout::for_project(Rect::from_min_size(Pos2::ZERO, vec2(1214.0, 600.0)), &editor.project);
        (editor, layout)
    }

    /// What is under a point of the marker bar, `x` pixels after time zero.
    fn at(editor: &Editor, layout: &Layout, x: f32) -> Option<(Mark, Part)> {
        let pos = pos2(layout.tracks.left() + x, layout.marker_bar.center().y);
        hit(&editor.project, layout, &editor.view, pos).map(|hit| (hit.mark, hit.part))
    }

    #[test]
    fn markers_are_grabbed_by_their_flag_or_their_label() {
        let (mut editor, layout) = fixture();
        let plain = Mark::Marker(ops::add_marker(&mut editor.project, secs(10.0), "").unwrap());
        let named = Mark::Marker(ops::add_marker(&mut editor.project, secs(20.0), "refrain").unwrap());
        let close = Mark::Marker(ops::add_marker(&mut editor.project, secs(23.0), "").unwrap());

        assert_eq!(at(&editor, &layout, 105.0), Some((plain, Part::Body)));
        assert_eq!(at(&editor, &layout, 120.0), None);
        assert_eq!(at(&editor, &layout, 205.0), Some((named, Part::Body)));
        assert_eq!(at(&editor, &layout, 220.0), Some((named, Part::Body)));
        // A flag painted over the label of its neighbour can still be grabbed.
        assert_eq!(at(&editor, &layout, 235.0), Some((close, Part::Body)));
        // Only in the marker bar: below, the ruler makes time selections.
        let on_ruler = pos2(layout.tracks.left() + 105.0, layout.ruler.center().y);
        assert_eq!(hit(&editor.project, &layout, &editor.view, on_ruler), None);
    }

    #[test]
    fn regions_are_moved_by_the_middle_and_resized_by_the_edges() {
        let (mut editor, layout) = fixture();
        let first = Mark::Region(ops::add_region(&mut editor.project, secs(10.0), secs(20.0), "").unwrap());
        let second = Mark::Region(ops::add_region(&mut editor.project, secs(20.0), secs(30.0), "").unwrap());
        let short = Mark::Region(ops::add_region(&mut editor.project, secs(50.0), secs(50.8), "").unwrap());

        assert_eq!(at(&editor, &layout, 95.0), None);
        assert_eq!(at(&editor, &layout, 98.0), Some((first, Part::Start)));
        assert_eq!(at(&editor, &layout, 102.0), Some((first, Part::Start)));
        assert_eq!(at(&editor, &layout, 150.0), Some((first, Part::Body)));
        // Where two regions touch, each side belongs to its own region.
        assert_eq!(at(&editor, &layout, 198.0), Some((first, Part::End)));
        assert_eq!(at(&editor, &layout, 202.0), Some((second, Part::Start)));
        // Eight pixels wide: it can still be moved.
        assert_eq!(at(&editor, &layout, 504.0), Some((short, Part::Body)));
        assert_eq!(at(&editor, &layout, 507.0), Some((short, Part::End)));

        // A marker at the start of a region leaves it its outer edge.
        let marker = Mark::Marker(ops::add_marker(&mut editor.project, secs(10.0), "").unwrap());
        assert_eq!(at(&editor, &layout, 102.0), Some((marker, Part::Body)));
        assert_eq!(at(&editor, &layout, 98.0), Some((first, Part::Start)));
    }

    #[test]
    fn renaming_and_deleting_go_through_the_history() {
        let (mut editor, _) = fixture();
        let id = ops::add_marker(&mut editor.project, secs(1.0), "intro").unwrap();
        let mark = Mark::Marker(id);

        editor.rename_mark(mark, " intro ");
        assert_eq!(editor.undo_label(), None);
        editor.rename_mark(mark, "outro");
        assert_eq!(editor.undo_label().as_deref(), Some("Renommer le marqueur"));
        editor.rename_mark(mark, "");
        assert_eq!(mark.label(&editor.project), Some(""));
        editor.undo();
        assert_eq!(mark.label(&editor.project), Some("outro"));

        editor.delete_mark(mark);
        assert_eq!(mark.span(&editor.project), None);
        editor.rename_mark(mark, "gone");
        assert_eq!(editor.undo_label().as_deref(), Some("Supprimer le marqueur"));
        editor.undo();
        assert_eq!(mark.span(&editor.project), Some((secs(1.0), secs(1.0))));
    }

    #[test]
    fn a_mark_does_not_attract_itself_but_its_neighbours_do() {
        let (mut editor, _) = fixture();
        let marker = Mark::Marker(ops::add_marker(&mut editor.project, secs(5.0), "").unwrap());
        let region = Mark::Region(ops::add_region(&mut editor.project, secs(8.0), secs(9.0), "").unwrap());
        editor.cursor = secs(3.0);

        assert_eq!(editor.snap_targets_for_mark(marker), vec![Time::ZERO, secs(3.0), secs(8.0), secs(9.0)]);
        assert_eq!(editor.snap_targets_for_mark(region), vec![Time::ZERO, secs(3.0), secs(5.0)]);
        editor.toggle_snapping();
        assert!(editor.snap_targets_for_mark(marker).is_empty());
    }
}
