//! Resource packs and file mounts used to start a simulation.
use crate::{
    Error, Result, SimulationConfig,
    runtime::{GameplayRuntime, RuntimeIdentity},
};
use ballance_host::{assets::scene::SceneResource, scene::system::VirtualSystem};
#[cfg(feature = "virtools")]
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Arc};

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Preparation {
    SkipOpening = 1,
    TasStartup = 2,
    RewritePlayMinion = 4,
}

impl Preparation {
    pub const ALL: [Self; 3] = [Self::SkipOpening, Self::TasStartup, Self::RewritePlayMinion];
    pub const MASK: u8 = 7;

    pub fn description(self) -> &'static str {
        match self {
            Self::SkipOpening => "Player 0.3.3 SkipOpening",
            Self::TasStartup => "TASSupport ball explosion scripts",
            Self::RewritePlayMinion => "TASSupport PlayMinion graph rewrite",
        }
    }
}

/// Load authored assets and mount the files visible to the game.
pub fn load(root: &Path, guest_directory: &[u8]) -> Result<(ResourcePack, SimulationConfig)> {
    let (pack, system) = ResourcePack::load_with_guest_files(root, guest_directory)?;
    Ok((
        pack,
        SimulationConfig {
            system,
            ..Default::default()
        },
    ))
}

/// Load the assets for the selected gameplay runtime and level.
pub fn load_for_runtime(
    root: &Path,
    guest_directory: &[u8],
    level: u8,
    runtime: GameplayRuntime,
) -> Result<(ResourcePack, SimulationConfig)> {
    if runtime != GameplayRuntime::Rules {
        return load(root, guest_directory);
    }
    #[cfg(not(feature = "ballance-runtime"))]
    {
        let _ = level;
        Err(Error(
            "native assets require the ballance-runtime feature".into(),
        ))
    }
    #[cfg(feature = "ballance-runtime")]
    {
        let (pack, system) = rayon::join(
            || ResourcePack::load_native_level(root, level),
            || ResourcePack::native_guest_system(root, guest_directory),
        );
        Ok((
            pack?,
            SimulationConfig {
                system: system?,
                ..Default::default()
            },
        ))
    }
}

/// Load assets for headless TAS replay and search.
///
/// For the native `Rules` runtime, this loads only the level pack (`shared.pack`
/// + `Level_XX.pack`) and populates in-memory default database tables without
/// loading `resource.pack` or any media/text/database files from disk.
pub fn load_for_headless_runtime(
    root: &Path,
    guest_directory: &[u8],
    level: u8,
    runtime: GameplayRuntime,
) -> Result<(ResourcePack, SimulationConfig)> {
    if runtime != GameplayRuntime::Rules {
        return load(root, guest_directory);
    }
    #[cfg(not(feature = "ballance-runtime"))]
    {
        let _ = level;
        Err(Error(
            "native assets require the ballance-runtime feature".into(),
        ))
    }
    #[cfg(feature = "ballance-runtime")]
    {
        let pack = ResourcePack::load_native_level(root, level)?;
        let config = SimulationConfig {
            system: ResourcePack::headless_system(),
            ..Default::default()
        }
        .with_headless_search();
        Ok((pack, config))
    }
}

/// Load a user-selected custom level file (`.pack` in native runtime, or `.nmo` in Virtools runtime).
/// Returns the prepared pack, simulation config, and the level slot (`1..=13`) it occupies.
pub fn load_custom_level_for_runtime(
    root: &Path,
    guest_directory: &[u8],
    level_path: &Path,
    runtime: GameplayRuntime,
) -> Result<(ResourcePack, SimulationConfig, u8)> {
    let ext = level_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("pack") => {
            #[cfg(not(feature = "ballance-runtime"))]
            {
                let _ = (root, guest_directory, runtime);
                Err(Error(
                    "native .pack levels require the ballance-runtime feature".into(),
                ))
            }
            #[cfg(feature = "ballance-runtime")]
            {
                let (pack, system) = rayon::join(
                    || ResourcePack::load_native_pack_file(root, level_path),
                    || ResourcePack::native_guest_system(root, guest_directory),
                );
                let (pack, slot) = pack?;
                Ok((
                    pack,
                    SimulationConfig {
                        system: system?,
                        ..Default::default()
                    },
                    slot,
                ))
            }
        }
        Some("nmo") => {
            if runtime == GameplayRuntime::Rules {
                return Err(Error(
                    "Native runtime loads .pack level bundles (convert .nmo with ballance-transfer, or build with --features virtools)"
                        .into(),
                ));
            }
            #[cfg(not(feature = "virtools"))]
            {
                let _ = (root, guest_directory);
                Err(Error(
                    "original .nmo levels require the virtools feature".into(),
                ))
            }
            #[cfg(feature = "virtools")]
            {
                let (mut pack, config) = load(root, guest_directory)?;
                let slot = level_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| {
                        let lower = s.to_ascii_lowercase();
                        lower.strip_prefix("level_")?.parse::<u8>().ok()
                    })
                    .filter(|n| (1..=13).contains(n))
                    .unwrap_or(1);
                let bytes = std::fs::read(level_path)
                    .map_err(|e| Error(format!("{}: {e}", level_path.display())))?;
                let sha256 = format!("{:x}", Sha256::digest(&bytes));
                let scene = Arc::new(
                    virtools_runtime::assets::scene::decode(&bytes)
                        .map_err(|error| Error(format!("{}: {error}", level_path.display())))?,
                );
                let namespace = format!("Level_{slot:02}");
                let key = namespace.to_ascii_lowercase();
                let path = pack
                    .resources
                    .get(&key)
                    .map(|existing| existing.path.clone())
                    .unwrap_or_else(|| format!("3D Entities/Level/{namespace}.NMO"));
                pack.resources.insert(
                    key,
                    Resource {
                        namespace,
                        path,
                        sha256,
                        backend: ResourceBackend::Original(scene),
                        preparations: Vec::new(),
                    },
                );
                Ok((pack, config, slot))
            }
        }
        _ => Err(Error(
            "Unsupported level file (expected .pack level bundle or .nmo map)".into(),
        )),
    }
}

#[derive(Debug, Clone)]
pub struct Resource {
    pub namespace: String,
    pub path: String,
    pub sha256: String,
    backend: ResourceBackend,
    /// Explicit caller transformations, in application order. The hash above
    /// continues to identify the original supplied bytes.
    pub preparations: Vec<String>,
}
#[derive(Debug, Clone)]
enum ResourceBackend {
    #[cfg(feature = "virtools")]
    Original(Arc<virtools_runtime::assets::scene::SceneResource>),
    #[cfg(feature = "ballance-runtime")]
    Native {
        scene: Arc<ballance_runtime::scene::NativeScene>,
        variants: Arc<BTreeMap<u8, native::Prepared>>,
    },
}
impl Resource {
    pub fn scene(&self) -> &Arc<SceneResource> {
        match &self.backend {
            #[cfg(feature = "virtools")]
            ResourceBackend::Original(resource) => &resource.scene,
            #[cfg(feature = "ballance-runtime")]
            ResourceBackend::Native { scene, .. } => scene.scene(),
        }
    }
    #[cfg(feature = "virtools")]
    pub fn original(&self) -> Result<&Arc<virtools_runtime::assets::scene::SceneResource>> {
        match &self.backend {
            ResourceBackend::Original(resource) => Ok(resource),
            #[cfg(feature = "ballance-runtime")]
            ResourceBackend::Native { .. } => Err(Error(format!(
                "{} has no original behavior graph",
                self.namespace
            ))),
        }
    }
    #[cfg(feature = "ballance-runtime")]
    pub fn native(&self) -> Result<&Arc<ballance_runtime::scene::NativeScene>> {
        match &self.backend {
            ResourceBackend::Native { scene, .. } => Ok(scene),
            #[cfg(feature = "virtools")]
            ResourceBackend::Original(_) => {
                Err(Error(format!("{} has no native scene", self.namespace)))
            }
        }
    }
    pub(crate) fn event_hooks(&self) -> Result<crate::tas_support::events::EventHooks> {
        match &self.backend {
            #[cfg(feature = "virtools")]
            ResourceBackend::Original(resource) => {
                crate::tas_support::events::EventHooks::bind(resource)
            }
            #[cfg(feature = "ballance-runtime")]
            ResourceBackend::Native { scene, .. } => Ok(crate::tas_support::events::EventHooks {
                level_owner_entry: scene.level_event_owner(),
                // Both the high-score entry and the regular end menu notify BML.
                score_menu_exits: if scene.level_event_owner().is_some() {
                    2
                } else {
                    0
                },
                ..Default::default()
            }),
        }
    }
}
#[derive(Debug, Clone)]
pub struct ResourcePack {
    resources: BTreeMap<String, Resource>,
    native_sha256: Option<String>,
    #[cfg(feature = "ballance-runtime")]
    native_preparations: u8,
    _shared_catalog: Option<Arc<BTreeMap<String, Resource>>>,
    pub(crate) inertia_cache: Arc<crate::physics::world::InertiaCache>,
    #[cfg(feature = "ballance-runtime")]
    pub(crate) surface_cache: Option<Arc<native::surfaces::SurfaceCache>>,
}
impl ResourcePack {
    /// Construct an in-memory native resource pack containing empty scenes for
    /// lightweight host, UI, audio, and simulation tests without `.nmo` fixtures.
    #[cfg(feature = "ballance-runtime")]
    pub fn empty_native(namespaces: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut resources = BTreeMap::new();
        let empty = Arc::new(ballance_runtime::scene::NativeScene::empty());
        let variants = Arc::new(BTreeMap::new());
        for name in namespaces {
            let namespace = name.into();
            let path = format!("{namespace}.pack");
            let key = namespace.to_ascii_lowercase();
            resources.insert(
                key,
                Resource {
                    namespace,
                    path,
                    sha256: "0".repeat(64),
                    backend: ResourceBackend::Native {
                        scene: empty.clone(),
                        variants: variants.clone(),
                    },
                    preparations: Vec::new(),
                },
            );
        }
        Self {
            resources,
            native_sha256: Some("0".repeat(64)),
            native_preparations: 0,
            _shared_catalog: None,
            inertia_cache: Arc::default(),
            surface_cache: None,
        }
    }

    #[cfg(not(feature = "virtools"))]
    pub fn load(_root: &Path) -> Result<Self> {
        Err(Error(
            "original NMO/CMO assets require the virtools feature".into(),
        ))
    }

    #[cfg(feature = "virtools")]
    pub fn load(root: &Path) -> Result<Self> {
        fn collect(
            root: &Path,
            directory: &Path,
            files: &mut Vec<(String, Vec<u8>)>,
        ) -> Result<()> {
            let entries = std::fs::read_dir(directory)
                .map_err(|e| Error(format!("{}: {e}", directory.display())))?;
            for entry in entries {
                let entry = entry.map_err(|e| Error(e.to_string()))?;
                let path = entry.path();
                let kind = entry.file_type().map_err(|e| Error(e.to_string()))?;
                if kind.is_dir() {
                    collect(root, &path, files)?;
                } else if kind.is_file()
                    && path.extension().is_some_and(|e| {
                        e.eq_ignore_ascii_case("nmo") || e.eq_ignore_ascii_case("cmo")
                    })
                {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .ok_or_else(|| Error("non-UTF8 resource path".into()))?
                        .replace('\\', "/");
                    files.push((
                        relative,
                        std::fs::read(&path)
                            .map_err(|e| Error(format!("{}: {e}", path.display())))?,
                    ));
                }
            }
            Ok(())
        }
        let mut files = Vec::new();
        collect(root, root, &mut files)?;
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Self::decode(files)
    }
    /// Prepare scene resources and guest file lookups before stepping a simulation.
    pub fn load_with_guest_files(
        root: &Path,
        guest_directory: &[u8],
    ) -> Result<(Self, VirtualSystem)> {
        let (pack, system) = rayon::join(
            || Self::load(root),
            || Self::guest_system(root, guest_directory),
        );
        Ok((pack?, system?))
    }

    pub fn guest_system(root: &Path, guest_directory: &[u8]) -> Result<VirtualSystem> {
        let mut system = VirtualSystem::default();
        system.search_paths.push(guest_directory.to_vec());
        fn collect(
            root: &Path,
            directory: &Path,
            guest: &[u8],
            system: &mut VirtualSystem,
        ) -> Result<()> {
            let mut entries = std::fs::read_dir(directory)
                .map_err(|e| Error(e.to_string()))?
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| Error(e.to_string()))?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let kind = entry.file_type().map_err(|e| Error(e.to_string()))?;
                let file = entry.path();
                if kind.is_dir() {
                    // `assets/desktop/` holds desktop UI icons and locale resources
                    // rather than original guest files; keep it out of the guest VFS.
                    if directory == root && entry.file_name() == "desktop" {
                        continue;
                    }
                    collect(root, &file, guest, system)?;
                } else if kind.is_file()
                    && file.extension().is_some_and(|ext| {
                        ["tdb", "avi", "wav", "bmp", "tga", "txt"]
                            .iter()
                            .any(|kind| ext.eq_ignore_ascii_case(kind))
                    })
                {
                    let relative = file
                        .strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .ok_or_else(|| Error("non-UTF8 guest file path".into()))?;
                    let mut name = guest.to_vec();
                    if !name.is_empty() && !name.ends_with(b"/") && !name.ends_with(b"\\") {
                        name.push(b'/');
                    }
                    name.extend_from_slice(relative.as_bytes());
                    if let Some(index) = name.iter().rposition(|b| *b == b'/' || *b == b'\\') {
                        let path = name[..index].to_vec();
                        if !system.search_paths.contains(&path) {
                            system.search_paths.push(path);
                        }
                    }
                    let bytes = std::fs::read(&file)
                        .map_err(|e| Error(format!("{}: {e}", file.display())))?;
                    if system.files.get(&name).is_some() {
                        return Err(Error(format!(
                            "ambiguous guest file {}",
                            String::from_utf8_lossy(&name)
                        )));
                    }
                    system.files.insert(&name, bytes);
                }
            }
            Ok(())
        }
        collect(root, root, guest_directory, &mut system)?;
        Ok(system)
    }

    /// Build a zero-file `VirtualSystem` for headless native simulations.
    ///
    /// Supplies only the default in-memory database tables required by startup
    /// without reading `resource.pack` or scanning any asset directories.
    pub fn headless_system() -> VirtualSystem {
        let mut system = VirtualSystem::default();
        system.database_tables = Some(media_pack::default_database_tables());
        system
    }

    /// Build a `VirtualSystem` for the native runtime exclusively from
    /// `runtime/resource.pack` (PNG + Ogg Vorbis + Deflate) and in-memory
    /// default database tables, with no loose-file fallback.
    pub fn native_guest_system(root: &Path, guest_directory: &[u8]) -> Result<VirtualSystem> {
        let pack = media_pack::MediaPack::open_required(root)?;
        let mut system = Self::headless_system();
        pack.mount_guest_files(guest_directory, &mut system)?;
        Ok(system)
    }
    #[cfg(not(feature = "virtools"))]
    pub fn decode(_files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<Self> {
        Err(Error(
            "original NMO/CMO assets require the virtools feature".into(),
        ))
    }

    #[cfg(feature = "virtools")]
    pub fn decode(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<Self> {
        let mut resources = BTreeMap::new();
        let mut paths = std::collections::BTreeSet::new();
        for (file, bytes) in files {
            let file = file.replace('\\', "/");
            let path = Path::new(&file);
            if file.contains(':')
                || path.is_absolute()
                || path
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err(Error(format!("invalid resource path {file}")));
            }
            let namespace = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| Error("missing resource namespace".into()))?
                .to_owned();
            let key = namespace.to_ascii_lowercase();
            if resources.contains_key(&key) || !paths.insert(file.to_ascii_lowercase()) {
                return Err(Error(format!("ambiguous resource namespace {namespace}")));
            }
            let sha256 = format!("{:x}", Sha256::digest(&bytes));
            let scene = Arc::new(
                virtools_runtime::assets::scene::decode(&bytes)
                    .map_err(|error| Error(format!("{file}: {error}")))?,
            );
            resources.insert(
                key,
                Resource {
                    namespace,
                    path: file,
                    sha256,
                    backend: ResourceBackend::Original(scene),
                    preparations: Vec::new(),
                },
            );
        }
        if resources.is_empty() {
            return Err(Error("empty resource pack".into()));
        }
        Ok(Self {
            resources,
            native_sha256: None,
            #[cfg(feature = "ballance-runtime")]
            native_preparations: 0,
            _shared_catalog: None,
            inertia_cache: Default::default(),
            #[cfg(feature = "ballance-runtime")]
            surface_cache: None,
        })
    }
    pub fn entries(&self) -> impl Iterator<Item = &Resource> {
        self.resources.values()
    }
    pub fn resource(&self, name: &str) -> Result<Arc<SceneResource>> {
        Ok(self.resolve(name)?.scene().clone())
    }
    #[cfg(feature = "virtools")]
    pub fn original_resource(
        &self,
        name: &str,
    ) -> Result<Arc<virtools_runtime::assets::scene::SceneResource>> {
        Ok(self.resolve(name)?.original()?.clone())
    }
    #[cfg(feature = "virtools")]
    pub fn prepare_original(
        &mut self,
        name: &str,
        description: &str,
        transform: impl FnOnce(&mut virtools_runtime::assets::scene::SceneResource) -> Result<()>,
    ) -> Result<()> {
        if description.is_empty() {
            return Err(Error("empty resource preparation description".into()));
        }
        let entry = self.resolve(name)?;
        let key = entry.namespace.to_ascii_lowercase();
        let mut original = (**entry.original()?).clone();
        transform(&mut original)?;
        original.bind()?;
        let entry = self.resources.get_mut(&key).unwrap();
        entry.backend = ResourceBackend::Original(Arc::new(original));
        entry.preparations.push(description.into());
        Ok(())
    }
    fn resolve(&self, name: &str) -> Result<&Resource> {
        let path = name.replace('\\', "/");
        let stem = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error("invalid resource name".into()))?;
        let resource = self
            .resources
            .get(&stem.to_ascii_lowercase())
            .ok_or_else(|| Error(format!("missing resource {name}")))?;
        if path.contains('/') && !resource.path.eq_ignore_ascii_case(&path) {
            return Err(Error(format!("resource path does not match pack: {name}")));
        }
        Ok(resource)
    }
    /// Prepare a private resource copy before creating simulations. Shared packs
    /// remain unchanged; failed preparations leave this pack unchanged as well.
    /// Native topology edits are authored offline as transfer variants.
    pub fn prepare(
        &mut self,
        name: &str,
        description: &str,
        transform: impl FnOnce(&mut SceneResource) -> Result<()>,
    ) -> Result<()> {
        if description.is_empty() {
            return Err(Error("empty resource preparation description".into()));
        }
        let key = self.resolve(name)?.namespace.to_ascii_lowercase();
        let entry = self.resources.get_mut(&key).unwrap();
        match &mut entry.backend {
            #[cfg(feature = "virtools")]
            ResourceBackend::Original(_) => {
                self.prepare_original(name, description, |source| transform(source))
            }
            #[cfg(feature = "ballance-runtime")]
            ResourceBackend::Native { scene, .. } => {
                Arc::make_mut(scene).prepare(transform)?;
                entry.preparations.push(description.into());
                Ok(())
            }
        }
    }
    pub fn native_sha256(&self) -> Option<&str> {
        self.native_sha256.as_deref()
    }

    pub fn identity(&self, profile: &str, floating_point_environment: &str) -> RuntimeIdentity {
        RuntimeIdentity {
            profile: profile.into(),
            components: Vec::new(),
            assets: self
                .resources
                .values()
                .map(|r| (r.path.clone(), r.sha256.clone()))
                .collect(),
            settings: self
                .resources
                .values()
                .filter(|r| !r.preparations.is_empty())
                .map(|r| {
                    (
                        format!("resource_preparations:{}", r.path),
                        format!("{:?}", r.preparations),
                    )
                })
                .collect(),
            floating_point_environment: floating_point_environment.into(),
        }
    }
}

pub mod media_pack;
#[cfg(feature = "ballance-runtime")]
#[doc(hidden)]
pub mod native;
pub mod player_hotfix;
