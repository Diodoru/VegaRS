//! Right-click menu of a point of an envelope, or of the line leaving it: how
//! the value goes from this point to the next.

use egui::Ui;
use vegars_core::{Edit, EnvelopeKind, EnvelopePoint, EventId, FadeCurve, Time, TrackId};

use super::envelope::EnvelopeHit;
use super::menus::entry;
use crate::editor::Editor;
use crate::panels::transitions::curve_name;

/// The envelopes shown on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvelopeRef {
    /// The level of an event.
    Level(EventId),
    Velocity(EventId),
    Track(TrackId, EnvelopeKind),
}

/// A point of an envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointRef {
    pub envelope: EnvelopeRef,
    pub index: usize,
    /// The point itself was clicked, rather than the line after it.
    pub on_point: bool,
}

impl EnvelopeRef {
    fn points(self, editor: &Editor) -> Option<&[EnvelopePoint]> {
        Some(match self {
            EnvelopeRef::Level(id) => &editor.project.event(id)?.envelope,
            EnvelopeRef::Velocity(id) => &editor.project.event(id)?.velocity,
            EnvelopeRef::Track(track, kind) => editor.project.track(track)?.envelope(kind)?.points(),
        })
    }

    /// The point `part` designates at the timeline position `time`.
    pub fn point(self, editor: &Editor, part: EnvelopeHit, time: Time) -> Option<PointRef> {
        let points = self.points(editor)?;
        let origin = match self {
            EnvelopeRef::Level(id) | EnvelopeRef::Velocity(id) => editor.project.event(id)?.start,
            EnvelopeRef::Track(..) => Time::ZERO,
        };
        let (index, on_point) = match part {
            EnvelopeHit::Point(index) => (index, true),
            EnvelopeHit::Line => (points.partition_point(|point| point.time <= time - origin).checked_sub(1)?, false),
        };
        // Nothing changes after the last point.
        let useful = index < points.len() && (on_point || index + 1 < points.len());
        useful.then_some(PointRef { envelope: self, index, on_point })
    }

    fn set(self, index: usize, point: EnvelopePoint) -> Edit {
        let index = Some(index);
        match self {
            EnvelopeRef::Level(id) => Edit::SetEnvelopePoint { id, index, point },
            EnvelopeRef::Velocity(id) => Edit::SetVelocityPoint { id, index, point },
            EnvelopeRef::Track(track, kind) => Edit::SetTrackEnvelopePoint { track, kind, index, point },
        }
    }

    fn remove(self, index: usize) -> Edit {
        match self {
            EnvelopeRef::Level(id) => Edit::RemoveEnvelopePoint { id, index },
            EnvelopeRef::Velocity(id) => Edit::RemoveVelocityPoint { id, index },
            EnvelopeRef::Track(track, kind) => Edit::RemoveTrackEnvelopePoint { track, kind, index },
        }
    }
}

pub fn menu(ui: &mut Ui, editor: &mut Editor, target: PointRef) {
    let PointRef { envelope, index, on_point } = target;
    let points = envelope.points(editor).unwrap_or_default();
    let last = index + 1 >= points.len();
    let Some(point) = points.get(index).copied() else {
        ui.close();
        return;
    };
    if !last {
        ui.label("Jusqu'au point suivant");
        for curve in FadeCurve::BETWEEN_POINTS {
            if ui.radio(point.curve == curve, curve_name(curve)).clicked() {
                editor.apply(envelope.set(index, EnvelopePoint { curve, ..point }));
                ui.close();
            }
        }
    }
    if on_point {
        if !last {
            ui.separator();
        }
        if entry(ui, "Supprimer le point", "") {
            editor.apply(envelope.remove(index));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_belongs_to_the_point_before_it() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let id = editor.project.tracks[0].events[1].id;
        let start = editor.project.event(id).unwrap().start;
        for (secs, value) in [(0, 1.0), (2, 0.5)] {
            let point = EnvelopePoint { time: Time::from_secs(secs), value, curve: FadeCurve::Linear };
            editor.apply(Edit::SetEnvelopePoint { id, index: None, point });
        }
        let level = EnvelopeRef::Level(id);
        let at = |editor: &Editor, part, secs| level.point(editor, part, start + Time::from_secs(secs));
        let line = PointRef { envelope: level, index: 0, on_point: false };
        assert_eq!(at(&editor, EnvelopeHit::Line, 1), Some(line));
        assert_eq!(at(&editor, EnvelopeHit::Line, 3), None, "nothing to shape after the last point");
        assert!(at(&editor, EnvelopeHit::Point(1), 2).unwrap().on_point);
        assert_eq!(at(&editor, EnvelopeHit::Point(7), 2), None);

        let point = level.points(&editor).unwrap()[0];
        editor.apply(level.set(0, EnvelopePoint { curve: FadeCurve::Hold, ..point }));
        let value = |secs| editor.project.event(id).unwrap().level_at(start + Time::from_secs(secs));
        assert_eq!((value(1), value(2)), (1.0, 0.5));
    }
}
