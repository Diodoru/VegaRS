//! User preferences and working environment, kept in `config.json` in the
//! user's configuration folder (`%APPDATA%\VegaRS` on Windows).
//!
//! This is about the person and the machine, not about a project: the
//! explorer's default folder, view modes, the last export preset and the
//! arrangement of the panels. Projects are `.vrs` files (see
//! [`vegars_core::persist`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use vegars_media::{OutputDevice, ProxySize};

use crate::panels::explorer::ExplorerView;
use crate::panels::media::ViewMode;
use crate::render_dialog::EncodingChoice;
use crate::snapshot::SnapshotSettings;
use serde::{Deserialize, Serialize};

/// Number of panel layouts the user can save and recall.
pub const LAYOUT_SLOTS: usize = 3;
/// How often the configuration is checked for changes to write.
const CHECK_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    /// Folder the explorer starts in.
    pub default_dir: Option<PathBuf>,
    /// How the explorer shows folders.
    pub explorer_view: ExplorerView,
    /// How the project media are shown.
    pub media_view: ViewMode,
    /// Name of the last export preset used.
    pub export_preset: Option<String>,
    /// Encoder and bit rate or quality of the last export.
    pub export_encoding: EncodingChoice,
    /// Arrangement of the panels when the application was last used, as
    /// written by `dock::layout_to_text`.
    pub layout: Option<String>,
    /// Arrangements saved by the user from the View menu.
    pub saved_layouts: [Option<String>; LAYOUT_SLOTS],
    /// How pictures of the monitor are saved.
    pub snapshots: SnapshotSettings,
    /// Preview with proxies, and their size.
    pub use_proxies: bool,
    pub proxy_size: ProxySize,
    /// Never offer to adapt a project to its first video.
    pub keep_project_settings: bool,
    /// Where the sound goes; `None` for the default output of the system.
    pub audio_output: Option<OutputDevice>,
    /// The project being worked on, to find its backup after a crash.
    pub last_project: Option<PathBuf>,
    /// Shortcuts that are not the default ones, by command.
    pub shortcuts: crate::shortcut_keys::Saved,
}

/// Environment variable that moves the configuration folder, for a portable
/// installation or to try things without touching the usual settings.
pub const CONFIG_DIR_VARIABLE: &str = "VEGARS_CONFIG_DIR";

/// The configuration folder: `explicit` if given, the platform's otherwise.
fn resolve_config_dir(explicit: Option<std::ffi::OsString>, platform: Option<PathBuf>) -> Option<PathBuf> {
    match explicit.filter(|value| !value.is_empty()) {
        Some(explicit) => Some(PathBuf::from(explicit)),
        None => platform.map(|dir| dir.join("VegaRS")),
    }
}

/// Folder holding the files VegaRS keeps for the user.
pub fn config_dir() -> Option<PathBuf> {
    resolve_config_dir(std::env::var_os(CONFIG_DIR_VARIABLE), dirs::config_dir())
}

/// A folder of what stays on this machine: never in the roaming part of a
/// Windows profile, which is copied over the network.
fn resolve_local_dir(name: &str, explicit: Option<std::ffi::OsString>, platform: Option<PathBuf>) -> Option<PathBuf> {
    match explicit.filter(|value| !value.is_empty()) {
        Some(explicit) => Some(PathBuf::from(explicit).join(name)),
        None => platform.map(|dir| dir.join("VegaRS").join(name)),
    }
}

/// Folder holding what VegaRS can make again: decoded audio, waveforms and
/// proxies (`%LOCALAPPDATA%\VegaRS\cache` on Windows).
pub fn cache_dir() -> Option<PathBuf> {
    resolve_local_dir("cache", std::env::var_os(CONFIG_DIR_VARIABLE), dirs::cache_dir())
}

/// Folder of the logs and of the crash reports.
pub fn log_dir() -> Option<PathBuf> {
    resolve_local_dir("logs", std::env::var_os(CONFIG_DIR_VARIABLE), dirs::cache_dir())
}

/// Location of the configuration file.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.json"))
}

impl UserConfig {
    /// Read the configuration. A missing or unreadable file gives the
    /// defaults: preferences must never prevent the application from starting.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        // Serialising plain data to a string cannot fail.
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

/// Write `contents` to `path` through a temporary file, creating the folder.
pub fn write_atomically(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path)
}

/// What to write to `path` when the configuration of this window goes from
/// `before` to `after`: another window may have changed the rest of the file.
/// `None` when there is no file, or one that would be refused at the next start.
fn merged(path: &Path, before: &str, after: &str) -> Option<String> {
    let file = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<UserConfig>(&file).ok()?;
    let fields = |json: &str| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json).ok();
    let (mut file, before) = (fields(&file)?, fields(before)?);
    file.extend(fields(after)?.into_iter().filter(|(name, value)| before.get(name) != Some(value)));
    serde_json::to_string_pretty(&file).ok()
}

/// Keeps the configuration file up to date: it is rewritten when the
/// configuration has changed, checked at most every [`CHECK_INTERVAL`].
pub struct ConfigStore {
    path: Option<PathBuf>,
    /// The configuration as this window last read or wrote it.
    written: String,
    last_check: Instant,
}

impl ConfigStore {
    /// Load the configuration at `path` (`None`: nothing is read or written).
    pub fn open(path: Option<PathBuf>, now: Instant) -> (Self, UserConfig) {
        let config = path.as_deref().map(UserConfig::load).unwrap_or_default();
        (Self { path, written: config.to_json(), last_check: now }, config)
    }

    /// Whether it is time to look for changes again.
    pub fn is_due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_check) >= CHECK_INTERVAL
    }

    /// Have the project written at the next save, even if it did not change.
    pub fn forget_project(&mut self) {
        let written = serde_json::from_str::<UserConfig>(&self.written).unwrap_or_default();
        self.written = UserConfig { last_project: None, ..written }.to_json();
    }

    /// Write `config` if it differs from the file. Returns whether it was written.
    pub fn save_if_changed(&mut self, config: &UserConfig, now: Instant) -> bool {
        self.last_check = now;
        let json = config.to_json();
        let Some(path) = self.path.as_deref().filter(|_| json != self.written) else { return false };
        let contents = merged(path, &self.written, &json);
        // A failed write (read-only folder...) is retried at the next change.
        if write_atomically(path, contents.as_ref().unwrap_or(&json)).is_err() {
            return false;
        }
        self.written = json;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_dialog::RateChoice;

    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vegars-config-{}-{name}", std::process::id())).join("config.json")
    }

    fn sample() -> UserConfig {
        UserConfig {
            default_dir: Some(PathBuf::from("D:/captures OBS")),
            explorer_view: ExplorerView::Small,
            media_view: ViewMode::List,
            export_preset: Some("720p".to_owned()),
            export_encoding: EncodingChoice { encoder: Some("h264_nvenc".to_owned()), rate: RateChoice::Quality(23) },
            layout: Some("(tabs: [1, 2, 3])".to_owned()),
            saved_layouts: [None, Some("slot 2".to_owned()), None],
            snapshots: SnapshotSettings { folder: Some("D:/miniatures".into()), ..Default::default() },
            use_proxies: true,
            proxy_size: ProxySize::P720,
            keep_project_settings: true,
            audio_output: Some(OutputDevice { id: "wasapi:{1}".to_owned(), name: "Casque".to_owned() }),
            last_project: Some(PathBuf::from("D:/films/voyage.vrs")),
            shortcuts: [("split".to_owned(), vec!["Ctrl+B".to_owned()])].into(),
        }
    }

    #[test]
    fn the_configuration_survives_a_round_trip() {
        let path = temp_file("roundtrip");
        write_atomically(&path, &sample().to_json()).unwrap();
        let loaded = UserConfig::load(&path);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(loaded, sample());
    }

    #[test]
    fn missing_broken_or_partial_files_fall_back_to_defaults() {
        assert_eq!(UserConfig::load(Path::new("Z:/vegars/none/config.json")), UserConfig::default());

        let path = temp_file("broken");
        write_atomically(&path, "{ not json").unwrap();
        assert_eq!(UserConfig::load(&path), UserConfig::default());

        // A file from another version: unknown fields are ignored, missing ones take their default.
        write_atomically(&path, r#"{ "export_preset": "Source", "from_the_future": 42 }"#).unwrap();
        let partial = UserConfig::load(&path);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(partial, UserConfig { export_preset: Some("Source".to_owned()), ..Default::default() });
    }

    #[test]
    fn the_store_writes_only_what_changed_and_not_too_often() {
        let path = temp_file("store");
        let start = Instant::now();
        let (mut store, mut config) = ConfigStore::open(Some(path.clone()), start);
        assert_eq!(config, UserConfig::default());
        assert!(!store.is_due(start + Duration::from_millis(500)));
        assert!(store.is_due(start + CHECK_INTERVAL));

        // Nothing changed: nothing is written, not even the file.
        assert!(!store.save_if_changed(&config, start));
        assert!(!path.exists());

        config.default_dir = Some(PathBuf::from("C:/videos"));
        assert!(store.save_if_changed(&config, start));
        assert!(!store.save_if_changed(&config, start));
        assert_eq!(UserConfig::load(&path), config);

        // Reopening gives back what was saved.
        let (_, reloaded) = ConfigStore::open(Some(path.clone()), start);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(reloaded, config);
    }

    #[test]
    fn a_window_leaves_what_another_one_saved() {
        let path = temp_file("windows");
        let now = Instant::now();
        let [(mut store, mut first), (mut other_store, mut second)] =
            [(); 2].map(|()| ConfigStore::open(Some(path.clone()), now));
        first.shortcuts = sample().shortcuts;
        first.saved_layouts = sample().saved_layouts;
        assert!(store.save_if_changed(&first, now));
        second.last_project = sample().last_project;
        assert!(other_store.save_if_changed(&second, now));
        assert_eq!(UserConfig::load(&path), UserConfig { last_project: sample().last_project, ..first.clone() });

        // Back to the default ones: a change like any other.
        first.shortcuts.clear();
        assert!(store.save_if_changed(&first, now));
        assert_eq!(UserConfig::load(&path), UserConfig { last_project: sample().last_project, ..first });

        // Nothing to spare in a file that cannot be read.
        for damaged in ["{ not json", r#"{ "explorer_view": "from the future" }"#] {
            std::fs::write(&path, damaged).unwrap();
            second.use_proxies = !second.use_proxies;
            assert!(other_store.save_if_changed(&second, now));
            assert_eq!(UserConfig::load(&path), second);
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_configuration_folder_can_be_moved() {
        let platform = Some(PathBuf::from("C:/Users/moi/AppData/Roaming"));
        let usual = Some(PathBuf::from("C:/Users/moi/AppData/Roaming").join("VegaRS"));
        assert_eq!(resolve_config_dir(None, platform.clone()), usual);
        assert_eq!(
            resolve_config_dir(Some("E:/portable".into()), platform.clone()),
            Some(PathBuf::from("E:/portable"))
        );
        // An empty variable is as good as none.
        assert_eq!(resolve_config_dir(Some("".into()), platform), usual);
        assert_eq!(resolve_config_dir(None, None), None);
    }

    #[test]
    fn the_cache_stays_on_the_machine_and_moves_with_the_configuration() {
        let platform = Some(PathBuf::from("C:/Users/moi/AppData/Local"));
        let usual = Some(PathBuf::from("C:/Users/moi/AppData/Local").join("VegaRS").join("cache"));
        assert_eq!(resolve_local_dir("cache", None, platform.clone()), usual);
        assert_eq!(resolve_local_dir("cache", Some("".into()), platform.clone()), usual);
        assert_eq!(
            resolve_local_dir("cache", Some("E:/portable".into()), platform),
            Some(PathBuf::from("E:/portable/cache"))
        );
    }

    #[test]
    fn without_a_path_nothing_is_written() {
        let (mut store, config) = ConfigStore::open(None, Instant::now());
        let changed = UserConfig { export_preset: Some("720p".to_owned()), ..config };
        assert!(!store.save_if_changed(&changed, Instant::now()));
    }
}
