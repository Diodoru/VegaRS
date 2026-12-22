//! VegaRS: non-linear video editor.

// No console window behind the application in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::panic::catch_unwind(vegars_ui::run) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(error)) => {
            vegars_ui::show_failure(Some(&error));
            ExitCode::FAILURE
        }
        // The report was written when the panic happened.
        Err(_) => {
            vegars_ui::show_failure(None);
            ExitCode::FAILURE
        }
    }
}
