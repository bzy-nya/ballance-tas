use self::surfaces::SurfaceCache;
pub use self::surfaces::SurfaceImage;
use super::{Error, Preparation, Resource, ResourceBackend, ResourcePack, Result};
mod geometry;
pub(crate) mod surfaces;
use crate::physics::world::InertiaCache;
pub use crate::physics::world::InertiaImage;
use ballance_runtime::scene::Scene;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Component, Path},
    sync::Arc,
};
mod pack;
use ballance_runtime::scene::Gameplay;
pub use pack::{MenuLayout, write_bundle, write_menu_pack};

/// Hash only the edited scene at prepare time. NativeScene::prepare preserves
/// the binding Arc. Match the rest exhaustively so new writable fields cannot
/// accidentally escape the checkpoint identity.
pub(super) fn prepared_scene_sha256(
    source: &ballance_host::assets::scene::SceneResource,
) -> Result<String> {
    use ballance_host::assets::{lifecycle::SavedScene, scene::SceneResource};
    use sha2::{Digest, Sha256};
    let SceneResource {
        objects,
        meshes,
        entities,
        groups,
        tables,
        parameters,
        structures,
        bindings: _,
        lifecycle:
            SavedScene {
                descriptors,
                settings,
                environment,
                level,
            },
        owners,
        attribute_types,
        messages,
        presentation,
    } = source;
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            objects,
            meshes,
            entities,
            groups,
            tables,
            parameters,
            structures,
            (descriptors, settings, environment, level),
            owners,
            attribute_types,
            messages,
            presentation,
        ),
    )
    .map_err(|e| Error(format!("cannot identify prepared scene: {e}")))?;
    Ok(format!("{:x}", hash.finalize()))
}

pub const VERSION: u32 = 10;
const MAX_SCENE_JSON: u64 = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub version: u32,
    pub level: u8,
    pub inertia: InertiaImage,
    #[serde(default)]
    pub surfaces: SurfaceImage,
    pub scenes: Vec<SceneEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneEntry {
    pub namespace: String,
    pub source: String,
    pub source_sha256: String,
    pub scene: Scene,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<u8, Prepared>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepared {
    #[serde(default, skip_serializing_if = "Gameplay::is_empty")]
    pub gameplay: Gameplay,
    pub removed_play_minions: usize,
}

impl SceneEntry {
    /// A disconnected particle input requests the emitter default. Resolve this
    /// while the source parameters are still present, including in older packs.
    pub fn resolve_particle_defaults(&mut self) {
        use ballance_host::assets::parameter::Parameter;
        let values = &self.scene.parameters.entries;
        for game in std::iter::once(&mut self.scene.gameplay)
            .chain(self.variants.values_mut().map(|v| &mut v.gameplay))
        {
            for property in game.particle_sources_mut().flat_map(|e| &mut e.properties) {
                if property.is_some_and(|id| {
                    matches!(values.get(&id), Some(Parameter::Input { source: None, .. }))
                }) {
                    *property = None;
                }
            }
        }
    }
}

impl ResourcePack {
    pub fn captured_inertia(&self) -> InertiaImage {
        self.inertia_cache.image()
    }

    /// Collect collision geometry during the offline transfer startup.
    pub fn enable_surface_capture(&mut self) {
        self.surface_cache = Some(Arc::new(SurfaceCache::Capture(Default::default())));
    }

    pub fn captured_surfaces(&self) -> SurfaceImage {
        self.surface_cache
            .as_ref()
            .map_or_else(SurfaceImage::default, |cache| cache.image())
    }

    /// A playable level needs both pack files. Loading verifies their contents.
    pub fn has_native_level(root: &Path, number: u8) -> bool {
        let runtime = root.join("runtime");
        runtime.join(pack::filename(number)).is_file()
            && runtime.join(pack::SHARED_FILENAME).is_file()
    }

    pub fn load_native_level(root: &Path, number: u8) -> Result<Self> {
        pack::load(&root.join("runtime"), number)
    }

    /// Load a custom native `.pack` map bundle, resolving `shared.pack` from either
    /// the bundle's directory or `<root>/runtime`. Returns `(pack, level_slot)`.
    pub fn load_native_pack_file(root: &Path, pack_path: &Path) -> Result<(Self, u8)> {
        pack::load_file(&root.join("runtime"), pack_path)
    }

    /// Standalone desktop menu resources, without a game level.
    pub fn load_menu_assets(root: &Path) -> Result<Self> {
        pack::load_menu(&root.join("runtime"))
    }

    /// Authored menu layout metadata stored inside `runtime/menu.pack`.
    pub fn load_menu_layout(root: &Path) -> Result<MenuLayout> {
        pack::load_menu_layout(&root.join("runtime"))
    }

    pub(crate) fn use_native_preparation(
        &mut self,
        preparation: Preparation,
    ) -> Result<Option<usize>> {
        if self.native_sha256.is_none() {
            return Ok(None);
        }
        let bit = preparation as u8;
        let selected = self.native_preparations | bit;
        let mut changes = Vec::new();
        let mut removed = 0;
        for entry in self.resources.values_mut() {
            let (scene, variants) = match &mut entry.backend {
                ResourceBackend::Native {
                    scene, variants, ..
                } => (scene, variants),
                #[cfg(feature = "virtools")]
                ResourceBackend::Original(_) => continue,
            };
            let available = variants.keys().fold(0, |mask, variant| mask | variant);
            if available & bit == 0 {
                continue;
            }
            let variant = &variants[&(available & selected)];
            removed += variant.removed_play_minions;
            if self.native_preparations != selected {
                let next = variant
                    .gameplay
                    .clone()
                    .bind((**scene.scene()).clone())
                    .map_err(|error| Error(format!("{}: {error}", entry.namespace)))?;
                changes.push((scene, &mut entry.preparations, next));
            }
        }
        for (scene, preparations, next) in changes {
            *scene = Arc::new(next);
            preparations.push(preparation.description().into());
        }
        self.native_preparations = selected;
        Ok(Some(removed))
    }
}

fn bind_entries(entries: Vec<SceneEntry>) -> Result<BTreeMap<String, Resource>> {
    let mut resources = BTreeMap::new();
    for entry in entries {
        validate_variants(&entry.variants)?;
        let name = Path::new(&entry.source);
        if name.file_stem().and_then(|stem| stem.to_str()) != Some(&entry.namespace)
            || name
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || entry.source.contains(['\\', ':'])
            || entry.source_sha256.len() != 64
            || entry.source_sha256.bytes().any(|b| !b.is_ascii_hexdigit())
        {
            return Err(Error(format!("invalid scene provenance {}", entry.source)));
        }

        let scene = entry
            .scene
            .load()
            .map_err(|error| Error(format!("{}: {error}", entry.namespace)))?;
        let scene = Arc::new(scene);
        let key = entry.namespace.to_ascii_lowercase();
        if resources
            .insert(
                key,
                Resource {
                    namespace: entry.namespace,
                    path: entry.source,
                    sha256: entry.source_sha256,
                    backend: ResourceBackend::Native {
                        scene,
                        variants: Arc::new(entry.variants),
                        prepared_sha256: None,
                    },
                    preparations: vec![],
                },
            )
            .is_some()
        {
            return Err(Error("duplicate scene in rule assets".into()));
        }
    }
    Ok(resources)
}

fn validate_variants(variants: &BTreeMap<u8, Prepared>) -> Result<()> {
    let mask = variants.keys().fold(0, |mask, bits| mask | bits);
    if mask & !Preparation::MASK != 0
        || variants.contains_key(&0)
        || (1..=mask).filter(|bits| bits & mask == *bits).any(|bits| {
            variants.get(&bits).is_none_or(|variant| {
                (variant.removed_play_minions != 0)
                    != (bits & Preparation::RewritePlayMinion as u8 != 0)
            })
        })
    {
        return Err(Error("invalid native scene preparations".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_pack_supplies_its_lights_and_camera_targets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let menu = ResourcePack::load_menu_assets(&root).unwrap();
        let gameplay = menu.resource("Gameplay").unwrap();
        let lights = &gameplay.presentation.lights;
        assert_eq!(lights.len(), 2);
        for (&id, &light) in lights {
            assert_eq!(gameplay.light(id), Some(light));
        }
        let camera = menu.resource("Camera").unwrap();
        let lens = camera.find(b"InGameCam", 35).unwrap();
        assert_eq!(
            camera.camera_target(lens),
            Some(camera.find(b"Cam_Target", 33).unwrap())
        );
    }
}
