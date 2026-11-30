use ballance_core::level::definition::LevelData;
use ballance_core::resources::ResourcePack;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use virtools_runtime::assets::{
    parameter::{Parameter, Parameters, StoredValue},
    scene::SceneResource,
};
#[cfg(feature = "virtools")]
use virtools_runtime::behavior::Executor;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")
}
fn resources() -> &'static ResourcePack {
    static RESOURCES: OnceLock<ResourcePack> = OnceLock::new();
    RESOURCES.get_or_init(|| ResourcePack::load(&root()).unwrap())
}
fn resource(file: &str) -> Arc<SceneResource> {
    resources().original_resource(file).unwrap()
}

#[derive(Deserialize)]
struct Manifest {
    records: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    file: String,
    bytes: usize,
    sha256: String,
    kind: String,
}

#[test]
fn all_bundled_resources_match_the_manifest_and_have_valid_scene_references() {
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(root().join("source.json")).unwrap()).unwrap();
    assert_eq!(manifest.records.len(), 426);
    assert_eq!(
        manifest.records.iter().map(|r| r.bytes).sum::<usize>(),
        152_479_076
    );
    let mut scene_count = 0;
    for asset in manifest.records {
        let bytes = std::fs::read(root().join(&asset.file)).unwrap();
        assert_eq!(bytes.len(), asset.bytes, "{}", asset.file);
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            asset.sha256,
            "{}",
            asset.file
        );
        if asset.kind == "scene" {
            scene_count += 1;
            #[cfg(feature = "virtools")]
            Executor::new(&resource(&asset.file), 80_000)
                .unwrap_or_else(|e| panic!("{}: {e}", asset.file));
        }
    }
    assert_eq!(scene_count, 52);
}

#[test]
fn original_level_one_tables_and_markers_are_loaded_without_guessing_physics() {
    let level = resource("3D Entities/Level/Level_01.NMO");
    let init = resource("3D Entities/Levelinit.nmo");
    let balls = resource("3D Entities/Balls.nmo");
    assert_eq!(level.objects.len(), 356);
    assert_eq!(level.meshes.len(), 128);
    assert_eq!(level.entities.len(), 128);
    assert_eq!(
        level
            .meshes
            .values()
            .map(|m| m.positions.len())
            .sum::<usize>(),
        44_438
    );
    assert_eq!(
        level
            .meshes
            .values()
            .map(|m| m.triangles.len())
            .sum::<usize>(),
        33_743
    );
    assert!(level.graph.behaviors.is_empty()); // Logic is in the companion files.
    let data = LevelData::read(&level, &init, &balls, "Level_01.NMO").unwrap();
    assert_eq!(data.starting_ball, "Ball_Wood");
    assert_eq!(data.starting_resetpoint, 0);
    assert_eq!(data.reset_points.len(), 4);
    assert_eq!(data.checkpoints.len(), 3);
    assert_eq!(data.starts.len(), 1);
    assert_eq!(data.endings.len(), 1);
    for marker in &data.reset_points {
        assert_eq!(
            level.objects[marker.entity as usize].name,
            marker.name.as_bytes()
        );
    }
    assert_eq!(
        data.reset_points[0].world_matrix[3],
        [54.095623_f32, 17.65651_f32, -153.07182_f32, 1.0]
    );
    // Values independently decoded from the original byte tables with Python
    // struct/zlib. These assert authored parameters, not simulated trajectories.
    let wood = data.players.iter().find(|p| p.name == "Ball_Wood").unwrap();
    assert_eq!(
        balls.objects[wood.entity as usize].name,
        wood.name.as_bytes()
    );
    for (actual, expected) in [
        (wood.mass, 1.9_f32),
        (wood.friction, 0.8_f32),
        (wood.elasticity, 0.2_f32),
        (wood.linear_damping, 0.9_f32),
        (wood.angular_damping, 0.1_f32),
        (wood.force, 0.43_f32),
    ] {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
    assert_eq!(
        data.floors
            .iter()
            .map(|g| (g.name.as_str(), g.entities.len()))
            .collect::<Vec<_>>(),
        [
            ("Phys_FloorRails", 17),
            ("Phys_Floors", 19),
            ("Phys_FloorStopper", 0)
        ]
    );
    assert_eq!(
        data.physical_groups
            .iter()
            .map(|g| g.entities.len())
            .collect::<Vec<_>>(),
        [6, 8, 1, 4, 7]
    );
    assert_eq!(
        data.sectors
            .iter()
            .map(|(n, m)| (n.as_str(), m.len()))
            .collect::<Vec<_>>(),
        [
            ("Sector_03", 12),
            ("Sector_04", 11),
            ("Sector_02", 11),
            ("Sector_01", 15)
        ]
    );
    assert!(LevelData::read(&level, &init, &balls, "missing.nmo").is_err());
}

#[test]
fn saved_parameter_channels_preserve_manager_ids_nulls_and_owner_bindings() {
    let gameplay = resource("3D Entities/Gameplay.nmo");
    let query = virtools_runtime::query::Query::new(&gameplay);
    let gameplay_script = query.script(b"Gameplay_Ingame").unwrap();
    let init = query.graph(gameplay_script, b"Init Ingame").unwrap();
    let physics_globals = [0x72af347c, 0x03da71e1];
    let globals = query
        .unique(
            query.nodes(init, physics_globals).unwrap(),
            "initial physics globals",
        )
        .unwrap();
    query
        .signature(globals, Some(physics_globals), 2, 1)
        .unwrap();
    let value = gameplay
        .parameters
        .value(query.input_source(globals, 0).unwrap())
        .unwrap();
    let StoredValue::Bytes(bytes) = &value.stored else {
        panic!("gravity bytes")
    };
    assert_eq!(
        bytes.as_slice(),
        [0.0_f32, -20.0, 0.0].map(f32::to_le_bytes).concat()
    );
    assert_eq!(
        gameplay
            .parameters
            .value(query.input_source(globals, 1).unwrap())
            .unwrap()
            .float()
            .unwrap(),
        2.0
    );
    assert!(!gameplay.messages.is_empty());
    let two_flames = resource("3D Entities/PH/PC_TwoFlames.nmo");
    let (&owner, _) = two_flames
        .parameters
        .entries
        .iter()
        .find(|(_, p)| matches!(p, Parameter::Owner))
        .unwrap();
    assert!(
        two_flames
            .parameters
            .value(owner)
            .unwrap_err()
            .0
            .contains("owner binding")
    );
    let mut parameters = Parameters {
        entries: Default::default(),
    };
    let input = |source| Parameter::Input {
        guid: [1, 2],
        source: Some(source),
        shared: true,
        disabled: false,
    };
    parameters.entries.insert(0, input(1));
    parameters.entries.insert(1, input(0));
    assert!(parameters.value(0).unwrap_err().0.contains("cyclic"));
    let mut document = virtools_runtime::assets::nmo::Document::decode(
        &std::fs::read(root().join("3D Entities/Balls.nmo")).unwrap(),
    )
    .unwrap();
    document.objects[0].class_id = 2; // Wrong class must not reuse its unrelated sections.
    assert!(virtools_runtime::assets::parameter::decode(&document).is_err());
}
