//! The fonts installed on the system, for titles.

use std::path::{Path, PathBuf};

/// A font file found on the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontEntry {
    /// Name shown to the user: the file name without its extension.
    pub name: String,
    pub path: PathBuf,
}

/// Folders where the platform keeps its fonts.
pub fn font_dirs() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut dirs = Vec::new();
    if cfg!(target_os = "windows") {
        dirs.extend(variable("WINDIR").map(|dir| dir.join("Fonts")));
        dirs.extend(variable("LOCALAPPDATA").map(|dir| dir.join("Microsoft").join("Windows").join("Fonts")));
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        dirs.extend(variable("HOME").map(|home| home.join("Library").join("Fonts")));
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        dirs.extend(variable("HOME").map(|home| home.join(".local").join("share").join("fonts")));
        dirs.extend(variable("HOME").map(|home| home.join(".fonts")));
    }
    dirs
}

/// Whether `path` names a TrueType or OpenType font file.
pub fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| ["ttf", "otf"].contains(&extension.to_ascii_lowercase().as_str()))
}

/// The font files under `dirs`, sub-folders included, sorted by name.
/// Folders that cannot be read are skipped.
pub fn fonts_in(dirs: &[PathBuf]) -> Vec<FontEntry> {
    /// Font folders are shallow; this only guards against link loops.
    const MAX_DEPTH: usize = 6;
    let mut fonts = Vec::new();
    let mut pending: Vec<(PathBuf, usize)> = dirs.iter().map(|dir| (dir.clone(), 0)).collect();
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                if depth < MAX_DEPTH {
                    pending.push((path, depth + 1));
                }
            } else if is_font_file(&path) {
                let name = path.file_stem().map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
                fonts.push(FontEntry { name, path });
            }
        }
    }
    fonts.sort_by_key(|font| (font.name.to_lowercase(), font.path.clone()));
    fonts.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    fonts
}

/// The fonts installed on this system. Reads the disk: call it off the UI thread.
pub fn system_fonts() -> Vec<FontEntry> {
    fonts_in(&font_dirs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_files_are_found_in_sub_folders_and_sorted() {
        let root = std::env::temp_dir().join(format!("vegars-fonts-{}", std::process::id()));
        std::fs::create_dir_all(root.join("truetype").join("deep")).unwrap();
        for file in ["Zeta.ttf", "alpha.OTF", "notes.txt", "truetype/Beta.ttf", "truetype/deep/alpha.ttf"] {
            std::fs::write(root.join(file), b"").unwrap();
        }

        let fonts = fonts_in(&[root.clone(), PathBuf::from("Z:/vegars/no/such/folder")]);
        std::fs::remove_dir_all(&root).unwrap();

        // Sorted without regard to case; the same name twice is listed once.
        let names: Vec<&str> = fonts.iter().map(|font| font.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "Zeta"]);
        assert!(fonts[1].path.ends_with("truetype/Beta.ttf") || fonts[1].path.ends_with("truetype\\Beta.ttf"));
    }

    #[test]
    fn only_truetype_and_opentype_files_are_fonts() {
        assert!(is_font_file(Path::new("C:/Windows/Fonts/ARIAL.TTF")));
        assert!(is_font_file(Path::new("/usr/share/fonts/Inter.otf")));
        assert!(!is_font_file(Path::new("fonts/readme.txt")));
        assert!(!is_font_file(Path::new("ttf")));
    }

    #[test]
    fn the_platform_has_font_folders() {
        assert!(!font_dirs().is_empty());
    }
}
