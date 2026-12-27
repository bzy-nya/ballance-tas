//! Packed media archive (`runtime/resource.pack`) storing PNG textures,
//! Ogg Vorbis audio, and deflate-compressed text/movie assets.
use crate::{Error, Result};
use ballance_host::{
    assets::table::{Cell, Column, ColumnType, Table},
    scene::system::VirtualSystem,
};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
    path::Path,
    sync::Arc,
};

pub const RESOURCE_PACK_FILENAME: &str = "resource.pack";
const MAGIC: &[u8; 8] = b"BLNCRP1\0";
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaCodec {
    Raw = 0,
    Deflate = 1,
    Png = 2,
    OggVorbis = 3,
    Jpeg = 4,
}

impl MediaCodec {
    fn from_byte(byte: u8) -> Result<Self> {
        match byte {
            0 => Ok(Self::Raw),
            1 => Ok(Self::Deflate),
            2 => Ok(Self::Png),
            3 => Ok(Self::OggVorbis),
            4 => Ok(Self::Jpeg),
            _ => Err(Error(format!("unknown resource.pack codec {byte}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaEntry {
    pub path: String,
    pub codec: MediaCodec,
    offset: usize,
    size: usize,
}

#[derive(Clone)]
pub struct MediaPack {
    bytes: Arc<[u8]>,
    entries: Vec<MediaEntry>,
    index: HashMap<String, usize>,
}

impl MediaPack {
    /// Open `<assets_root>/runtime/resource.pack` if it exists.
    pub fn open(assets_root: &Path) -> Result<Option<Self>> {
        let path = assets_root.join("runtime").join(RESOURCE_PACK_FILENAME);
        if !path.is_file() {
            return Ok(None);
        }
        Self::open_file(&path).map(Some)
    }

    /// Open `<assets_root>/runtime/resource.pack`, failing if it is missing.
    pub fn open_required(assets_root: &Path) -> Result<Self> {
        Self::open_file(&assets_root.join("runtime").join(RESOURCE_PACK_FILENAME))
    }

    pub fn open_file(path: &Path) -> Result<Self> {
        let raw = fs::read(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
        Self::from_bytes(Arc::from(raw))
    }

    pub fn from_bytes(bytes: Arc<[u8]>) -> Result<Self> {
        if bytes.get(..8) != Some(MAGIC.as_slice()) {
            return Err(Error("invalid resource.pack magic".into()));
        }
        let count = u32::from_le_bytes(
            bytes
                .get(8..12)
                .ok_or_else(|| Error("truncated resource.pack header".into()))?
                .try_into()
                .unwrap(),
        ) as usize;
        // Each entry header takes at least 19 bytes (u16 len + u8 codec + u64 offset + u64 size).
        if count > (bytes.len() - 12) / 19 {
            return Err(Error("truncated resource.pack entry table".into()));
        }
        let mut cursor = 12usize;
        let mut raw_entries = Vec::with_capacity(count);
        for _ in 0..count {
            let path_len = u16::from_le_bytes(
                bytes
                    .get(cursor..cursor + 2)
                    .ok_or_else(|| Error("truncated resource.pack entry path length".into()))?
                    .try_into()
                    .unwrap(),
            ) as usize;
            cursor += 2;
            let path_bytes = bytes
                .get(cursor..cursor + path_len)
                .ok_or_else(|| Error("truncated resource.pack entry path".into()))?;
            let path = std::str::from_utf8(path_bytes)
                .map_err(|_| Error("non-UTF8 path in resource.pack".into()))?
                .to_owned();
            cursor += path_len;
            let codec = MediaCodec::from_byte(
                *bytes
                    .get(cursor)
                    .ok_or_else(|| Error("truncated resource.pack entry codec".into()))?,
            )?;
            cursor += 1;
            let offset = u64::from_le_bytes(
                bytes
                    .get(cursor..cursor + 8)
                    .ok_or_else(|| Error("truncated resource.pack entry offset".into()))?
                    .try_into()
                    .unwrap(),
            );
            cursor += 8;
            let size = u64::from_le_bytes(
                bytes
                    .get(cursor..cursor + 8)
                    .ok_or_else(|| Error("truncated resource.pack entry size".into()))?
                    .try_into()
                    .unwrap(),
            );
            cursor += 8;
            raw_entries.push((path, codec, offset, size));
        }

        let data_base = cursor;
        let mut entries = Vec::with_capacity(count);
        let mut index = HashMap::with_capacity(count * 2);
        for (i, (path, codec, offset, size)) in raw_entries.into_iter().enumerate() {
            let abs_offset = data_base
                .checked_add(
                    usize::try_from(offset)
                        .map_err(|_| Error("resource.pack offset overflow".into()))?,
                )
                .ok_or_else(|| Error("resource.pack offset overflow".into()))?;
            let size =
                usize::try_from(size).map_err(|_| Error("resource.pack size overflow".into()))?;
            let end = abs_offset
                .checked_add(size)
                .ok_or_else(|| Error("resource.pack end overflow".into()))?;
            if end > bytes.len() {
                return Err(Error(format!("resource.pack entry {path} exceeds file length")));
            }
            let normalized = normalize_key(&path);
            index.insert(normalized.clone(), i);
            if let Some(base) = normalized.rsplit('/').next() {
                index.entry(base.to_owned()).or_insert(i);
            }
            entries.push(MediaEntry {
                path,
                codec,
                offset: abs_offset,
                size,
            });
        }
        Ok(Self {
            bytes,
            entries,
            index,
        })
    }

    pub fn entries(&self) -> &[MediaEntry] {
        &self.entries
    }

    pub fn get(&self, key: &str) -> Option<&MediaEntry> {
        let normalized = normalize_key(key);
        let idx = self
            .index
            .get(&normalized)
            .or_else(|| normalized.rsplit('/').next().and_then(|b| self.index.get(b)))?;
        self.entries.get(*idx)
    }

    pub fn payload(&self, entry: &MediaEntry) -> &[u8] {
        &self.bytes[entry.offset..entry.offset + entry.size]
    }

    /// Zero-copy payload slice for codecs whose stored bytes are directly usable
    /// (`Raw`, `Png`, `OggVorbis`, `Jpeg`). Returns `None` for `Deflate`.
    pub fn read_slice(&self, entry: &MediaEntry) -> Option<&[u8]> {
        match entry.codec {
            MediaCodec::Raw | MediaCodec::Png | MediaCodec::OggVorbis | MediaCodec::Jpeg => {
                Some(self.payload(entry))
            }
            MediaCodec::Deflate => None,
        }
    }

    pub fn read_bytes(&self, entry: &MediaEntry) -> Result<Vec<u8>> {
        let payload = self.payload(entry);
        match entry.codec {
            MediaCodec::Raw | MediaCodec::Png | MediaCodec::OggVorbis | MediaCodec::Jpeg => {
                Ok(payload.to_vec())
            }
            MediaCodec::Deflate => {
                let mut decoder = DeflateDecoder::new(payload).take(MAX_ENTRY_BYTES + 1);
                let mut out = Vec::new();
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| Error(format!("deflate decode {}: {e}", entry.path)))?;
                if out.len() as u64 > MAX_ENTRY_BYTES {
                    return Err(Error(format!(
                        "resource.pack entry {} exceeds decoded size limit",
                        entry.path
                    )));
                }
                Ok(out)
            }
        }
    }

    /// Mount guest-accessible files (`.wav` as Ogg Vorbis, `.avi`, `.txt`, and
    /// texture presence markers) into a `VirtualSystem` lazily and zero-copy
    /// from the pack's shared buffer without eagerly copying or decompressing
    /// untouched entries.
    pub fn mount_guest_files(
        &self,
        guest_directory: &[u8],
        system: &mut VirtualSystem,
    ) -> Result<()> {
        if !system.search_paths.iter().any(|p| p == guest_directory) {
            system.search_paths.push(guest_directory.to_vec());
        }
        for entry in &self.entries {
            let ext = Path::new(&entry.path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if !["wav", "avi", "txt", "bmp", "tga"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
            {
                continue;
            }
            let mut name = guest_directory.to_vec();
            if !name.is_empty() && !name.ends_with(b"/") && !name.ends_with(b"\\") {
                name.push(b'/');
            }
            name.extend_from_slice(entry.path.as_bytes());
            if let Some(index) = name.iter().rposition(|b| *b == b'/' || *b == b'\\') {
                let path = name[..index].to_vec();
                if !system.search_paths.contains(&path) {
                    system.search_paths.push(path);
                }
            }
            // Textures are decoded on demand by `SceneView` directly from `MediaPack`;
            // runtime scripts only probe `system.file(&path).is_some()` for BMP/TGA.
            match entry.codec {
                MediaCodec::Png | MediaCodec::Jpeg => {
                    system.files.insert_empty(&name);
                }
                MediaCodec::Raw | MediaCodec::OggVorbis => {
                    system.files.insert_slice(
                        &name,
                        Arc::clone(&self.bytes),
                        entry.offset..entry.offset + entry.size,
                    );
                }
                MediaCodec::Deflate => {
                    let range = entry.offset..entry.offset + entry.size;
                    let load_bytes = Arc::clone(&self.bytes);
                    let load_range = range.clone();
                    let loader = Arc::new(move || -> Option<Arc<[u8]>> {
                        let payload = &load_bytes[load_range.clone()];
                        let mut decoder = DeflateDecoder::new(payload).take(MAX_ENTRY_BYTES + 1);
                        let mut out = Vec::new();
                        decoder.read_to_end(&mut out).ok()?;
                        if out.len() as u64 > MAX_ENTRY_BYTES {
                            return None;
                        }
                        Some(Arc::from(out))
                    });
                    let hash_bytes = Arc::clone(&self.bytes);
                    let hash_range = range;
                    let fingerprint = Arc::new(move || {
                        format!("deflate:{:x}", Sha256::digest(&hash_bytes[hash_range.clone()]))
                    });
                    system
                        .files
                        .insert_lazy(&name, entry.size, loader, fingerprint);
                }
            }
        }
        Ok(())
    }

    /// Atomically write a `resource.pack` file from `(relative_path, codec, payload)` items.
    pub fn write(destination: &Path, items: &[(String, MediaCodec, Vec<u8>)]) -> Result<()> {
        let mut sorted: Vec<_> = items.iter().collect();
        sorted.sort_by(|a, b| {
            a.0.bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.0.bytes().map(|c| c.to_ascii_lowercase()))
        });

        let mut encoded = Vec::new();
        encoded.extend_from_slice(MAGIC);
        let count = u32::try_from(sorted.len())
            .map_err(|_| Error("resource.pack exceeds u32 entry count".into()))?;
        encoded.extend_from_slice(&count.to_le_bytes());

        let mut offset = 0u64;
        for (path, codec, payload) in &sorted {
            let normalized = path.replace('\\', "/");
            let path_len = u16::try_from(normalized.len())
                .map_err(|_| Error(format!("resource.pack path too long: {normalized}")))?;
            let size = payload.len() as u64;
            encoded.extend_from_slice(&path_len.to_le_bytes());
            encoded.extend_from_slice(normalized.as_bytes());
            encoded.push(*codec as u8);
            encoded.extend_from_slice(&offset.to_le_bytes());
            encoded.extend_from_slice(&size.to_le_bytes());
            offset = offset
                .checked_add(size)
                .ok_or_else(|| Error("resource.pack size overflow".into()))?;
        }
        for (_, _, payload) in &sorted {
            encoded.extend_from_slice(payload);
        }

        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error(format!("{}: {e}", parent.display())))?;
        }
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT_TMP: AtomicUsize = AtomicUsize::new(0);
        let (temp, mut file) = loop {
            let temp = destination.with_extension(format!(
                "pack.{}.{}.tmp",
                std::process::id(),
                NEXT_TMP.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)
            {
                Ok(file) => break (temp, file),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error(format!("{}: {e}", temp.display()))),
            }
        };
        let written = file.write_all(&encoded);
        drop(file);
        let result = written.and_then(|()| fs::rename(&temp, destination));
        if let Err(e) = result {
            let _ = fs::remove_file(&temp);
            return Err(Error(format!("{}: {e}", destination.display())));
        }
        Ok(())
    }
}

pub fn deflate_bytes(raw: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(raw)
        .map_err(|e| Error(format!("deflate encode failed: {e}")))?;
    encoder
        .finish()
        .map_err(|e| Error(format!("deflate finish failed: {e}")))
}

fn normalize_key(name: &str) -> String {
    let normalized = name.replace('\\', "/").to_ascii_lowercase();
    normalized.trim_start_matches("../").to_owned()
}

/// Built-in default in-memory database tables matching stock `Database.tdb`
/// (`DB_Options`, `DB_Levelfreischaltung`, `DB_Highscore_Lv01..Lv12`) so native
/// and headless runs never read `Database.tdb` from disk.
pub fn default_database_tables() -> Arc<BTreeMap<Vec<u8>, Table>> {
    let mut tables = BTreeMap::new();
    tables.insert(
        b"DB_Options".to_vec(),
        Table {
            columns: vec![
                Column {
                    name: b"Volume".to_vec(),
                    kind: ColumnType::Float,
                },
                Column {
                    name: b"Synch to Screen?".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Forward".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Backward".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Left".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Right".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Rotate Cam".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Key Lift Cam".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"Invert Cam Rotation?".to_vec(),
                    kind: ColumnType::Integer,
                },
                Column {
                    name: b"LastPlayer".to_vec(),
                    kind: ColumnType::String,
                },
                Column {
                    name: b"CloudLayer?".to_vec(),
                    kind: ColumnType::Integer,
                },
            ],
            rows: vec![vec![
                Cell::Float(1.0),
                Cell::Integer(0),
                Cell::Integer(68),
                Cell::Integer(69),
                Cell::Integer(70),
                Cell::Integer(71),
                Cell::Integer(39),
                Cell::Integer(53),
                Cell::Integer(0),
                Cell::String(b"name".to_vec()),
                Cell::Integer(1),
            ]],
            order: 0,
            column_index: 0,
            key_column: -1,
        },
    );
    tables.insert(
        b"DB_Levelfreischaltung".to_vec(),
        Table {
            columns: vec![Column {
                name: b"Freigeschaltet?".to_vec(),
                kind: ColumnType::Integer,
            }],
            rows: (0..12)
                .map(|i| vec![Cell::Integer(i32::from(i == 0))])
                .collect(),
            order: 0,
            column_index: 0,
            key_column: -1,
        },
    );
    for level in 1..=12u8 {
        let (name, top_points) = if level == 12 {
            (b"Mrs. Default".as_slice(), 7000)
        } else {
            (b"Mr. Default".as_slice(), 4000)
        };
        let rows = (0..10)
            .map(|i| vec![Cell::String(name.to_vec()), Cell::Integer(top_points - i * 400)])
            .collect();
        tables.insert(
            format!("DB_Highscore_Lv{level:02}").into_bytes(),
            Table {
                columns: vec![
                    Column {
                        name: b"Playername".to_vec(),
                        kind: ColumnType::String,
                    },
                    Column {
                        name: b"Points".to_vec(),
                        kind: ColumnType::Integer,
                    },
                ],
                rows,
                order: 0,
                column_index: 0,
                key_column: -1,
            },
        );
    }
    Arc::new(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_pack_roundtrips_all_codecs_and_mounts_guest_files() {
        let dir = tempfile::tempdir().unwrap();
        let pack_path = dir.path().join(RESOURCE_PACK_FILENAME);
        let text = b"Hello tutorial line 1\nLine 2\n";
        let deflated = deflate_bytes(text).unwrap();
        let fake_png = b"\x89PNG\r\n\x1a\nfake".to_vec();
        let fake_ogg = b"OggSfakeogg".to_vec();

        MediaPack::write(
            &pack_path,
            &[
                ("Text/Tutorial1.txt".into(), MediaCodec::Deflate, deflated),
                ("Textures/sky/Sky_A_Back.bmp".into(), MediaCodec::Png, fake_png.clone()),
                ("Sounds/Hit_Wood_Stone.wav".into(), MediaCodec::OggVorbis, fake_ogg.clone()),
            ],
        )
        .unwrap();

        let pack = MediaPack::open_file(&pack_path).unwrap();
        assert_eq!(pack.entries().len(), 3);

        let txt_entry = pack.get("Text/Tutorial1.txt").unwrap();
        assert_eq!(pack.read_slice(txt_entry), None);
        assert_eq!(pack.read_bytes(txt_entry).unwrap(), text);

        let tex_entry = pack.get("../Textures/sky/Sky_A_Back.bmp").unwrap();
        assert_eq!(pack.read_slice(tex_entry), Some(fake_png.as_slice()));
        assert_eq!(
            pack.get("sky_a_back.bmp").map(|e| e.path.as_str()),
            Some("Textures/sky/Sky_A_Back.bmp")
        );

        let mut system = VirtualSystem::default();
        pack.mount_guest_files(b"..", &mut system).unwrap();
        assert_eq!(
            system.file(b"../Text/Tutorial1.txt").as_deref(),
            Some(text.as_slice())
        );
        assert_eq!(
            system.file(b"Hit_Wood_Stone.wav").as_deref(),
            Some(fake_ogg.as_slice())
        );
        assert!(system.file(b"..\\Textures\\sky\\Sky_A_Back.bmp").is_some());
    }

    #[test]
    fn media_pack_rejects_corrupt_huge_entry_count_without_oom() {
        let mut corrupt = Vec::new();
        corrupt.extend_from_slice(MAGIC);
        corrupt.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(MediaPack::from_bytes(Arc::from(corrupt)).is_err());
    }

    #[test]
    fn lazy_media_pack_mount_supports_case_insensitive_reads_overrides_and_checkpoint_isolation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let pack_path = dir.path().join("resource.pack");
        let text = b"Lazy tutorial text payload\nLine 2\n";
        let deflated = deflate_bytes(text).unwrap();
        let ogg = b"OggS_lazy_audio_bytes".to_vec();
        let png = b"\x89PNG\r\n\x1a\nlazy".to_vec();

        MediaPack::write(
            &pack_path,
            &[
                ("Text/Tutorial1.txt".into(), MediaCodec::Deflate, deflated),
                ("Sounds/Roll.wav".into(), MediaCodec::OggVorbis, ogg.clone()),
                ("Textures/Sky.bmp".into(), MediaCodec::Png, png),
            ],
        )
        .unwrap();

        let pack = MediaPack::open_file(&pack_path).unwrap();
        let mut system = VirtualSystem::default();
        pack.mount_guest_files(b"..", &mut system).unwrap();

        // Debug formatting and fingerprints are deterministic before and after reads.
        let debug_before = format!("{:?}", system.files);
        let fp_before: Vec<(Vec<u8>, String)> = system
            .files
            .fingerprints()
            .map(|(k, v)| (k.to_vec(), v.to_owned()))
            .collect();

        // Case-insensitive lookup and backslash normalization match eager mounts.
        assert!(system.files.contains(b"..\\TEXT\\TUTORIAL1.TXT"));
        assert_eq!(
            system.file(b"..\\TEXT\\TUTORIAL1.TXT").as_deref(),
            Some(text.as_slice())
        );
        assert_eq!(system.file(b"ROLL.WAV").as_deref(), Some(ogg.as_slice()));
        assert_eq!(
            system.file(b"../textures/sky.bmp").as_deref(),
            Some(&[][..])
        );
        assert_eq!(format!("{:?}", system.files), debug_before);
        let fp_after: Vec<(Vec<u8>, String)> = system
            .files
            .fingerprints()
            .map(|(k, v)| (k.to_vec(), v.to_owned()))
            .collect();
        assert_eq!(fp_after, fp_before);

        // Overrides and restores stay isolated per VirtualSystem clone.
        let checkpoint = system.clone();
        system
            .files
            .insert(b"../Text/Tutorial1.txt", b"overridden".as_slice());
        assert_eq!(
            system.file(b"../text/tutorial1.txt").as_deref(),
            Some(b"overridden".as_slice())
        );
        assert_eq!(
            checkpoint.file(b"../text/tutorial1.txt").as_deref(),
            Some(text.as_slice())
        );
        system.restore_from(&checkpoint);
        assert_eq!(
            system.file(b"../text/tutorial1.txt").as_deref(),
            Some(text.as_slice())
        );

        // Verify insert_lazy defers decoding until first get() and memoizes once.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        system.files.insert_lazy(
            b"../Text/OnDemand.txt",
            5,
            Arc::new(move || {
                calls_ref.fetch_add(1, Ordering::Relaxed);
                Some(Arc::from(&b"hello"[..]))
            }),
            Arc::new(|| "custom-fp".to_owned()),
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let _ = format!("{:?}", system.files);
        let _ = system.files.fingerprints().count();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            system.file(b"..\\text\\ondemand.txt").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(
            system.file(b"ondemand.txt").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn headless_native_runtime_loads_zero_media_files_and_steps_level_one() {
        use crate::{
            Simulation,
            input::InputFrame,
            physics::DeltaTime,
            resources::load_for_headless_runtime,
            runtime::GameplayRuntime,
            tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
        };

        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        for name in ["shared.pack", "Level_01.pack"] {
            fs::copy(workspace.join("runtime").join(name), runtime_dir.join(name)).unwrap();
        }
        // Notice: NO resource.pack, NO Textures/, NO Sounds/, NO Text/, NO Database.tdb!
        let (pack, config) =
            load_for_headless_runtime(dir.path(), b"..", 1, GameplayRuntime::Rules).unwrap();
        assert!(
            config.system.files.entries().next().is_none(),
            "headless native runtime must not mount any media or database files"
        );
        assert!(config.system.database_tables.is_some());

        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
            .unwrap()
            .with_gameplay_runtime(GameplayRuntime::Rules)
            .unwrap();
        let mut sim = Simulation::with_hooks(pack, config, hooks).unwrap();
        let input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        let mut started = false;
        for _ in 0..4000 {
            let obs = sim.step(&input).unwrap();
            if obs.events.iter().any(|e| e.name == "OnStartLevel") {
                started = true;
                break;
            }
        }
        assert!(started, "headless Level_01 must start with zero media files");
    }
}
