//! User-importable TAS recording library with directory preloading (no manifest or SHA checks).
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_SCAN_DEPTH: usize = 2;
const MAX_LIBRARY_ENTRIES: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct LibraryEntry {
    pub path: PathBuf,
    pub canonical: Option<PathBuf>,
    pub name: String,
    pub level: Option<u8>,
    pub frames: Option<u64>,
    pub direct_file: bool,
}

impl LibraryEntry {
    pub(crate) fn matches_custom_level(
        &self,
        level_name: &str,
        level_path: &Path,
        level_canonical_dir: Option<&Path>,
    ) -> bool {
        let lower_target = level_name.to_ascii_lowercase();
        if !lower_target.is_empty() && self.name.to_ascii_lowercase().contains(&lower_target) {
            return true;
        }
        if let Some(parent) = self.path.parent() {
            if let Some(dir_name) = parent.file_name().and_then(|n| n.to_str())
                && !lower_target.is_empty()
                && dir_name.to_ascii_lowercase().contains(&lower_target)
            {
                return true;
            }
            if let Some(level_dir) = level_path.parent()
                && parent == level_dir
            {
                return true;
            }
            if let (Some(entry_dir), Some(target_dir)) = (
                self.canonical.as_deref().and_then(Path::parent),
                level_canonical_dir,
            ) && entry_dir == target_dir
            {
                return true;
            }
        }
        false
    }
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedLibrary {
    #[serde(default)]
    folders: Vec<PathBuf>,
    #[serde(default)]
    files: Vec<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Library {
    folders: Vec<PathBuf>,
    files: Vec<PathBuf>,
    entries: Vec<LibraryEntry>,
    storage_path: Option<PathBuf>,
}

impl Library {
    pub(crate) fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    pub(crate) fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.folders.is_empty() && self.files.is_empty()
    }

    pub(crate) fn load_persisted(&mut self, storage_path: PathBuf) {
        self.storage_path = Some(storage_path.clone());
        if let Ok(bytes) = std::fs::read(&storage_path)
            && let Ok(saved) = serde_json::from_slice::<PersistedLibrary>(&bytes)
        {
            for folder in saved.folders {
                if folder.is_dir() {
                    self.push_unique_folder(folder);
                }
            }
            for file in saved.files {
                if file.is_file() {
                    self.push_unique_file(file);
                }
            }
        }
        // Portable fallback: if no folders were imported yet and a `tas/` folder
        // sits next to the executable, preload it automatically.
        if self.folders.is_empty()
            && self.files.is_empty()
            && let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let portable = dir.join("tas");
            if portable.is_dir() {
                self.push_unique_folder(portable);
            }
        }
        self.rebuild();
    }

    pub(crate) fn import_folder(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        self.push_unique_folder(dir);
        self.rebuild();
        self.save();
    }

    pub(crate) fn import_files(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut changed = false;
        for path in paths {
            if path.is_file() {
                changed |= self.push_unique_file(path);
            }
        }
        if changed {
            self.rebuild();
            self.save();
        }
    }

    /// Preload sibling `.tas` files from the directory containing `file_path`.
    pub(crate) fn preload_directory_of(&mut self, file_path: &Path) {
        let mut changed = false;
        if let Some(parent) = file_path.parent()
            && !parent.as_os_str().is_empty()
            && parent.is_dir()
        {
            changed |= self.push_unique_folder(parent.to_path_buf());
        }
        let has_tas_ext = file_path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tas"));
        if !has_tas_ext && file_path.is_file() {
            changed |= self.push_unique_file(file_path.to_path_buf());
        }
        if changed {
            self.rebuild();
            self.save();
        } else if !self.entries.iter().any(|e| paths_match(&e.path, e.canonical.as_ref(), file_path))
        {
            // Newly saved file in an already-imported folder: rescan to include it.
            self.rebuild();
        }
    }

    pub(crate) fn remove_folder(&mut self, index: usize) {
        if index < self.folders.len() {
            self.folders.remove(index);
            self.rebuild();
            self.save();
        }
    }

    pub(crate) fn remove_file(&mut self, path: &Path) {
        let target_canon = std::fs::canonicalize(path).ok();
        let before = self.files.len();
        self.files.retain(|p| {
            p != path
                && target_canon
                    .as_ref()
                    .is_none_or(|tc| std::fs::canonicalize(p).ok().as_ref() != Some(tc))
        });
        if self.files.len() != before {
            self.rebuild();
            self.save();
        }
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.folders.clear();
        self.files.clear();
        self.entries.clear();
        self.save();
    }

    fn push_unique_folder(&mut self, dir: PathBuf) -> bool {
        let canonical = std::fs::canonicalize(&dir).ok();
        let exists = self.folders.iter().any(|existing| {
            *existing == dir
                || canonical
                    .as_ref()
                    .is_some_and(|c| std::fs::canonicalize(existing).ok().as_ref() == Some(c))
        });
        if exists {
            return false;
        }
        self.folders.push(dir);
        true
    }

    fn push_unique_file(&mut self, path: PathBuf) -> bool {
        let canonical = std::fs::canonicalize(&path).ok();
        let exists = self.files.iter().any(|existing| {
            *existing == path
                || canonical
                    .as_ref()
                    .is_some_and(|c| std::fs::canonicalize(existing).ok().as_ref() == Some(c))
        });
        if exists {
            return false;
        }
        self.files.push(path);
        true
    }

    fn rebuild(&mut self) {
        let mut seen = HashSet::<PathBuf>::new();
        let mut entries = Vec::new();

        let mut push_entry = |path: PathBuf, direct_file: bool| {
            if entries.len() >= MAX_LIBRARY_ENTRIES {
                return;
            }
            let canonical = std::fs::canonicalize(&path).ok();
            let dedup_key = canonical.clone().unwrap_or_else(|| path.clone());
            if !seen.insert(dedup_key) {
                return;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let level = infer_level_from_path(&path);
            let frames = peek_tas_frames(&path);
            entries.push(LibraryEntry {
                path,
                canonical,
                name,
                level,
                frames,
                direct_file,
            });
        };

        // Process directly imported files first so they are always retained even when
        // an imported folder reaches MAX_LIBRARY_ENTRIES, and are marked `direct_file`.
        for file in &self.files {
            if file.is_file() {
                push_entry(file.clone(), true);
            }
        }
        for folder in &self.folders {
            let mut found = Vec::new();
            collect_tas_in_dir(folder, 0, &mut found, MAX_LIBRARY_ENTRIES);
            for path in found {
                push_entry(path, false);
            }
        }

        entries.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        });
        self.entries = entries;
    }

    fn save(&self) {
        let Some(path) = &self.storage_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let payload = PersistedLibrary {
            folders: self.folders.clone(),
            files: self.files.clone(),
        };
        if let Ok(json) = serde_json::to_vec_pretty(&payload) {
            let _ = std::fs::write(path, json);
        }
    }
}

pub(crate) fn default_storage_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".config"))
        });
    base.map(|dir| dir.join("ballance-tas-studio").join("library.json"))
}

pub(crate) fn folder_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn paths_match(entry_path: &Path, entry_canonical: Option<&PathBuf>, candidate: &Path) -> bool {
    if entry_path == candidate {
        return true;
    }
    if let (Some(a), Ok(b)) = (entry_canonical, std::fs::canonicalize(candidate)) {
        return *a == b;
    }
    false
}

fn collect_tas_in_dir(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    children.sort();
    for path in children {
        if out.len() >= limit {
            break;
        }
        if path.is_file() {
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tas"))
            {
                out.push(path);
            }
        } else if path.is_dir() && depth < MAX_SCAN_DEPTH {
            let skip = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with('.') || name == "target");
            if !skip {
                collect_tas_in_dir(&path, depth + 1, out, limit);
            }
        }
    }
}

pub(crate) fn infer_level_from_path(path: &Path) -> Option<u8> {
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        && let Some(level) = infer_level_from_str(stem)
    {
        return Some(level);
    }
    path.parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .and_then(infer_level_from_str)
}

fn infer_level_from_str(text: &str) -> Option<u8> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let prefixes: [(&[u8], bool); 6] = [
        (b"level", false),
        (b"lvl", false),
        (b"lv", false),
        (b"hs", false),
        (b"sr", false),
        (b"l", true),
    ];
    for i in 0..bytes.len() {
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        for &(prefix, strict_boundary) in &prefixes {
            if !bytes[i..].starts_with(prefix) {
                continue;
            }
            let mut pos = i + prefix.len();
            if pos < bytes.len() && matches!(bytes[pos], b'_' | b'-' | b' ') {
                pos += 1;
            }
            let start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            let digit_len = pos - start;
            if digit_len == 0 || digit_len > 2 {
                continue;
            }
            if strict_boundary && pos < bytes.len() && bytes[pos].is_ascii_alphanumeric() {
                continue;
            }
            if let Ok(level) = lower[start..pos].parse::<u8>()
                && (1..=13).contains(&level)
            {
                return Some(level);
            }
        }
    }
    None
}

/// Read exact frame count from the 4-byte TAS header + 2-byte zlib check without
/// decompressing or computing SHA hashes.
fn peek_tas_frames(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 6];
    let mut n = 0usize;
    while n < head.len() {
        match file.read(&mut head[n..]) {
            Ok(0) | Err(_) => return None,
            Ok(read) => n += read,
        }
    }
    let size = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
    if size == 0 || !size.is_multiple_of(8) || size > ballance_tas::tas::MAX_RECORD_BYTES {
        return None;
    }
    let cmf = head[4];
    let flg = head[5];
    if (cmf & 0x0f) != 8
        || (cmf >> 4) > 7
        || !(u16::from(cmf) * 256 + u16::from(flg)).is_multiple_of(31)
    {
        return None;
    }
    Some((size / 8) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::physics::DeltaTime;
    use ballance_tas::tas::{Recording, TasFrame};

    #[test]
    fn imports_folders_preloads_siblings_reads_frames_and_persists_without_manifest() {
        let root = tempfile::tempdir().unwrap();
        let dir_a = root.path().join("runs_a");
        let nested = dir_a.join("sub");
        let dir_b = root.path().join("runs_b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let make_movie = |count: usize| {
            Recording::new(vec![
                TasFrame {
                    delta: DeltaTime::from_hz(120.).unwrap(),
                    keys: Default::default(),
                };
                count
            ])
            .unwrap()
            .encode()
            .unwrap()
        };

        let f1 = dir_a.join("beta.tas");
        let f2 = dir_a.join("Alpha.tas");
        let f3 = nested.join("gamma.tas");
        let f4 = dir_b.join("solo.tas");
        std::fs::write(&f1, make_movie(12)).unwrap();
        std::fs::write(&f2, make_movie(34)).unwrap();
        std::fs::write(&f3, make_movie(56)).unwrap();
        std::fs::write(&f4, make_movie(7)).unwrap();
        // Non-.tas files are ignored without errors or manifest checks.
        std::fs::write(dir_a.join("notes.txt"), b"hello").unwrap();

        let storage = root.path().join("library.json");
        let mut lib = Library::default();
        lib.load_persisted(storage.clone());
        assert!(lib.is_empty());

        // Preloading the directory of f1 loads all .tas files in dir_a (including nested).
        lib.preload_directory_of(&f1);
        assert_eq!(lib.folders().len(), 1);
        let names: Vec<&str> = lib.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Alpha.tas", "beta.tas", "gamma.tas"]);
        assert_eq!(lib.entries()[0].frames, Some(34));
        assert_eq!(lib.entries()[1].frames, Some(12));
        assert_eq!(lib.entries()[2].frames, Some(56));

        // Importing an individual file adds it alongside folder entries, deduplicated.
        lib.import_files([f1.clone(), f4.clone()]);
        assert_eq!(lib.entries().len(), 4);
        assert!(lib.entries().iter().any(|e| e.name == "solo.tas" && e.frames == Some(7)));

        // Persisted JSON reloads cleanly in a new Library instance.
        let mut reloaded = Library::default();
        reloaded.load_persisted(storage);
        assert_eq!(reloaded.folders().len(), 1);
        assert_eq!(reloaded.entries().len(), 4);

        // Removing the folder leaves only the individually imported files.
        reloaded.remove_folder(0);
        assert_eq!(reloaded.folders().len(), 0);
        let remaining: Vec<&str> = reloaded.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(remaining, ["beta.tas", "solo.tas"]);

        reloaded.clear();
        assert!(reloaded.is_empty());
    }

    #[test]
    fn infers_level_from_filenames_and_parent_folders_without_manifest() {
        assert_eq!(infer_level_from_path(Path::new("HS01_23f405fdf39c.tas")), Some(1));
        assert_eq!(infer_level_from_path(Path::new("HS1-4743-23481.tas")), Some(1));
        assert_eq!(infer_level_from_path(Path::new("HS13_8dc54095e32f.tas")), Some(13));
        assert_eq!(infer_level_from_path(Path::new("SR04_315944aed766.tas")), Some(4));
        assert_eq!(infer_level_from_path(Path::new("Level_05_test.tas")), Some(5));
        assert_eq!(infer_level_from_path(Path::new("Lv9_route.tas")), Some(9));
        assert_eq!(infer_level_from_path(Path::new("L03_v2.tas")), Some(3));
        assert_eq!(
            infer_level_from_path(Path::new("results/level01-HS4743-23481/attempt.tas")),
            Some(1)
        );
        assert_eq!(infer_level_from_path(Path::new("my_run_2026.tas")), None);
        assert_eq!(infer_level_from_path(Path::new("HS14_invalid.tas")), None);
        assert_eq!(infer_level_from_path(Path::new("attempt2.tas")), None);
    }
}
