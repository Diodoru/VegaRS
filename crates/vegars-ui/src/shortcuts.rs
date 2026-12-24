//! What keyboard shortcuts do. Which keys run what is in [`crate::shortcut_keys`].

use std::time::Instant;

use egui::text_selection::LabelSelectionState;
use egui::{Event, Key};
use vegars_core::Time;

use crate::editor::Editor;
use crate::shortcut_keys::Shortcut;
use crate::transport::Direction;
use crate::trimmer::Trimmer;

/// File commands. They need native dialogs, so the application runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAction {
    Open,
    Save,
    SaveAs,
    ImportSubtitles,
    ExportSubtitles,
    /// Add files to the project media.
    ImportMedia,
    /// Copy the project and its files to a folder.
    Collect,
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
    /// `Ctrl+Shift+U`: edit the events of a group one by one.
    ToggleIgnoreGroups,
    ToggleSnapping,
    ToggleEnvelopes,
    ToggleLoop,
    /// `I` / `O`: start or end the time selection at the cursor.
    MarkIn,
    MarkOut,
    /// `A`: place what is selected in the Trimmer at the cursor.
    InsertFromTrimmer,
    Split,
    /// `Alt+[`: trim the start of the selected events to the cursor.
    TrimStart,
    /// `Alt+]`: trim their end to the cursor.
    TrimEnd,
    /// Freeze the picture from the cursor to the end of its event.
    FreezeFrame,
    Delete,
    /// `Ctrl+Delete`: delete and close the gap.
    DeleteAndClose,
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
    /// Go to where an event starts or ends.
    PreviousCut,
    NextCut,
    /// Move the selected events by a number of frames.
    Nudge(i64),
    /// Select every event from the cursor on.
    SelectToEnd,
    /// Show the whole project in the timeline.
    ZoomToFit,
    /// Save the picture on the monitor.
    Snapshot,
    /// Render the selected events to a file that takes their place.
    Precompose,
    Zoom(f64),
}

/// Read this frame's shortcuts and run them, in the Trimmer when they are for
/// it. While a text field has the keyboard, they only save the project. File
/// commands are returned to the caller.
pub fn handle(ctx: &egui::Context, editor: &mut Editor, trimmer: &mut Trimmer, now: Instant) -> Vec<FileAction> {
    if editor.choosing_shortcut {
        return Vec::new();
    }
    let mut bindings = editor.keymap.bindings();
    let mut actions = Vec::new();
    if ctx.egui_wants_keyboard_input() {
        // Ctrl+S means nothing to a text. With Alt as well, it is AltGr: a character.
        bindings.retain(|(shortcut, action)| {
            let saves = matches!(action, Action::File(FileAction::Save | FileAction::SaveAs));
            saves && shortcut.ctrl && !shortcut.alt
        });
    } else {
        ctx.input_mut(|input| {
            let alt_gr = input.key_down(Key::AltRight) || input.key_released(Key::AltRight);
            input.events.iter_mut().for_each(|event| read_french_key(event, alt_gr, &bindings));
        });
        actions = clipboard_actions(ctx);
    }
    ctx.input_mut(|input| {
        let pressed = bindings.iter().filter(|(shortcut, _)| input.consume_key(shortcut.modifiers(), shortcut.key));
        actions.extend(pressed.map(|(_, action)| *action));
    });
    let mut file_actions = Vec::new();
    for action in actions {
        match action {
            Action::File(file_action) => file_actions.push(file_action),
            other if trimmer.run(editor, other, now) => {}
            other => run(editor, other, now),
        }
    }
    file_actions
}

/// Take a key of the digit row for its digit, whatever it types: without Shift,
/// a French keyboard has other characters there. Most are unknown to egui, which
/// does this itself; two are not. And take the brackets for Alt+[ and Alt+]: they
/// are typed with AltGr (`alt_gr` while it is held), and the window system does
/// not tell of Alt then. All stay what they are for the commands of `bindings`
/// they were given to.
fn read_french_key(event: &mut Event, alt_gr: bool, bindings: &[(Shortcut, Action)]) {
    let Event::Key { key, physical_key: Some(physical), modifiers, .. } = event else { return };
    let given = bindings.iter().any(|(shortcut, _)| *shortcut == Shortcut::new(*modifiers, *key));
    if !modifiers.is_none() || given {
        return;
    }
    match (*key, *physical) {
        (Key::Quote, Key::Num4) | (Key::Minus, Key::Num6) => *key = *physical,
        (Key::OpenBracket | Key::CloseBracket, _) if alt_gr => modifiers.alt = true,
        _ => {}
    }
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
        Action::ToggleIgnoreGroups => editor.toggle_ignore_groups(),
        Action::ToggleSnapping => editor.toggle_snapping(),
        Action::ToggleEnvelopes => editor.toggle_envelopes(),
        Action::ToggleLoop => editor.toggle_loop(),
        Action::MarkIn => editor.mark_in(now),
        Action::MarkOut => editor.mark_out(now),
        // Run by the Trimmer.
        Action::InsertFromTrimmer => {}
        Action::Split => editor.split(now),
        Action::TrimStart => editor.trim_to_cursor(now, true),
        Action::TrimEnd => editor.trim_to_cursor(now, false),
        Action::FreezeFrame => editor.freeze_frame(now),
        Action::Delete => editor.delete_selection(),
        Action::DeleteAndClose => editor.delete_and_close(),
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
        Action::PreviousCut => editor.go_to_cut(now, false),
        Action::NextCut => editor.go_to_cut(now, true),
        Action::Nudge(frames) => editor.nudge(frames),
        Action::SelectToEnd => editor.select_to_end(now),
        Action::ZoomToFit => editor.fit_timeline = true,
        Action::Snapshot => editor.snapshots.requested = true,
        // The application asks for the file.
        Action::Precompose => editor.precompositions.requested = true,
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

    /// Run one frame with `events`, with or without a focused text field.
    fn frame(ctx: &egui::Context, editor: &mut Editor, events: Vec<Event>, typing: bool) -> String {
        let mut text = "titre".to_owned();
        let input = egui::RawInput { events, ..Default::default() };
        let output = ctx.run_ui(input, |ui| {
            if typing {
                ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("field"))).request_focus();
            }
            handle(ui.ctx(), editor, &mut Trimmer::default(), Instant::now());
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
    fn the_project_can_be_saved_while_a_text_is_typed() {
        use egui::Modifiers;
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let mut text = "titre".to_owned();
        let mut press = |key, modifiers| {
            let press = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            let mut asked = Vec::new();
            for events in [vec![], vec![press]] {
                let output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    asked.extend(handle(ui.ctx(), &mut editor, &mut Trimmer::default(), Instant::now()));
                    ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("field"))).request_focus();
                });
                output.drop_without_applying_deltas();
            }
            (asked, editor.project.markers.len())
        };
        assert_eq!(press(Key::S, Modifiers::COMMAND), (vec![FileAction::Save], 0));
        assert_eq!(press(Key::S, Modifiers::COMMAND | Modifiers::SHIFT), (vec![FileAction::SaveAs], 0));
        // The other shortcuts are about the text.
        assert_eq!(press(Key::O, Modifiers::COMMAND), (vec![], 0));
        assert_eq!(press(Key::M, Modifiers::NONE), (vec![], 0));
    }

    #[test]
    fn the_digit_row_gives_digits_on_a_french_keyboard() {
        use egui::Modifiers;
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let mut press = |key, physical, modifiers| {
            let physical_key = Some(physical);
            editor.status.clear();
            let event = Event::Key { key, physical_key, pressed: true, repeat: false, modifiers };
            frame(&ctx, &mut editor, vec![event], false);
            editor.status.clone()
        };
        assert_eq!(press(Key::Quote, Key::Num4, Modifiers::NONE), "Pas de marqueur 4");
        assert_eq!(press(Key::Minus, Key::Num6, Modifiers::NONE), "Pas de marqueur 6");
        assert_eq!(press(Key::Minus, Key::Num6, Modifiers::COMMAND), "");
        // The arrows of the number pad are not digits.
        assert_eq!(press(Key::ArrowLeft, Key::Num4, Modifiers::NONE), "");
        // Nor a key the user gave to a command.
        let saved = crate::shortcut_keys::Saved::from([("marker".into(), vec!["Minus".into()])]);
        editor.keymap = crate::shortcut_keys::Keymap::from_saved(&saved);
        let (key, physical_key, modifiers) = (Key::Minus, Some(Key::Num6), Modifiers::NONE);
        frame(
            &ctx,
            &mut editor,
            vec![Event::Key { key, physical_key, pressed: true, repeat: false, modifiers }],
            false,
        );
        assert_eq!(editor.project.markers.len(), 1);
    }

    #[test]
    fn brackets_typed_with_alt_gr_trim_to_the_cursor() {
        use egui::Modifiers;
        let (start, cursor, end) = (Time::ZERO, Time::from_secs(2), Time::from_secs(6));
        // The start and the end of a clip after `key` was pressed, with AltGr or not.
        let trimmed = |alt_gr: bool, key, physical, modifiers, saved: &[(&str, &str)]| {
            let mut editor = Editor::default();
            editor.generate_test_clips();
            let id = editor.project.tracks[0].events[0].id;
            editor.select_only(id);
            editor.cursor = cursor;
            let saved = saved.iter().map(|(id, key)| ((*id).to_owned(), vec![(*key).to_owned()])).collect();
            editor.keymap = crate::shortcut_keys::Keymap::from_saved(&saved);
            let press = |key, physical, modifiers| {
                let physical_key = Some(physical);
                Event::Key { key, physical_key, pressed: true, repeat: false, modifiers }
            };
            // The window system tells of the key AltGr, but of no modifier.
            let held = alt_gr.then(|| press(Key::AltRight, Key::AltRight, Modifiers::NONE));
            let ctx = egui::Context::default();
            frame(&ctx, &mut editor, held.into_iter().collect(), false);
            frame(&ctx, &mut editor, vec![press(key, physical, modifiers)], false);
            let event = editor.project.event(id).unwrap();
            (event.start, event.end())
        };
        let none = Modifiers::NONE;
        assert_eq!(trimmed(true, Key::OpenBracket, Key::Num5, none, &[]), (cursor, end));
        assert_eq!(trimmed(true, Key::CloseBracket, Key::Minus, none, &[]), (start, cursor));
        // "^" and "$" are where an American keyboard has its brackets.
        assert_eq!(trimmed(false, Key::OpenBracket, Key::OpenBracket, Modifiers::ALT, &[]), (cursor, end));
        assert_eq!(trimmed(false, Key::OpenBracket, Key::OpenBracket, none, &[]), (start, end));
        // Another command was given the bracket alone.
        let given = [("trim_end", "OpenBracket")];
        assert_eq!(trimmed(true, Key::OpenBracket, Key::Num5, none, &given), (start, cursor));
    }

    #[test]
    fn keys_run_the_command_the_user_gave_them() {
        use egui::{Key, Modifiers};
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let press = |key, modifiers| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        frame(&ctx, &mut editor, vec![press(Key::L, Modifiers::COMMAND)], false);
        assert!(editor.project.auto_ripple && !editor.is_playing(), "Ctrl+L is not L");

        let saved = crate::shortcut_keys::Saved::from([("marker".into(), vec!["Alt+B".into()])]);
        editor.keymap = crate::shortcut_keys::Keymap::from_saved(&saved);
        frame(&ctx, &mut editor, vec![press(Key::M, Modifiers::NONE)], false);
        assert!(editor.project.markers.is_empty());
        // Nothing runs while the user is choosing a shortcut.
        editor.choosing_shortcut = true;
        frame(&ctx, &mut editor, vec![press(Key::B, Modifiers::ALT)], false);
        assert!(editor.project.markers.is_empty());
        editor.choosing_shortcut = false;
        frame(&ctx, &mut editor, vec![press(Key::B, Modifiers::ALT)], false);
        assert_eq!(editor.project.markers.len(), 1);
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
