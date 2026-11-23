use self::surfaces::SurfaceCache;
pub use self::surfaces::SurfaceImage;
use super::{Error, Resource, ResourcePack, Result};
pub use crate::physics::world::InertiaImage;
use crate::{error::physics_error, physics::world::InertiaCache};
use crate::tas_support::events::EventImage;
use ballance_runtime::assembly::Assembly;
use flate2::bufread::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufReader, Read},
    path::{Component, Path},
    sync::Arc,
};
use virtools_runtime::assets::{
    appearance::{Camera, Light, Sprite3d},
    frozen::{Scene, Schedule},
    nmo::Document,
};
pub(crate) mod geometry;
mod pack;
pub(crate) mod surfaces;
mod variants;
pub use pack::write_bundle;

pub const VERSION: u32 = 1;
const MAX_SCENE_JSON: u64 = 256 * 1024 * 1024;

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
    pub events: EventImage,
    pub variants: BTreeMap<u8, Prepared>,
}

/// Construction data generated from the same original layouts as the scene pack.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssemblyImage {
    pub version: u32,
    pub level: u8,
    pub sources: BTreeMap<String, String>,
    pub construction: Assembly,
}

pub const ASSEMBLY_VERSION: u32 = 1;

fn read_assembly(root: &Path, number: u8) -> Result<Option<(AssemblyImage, Vec<u8>)>> {
    if number != 1 {
        return Ok(None);
    }
    let path = root.join("runtime/Level_01.assembly.json");
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error(format!("{}: {error}", path.display()))),
    };
    let image: AssemblyImage = serde_json::from_slice(&data)
        .map_err(|error| Error(format!("{}: {error}", path.display())))?;
    if image.version != ASSEMBLY_VERSION || image.level != number {
        return Err(Error(format!("invalid level assembly {}", path.display())));
    }
    Ok(Some((image, data)))
}

impl SceneEntry {
    fn restore_presentation(&mut self, root: &Path) -> Result<()> {
        let missing_lights = self.scene.presentation.lights.is_none();
        let missing_camera_targets = self.scene.presentation.camera_targets.is_none();
        let missing_sprites = self.scene.presentation.sprites_3d.is_none();
        if !missing_lights && !missing_camera_targets && !missing_sprites {
            return Ok(());
        }
        let mut slots = self
            .scene
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| match slot.class {
                35 => missing_camera_targets,
                37 => missing_sprites,
                38 | 39 => missing_lights,
                _ => false,
            })
            .peekable();
        let mut lights = BTreeMap::new();
        let mut camera_targets = BTreeMap::new();
        let mut sprites = BTreeMap::new();
        if slots.peek().is_some() {
            let source = fs::read(root.join(&self.source)).ok().filter(|bytes| {
                format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(&self.source_sha256)
            });
            let Some(source) = source else {
                if slots.any(|(_, slot)| slot.class != 37) {
                    return Err(Error(format!(
                        "native scene {} is missing light or camera target data. Update the scene package or install its original {}",
                        self.namespace, self.source
                    )));
                }
                // Older archives without the original NMO still support headless replay.
                return Ok(());
            };
            let document = Document::decode(&source)?;
            for (id, slot) in slots {
                let object = document
                    .objects
                    .get(id)
                    .filter(|object| {
                        object.saved_id == slot.original_id
                            && object.class_id == slot.class
                            && object.name == slot.name
                    })
                    .ok_or_else(|| {
                        Error(format!(
                            "invalid presentation slot {id} in {}",
                            self.namespace
                        ))
                    })?;
                if let Some(light) = Light::decode(object)? {
                    lights.insert(id as u32, light);
                }
                if let Some(target) = Camera::decode_target(object)? {
                    camera_targets.insert(id as u32, target);
                }
                if let Some(sprite) = Sprite3d::decode(object)? {
                    sprites.insert(id as u32, sprite);
                }
            }
        }
        if missing_lights {
            self.scene.presentation.lights = Some(lights);
        }
        if missing_camera_targets {
            self.scene.presentation.camera_targets = Some(camera_targets);
        }
        if missing_sprites {
            self.scene.presentation.sprites_3d = Some(sprites);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepared {
    pub schedule: Schedule,
    pub events: EventImage,
    pub removed_play_minions: usize,
}

fn validate_event_points(schedule: &Schedule, events: &EventImage) -> Result<()> {
    if !schedule
        .plan
        .events
        .iter()
        .copied()
        .eq(events.signals.iter().map(|(point, _)| *point))
    {
        return Err(Error(
            "native schedule events do not match the level bindings".into(),
        ));
    }
    Ok(())
}

fn filename(level: u8) -> String {
    format!("Level_{level:02}.scene.json.gz")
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

    /// Check installation metadata without reading or decoding a scene archive.
    pub fn has_rule_assets(root: &Path, number: u8) -> bool {
        let runtime = root.join("runtime");
        (runtime.join(pack::filename(number)).is_file() || runtime.join(filename(number)).is_file())
            && runtime
                .join(super::runtime_format::rules_filename(number))
                .is_file()
    }

    pub fn load_rule_assets(root: &Path, number: u8) -> Result<Self> {
        let runtime = root.join("runtime");
        let bundle = runtime.join(pack::filename(number));
        if bundle.is_file() {
            pack::load(root, &bundle, number)
        } else {
            Self::load_native_assets(root, runtime.join(filename(number)), number)
        }
    }

    /// Standalone desktop menu resources, without a game level.
    pub fn load_menu_assets(root: &Path) -> Result<Self> {
        Self::load_native_assets(root, root.join("player/Menu.scene.json.gz"), 0)
    }

    fn load_native_assets(root: &Path, path: std::path::PathBuf, number: u8) -> Result<Self> {
        let bytes =
            fs::read(&path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
        let mut digest = Sha256::new();
        digest.update(&bytes);
        let mut decoded = GzDecoder::new(bytes.as_slice()).take(MAX_SCENE_JSON + 1);
        let archive: Archive = serde_json::from_reader(BufReader::new(&mut decoded))
            .map_err(|error| Error(format!("{}: {error}", path.display())))?;
        if decoded.limit() == 0 {
            return Err(Error(
                "native scene archive exceeds its decoded size limit".into(),
            ));
        }
        if archive.version != VERSION || archive.level != number || archive.scenes.is_empty() {
            return Err(Error(format!("invalid scene archive {}", path.display())));
        }
        let mut assembly = read_assembly(root, number)?.and_then(|(image, data)| {
            let expected: BTreeMap<_, _> = archive
                .scenes
                .iter()
                .map(|entry| (&entry.namespace, &entry.source_sha256))
                .collect();
            if image.sources.iter().eq(expected) {
                digest.update(data);
                Some(image.construction)
            } else {
                None
            }
        });
        let mut resources = bind_entries(root, archive.scenes)?;
        if let Some(assembly) = assembly.take() {
            let entry = resources
                .get_mut("levelinit")
                .ok_or_else(|| Error("assembly requires Levelinit".into()))?;
            bind_assembly(entry, assembly)?;
        }
        Ok(Self {
            resources,
            root: Some(root.to_owned()),
            native_sha256: Some(format!("{:x}", digest.finalize())),
            native_preparations: 0,
            inertia_cache: Arc::new(InertiaCache::from_image(archive.inertia).map_err(physics_error)?),
            surface_cache: SurfaceCache::load(archive.surfaces)?,
            _shared_catalog: None,
        })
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
        for (key, entry) in &self.resources {
            let available = entry
                .native_variants
                .keys()
                .fold(0, |mask, variant| mask | variant);
            if available & bit == 0 {
                continue;
            }
            let variant = &entry.native_variants[&(available & selected)];
            removed += variant.removed_play_minions;
            if self.native_preparations != selected {
                let mut scene = (*entry.scene).clone();
                variant
                    .schedule
                    .clone()
                    .apply(&mut scene)
                    .map_err(|error| Error(format!("{}: {error}", entry.namespace)))?;
                changes.push((key.clone(), Arc::new(scene), variant.events.clone()));
            }
        }
        for (key, scene, events) in changes {
            let entry = self.resources.get_mut(&key).expect("registered scene");
            entry.scene = scene;
            entry.native_events = Some(events);
            entry.preparations.push(preparation.description().into());
        }
        self.native_preparations = selected;
        Ok(Some(removed))
    }

    pub fn rule_assets_sha256(&self) -> Option<&str> {
        self.native_sha256.as_deref()
    }
}

fn assembly_for(
    image: Option<AssemblyImage>,
    number: u8,
    sources: &BTreeMap<&String, &String>,
) -> Result<Option<Assembly>> {
    let Some(image) = image else { return Ok(None) };
    if image.version != ASSEMBLY_VERSION || image.level != number {
        return Err(Error("invalid native assembly version or level".into()));
    }
    if !image
        .sources
        .iter()
        .eq(sources.iter().map(|(&k, &v)| (k, v)))
    {
        return Err(Error(
            "native assembly does not match the map and catalog".into(),
        ));
    }
    Ok(Some(image.construction))
}

fn bind_assembly(entry: &mut Resource, assembly: Assembly) -> Result<()> {
    if !entry.native_variants.is_empty()
        || entry
            .native_events
            .as_ref()
            .is_some_and(|events| !events.signals.is_empty())
    {
        return Err(Error(
            "level assembly requires an independent construction entry".into(),
        ));
    }
    Arc::make_mut(&mut entry.scene).bind_assembly(assembly)?;
    Ok(())
}

fn bind_entries(root: &Path, entries: Vec<SceneEntry>) -> Result<BTreeMap<String, Resource>> {
    let mut resources = BTreeMap::new();
    for mut entry in entries {
        validate_variants(&entry.variants)?;
        validate_event_points(&entry.scene.schedule, &entry.events)?;
        for variant in entry.variants.values() {
            validate_event_points(&variant.schedule, &variant.events)?;
        }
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
        entry.restore_presentation(root)?;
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
                    scene,
                    native_events: Some(entry.events),
                    native_variants: Arc::new(entry.variants),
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
    fn restores_original_lights_for_a_legacy_scene() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let archive = fs::read(root.join("player/Menu.scene.json.gz")).unwrap();
        let archive: Archive = serde_json::from_reader(GzDecoder::new(archive.as_slice())).unwrap();
        let entry = archive
            .scenes
            .into_iter()
            .find(|entry| entry.namespace == "Gameplay")
            .unwrap();
        let expected = entry.scene.presentation.lights.clone().unwrap();
        assert_eq!(expected.len(), 2);
        let mut legacy = serde_json::to_value(entry).unwrap();
        legacy["scene"]["presentation"]
            .as_object_mut()
            .unwrap()
            .remove("lights")
            .unwrap();
        let mut legacy: SceneEntry = serde_json::from_value(legacy).unwrap();
        assert!(legacy.restore_presentation(&root.join("runtime")).is_err());
        legacy.restore_presentation(&root).unwrap();
        let resource = legacy.scene.load().unwrap();
        for (id, light) in expected {
            assert_eq!(resource.light(id).unwrap(), Some(light));
        }
    }

    #[test]
    fn restores_original_camera_target_for_a_legacy_scene() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let bytes = fs::read(root.join("player/Menu.scene.json.gz")).unwrap();
        let archive: Archive = serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap();
        let mut entry = archive
            .scenes
            .into_iter()
            .find(|entry| entry.namespace == "Camera")
            .unwrap();
        let encoded = entry.scene.presentation.camera_targets.take().unwrap();
        assert_eq!(encoded.len(), 1);
        assert!(entry.restore_presentation(&root.join("runtime")).is_err());
        entry.restore_presentation(&root).unwrap();
        assert_eq!(entry.scene.presentation.camera_targets, Some(encoded));
        let resource = entry.scene.load().unwrap();
        let camera = resource.find(b"InGameCam", 35).unwrap();
        let target = resource.find(b"Cam_Target", 33).unwrap();
        assert_eq!(resource.camera_target(camera).unwrap(), Some(target));
    }
}
