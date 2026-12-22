//! What happened, for when something goes wrong: a log file per day, and a
//! report for each crash.
//!
//! The application has no console, so nothing else would tell. Everything
//! stays on the machine (`%LOCALAPPDATA%\VegaRS\logs` on Windows); logs name
//! the files the user works with.

use std::backtrace::Backtrace;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tracing::level_filters::LevelFilter;
use tracing::Subscriber;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::Layer;

/// Days of logs kept.
const LOG_FILES: usize = 7;
/// Crash reports kept.
const REPORTS: usize = 10;
/// Environment variable to log more or less, such as `vegars_media=debug,wgpu_hal=info`.
pub const LOG_VARIABLE: &str = "VEGARS_LOG";

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// What is written: the news of VegaRS, and the problems of the libraries.
fn filter(setting: Option<&str>) -> Targets {
    let chosen = setting.and_then(|setting| setting.parse().ok());
    chosen.unwrap_or_else(|| {
        let ours = ["vegars", "vegars_core", "vegars_media", "vegars_render", "vegars_ui"];
        Targets::new().with_targets(ours.map(|name| (name, LevelFilter::INFO))).with_default(LevelFilter::WARN)
    })
}

/// Where the events go: a file per day in `dir`.
fn subscriber(dir: &Path, setting: Option<&str>) -> Option<impl Subscriber + Send + Sync> {
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("vegars")
        .filename_suffix("log")
        .max_log_files(LOG_FILES)
        .build(dir)
        .ok()?;
    let layer = tracing_subscriber::fmt::layer().with_writer(file).with_ansi(false).with_filter(filter(setting));
    Some(tracing_subscriber::registry().with(layer))
}

/// Current time, as in the logs, usable in a file name.
fn timestamp() -> String {
    let mut text = String::new();
    // Writing to a string cannot fail.
    let _ = SystemTime.format_time(&mut Writer::new(&mut text));
    let seconds = text.split('.').next().unwrap_or_default();
    seconds.replace(':', "-")
}

/// The report of the last crash, for the message shown to the user.
static LAST_REPORT: OnceLock<PathBuf> = OnceLock::new();

pub fn last_report() -> Option<&'static Path> {
    LAST_REPORT.get().map(PathBuf::as_path)
}

/// Write a crash report in `dir`, and forget the oldest ones.
fn write_report(dir: &Path, what: &str, place: &str) -> Option<PathBuf> {
    let mut report = String::new();
    let thread = std::thread::current();
    let _ = writeln!(report, "VegaRS {} ({} {})", version(), std::env::consts::OS, std::env::consts::ARCH);
    let _ = writeln!(report, "Date (UTC) : {}", timestamp());
    let _ = writeln!(report, "Thread : {}", thread.name().unwrap_or("?"));
    let _ = writeln!(report, "Position : {place}\nMessage : {what}\n\n{}", Backtrace::force_capture());
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("crash-{}-{}.txt", timestamp(), std::process::id()));
    std::fs::write(&path, report).ok()?;

    // Their names sort by date.
    let is_report =
        |path: &PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("crash-"));
    let mut reports: Vec<PathBuf> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).filter(is_report).collect();
    reports.sort();
    let extra = reports.len().saturating_sub(REPORTS);
    for old in &reports[..extra] {
        let _ = std::fs::remove_file(old);
    }
    Some(path)
}

/// Write a report in `dir` whenever a thread panics, besides what is done already.
fn install_panic_hook(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let payload = panic.payload();
        let text = payload.downcast_ref::<&str>().copied();
        let what = text.or(payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("?");
        let place = panic.location().map_or_else(|| "?".to_owned(), ToString::to_string);
        let report = write_report(&dir, what, &place);
        tracing::error!(place, report = ?report, "panic: {what}");
        if let Some(report) = report {
            let _ = LAST_REPORT.set(report);
        }
        previous(panic);
    }));
}

/// Start logging in `dir`. Without a folder that can be written, the
/// application runs all the same.
pub fn start(dir: Option<PathBuf>) {
    let Some(dir) = dir else { return };
    let setting = std::env::var(LOG_VARIABLE).ok();
    if let Some(subscriber) = subscriber(&dir, setting.as_deref()) {
        let _ = subscriber.try_init();
    }
    install_panic_hook(dir);
    tracing::info!(version = version(), "VegaRS starts");
}

/// Show `dir` in the file manager.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    let program = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(dir).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tells the test below, run in a process of its own, to crash.
    const CRASH_VARIABLE: &str = "VEGARS_TEST_CRASH_DIR";

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vegars-logs-{}-{name}", std::process::id()))
    }

    fn files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
        files.retain(|path| path.file_name().unwrap().to_str().unwrap().starts_with(prefix));
        files.sort();
        files
    }

    #[test]
    fn events_are_written_and_the_chatter_of_libraries_is_not() {
        let dir = folder("events");
        tracing::subscriber::with_default(subscriber(&dir, None).unwrap(), || {
            tracing::info!(target: "vegars_media", "un média illisible : été.mp4");
            tracing::info!(target: "wgpu_core", "nothing to see");
            tracing::warn!(target: "wgpu_core", "a real problem");
            tracing::debug!(target: "vegars_ui", "a detail");
        });
        let files = files(&dir, "vegars");
        let text = std::fs::read_to_string(&files[0]).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(files.len(), 1);
        assert!(text.contains("été.mp4") && text.contains("a real problem"), "{text}");
        assert!(!text.contains("nothing to see") && !text.contains("a detail"), "{text}");
    }

    #[test]
    fn the_filter_can_be_chosen_and_a_wrong_one_is_ignored() {
        let debug = filter(Some("vegars_media=debug"));
        assert!(debug.would_enable("vegars_media", &tracing::Level::DEBUG));
        let usual = filter(Some("=!?"));
        assert!(!usual.would_enable("vegars_media", &tracing::Level::DEBUG));
        assert!(usual.would_enable("vegars_media", &tracing::Level::INFO));
    }

    /// Not a test by itself: what [`a_crash_leaves_a_report_and_a_line_in_the_log`] runs.
    #[test]
    fn crash_when_asked_to() {
        let Some(dir) = std::env::var_os(CRASH_VARIABLE) else { return };
        start(Some(PathBuf::from(dir)));
        std::thread::Builder::new()
            .name("vegars-victim".to_owned())
            .spawn(|| panic!("le disque {} a disparu", "D:"))
            .unwrap()
            .join()
            .unwrap_err();
        assert!(last_report().is_some_and(Path::is_file));
    }

    #[test]
    fn a_crash_leaves_a_report_and_a_line_in_the_log() {
        let dir = folder("crash");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "logs::tests::crash_when_asked_to"])
            .env(CRASH_VARIABLE, &dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        let (reports, logs) = (files(&dir, "crash-"), files(&dir, "vegars"));
        assert_eq!((reports.len(), logs.len()), (1, 1));
        let report = std::fs::read_to_string(&reports[0]).unwrap();
        let log = std::fs::read_to_string(&logs[0]).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        for expected in ["le disque D: a disparu", "vegars-victim", "logs.rs:", version()] {
            assert!(report.contains(expected), "{expected} is not in:\n{report}");
        }
        assert!(log.contains("VegaRS starts") && log.contains("le disque D: a disparu"), "{log}");
    }

    #[test]
    fn only_the_last_reports_are_kept() {
        let dir = folder("many");
        std::fs::create_dir_all(&dir).unwrap();
        for day in 0..REPORTS + 5 {
            std::fs::write(dir.join(format!("crash-2020-01-{day:02}T00-00-00-1.txt")), "old").unwrap();
        }
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        let last = write_report(&dir, "encore", "ici").unwrap();
        let left = files(&dir, "crash-");
        assert!(dir.join("notes.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((left.len(), left.last()), (REPORTS, Some(&last)));
    }
}
