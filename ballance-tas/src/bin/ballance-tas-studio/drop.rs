//! Automatic file-type recognition and multi-file drag-and-drop planning.
use ballance_core::runtime::GameplayRuntime;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

const MAX_DIR_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    TasRecording,
    LevelPack,
    VirtoolsLevel,
    SystemPack,
    MediaPack,
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClassifiedFile {
    pub path: PathBuf,
    pub kind: FileKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DropPlan {
    pub level: Option<PathBuf>,
    pub movie: Option<PathBuf>,
    pub reference: Option<PathBuf>,
}

impl FileKind {
    pub(crate) fn badge(&self, as_reference: bool) -> (&'static str, bool) {
        match self {
            Self::TasRecording if as_reference => ("REF TAS", true),
            Self::TasRecording => ("TAS", true),
            Self::LevelPack => ("LEVEL PACK", true),
            Self::VirtoolsLevel => ("NMO MAP", true),
            Self::SystemPack => ("SYSTEM PACK", false),
            Self::MediaPack => ("MEDIA PACK", false),
            Self::Unsupported(_) => ("UNSUPPORTED", false),
        }
    }

    pub(crate) fn is_supported(&self) -> bool {
        matches!(
            self,
            Self::TasRecording | Self::LevelPack | Self::VirtoolsLevel
        )
    }

    pub(crate) fn unsupported_reason(&self, path: &Path) -> Option<String> {
        let name = display_name(path);
        match self {
            Self::SystemPack => Some(format!(
                "{name} is a runtime system pack (shared/menu), not a playable level"
            )),
            Self::MediaPack => Some(format!(
                "{name} is a media resource pack, not a playable level"
            )),
            Self::Unsupported(reason) => Some(reason.clone()),
            _ => None,
        }
    }
}

pub(crate) fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Expand dropped paths (scanning dropped folders 1 level deep) and classify each entry.
pub(crate) fn classify_paths(paths: &[PathBuf]) -> Vec<ClassifiedFile> {
    let mut out = Vec::new();
    let mut seen = Vec::<PathBuf>::new();
    let mut push_unique = |path: PathBuf, kind: FileKind| {
        if !seen.contains(&path) {
            seen.push(path.clone());
            out.push(ClassifiedFile { path, kind });
        }
    };

    for path in paths {
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .take(MAX_DIR_ENTRIES)
                .collect();
            entries.sort();
            let mut found = 0usize;
            for entry in entries {
                let kind = classify_file(&entry);
                if kind.is_supported() {
                    push_unique(entry, kind);
                    found += 1;
                }
            }
            if found == 0 {
                push_unique(
                    path.clone(),
                    FileKind::Unsupported(format!(
                        "{} contains no .tas, .pack, or .nmo files",
                        display_name(path)
                    )),
                );
            }
        } else {
            let kind = classify_file(path);
            push_unique(path.clone(), kind);
        }
    }
    out
}

/// Inspect magic bytes first (handles renamed or extensionless files), falling back to extension.
pub(crate) fn classify_file(path: &Path) -> FileKind {
    let Ok(mut file) = std::fs::File::open(path) else {
        return FileKind::Unsupported(format!("Cannot open {}", display_name(path)));
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 16];
    let mut head_len = 0usize;
    while head_len < head.len() {
        match file.read(&mut head[head_len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => head_len += n,
        }
    }
    let head = &head[..head_len];
    let lower_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase);

    if head.len() >= 8 {
        match &head[..8] {
            b"BLNCPK10" | b"BLNCPK9\0" | b"BLNCPK8\0" => {
                if matches!(lower_name.as_deref(), Some("shared.pack" | "menu.pack")) {
                    return FileKind::SystemPack;
                }
                return FileKind::LevelPack;
            }
            b"BLNCRP1\0" => return FileKind::MediaPack,
            b"Nemo Fi\0" => return FileKind::VirtoolsLevel,
            _ => {}
        }
    }

    if head.len() >= 6 && looks_like_tas_header(head, file_len) {
        return FileKind::TasRecording;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("tas") => FileKind::TasRecording,
        Some("pack") => match lower_name.as_deref() {
            Some("shared.pack" | "menu.pack") => FileKind::SystemPack,
            Some("resource.pack" | "resources.pack") => FileKind::MediaPack,
            _ => FileKind::LevelPack,
        },
        Some("nmo") => FileKind::VirtoolsLevel,
        _ => FileKind::Unsupported(format!("Unsupported file: {}", display_name(path))),
    }
}

fn looks_like_tas_header(head: &[u8], file_len: u64) -> bool {
    let max_bytes = ballance_tas::tas::MAX_RECORD_BYTES;
    if file_len > (max_bytes + 65_536) as u64 {
        return false;
    }
    let decompressed_size = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
    if decompressed_size == 0
        || !decompressed_size.is_multiple_of(8)
        || decompressed_size > max_bytes
    {
        return false;
    }
    is_zlib_header(head[4], head[5])
}

fn is_zlib_header(cmf: u8, flg: u8) -> bool {
    (cmf & 0x0f) == 8
        && (cmf >> 4) <= 7
        && (u16::from(cmf) * 256 + u16::from(flg)).is_multiple_of(31)
}

pub(crate) fn plan_drop(
    files: &[ClassifiedFile],
    runtime: GameplayRuntime,
    shift_held: bool,
) -> std::result::Result<DropPlan, String> {
    let mut level_packs = Vec::new();
    let mut virtools_levels = Vec::new();
    let mut recordings = Vec::new();

    for item in files {
        match item.kind {
            FileKind::LevelPack => level_packs.push(item.path.clone()),
            FileKind::VirtoolsLevel => virtools_levels.push(item.path.clone()),
            FileKind::TasRecording => recordings.push(item.path.clone()),
            FileKind::SystemPack | FileKind::MediaPack | FileKind::Unsupported(_) => {}
        }
    }

    let level = if let Some(pack) = level_packs.into_iter().next() {
        Some(pack)
    } else if let Some(nmo) = virtools_levels.into_iter().next() {
        if runtime == GameplayRuntime::Rules {
            return Err(
                "Original .nmo maps require --features virtools (or convert to .pack with ballance-transfer)"
                    .into(),
            );
        }
        Some(nmo)
    } else {
        None
    };

    let (movie, reference) = match recordings.len() {
        0 => (None, None),
        1 => {
            let path = recordings.into_iter().next().unwrap();
            if shift_held && level.is_none() {
                (None, Some(path))
            } else {
                (Some(path), None)
            }
        }
        _ => {
            let mut iter = recordings.into_iter();
            (iter.next(), iter.next())
        }
    };

    if level.is_none() && movie.is_none() && reference.is_none() {
        let reason = files
            .iter()
            .find_map(|f| f.kind.unsupported_reason(&f.path))
            .unwrap_or_else(|| "Drop a .tas recording or .pack / .nmo level file".into());
        return Err(reason);
    }

    Ok(DropPlan {
        level,
        movie,
        reference,
    })
}

impl DropPlan {
    pub(crate) fn summary(&self) -> &'static str {
        match (
            self.level.is_some(),
            self.movie.is_some(),
            self.reference.is_some(),
        ) {
            (true, true, true) => "Drop to load custom level, TAS recording, and Reference ghost",
            (true, true, false) => "Drop to load custom level and open TAS recording",
            (true, false, true) => "Drop to load custom level and Reference ghost",
            (true, false, false) => "Drop to load custom level",
            (false, true, true) => "Drop to open TAS recording + Reference ghost",
            (false, true, false) => "Drop to open TAS recording",
            (false, false, true) => "Drop to load as Reference ghost",
            (false, false, false) => "Drop files to open",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::physics::DeltaTime;
    use ballance_tas::tas::{Recording, TasFrame};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ballance-drop-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn auto_recognizes_tas_pack_nmo_and_media_even_when_renamed() {
        let dir = temp_dir("magic");
        let movie = Recording::new(vec![TasFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap();

        let renamed_tas = dir.join("mystery_run.bin");
        std::fs::write(&renamed_tas, movie.encode().unwrap()).unwrap();
        assert_eq!(classify_file(&renamed_tas), FileKind::TasRecording);

        let renamed_pack = dir.join("custom_map_no_ext");
        std::fs::write(&renamed_pack, b"BLNCPK10payload").unwrap();
        assert_eq!(classify_file(&renamed_pack), FileKind::LevelPack);

        let shared_pack = dir.join("shared.pack");
        std::fs::write(&shared_pack, b"BLNCPK10payload").unwrap();
        assert_eq!(classify_file(&shared_pack), FileKind::SystemPack);

        let media_pack = dir.join("resources.pack");
        std::fs::write(&media_pack, b"BLNCRP1\0payload").unwrap();
        assert_eq!(classify_file(&media_pack), FileKind::MediaPack);

        let singular_media_pack = dir.join("resource.pack");
        std::fs::write(&singular_media_pack, b"fallback_ext").unwrap();
        assert_eq!(classify_file(&singular_media_pack), FileKind::MediaPack);

        let renamed_nmo = dir.join("Level_Custom.dat");
        std::fs::write(&renamed_nmo, b"Nemo Fi\0payload").unwrap();
        assert_eq!(classify_file(&renamed_nmo), FileKind::VirtoolsLevel);

        let text = dir.join("readme.txt");
        std::fs::write(&text, b"hello world").unwrap();
        assert!(matches!(classify_file(&text), FileKind::Unsupported(_)));

        // Folder expansion skips unsupported files and picks up supported ones.
        let folder = temp_dir("folder");
        std::fs::write(folder.join("notes.md"), b"# notes").unwrap();
        let tas_in_dir = folder.join("run.tas");
        std::fs::write(&tas_in_dir, movie.encode().unwrap()).unwrap();
        let pack_in_dir = folder.join("map.pack");
        std::fs::write(&pack_in_dir, b"BLNCPK10payload").unwrap();
        let expanded = classify_paths(&[folder.clone()]);
        assert_eq!(expanded.len(), 2);
        assert!(expanded.iter().any(|f| f.path == pack_in_dir && f.kind == FileKind::LevelPack));
        assert!(expanded.iter().any(|f| f.path == tas_in_dir && f.kind == FileKind::TasRecording));

        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn plans_single_multi_shift_and_runtime_drops() {
        let tas_a = ClassifiedFile {
            path: PathBuf::from("a.tas"),
            kind: FileKind::TasRecording,
        };
        let tas_b = ClassifiedFile {
            path: PathBuf::from("b.tas"),
            kind: FileKind::TasRecording,
        };
        let pack = ClassifiedFile {
            path: PathBuf::from("custom.pack"),
            kind: FileKind::LevelPack,
        };
        let nmo = ClassifiedFile {
            path: PathBuf::from("custom.nmo"),
            kind: FileKind::VirtoolsLevel,
        };

        assert_eq!(
            plan_drop(&[tas_a.clone()], GameplayRuntime::Rules, false).unwrap(),
            DropPlan {
                level: None,
                movie: Some(PathBuf::from("a.tas")),
                reference: None,
            }
        );
        assert_eq!(
            plan_drop(&[tas_a.clone()], GameplayRuntime::Rules, true).unwrap(),
            DropPlan {
                level: None,
                movie: None,
                reference: Some(PathBuf::from("a.tas")),
            }
        );
        assert_eq!(
            plan_drop(&[tas_a.clone(), tas_b.clone()], GameplayRuntime::Rules, false).unwrap(),
            DropPlan {
                level: None,
                movie: Some(PathBuf::from("a.tas")),
                reference: Some(PathBuf::from("b.tas")),
            }
        );
        assert_eq!(
            plan_drop(&[tas_a.clone(), pack.clone()], GameplayRuntime::Rules, false).unwrap(),
            DropPlan {
                level: Some(PathBuf::from("custom.pack")),
                movie: Some(PathBuf::from("a.tas")),
                reference: None,
            }
        );
        assert!(plan_drop(&[nmo.clone()], GameplayRuntime::Rules, false).is_err());
        assert_eq!(
            plan_drop(&[nmo], GameplayRuntime::Virtools, false).unwrap(),
            DropPlan {
                level: Some(PathBuf::from("custom.nmo")),
                movie: None,
                reference: None,
            }
        );
    }
}
