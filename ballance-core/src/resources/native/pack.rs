//! V2 packs separate the shared scene catalog from per-level data.
use super::{
    Archive, AssemblyImage, InertiaCache, InertiaImage, MAX_SCENE_JSON, Resource, ResourcePack,
    SceneEntry, SurfaceCache, SurfaceImage, assembly_for, bind_entries, geometry,
    variants::Variant,
};
use crate::{Error, Result, error::physics_error, tas_support::events::EventImage};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use virtools_runtime::assets::frozen::{ObjectSlot, Scene, ScheduleSpec};

type Catalog = BTreeMap<String, Resource>;
static CATALOGS: OnceLock<Mutex<BTreeMap<[u8; 32], Weak<Catalog>>>> = OnceLock::new();
const MAGIC: &[u8; 8] = b"BLNCPK2\0";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory {
    level: u8,
    shared: Option<[u8; 32]>,
    scenes: Vec<Entry>,
    inertia: InertiaImage,
    assembly: Option<AssemblyImage>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    namespace: String,
    source: String,
    source_sha256: String,
    scene: Scene<ScheduleSpec>,
    events: EventImage,
    variants: BTreeMap<u8, Variant>,
}

impl Entry {
    fn from_scene(entry: SceneEntry) -> Self {
        let scene = entry.scene.map_schedule(ScheduleSpec::from_schedule);
        let variants = entry
            .variants
            .into_iter()
            .map(|(mask, prepared)| (mask, Variant::new(&scene.schedule, prepared)))
            .collect();
        Self {
            namespace: entry.namespace,
            source: entry.source,
            source_sha256: entry.source_sha256,
            scene,
            events: entry.events,
            variants,
        }
    }

    fn expand(self) -> Result<SceneEntry> {
        let slots = self.scene.slots.len();
        let variants = self
            .variants
            .into_iter()
            .map(|(mask, variant)| Ok((mask, variant.expand(&self.scene.schedule, slots)?)))
            .collect::<Result<_>>()?;
        let scene = self.scene.try_map_schedule(|spec| {
            spec.expand(
                slots,
                self.events
                    .signals
                    .iter()
                    .map(|(event, _)| *event)
                    .collect(),
            )
        })?;
        Ok(SceneEntry {
            namespace: self.namespace,
            source: self.source,
            source_sha256: self.source_sha256,
            scene,
            events: self.events,
            variants,
        })
    }
}

pub(super) fn filename(level: u8) -> String {
    format!("Level_{level:02}.pack")
}
fn shared_filename(digest: &[u8; 32]) -> String {
    let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("Shared_{hash}.pack")
}

/// Emit the shared catalog first and publish the level only after its dependency exists.
pub fn write_bundle(
    destination: &Path,
    archive: Archive,
    assembly: Option<AssemblyImage>,
) -> Result<()> {
    let level = archive.level;
    if level == 0 {
        return Err(Error("gameplay packs require a level".into()));
    }
    let (layout, shared): (Vec<_>, Vec<_>) = archive.scenes.into_iter().partition(|entry| {
        entry
            .namespace
            .eq_ignore_ascii_case(&format!("Level_{level:02}"))
    });
    if layout.len() != 1 || shared.is_empty() {
        return Err(Error(
            "native bundle requires a map and shared resources".into(),
        ));
    }
    fs::create_dir_all(destination).map_err(io_error)?;
    let common = Directory {
        level: 0,
        shared: None,
        scenes: shared.into_iter().map(Entry::from_scene).collect(),
        inertia: InertiaImage::default(),
        assembly: None,
    };
    let common = encode(common, &SurfaceImage::default())?;
    let digest: [u8; 32] = Sha256::digest(&common).into();
    let common_path = destination.join(shared_filename(&digest));
    if !fs::read(&common_path).is_ok_and(|existing| existing == common) {
        publish(&common_path, &common)?;
    }
    let level_file = Directory {
        level,
        shared: Some(digest),
        scenes: layout.into_iter().map(Entry::from_scene).collect(),
        inertia: archive.inertia,
        assembly,
    };
    publish(
        &destination.join(filename(level)),
        &encode(level_file, &archive.surfaces)?,
    )
}

fn io_error(error: std::io::Error) -> Error {
    Error(error.to_string())
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let temporary = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?
            .write_all(bytes)?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(io_error)
}

fn encode(mut directory: Directory, surfaces: &SurfaceImage) -> Result<Vec<u8>> {
    let meshes = compressed(|writer| {
        let mut out = geometry::Writer(writer);
        out.count(directory.scenes.len())?;
        for entry in &mut directory.scenes {
            let meshes = std::mem::take(&mut entry.scene.meshes);
            out.count(meshes.len())?;
            for (id, mesh) in meshes {
                out.u32(id)?;
                geometry::write_mesh(&mut out, &mesh)?;
            }
        }
        Ok(())
    })?;
    let symbols =
        compressed(|writer| write_slots(&mut geometry::Writer(writer), &mut directory.scenes))?;
    let scene = compressed(|writer| {
        serde_json::to_writer(writer, &directory).map_err(|error| Error(error.to_string()))
    })?;
    let surface = compressed(|writer| surfaces.write_binary(&mut geometry::Writer(writer)))?;
    let mut out = geometry::Writer(MAGIC.to_vec());
    for chunk in [scene, symbols, meshes, surface] {
        out.count(chunk.len())?;
        out.bytes(&chunk)?;
    }
    Ok(out.0)
}

fn compressed(write: impl FnOnce(&mut GzEncoder<Vec<u8>>) -> Result<()>) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    write(&mut encoder)?;
    encoder.finish().map_err(io_error)
}

fn decode(bytes: &[u8]) -> Result<(Directory, SurfaceImage)> {
    let mut pack = geometry::Reader(bytes);
    if pack.take(MAGIC.len())? != MAGIC {
        return Err(Error("invalid native pack header".into()));
    }
    let directory = read_section(&mut pack)?;
    let symbols = read_section(&mut pack)?;
    let meshes = read_section(&mut pack)?;
    let surfaces = read_section(&mut pack)?;
    pack.finish()?;
    let mut directory: Directory =
        serde_json::from_slice(&directory).map_err(|error| Error(error.to_string()))?;
    read_slots(&symbols, &mut directory.scenes)?;
    let mut meshes = geometry::Reader(&meshes);
    if meshes.count(4)? != directory.scenes.len() {
        return Err(Error(
            "native mesh section has a different scene count".into(),
        ));
    }
    for entry in &mut directory.scenes {
        if !entry.scene.meshes.is_empty() {
            return Err(Error("inline mesh in native pack".into()));
        }
        for _ in 0..meshes.count(32)? {
            let id = meshes.u32()?;
            if entry
                .scene
                .meshes
                .insert(id, geometry::read_mesh(&mut meshes)?)
                .is_some()
            {
                return Err(Error("duplicate packed mesh".into()));
            }
        }
    }
    meshes.finish()?;
    let mut reader = geometry::Reader(&surfaces);
    let surfaces = SurfaceImage::read_binary(&mut reader)?;
    reader.finish()?;
    Ok((directory, surfaces))
}

fn write_slots(writer: &mut geometry::Writer<impl Write>, scenes: &mut [Entry]) -> Result<()> {
    let slot_names: BTreeSet<_> = scenes
        .iter()
        .flat_map(|entry| &entry.scene.slots)
        .map(|slot| slot.name.clone())
        .collect();
    writer.count(slot_names.len())?;
    let mut indexed = BTreeMap::new();
    for (index, name) in slot_names.into_iter().enumerate() {
        writer.count(name.len())?;
        writer.bytes(&name)?;
        indexed.insert(name, index);
    }
    writer.count(scenes.len())?;
    for entry in scenes {
        let slots = std::mem::take(&mut entry.scene.slots);
        writer.list(&slots, |writer, slot| {
            writer.u32(slot.original_id)?;
            writer.u32(slot.class)?;
            writer.count(indexed[&slot.name])
        })?;
    }
    Ok(())
}

fn read_slots(bytes: &[u8], scenes: &mut [Entry]) -> Result<()> {
    let mut reader = geometry::Reader(bytes);
    let names = reader.list(4, |r| {
        let len = r.count(1)?;
        r.take(len)
    })?;
    if reader.count(4)? != scenes.len() {
        return Err(Error(
            "native object section has a different scene count".into(),
        ));
    }
    for entry in scenes {
        if !entry.scene.slots.is_empty() {
            return Err(Error("inline object slots in native pack".into()));
        }
        entry.scene.slots = reader.list(12, |reader| {
            let original_id = reader.u32()?;
            let class = reader.u32()?;
            let name = names
                .get(reader.u32()? as usize)
                .ok_or_else(|| Error("invalid native object name index".into()))?
                .to_vec();
            Ok(ObjectSlot {
                original_id,
                class,
                name,
            })
        })?;
    }
    reader.finish()
}

fn read_section(pack: &mut geometry::Reader<'_>) -> Result<Vec<u8>> {
    let len = pack.count(1)?;
    let mut unzip = GzDecoder::new(pack.take(len)?).take(MAX_SCENE_JSON + 1);
    let mut data = Vec::new();
    unzip.read_to_end(&mut data).map_err(io_error)?;
    if unzip.limit() == 0 || !unzip.into_inner().into_inner().is_empty() {
        return Err(Error("invalid native pack section length".into()));
    }
    Ok(data)
}

fn common(destination: &Path, key: [u8; 32]) -> Result<Arc<Catalog>> {
    let catalogs = CATALOGS.get_or_init(Mutex::default);
    if let Some(catalog) = catalogs.lock().unwrap().get(&key).and_then(Weak::upgrade) {
        return Ok(catalog);
    }
    let path = destination.join("runtime").join(shared_filename(&key));
    let bytes = fs::read(&path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    if <[u8; 32]>::from(Sha256::digest(&bytes)) != key {
        return Err(Error(format!(
            "shared catalog hash does not match {}",
            path.display()
        )));
    }
    let (directory, surfaces) = decode(&bytes)?;
    if directory.level != 0
        || directory.shared.is_some()
        || directory.assembly.is_some()
        || !surfaces.is_empty()
        || !directory.inertia.is_empty()
        || directory.scenes.is_empty()
        || directory
            .scenes
            .iter()
            .any(|scene| scene.namespace.to_ascii_lowercase().starts_with("level_"))
    {
        return Err(Error("invalid shared catalog".into()));
    }
    let entries = directory
        .scenes
        .into_iter()
        .map(Entry::expand)
        .collect::<Result<Vec<_>>>()?;
    let needs_local_sprites = entries.iter().any(|entry| {
        entry.scene.presentation.sprites_3d.is_none()
            && entry.scene.slots.iter().any(|slot| slot.class == 37)
    });
    let loaded = Arc::new(bind_entries(destination, entries)?);
    if needs_local_sprites {
        // Legacy Sprite3D recovery depends on the source files in this
        // installation. A pack-only install may have the same digest.
        return Ok(loaded);
    }
    let mut catalogs = catalogs.lock().unwrap();
    catalogs.retain(|_, entry| entry.strong_count() != 0);
    if let Some(other) = catalogs.get(&key).and_then(Weak::upgrade) {
        return Ok(other);
    }
    catalogs.insert(key, Arc::downgrade(&loaded));
    Ok(loaded)
}

pub(super) fn load(root: &Path, path: &Path, level: u8) -> Result<ResourcePack> {
    let bytes = fs::read(path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    let (directory, surfaces) =
        decode(&bytes).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    if directory.level != level
        || directory.scenes.len() != 1
        || !directory.scenes[0]
            .namespace
            .eq_ignore_ascii_case(&format!("Level_{level:02}"))
    {
        return Err(Error("invalid native map pack".into()));
    }
    let key = directory
        .shared
        .ok_or_else(|| Error("missing shared catalog digest".into()))?;
    let common = common(root, key)?;
    let map = directory
        .scenes
        .into_iter()
        .map(Entry::expand)
        .collect::<Result<Vec<_>>>()?;
    let sources = common
        .values()
        .map(|entry| (&entry.namespace, &entry.sha256))
        .chain(
            map.iter()
                .map(|entry| (&entry.namespace, &entry.source_sha256)),
        )
        .collect();
    let assembly = assembly_for(directory.assembly, level, &sources)?;
    let mut resources = (*common).clone();
    if let Some(assembly) = assembly {
        let init = resources
            .get_mut("levelinit")
            .ok_or_else(|| Error("assembly requires Levelinit".into()))?;
        super::bind_assembly(init, assembly)?;
    }
    resources.extend(bind_entries(root, map)?);
    Ok(ResourcePack {
        resources,
        root: Some(root.to_owned()),
        native_sha256: Some(format!("{:x}", Sha256::digest(&bytes))),
        native_preparations: 0,
        inertia_cache: Arc::new(InertiaCache::from_image(directory.inertia).map_err(physics_error)?),
        surface_cache: SurfaceCache::load(surfaces)?,
        _shared_catalog: Some(common),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pack_reuses_bound_shared_resources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let first = ResourcePack::load_rule_assets(&root, 1).unwrap();
        let second = ResourcePack::load_rule_assets(&root, 1).unwrap();
        assert!(Arc::ptr_eq(
            &first.resource("Gameplay").unwrap(),
            &second.resource("Gameplay").unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &first.resource("Level_01").unwrap(),
            &second.resource("Level_01").unwrap()
        ));
        let camera = second.resource("Camera").unwrap();
        let lens = camera.find(b"InGameCam", 35).unwrap();
        assert_eq!(
            camera.camera_target(lens).unwrap(),
            Some(camera.find(b"Cam_Target", 33).unwrap())
        );
    }

    #[test]
    fn legacy_reward_sprites_are_restored_from_matching_nmos() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let runtime = root.join("runtime");
        let (level, _) = decode(&fs::read(runtime.join(filename(1))).unwrap()).unwrap();
        let shared = fs::read(runtime.join(shared_filename(&level.shared.unwrap()))).unwrap();
        let (directory, _) = decode(&shared).unwrap();
        for entry in directory
            .scenes
            .into_iter()
            .filter(|entry| matches!(entry.namespace.as_str(), "P_Extra_Life" | "P_Extra_Point"))
        {
            let mut entry = entry.expand().unwrap();
            let authored = entry.scene.presentation.sprites_3d.take().unwrap();
            assert!(!authored.is_empty());
            entry.restore_presentation(&runtime).unwrap();
            assert!(entry.scene.presentation.sprites_3d.is_none());
            entry.restore_presentation(&root).unwrap();
            assert_eq!(entry.scene.presentation.sprites_3d, Some(authored));
        }
    }
}
