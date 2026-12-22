//! Vegas Pro keyboard shortcuts.

use std::time::Instant;

use egui::text_selection::LabelSelectionState;
use egui::{Event, Key, Modifiers};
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
    Cut,
    Copy,
    /// `Ctrl+V`: paste the copied events at the cursor.
    Paste,
    /// `Ctrl+Shift+V`: open the "Coller les attributs" window.
    PasteAttributes,
    Duplicate,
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
///
/// `Ctrl+C`, `Ctrl+X` and `Ctrl+V` are not here: they never arrive as keys
/// (see [`clipboard_actions`]).
const BINDINGS: [(Modifiers, Key, Action); 42] = [
    (Modifiers::ALT, Key::OpenBracket, Action::TrimStart),
    (Modifiers::ALT, Key::CloseBracket, Action::TrimEnd),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S, Action::File(FileAction::SaveAs)),
    (Modifiers::COMMAND, Key::S, Action::File(FileAction::Save)),
    (Modifiers::COMMAND, Key::O, Action::File(FileAction::Open)),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z, Action::Redo),
    (Modifiers::COMMAND, Key::Z, Action::Undo),
    (Modifiers::COMMAND, Key::Y, Action::Redo),
    (Modifiers::COMMAND, Key::A, Action::SelectAll),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::V, Action::PasteAttributes),
    (Modifiers::COMMAND, Key::D, Action::Duplicate),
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
    let mut actions = clipboard_actions(ctx);
    ctx.input_mut(|input| {
        let pressed = BINDINGS.iter().filter(|(modifiers, key, _)| input.consume_key(*modifiers, *key));
        actions.extend(pressed.map(|binding| binding.2));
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

/// Cut, copy and paste. The window system turns their shortcuts into events of
/// their own, and announces a paste only when its clipboard holds a text or
/// an image; what it holds does not matter here, the copied events are kept
/// by the editor.
fn clipboard_actions(ctx: &egui::Context) -> Vec<Action> {
    // Text selected with the mouse in a panel is what the user wants to copy.
    let text_selected =
        ctx.plugin_opt::<LabelSelectionState>().is_some_and(|selection| selection.lock().has_selection());
    let mut actions = Vec::new();
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            let action = match event {
                Event::Cut if !text_selected => Action::Cut,
                Event::Copy if !text_selected => Action::Copy,
                Event::Paste(_) | Event::PasteImage(_) => Action::Paste,
                _ => return true,
            };
            actions.push(action);
            false
        });
    });
    actions
}

pub fn run(editor: &mut Editor, action: Action, now: Instant) {
    match action {
        // Run by the application, which owns the file dialogs.
        Action::File(_) => {}
        Action::Undo => editor.undo(),
        Action::Redo => editor.redo(),
        Action::SelectAll => editor.select_all(),
        Action::Cut => editor.cut_selection(),
        Action::Copy => {
            editor.copy_selection();
        }
        Action::Paste => editor.paste_at_cursor(now),
        Action::PasteAttributes => editor.ask_attributes(),
        Action::Duplicate => editor.duplicate_selection(),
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
        assert!(position(Action::PasteAttributes) < position(Action::ToggleEnvelopes));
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

    /// Run one frame with `events`, with or without a focused text field.
    fn frame(ctx: &egui::Context, editor: &mut Editor, events: Vec<Event>, typing: bool) -> String {
        let mut text = "titre".to_owned();
        let input = egui::RawInput { events, ..Default::default() };
        let output = ctx.run_ui(input, |ui| {
            if typing {
                ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("field"))).request_focus();
            }
            handle(ui.ctx(), editor, Instant::now());
        });
        output.drop_without_applying_deltas();
        text
    }

    #[test]
    fn clipboard_events_drive_the_timeline_unless_text_is_being_edited() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        editor.generate_test_clips();
        editor.select_all();
        let count = |editor: &Editor| editor.project.all_events().count();
        let paste = || Event::Paste("whatever".to_owned());

        frame(&ctx, &mut editor, vec![Event::Copy], false);
        frame(&ctx, &mut editor, vec![paste()], false);
        assert_eq!(count(&editor), 16);
        // The pasted events are selected: cutting removes them, pasting brings them back.
        frame(&ctx, &mut editor, vec![Event::Cut], false);
        assert_eq!(count(&editor), 8);
        frame(&ctx, &mut editor, vec![paste()], false);
        assert_eq!(count(&editor), 16);

        // In a text field the same keys are about the text.
        frame(&ctx, &mut editor, vec![], true);
        let text = frame(&ctx, &mut editor, vec![paste()], true);
        assert!(text.contains("whatever"), "{text}");
        frame(&ctx, &mut editor, vec![Event::Cut], true);
        assert_eq!(count(&editor), 16);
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
