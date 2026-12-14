//! VegaRS: non-linear video editor.

// No console window behind the application in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    match vegars_ui::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VegaRS could not start: {error}");
            ExitCode::FAILURE
        }
    }
}
