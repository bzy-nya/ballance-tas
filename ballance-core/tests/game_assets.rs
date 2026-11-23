use ballance_core::backend::level::definition::LevelData;
use ballance_core::resources::ResourcePack;
use sha2::{Digest, Sha256};
use std::path::Path;

#[test]
fn patched_resources_include_thirteen_levels_and_use_script_marker_row_numbers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("source.json")).unwrap()).unwrap();
    let records: Vec<_> = manifest["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|record| record["kind"] == "scene")
        .collect();
    assert_eq!(records.len(), 52);
    assert_eq!(manifest["levels"].as_array().unwrap().len(), 13);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["source"] == "sudu-level13")
            .count(),
        7
    );
    let resources = ResourcePack::load(&root).unwrap();
    let identity = resources.identity("resource-test", "not a trajectory reference");
    for record in &records {
        let file = record["file"].as_str().unwrap();
        let bytes = std::fs::read(root.join(file)).unwrap();
        assert_eq!(
            bytes.len() as u64,
            record["bytes"].as_u64().unwrap(),
            "{file}"
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            record["sha256"].as_str().unwrap(),
            "{file}"
        );
        assert_eq!(identity.assets[file], record["sha256"].as_str().unwrap());
    }
    assert_eq!(resources.entries().count(), records.len());
    for index in 1..=13 {
        let key = format!("Level_{index:02}");
        let data = LevelData::read(
            &resources.resource(&key).unwrap(),
            &resources.resource("Levelinit").unwrap(),
            &resources.resource("Balls").unwrap(),
            &format!("{key}.NMO"),
        )
        .unwrap();
        assert_eq!(data.reset_points[0].name, "PR_Resetpoint_01", "{key}");
        assert_eq!(data.checkpoints[0].name, "PC_TwoFlames_01", "{key}");
        for (i, p) in data.reset_points.iter().enumerate() {
            assert!(p.name.ends_with(&format!("_{:02}", i + 1)));
        }
        // Original marker group order differs from runtime table row order in
        // Level 04 (reset points) and Level 12 (checkpoints).
        if index == 4 {
            assert!(data.reset_points[0].world_matrix[3][0].abs() < 0.01);
            assert!(data.checkpoints[0].world_matrix[3][0] > 900.0);
        }
        if index == 13 {
            assert_eq!(data.starting_ball, "Ball_Stone");
            assert_eq!(resources.resource(&key).unwrap().meshes.len(), 189);
        }
    }
}
