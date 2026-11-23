//! Resource packs and file mounts used to start a simulation.
use crate::{
    Error, Result, SimulationConfig,
    runtime::{GameplayRuntime, RuntimeIdentity},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use virtools_runtime::{assets::scene::SceneResource, system::VirtualSystem};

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
    let (pack, system) = rayon::join(
        || ResourcePack::load_rule_assets(root, level),
        || ResourcePack::guest_system(root, guest_directory),
    );
    Ok((
        pack?,
        SimulationConfig {
            system: system?,
            ..Default::default()
        },
    ))
}

#[derive(Debug, Clone)]
pub struct Resource {
    pub namespace: String,
    pub path: String,
    pub sha256: String,
    pub scene: Arc<SceneResource>,
    native_variants: Arc<BTreeMap<u8, native::Prepared>>,
    pub(crate) native_events: Option<crate::tas_support::events::EventImage>,
    /// Explicit caller transformations, in application order. The hash above
    /// continues to identify the original supplied bytes.
    pub preparations: Vec<String>,
}
#[derive(Debug, Clone)]
pub struct ResourcePack {
    resources: BTreeMap<String, Resource>,
    root: Option<PathBuf>,
    native_sha256: Option<String>,
    native_preparations: u8,
    _shared_catalog: Option<Arc<BTreeMap<String, Resource>>>,
    pub(crate) inertia_cache: Arc<crate::physics::world::InertiaCache>,
    pub(crate) surface_cache: Option<Arc<native::surfaces::SurfaceCache>>,
}
impl ResourcePack {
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
        let mut pack = Self::decode(files)?;
        pack.root = Some(root.to_owned());
        Ok(pack)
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
                    .any(|c| !matches!(c, Component::Normal(_)))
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
                SceneResource::decode(&bytes).map_err(|error| Error(format!("{file}: {error}")))?,
            );
            resources.insert(
                key,
                Resource {
                    namespace,
                    path: file,
                    sha256,
                    scene,
                    native_events: None,
                    native_variants: Default::default(),
                    preparations: Vec::new(),
                },
            );
        }
        if resources.is_empty() {
            return Err(Error("empty resource pack".into()));
        }
        Ok(Self {
            resources,
            root: None,
            native_sha256: None,
            native_preparations: 0,
            _shared_catalog: None,
            inertia_cache: Default::default(),
            surface_cache: None,
        })
    }
    pub fn entries(&self) -> impl Iterator<Item = &Resource> {
        self.resources.values()
    }
    pub fn resource(&self, name: &str) -> Result<Arc<SceneResource>> {
        Ok(self.resolve(name)?.scene.clone())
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
        let resource = self.resolve(name)?;
        let key = resource.namespace.to_ascii_lowercase();
        let mut scene = (*resource.scene).clone();
        transform(&mut scene)?;
        if resource.scene.execution.is_some()
            && (scene.execution.is_none()
                || scene.document.objects.len() != resource.scene.document.objects.len()
                || scene.graph != resource.scene.graph
                || scene.owners != resource.scene.owners)
        {
            return Err(Error(
                "scene topology edits require transfer for native assets".into(),
            ));
        }
        let resource = self.resources.get_mut(&key).unwrap();
        resource.scene = Arc::new(scene);
        resource.preparations.push(description.into());
        Ok(())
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

#[doc(hidden)]
pub mod native;
pub mod player_hotfix;
mod runtime_format;
