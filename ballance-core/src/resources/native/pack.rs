//! Binary format for the shared scene catalog and individual maps.
use super::{
    Archive, InertiaCache, InertiaImage, MAX_SCENE_JSON, Resource, ResourcePack, SceneEntry,
    SurfaceCache, SurfaceImage, bind_entries, geometry,
};
use crate::{Error, Result, error::physics_error};
use ballance_host::assets::scene::ObjectSlot;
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

mod legacy;

type Catalog = BTreeMap<String, Resource>;
static CATALOGS: OnceLock<Mutex<BTreeMap<[u8; 32], Weak<Catalog>>>> = OnceLock::new();
pub(super) const SHARED_FILENAME: &str = "shared.pack";
pub(super) const MENU_FILENAME: &str = "menu.pack";
const MAGIC: &[u8; 8] = b"BLNCPK10";
const V8: &[u8; 8] = b"BLNCPK8\0";
const V9_MAP: &[u8; 8] = b"BLNCPK9\0";

/// Authored object names in the native menu pack used to bind desktop menu
/// navigation buttons to the original menu scene.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuLayout {
    pub main_start: String,
    pub level_back: String,
    pub level_button_prefix: String,
    pub level_count: u8,
}

impl Default for MenuLayout {
    fn default() -> Self {
        Self {
            main_start: "M_Main_But_1".into(),
            level_back: "M_Start_But_Back".into(),
            level_button_prefix: "M_Start_But_".into(),
            level_count: 13,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory {
    level: u8,
    shared: Option<[u8; 32]>,
    scenes: Vec<SceneEntry>,
    inertia: InertiaImage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    menu: Option<MenuLayout>,
}

pub(super) fn filename(level: u8) -> String {
    format!("Level_{level:02}.pack")
}
fn validate_map(entry: &SceneEntry) -> Result<()> {
    if entry.scene.layout.is_none() {
        return Err(Error(format!(
            "{} has no sector and respawn layout",
            entry.namespace
        )));
    }
    if !entry.scene.gameplay.is_empty()
        || entry
            .scene
            .slots
            .iter()
            .any(|o| matches!(o.class, 6 | 8 | 9))
        || !entry.variants.is_empty()
    {
        return Err(Error(format!(
            "{} contains executable scripts or startup overrides in its map data",
            entry.namespace
        )));
    }
    Ok(())
}

/// Emit the shared catalog first and publish the level only after its dependency exists.
pub fn write_bundle(destination: &Path, archive: Archive) -> Result<()> {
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
    validate_map(&layout[0])?;
    if !layout[0]
        .scene
        .layout
        .as_ref()
        .is_some_and(|m| m.program.is_some())
    {
        return Err(Error(
            "a new map must include a compiled fixture program".into(),
        ));
    }
    fs::create_dir_all(destination).map_err(io_error)?;
    let common = Directory {
        level: 0,
        shared: None,
        scenes: shared,
        inertia: InertiaImage::default(),
        menu: None,
    };
    let common = encode(common, &SurfaceImage::default())?;
    let digest: [u8; 32] = Sha256::digest(&common).into();
    let level_file = Directory {
        level,
        shared: Some(digest),
        scenes: layout,
        inertia: archive.inertia,
        menu: None,
    };
    let map = encode(level_file, &archive.surfaces)?;
    let common_path = destination.join(SHARED_FILENAME);
    if !fs::read(&common_path).is_ok_and(|existing| existing == common) {
        publish(&common_path, &common)?;
    }
    publish(&destination.join(filename(level)), &map)
}

/// Emit the standalone binary menu pack (`menu.pack`) with embedded menu layout
/// metadata.
pub fn write_menu_pack(destination: &Path, archive: Archive, layout: MenuLayout) -> Result<()> {
    if archive.level != 0 || archive.scenes.is_empty() {
        return Err(Error("menu pack requires level 0 menu scenes".into()));
    }
    fs::create_dir_all(destination).map_err(io_error)?;
    let directory = Directory {
        level: 0,
        shared: None,
        scenes: archive.scenes,
        inertia: archive.inertia,
        menu: Some(layout),
    };
    let bytes = encode(directory, &archive.surfaces)?;
    publish(&destination.join(MENU_FILENAME), &bytes)
}

fn io_error(error: std::io::Error) -> Error {
    Error(error.to_string())
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let (temporary, mut file) = loop {
        let temporary = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_error(e)),
        }
    };
    let written = file.write_all(bytes);
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, path));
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

fn check_header(header: &[u8]) -> Result<()> {
    if header == b"BLNCPK7\0" {
        return Err(Error(
            "native v7 assets require re-export with ballance-transfer".into(),
        ));
    }
    if header != MAGIC && header != V8 && header != V9_MAP {
        return Err(Error("invalid native pack header".into()));
    }
    Ok(())
}

fn read_directory(header: &[u8], bytes: &[u8]) -> Result<Directory> {
    if header == MAGIC {
        serde_json::from_slice(bytes).map_err(|error| Error(error.to_string()))
    } else {
        legacy::read_directory(bytes)
    }
}

fn decode(bytes: &[u8]) -> Result<(Directory, SurfaceImage)> {
    let mut pack = geometry::Reader(bytes);
    let header = pack.take(MAGIC.len())?;
    check_header(header)?;
    let directory = read_section(&mut pack)?;
    let symbols = read_section(&mut pack)?;
    let meshes = read_section(&mut pack)?;
    let surfaces = read_section(&mut pack)?;
    pack.finish()?;
    let mut directory = read_directory(header, &directory)?;
    if header == V9_MAP && directory.level == 0 {
        return Err(Error("invalid v9 map".into()));
    }
    if directory.level != 0
        && header != V8
        && !directory.scenes.iter().any(|e| {
            e.scene
                .layout
                .as_ref()
                .is_some_and(|layout| layout.program.is_some())
        })
    {
        return Err(Error("missing compiled fixture program".into()));
    }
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

fn write_slots(writer: &mut geometry::Writer<impl Write>, scenes: &mut [SceneEntry]) -> Result<()> {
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
            writer.u32(slot.class)?;
            writer.count(indexed[&slot.name])
        })?;
    }
    Ok(())
}

fn read_slots(bytes: &[u8], scenes: &mut [SceneEntry]) -> Result<()> {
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
        entry.scene.slots = reader.list(8, |reader| {
            let class = reader.u32()?;
            let name = names
                .get(reader.u32()? as usize)
                .ok_or_else(|| Error("invalid native object name index".into()))?
                .to_vec();
            Ok(ObjectSlot { class, name })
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

fn common(directory: &Path, key: [u8; 32]) -> Result<Arc<Catalog>> {
    let path = directory.join(SHARED_FILENAME);
    let bytes = fs::read(&path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    if <[u8; 32]>::from(Sha256::digest(&bytes)) != key {
        return Err(Error(format!(
            "{}: shared catalog hash does not match the map",
            path.display()
        )));
    }
    let catalogs = CATALOGS.get_or_init(Mutex::default);
    if let Some(catalog) = catalogs.lock().unwrap().get(&key).and_then(Weak::upgrade) {
        return Ok(catalog);
    }
    let (directory, surfaces) = decode(&bytes)?;
    if directory.level != 0
        || directory.shared.is_some()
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
    let entries = directory.scenes;
    let loaded = Arc::new(bind_entries(entries)?);
    let mut catalogs = catalogs.lock().unwrap();
    catalogs.retain(|_, entry| entry.strong_count() != 0);
    if let Some(other) = catalogs.get(&key).and_then(Weak::upgrade) {
        return Ok(other);
    }
    catalogs.insert(key, Arc::downgrade(&loaded));
    Ok(loaded)
}

pub(super) fn load_menu(runtime: &Path) -> Result<ResourcePack> {
    let path = runtime.join(MENU_FILENAME);
    let bytes = fs::read(&path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    let (directory, surfaces) =
        decode(&bytes).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    if directory.level != 0 || directory.shared.is_some() || directory.scenes.is_empty() {
        return Err(Error(format!(
            "invalid native menu pack {}",
            path.display()
        )));
    }
    Ok(ResourcePack {
        resources: bind_entries(directory.scenes)?,
        native_sha256: Some(format!("{:x}", Sha256::digest(&bytes))),
        native_preparations: 0,
        map_rules: Arc::default(),
        mechanisms: Arc::default(),
        inertia_cache: Arc::new(
            InertiaCache::from_image(directory.inertia).map_err(physics_error)?,
        ),
        surface_cache: SurfaceCache::load(surfaces)?,
        _shared_catalog: None,
    })
}

pub(super) fn load_menu_layout(runtime: &Path) -> Result<MenuLayout> {
    let path = runtime.join(MENU_FILENAME);
    let bytes = fs::read(&path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    let mut pack = geometry::Reader(&bytes);
    let header = pack.take(MAGIC.len())?;
    check_header(header)?;
    if header == V9_MAP {
        return Err(Error("expected a menu pack".into()));
    }
    let directory = read_directory(header, &read_section(&mut pack)?)?;
    if directory.level != 0 || directory.shared.is_some() || directory.scenes.is_empty() {
        return Err(Error(format!(
            "invalid native menu pack {}",
            path.display()
        )));
    }
    Ok(directory.menu.unwrap_or_default())
}

pub(super) fn load(runtime: &Path, level: u8) -> Result<ResourcePack> {
    let path = runtime.join(filename(level));
    let (pack, loaded_level) = load_file(runtime, &path)?;
    if loaded_level != level {
        return Err(Error("invalid native map pack".into()));
    }
    Ok(pack)
}

pub(super) fn load_file(runtime: &Path, path: &Path) -> Result<(ResourcePack, u8)> {
    let bytes = fs::read(path).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    let (directory, surfaces) =
        decode(&bytes).map_err(|error| Error(format!("{}: {error}", path.display())))?;
    let level = directory.level;
    if !(1..=13).contains(&level)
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
    validate_map(&directory.scenes[0])?;
    let shared_dir = path
        .parent()
        .filter(|dir| dir.join(SHARED_FILENAME).is_file())
        .unwrap_or(runtime);
    let common = common(shared_dir, key)?;
    let mut map = directory.scenes;
    if let Some(layout) = &mut map[0].scene.layout
        && layout.program.is_none()
    {
        legacy::compile_fixtures(layout, &common)?;
    }
    let mut resources = (*common).clone();
    resources.extend(bind_entries(map)?);
    Ok((
        ResourcePack {
            resources,
            native_sha256: Some(format!("{:x}", Sha256::digest(&bytes))),
            native_preparations: 0,
            map_rules: Arc::default(),
            mechanisms: Arc::default(),
            inertia_cache: Arc::new(
                InertiaCache::from_image(directory.inertia).map_err(physics_error)?,
            ),
            surface_cache: SurfaceCache::load(surfaces)?,
            _shared_catalog: Some(common),
        },
        level,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pack_reuses_bound_shared_resources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let first = ResourcePack::load_native_level(&root, 1).unwrap();
        let second = ResourcePack::load_native_level(&root, 1).unwrap();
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
            camera.camera_target(lens),
            Some(camera.find(b"Cam_Target", 33).unwrap())
        );
    }

    #[test]
    fn stock_maps_fixtures_and_particle_sources_use_native_gameplay() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/runtime");
        let (map, _) = decode(&std::fs::read(root.join(filename(1))).unwrap()).unwrap();
        let shared = fs::read(root.join(SHARED_FILENAME)).unwrap();
        let (catalog, _) = decode(&shared).unwrap();
        assert_eq!(map.shared, Some(Sha256::digest(&shared).into()));
        for entry in &catalog.scenes {
            assert!(
                entry
                    .scene
                    .slots
                    .iter()
                    .all(|slot| !matches!(slot.class, 6 | 9))
            );
            if entry.scene.gameplay.mechanism.is_some()
                || matches!(entry.namespace.as_str(), "base" | "Levelinit" | "Gameplay")
            {
                use ballance_host::assets::parameter::Parameter;
                assert!(entry.scene.slots.iter().all(|slot| slot.class != 2));
                assert!(entry.scene.parameters.entries.values().all(|p|
                    matches!(p, Parameter::Data { destinations, .. } if destinations.is_empty())
                ), "unexpected parameter wiring in {}", entry.namespace);
            }
            for gameplay in std::iter::once(&entry.scene.gameplay)
                .chain(entry.variants.values().map(|v| &v.gameplay))
            {
                let object = serde_json::to_value(gameplay).unwrap();
                assert!(object.get("schedule").is_none(), "{}", entry.namespace);
            }
        }
        for name in [
            "PC_TwoFlames",
            "PS_FourFlames",
            "PE_Balloon",
            "P_Extra_Point",
            "P_Extra_Life",
            "AnimTrafo",
            "P_Modul_01",
            "P_Modul_03",
            "P_Modul_08",
            "P_Modul_17",
            "P_Modul_18",
            "P_Modul_19",
            "P_Modul_25",
            "P_Modul_26",
            "P_Modul_29",
            "P_Modul_30",
            "P_Modul_34",
            "P_Modul_37",
            "P_Modul_41",
        ] {
            let scene = &catalog
                .scenes
                .iter()
                .find(|e| e.namespace == name)
                .unwrap()
                .scene;
            assert!(scene.gameplay.mechanism.is_some());
        }
        let opening = &catalog
            .scenes
            .iter()
            .find(|e| e.namespace == "Intro")
            .unwrap()
            .scene
            .gameplay;
        assert!(opening.opening.is_some());
        let background = &catalog
            .scenes
            .iter()
            .find(|e| e.namespace == "MenuLevel")
            .unwrap()
            .scene
            .gameplay;
        assert!(background.menu_background.is_some());
        let balls = catalog
            .scenes
            .iter()
            .find(|e| e.namespace == "Balls")
            .unwrap();
        for gameplay in std::iter::once(&balls.scene.gameplay)
            .chain(balls.variants.values().map(|v| &v.gameplay))
        {
            let def = gameplay.ball.as_ref().expect("native player ball");
            assert_eq!(def.fragments.wind_forces.len(), 18);
            assert_eq!(def.impacts.sets.len(), 2);
        }
        for (resource, controller) in [
            ("Sound", b"Sound_Init".as_slice()),
            ("Gameplay", b"Gameplay_Init"),
        ] {
            let scene = &catalog
                .scenes
                .iter()
                .find(|s| s.namespace == resource)
                .unwrap()
                .scene;
            let slot = scene
                .slots
                .iter()
                .position(|o| o.class == 8 && o.name == controller)
                .unwrap() as u32;
            assert!(scene.gameplay.references[&slot].startup.is_some());
        }
        let sound = catalog
            .scenes
            .iter()
            .find(|e| e.namespace == "Sound")
            .unwrap();
        for gameplay in std::iter::once(&sound.scene.gameplay)
            .chain(sound.variants.values().map(|v| &v.gameplay))
        {
            assert_eq!(gameplay.sound.as_ref().unwrap().impacts.len(), 4);
            let music = gameplay.music.as_ref().unwrap();
            assert_eq!(music.theme_delay_ms, 7000.);
            assert!(
                music
                    .ambient
                    .tracks
                    .iter()
                    .all(|id| !music.theme.tracks.contains(id))
            );
        }
        for level in 1..=13 {
            let (level_map, _) = decode(&fs::read(root.join(filename(level))).unwrap()).unwrap();
            assert_eq!(level_map.shared, map.shared, "catalog for level {level}");
            assert_eq!(level_map.scenes.len(), 1);
            let entry = &level_map.scenes[0];
            validate_map(entry).unwrap();
            let layout = entry.scene.layout.as_ref().unwrap();
            assert!(!layout.sectors.is_empty() && !layout.respawns.is_empty());
            let program = layout.program.as_ref().unwrap();
            assert_eq!(program.pools.len(), layout.fixtures.len());
            assert_eq!(program.sectors.len(), layout.sectors.len());
            let mut rows: Vec<_> = program.sectors.iter().flatten().copied().collect();
            rows.sort_unstable();
            let count = layout.placements.len()
                + usize::from(layout.start.is_some())
                + usize::from(layout.finish.is_some());
            assert!(rows.into_iter().eq(0..count as u32));
            assert!(entry.scene.gameplay.is_empty());
            let vacant: BTreeSet<_> = layout.recycle.iter().flatten().copied().collect();
            for &id in &vacant {
                if let Some(slot) = entry.scene.slots.get(id as usize) {
                    assert_eq!(slot.class, 0);
                    assert!(slot.name.is_empty());
                    assert!(!entry.scene.entities.contains_key(&id));
                    assert!(!entry.scene.meshes.contains_key(&id));
                    assert!(!entry.scene.groups.contains_key(&id));
                }
            }
            assert!(
                entry
                    .scene
                    .groups
                    .values()
                    .flatten()
                    .all(|id| !vacant.contains(id))
            );
            assert_eq!(
                layout.placements.len(),
                layout
                    .sectors
                    .iter()
                    .flatten()
                    .filter(|id| id.is_none())
                    .count()
            );
            if level == 1 {
                let (i, pool) = layout
                    .fixtures
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name == "P_Box")
                    .unwrap();
                assert_eq!(pool.capacity, 3);
                assert_eq!(
                    layout
                        .placements
                        .iter()
                        .filter(|row| row.pool as usize == i)
                        .count(),
                    6
                );
            }
            if level == 3 {
                assert!(!entry.scene.slots.iter().any(|o| o.name == b"P_Modul_18_04"));
            }
            let serialized = serde_json::to_value(entry).unwrap();
            assert!(serialized.get("events").is_none() && serialized.get("variants").is_none());
            assert!(serialized["scene"].get("gameplay").is_none());
        }
        for name in ["Gameplay", "base", "Menu"] {
            let entry = catalog.scenes.iter().find(|e| e.namespace == name).unwrap();
            for gameplay in std::iter::once(&entry.scene.gameplay)
                .chain(entry.variants.values().map(|v| &v.gameplay))
            {
                let controllers = if name == "Gameplay" {
                    let def = gameplay.level_gameplay.as_ref().unwrap();
                    assert!(!def.ingame.ball_loss.member_hierarchy);
                    assert!(!def.ingame.ball_loss.ball_hierarchy);
                    assert_eq!(def.ingame.movement.drives.len(), 5);
                    assert_ne!(def.tutorial.controller, def.ingame.controller);
                    def.controllers().to_vec()
                } else if name == "Menu" {
                    let menu = gameplay.menu.as_ref().unwrap();
                    assert_eq!(menu.setup.labels.labels.len(), 52);
                    assert_eq!(menu.setup.fonts.len(), 7);
                    menu.controllers().to_vec()
                } else {
                    gameplay.base.as_ref().unwrap().controllers().to_vec()
                };
                assert!(controllers.iter().all(|slot| {
                    entry
                        .scene
                        .owners
                        .values()
                        .any(|o| o.scripts.contains(slot))
                }));
            }
        }
        let init = catalog
            .scenes
            .iter()
            .find(|s| s.namespace == "Levelinit")
            .unwrap();
        for gameplay in
            std::iter::once(&init.scene.gameplay).chain(init.variants.values().map(|v| &v.gameplay))
        {
            let setup = gameplay.setup.as_ref().unwrap();
            assert!(!setup.terrain.floors.is_empty());
            assert_ne!(setup.terrain.reset_points, setup.placements.table);
        }
    }

    #[test]
    fn only_legacy_maps_can_omit_the_fixture_program() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/runtime");
        let (mut map, surfaces) = decode(&fs::read(root.join(filename(1))).unwrap()).unwrap();
        let layout = map.scenes[0].scene.layout.as_mut().unwrap();
        layout.program = None;
        let mut bytes = encode(map, &surfaces).unwrap();
        assert_eq!(&bytes[..8], MAGIC);
        assert!(decode(&bytes).is_err());
        bytes[..8].copy_from_slice(V9_MAP);
        assert!(decode(&bytes).is_err());
        bytes[..8].copy_from_slice(V8);
        let (mut legacy, _) = decode(&bytes).unwrap();
        let layout = legacy.scenes[0].scene.layout.as_mut().unwrap();
        assert!(layout.program.is_none());
        let shared = common(&root, legacy.shared.unwrap()).unwrap();
        legacy::compile_fixtures(layout, &shared).unwrap();
        let (stock, _) = decode(&fs::read(root.join(filename(1))).unwrap()).unwrap();
        let expected = stock.scenes[0].scene.layout.as_ref().unwrap();
        assert_eq!(
            serde_json::to_value(&layout.program).unwrap(),
            serde_json::to_value(&expected.program).unwrap()
        );
    }

    #[test]
    fn map_pack_requires_a_layout_and_rejects_executable_data() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/runtime");
        let (mut map, _) = decode(&fs::read(root.join(filename(1))).unwrap()).unwrap();
        let (catalog, _) = decode(&fs::read(root.join(SHARED_FILENAME)).unwrap()).unwrap();
        let mut entry = map.scenes.pop().unwrap();
        validate_map(&entry).unwrap();
        let layout = entry.scene.layout.take();
        assert!(validate_map(&entry).is_err());
        entry.scene.layout = layout;
        entry.scene.gameplay.level_gameplay = catalog
            .scenes
            .into_iter()
            .find_map(|e| e.scene.gameplay.level_gameplay);
        assert!(validate_map(&entry).is_err());
        entry.scene.gameplay.level_gameplay = None;
        let mut bad = entry.scene.clone();
        let layout = bad.layout.as_mut().unwrap();
        let slot = layout.recycle[0][0];
        layout.recycle[1].push(slot);
        assert!(bad.load().is_err());
        let mut bad = entry.scene.clone();
        bad.layout
            .as_mut()
            .unwrap()
            .program
            .as_mut()
            .unwrap()
            .sectors[0]
            .push(0);
        assert!(bad.load().is_err());
        let mut bad = entry.scene.clone();
        bad.layout.as_mut().unwrap().placements[0].instance = u32::MAX;
        assert!(bad.load().is_err());
        entry.scene.layout.as_mut().unwrap().placements[0].sector = u32::MAX;
        assert!(entry.scene.load().unwrap_err().0.contains("map sector"));
    }

    #[test]
    fn native_packages_bind_scene_objects_and_presentation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::load_native_level(&root, 1).unwrap();
        for entry in pack.entries() {
            let scene = entry.scene();
            assert!(entry.native().is_ok());
            #[cfg(feature = "virtools")]
            assert!(entry.original().is_err());
            assert!(
                scene
                    .objects
                    .iter()
                    .all(|object| !matches!(object.class, 6 | 9))
            );
        }
        for name in ["P_Extra_Life", "P_Extra_Point"] {
            let scene = pack.resource(name).unwrap();
            assert!(!scene.presentation.sprites_3d.is_empty());
        }
    }
}
