//! Vegas Pro keyboard shortcuts.

use std::time::Instant;

use egui::{Key, Modifiers};
use vegars_core::Time;

use crate::editor::Editor;
use crate::transport::Direction;

/// File commands. They need native dialogs, so the application runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAction {
    Open,
    Save,
    SaveAs,
    /// "Rendre en tant que...": export the project to a video file.
    Render,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    File(FileAction),
    Undo,
    Redo,
    SelectAll,
    ToggleAutoRipple,
    ToggleSnapping,
    ToggleEnvelopes,
    ToggleLoop,
    Split,
    /// `Alt+[`: trim the start of the selected events to the cursor.
    TrimStart,
    /// `Alt+]`: trim their end to the cursor.
    TrimEnd,
    Delete,
    Group,
    Ungroup,
    Marker,
    Region,
    GoToMarker(u32),
    PlayReturn,
    PlayStay,
    ShuttleReverse,
    Pause,
    ShuttleForward,
    StepFrames(i64),
    GoToStart,
    GoToEnd,
    Zoom(f64),
}

/// Shortcuts in matching order. Combinations with modifiers come first:
/// egui matches modifiers loosely, so `Ctrl+L` would otherwise also be `L`.
const BINDINGS: [(Modifiers, Key, Action); 40] = [
    (Modifiers::ALT, Key::OpenBracket, Action::TrimStart),
    (Modifiers::ALT, Key::CloseBracket, Action::TrimEnd),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S, Action::File(FileAction::SaveAs)),
    (Modifiers::COMMAND, Key::S, Action::File(FileAction::Save)),
    (Modifiers::COMMAND, Key::O, Action::File(FileAction::Open)),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z, Action::Redo),
    (Modifiers::COMMAND, Key::Z, Action::Undo),
    (Modifiers::COMMAND, Key::Y, Action::Redo),
    (Modifiers::COMMAND, Key::A, Action::SelectAll),
    (Modifiers::COMMAND, Key::L, Action::ToggleAutoRipple),
    (Modifiers::NONE, Key::F8, Action::ToggleSnapping),
    (Modifiers::NONE, Key::V, Action::ToggleEnvelopes),
    (Modifiers::NONE, Key::Q, Action::ToggleLoop),
    (Modifiers::NONE, Key::S, Action::Split),
    (Modifiers::NONE, Key::Delete, Action::Delete),
    (Modifiers::NONE, Key::G, Action::Group),
    (Modifiers::NONE, Key::U, Action::Ungroup),
    (Modifiers::NONE, Key::M, Action::Marker),
    (Modifiers::NONE, Key::R, Action::Region),
    (Modifiers::NONE, Key::Space, Action::PlayReturn),
    (Modifiers::NONE, Key::Enter, Action::PlayStay),
    (Modifiers::NONE, Key::J, Action::ShuttleReverse),
    (Modifiers::NONE, Key::K, Action::Pause),
    (Modifiers::NONE, Key::L, Action::ShuttleForward),
    (Modifiers::NONE, Key::ArrowLeft, Action::StepFrames(-1)),
    (Modifiers::NONE, Key::ArrowRight, Action::StepFrames(1)),
    (Modifiers::NONE, Key::Home, Action::GoToStart),
    (Modifiers::NONE, Key::End, Action::GoToEnd),
    (Modifiers::NONE, Key::ArrowUp, Action::Zoom(1.25)),
    (Modifiers::NONE, Key::ArrowDown, Action::Zoom(0.8)),
    (Modifiers::NONE, Key::Num1, Action::GoToMarker(1)),
    (Modifiers::NONE, Key::Num2, Action::GoToMarker(2)),
    (Modifiers::NONE, Key::Num3, Action::GoToMarker(3)),
    (Modifiers::NONE, Key::Num4, Action::GoToMarker(4)),
    (Modifiers::NONE, Key::Num5, Action::GoToMarker(5)),
    (Modifiers::NONE, Key::Num6, Action::GoToMarker(6)),
    (Modifiers::NONE, Key::Num7, Action::GoToMarker(7)),
    (Modifiers::NONE, Key::Num8, Action::GoToMarker(8)),
    (Modifiers::NONE, Key::Num9, Action::GoToMarker(9)),
    (Modifiers::NONE, Key::Num0, Action::GoToMarker(10)),
];

/// Read this frame's shortcuts and run them. Does nothing while a text
/// field has the keyboard. File commands are returned to the caller.
pub fn handle(ctx: &egui::Context, editor: &mut Editor, now: Instant) -> Vec<FileAction> {
    if ctx.egui_wants_keyboard_input() {
        return Vec::new();
    }
    let actions: Vec<Action> = ctx.input_mut(|input| {
        BINDINGS
            .iter()
            .filter(|(modifiers, key, _)| input.consume_key(*modifiers, *key))
            .map(|binding| binding.2)
            .collect()
    });
    let mut file_actions = Vec::new();
    for action in actions {
        match action {
            Action::File(file_action) => file_actions.push(file_action),
            other => run(editor, other, now),
        }
    }
    file_actions
}

pub fn run(editor: &mut Editor, action: Action, now: Instant) {
    match action {
        // Run by the application, which owns the file dialogs.
        Action::File(_) => {}
        Action::Undo => editor.undo(),
        Action::Redo => editor.redo(),
        Action::SelectAll => editor.select_all(),
        Action::ToggleAutoRipple => editor.toggle_auto_ripple(),
        Action::ToggleSnapping => editor.toggle_snapping(),
        Action::ToggleEnvelopes => editor.toggle_envelopes(),
        Action::ToggleLoop => editor.toggle_loop(),
        Action::Split => editor.split(now),
        Action::TrimStart => editor.trim_to_cursor(now, true),
        Action::TrimEnd => editor.trim_to_cursor(now, false),
        Action::Delete => editor.delete_selection(),
        Action::Group => editor.group_selection(),
        Action::Ungroup => editor.ungroup_selection(),
        Action::Marker => editor.add_marker(now),
        Action::Region => editor.add_region(),
        Action::GoToMarker(number) => editor.go_to_marker(now, number),
        Action::PlayReturn => editor.toggle_play_return(now),
        Action::PlayStay => editor.toggle_play_stay(now),
        Action::ShuttleReverse => editor.shuttle(now, Direction::Reverse),
        Action::Pause => editor.pause(now),
        Action::ShuttleForward => editor.shuttle(now, Direction::Forward),
        Action::StepFrames(frames) => editor.step_frames(now, frames),
        Action::GoToStart => editor.seek(now, Time::ZERO),
        Action::GoToEnd => {
            let end = editor.project.duration();
            editor.seek(now, end);
        }
        Action::Zoom(factor) => {
            // Keyboard zoom keeps the cursor in place.
            let x = editor.view.time_to_x(editor.cursor);
            editor.view.zoom_around(x, factor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modified_shortcuts_are_matched_before_plain_keys() {
        let position = |wanted: Action| BINDINGS.iter().position(|binding| binding.2 == wanted).unwrap();
        assert!(position(Action::ToggleAutoRipple) < position(Action::ShuttleForward));
        assert!(position(Action::Redo) < position(Action::Undo));
        // Ctrl+Maj+S before Ctrl+S, itself before S.
        assert!(position(Action::File(FileAction::SaveAs)) < position(Action::File(FileAction::Save)));
        assert!(position(Action::File(FileAction::Save)) < position(Action::Split));
        let first_plain = BINDINGS.iter().position(|binding| binding.0 == Modifiers::NONE).unwrap();
        assert!(BINDINGS[first_plain..].iter().all(|binding| binding.0 == Modifiers::NONE));
    }

    #[test]
    fn no_key_is_bound_twice_with_the_same_modifiers() {
        for (index, a) in BINDINGS.iter().enumerate() {
            for b in &BINDINGS[index + 1..] {
                assert!(!(a.0 == b.0 && a.1 == b.1), "{:?} bound twice", a.1);
            }
        }
    }

    #[test]
    fn actions_drive_the_editor() {
        let mut editor = Editor::default();
        editor.generate_test_clips();
        let now = Instant::now();

        editor.cursor = Time::from_secs(3);
        run(&mut editor, Action::Split, now);
        assert_eq!(editor.project.all_events().count(), 10);
        run(&mut editor, Action::Undo, now);
        assert_eq!(editor.project.all_events().count(), 8);

        run(&mut editor, Action::Marker, now);
        run(&mut editor, Action::GoToStart, now);
        run(&mut editor, Action::GoToMarker(1), now);
        assert_eq!(editor.cursor, Time::from_secs(3));

        run(&mut editor, Action::ShuttleForward, now);
        run(&mut editor, Action::ShuttleForward, now);
        assert_eq!(editor.playback_rate(), 2.0);
        run(&mut editor, Action::Pause, now);
        assert!(!editor.is_playing());

        run(&mut editor, Action::ToggleAutoRipple, now);
        assert!(editor.project.auto_ripple);
        run(&mut editor, Action::StepFrames(1), now);
        assert_eq!(editor.cursor, Time::from_millis(3040));
    }
}
