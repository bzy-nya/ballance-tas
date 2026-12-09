//! Explicit virtual guest state. Queries never consult the machine running Rust.
use crate::assets::table::Table;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

struct VirtualFile {
    bytes: Arc<[u8]>,
    sha256: String,
}

/// Explicit guest files. Clones share immutable initial bytes and the map via `Arc`;
/// writes CoW only the current instance's map and never access the host filesystem.
#[derive(Clone, Default)]
pub struct VirtualFiles(Arc<BTreeMap<Vec<u8>, Arc<VirtualFile>>>);
impl std::fmt::Debug for VirtualFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(name, file)| (name, file.bytes.len())))
            .finish()
    }
}
impl VirtualFiles {
    fn key(name: &[u8]) -> Vec<u8> {
        name.iter()
            .map(|&b| {
                if b == b'\\' {
                    b'/'
                } else {
                    b.to_ascii_lowercase()
                }
            })
            .collect()
    }
    pub fn insert(&mut self, name: &[u8], bytes: impl Into<Arc<[u8]>>) {
        let bytes = bytes.into();
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        Arc::make_mut(&mut self.0).insert(Self::key(name), Arc::new(VirtualFile { bytes, sha256 }));
    }
    pub fn get(&self, name: &[u8]) -> Option<Arc<[u8]>> {
        self.0.get(&Self::key(name)).map(|file| file.bytes.clone())
    }
    pub fn entries(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.0
            .iter()
            .map(|(name, file)| (name.as_slice(), file.bytes.as_ref()))
    }
    /// Fingerprints follow immutable file entries across clones. File writes
    /// replace only that instance's entry and compute its new fingerprint.
    pub fn fingerprints(&self) -> impl Iterator<Item = (&[u8], &str)> {
        self.0
            .iter()
            .map(|(name, file)| (name.as_slice(), file.sha256.as_str()))
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryValue {
    Dword(u32),
    String(Vec<u8>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStatus {
    pub load_percent: u32,
    pub total_physical: u64,
    pub available_physical: u64,
    pub total_virtual: u64,
    pub available_virtual: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: i32,
    pub height: i32,
    pub bpp: i32,
    pub refresh_rate: i32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayDriver {
    pub name: Vec<u8>,
    pub description: Vec<u8>,
    pub modes: Vec<DisplayMode>,
    /// Indices from Change Texture Video Format's declared enumeration.
    pub texture_formats: Vec<i32>,
}
#[derive(Debug, Clone)]
pub struct VirtualSystem {
    pub windows: bool,
    pub memory: MemoryStatus,
    pub drivers: Vec<DisplayDriver>,
    pub current_driver: i32,
    pub current_mode: i32,
    pub files: VirtualFiles,
    /// Optional structured in-memory table store used by the native desktop player
    /// to bypass binary `Database.tdb` files while keeping TAS runs bit-exact.
    pub database_tables: Option<Arc<BTreeMap<Vec<u8>, Table>>>,
    /// Ordered guest search paths used by authored file loaders.
    pub search_paths: Vec<Vec<u8>>,
    /// Explicit MSVC CRT state; seed selection belongs to the caller.
    pub random_state: u32,
    variables: BTreeMap<Vec<u8>, Vec<u8>>,
    registry: BTreeMap<(Vec<u8>, Vec<u8>), RegistryValue>,
}
impl Default for VirtualSystem {
    fn default() -> Self {
        // Reproducible guest configuration, not an inferred original-game
        // snapshot. Callers can supply a captured guest before Play.
        Self {
            windows: true,
            drivers: vec![DisplayDriver {
                name: b"Virtual display".to_vec(),
                description: b"Configured headless player display".to_vec(),
                texture_formats: (0..14).collect(),
                // The game's options script filters this list to 16-bit
                // 4:3 modes. Keep its saved default at mode 1.
                modes: [
                    (640, 480, 32),
                    (640, 480, 16),
                    (800, 600, 16),
                    (1024, 768, 16),
                    (1280, 960, 16),
                ]
                .into_iter()
                .map(|(width, height, bpp)| DisplayMode {
                    width,
                    height,
                    bpp,
                    refresh_rate: 60,
                })
                .collect(),
            }],
            current_driver: 0,
            current_mode: 1,
            files: VirtualFiles::default(),
            database_tables: None,
            search_paths: Vec::new(),
            random_state: 1,
            memory: MemoryStatus {
                load_percent: 0,
                total_physical: 1 << 30,
                available_physical: 1 << 30,
                total_virtual: 2 << 30,
                available_virtual: 2 << 30,
            },
            variables: BTreeMap::new(),
            registry: BTreeMap::new(),
        }
    }
}
impl VirtualSystem {
    pub fn restore_from(&mut self, source: &Self) {
        self.windows = source.windows;
        self.memory = source.memory.clone();
        if self.drivers != source.drivers {
            self.drivers.clone_from(&source.drivers);
        }
        self.current_driver = source.current_driver;
        self.current_mode = source.current_mode;
        if !Arc::ptr_eq(&self.files.0, &source.files.0) {
            self.files.0 = source.files.0.clone();
        }
        match (&mut self.database_tables, &source.database_tables) {
            (Some(dst), Some(src)) if Arc::ptr_eq(dst, src) => {}
            (dst, src) => *dst = src.clone(),
        }
        if self.search_paths != source.search_paths {
            self.search_paths.clone_from(&source.search_paths);
        }
        self.random_state = source.random_state;
        if (!self.variables.is_empty() || !source.variables.is_empty())
            && self.variables != source.variables
        {
            self.variables.clone_from(&source.variables);
        }
        if (!self.registry.is_empty() || !source.registry.is_empty())
            && self.registry != source.registry
        {
            self.registry.clone_from(&source.registry);
        }
    }

    pub fn random(&mut self) -> i32 {
        self.random_state = self.random_state.wrapping_mul(214013).wrapping_add(2531011);
        ((self.random_state >> 16) & 0x7fff) as i32
    }
    pub fn file(&self, name: &[u8]) -> Option<Arc<[u8]>> {
        if let Some(bytes) = self.files.get(name) {
            return Some(bytes);
        }
        for path in &self.search_paths {
            let mut candidate = path.clone();
            candidate.push(b'/');
            candidate.extend(name);
            if let Some(bytes) = self.files.get(&candidate) {
                return Some(bytes);
            }
        }
        let basename = name.rsplit(|b| *b == b'/' || *b == b'\\').next()?;
        if basename != name {
            for path in &self.search_paths {
                let mut candidate = path.clone();
                candidate.push(b'/');
                candidate.extend(basename);
                if let Some(bytes) = self.files.get(&candidate) {
                    return Some(bytes);
                }
            }
        }
        None
    }
    pub fn set_variable(&mut self, name: &[u8], value: Vec<u8>) {
        self.variables.insert(name.to_ascii_lowercase(), value);
    }
    pub fn variable(&self, name: &[u8]) -> Option<&[u8]> {
        self.variables
            .get(&name.to_ascii_lowercase())
            .map(Vec::as_slice)
    }
    pub fn set_registry(&mut self, section: &[u8], entry: &[u8], value: RegistryValue) {
        self.registry.insert(
            (section.to_ascii_lowercase(), entry.to_ascii_lowercase()),
            value,
        );
    }
    pub fn registry(&self, section: &[u8], entry: &[u8]) -> Option<&RegistryValue> {
        self.registry
            .get(&(section.to_ascii_lowercase(), entry.to_ascii_lowercase()))
    }
}
