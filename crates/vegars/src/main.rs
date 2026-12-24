//! VegaRS: non-linear video editor.

// No console window behind the application in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    // Also tells that the libraries shipped with the application are there:
    // without them it does not get this far.
    let mut arguments = std::env::args_os().skip(1).peekable();
    if arguments.peek().is_some_and(|argument| argument == "--version") {
        println!("VegaRS {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    // The files to open, wherever they are named from.
    let files = arguments.map(|file| std::path::absolute(&file).unwrap_or(file.into())).collect();
    match std::panic::catch_unwind(|| vegars_ui::run(files)) {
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
