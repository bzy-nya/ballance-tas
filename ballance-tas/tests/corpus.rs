//! Downloaded-input checks against the manifest. These do NOT execute Ballance.

use ballance_tas::tas::Recording;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};

fn tas_files(root: &Path, directory: &Path, files: &mut BTreeSet<String>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            tas_files(root, &path, files);
        } else if path.extension().is_some_and(|extension| extension == "tas") {
            files.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
            );
        }
    }
}

#[test]
fn public_corpus_preserves_frames_and_matches_manifest() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas");
    let manifest: Value =
        serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let records = manifest["records"].as_array().unwrap();
    let envs = manifest["envs"].as_object().unwrap();
    let summary = &manifest["summary"];
    assert!(!records.is_empty());
    assert_eq!(
        records.len() as u64,
        summary["total_records"].as_u64().unwrap()
    );
    let mut manifest_files = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    let mut total = 0;
    let mut total_bytes = 0;
    for entry in records {
        let file = entry["file"].as_str().unwrap();
        let environment = entry["environment"].as_str().unwrap();
        assert!(matches!(environment, "A" | "B" | "Unknown"), "{file}");
        if environment != "Unknown" {
            assert!(
                envs.contains_key(environment),
                "unknown environment: {file}"
            );
        }
        assert!(
            Path::new(file)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        );
        assert!(
            manifest_files.insert(file.to_owned()),
            "duplicate file: {file}"
        );
        assert!(
            hashes.insert(entry["sha256"].as_str().unwrap()),
            "duplicate input: {file}"
        );
        let source = entry["path"].as_str().unwrap();
        assert!(
            source.starts_with("TAS_Resources/TAS_Files/Official_Levels/"),
            "{file}"
        );
        let label = source
            .rsplit('/')
            .next()
            .unwrap()
            .split('_')
            .next()
            .unwrap();
        let level = label
            .strip_prefix("HS")
            .or_else(|| label.strip_prefix("SR"))
            .unwrap()
            .parse::<u8>()
            .unwrap();
        assert!((1..=13).contains(&level), "{file}");
        assert_eq!(entry["level"], format!("Level_{level:02}"), "{file}");
        let bytes = fs::read(root.join(file)).unwrap();
        total_bytes += bytes.len();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(checksum, entry["sha256"].as_str().unwrap(), "{file}");
        let record = Recording::decode(&bytes).unwrap();
        assert_eq!(
            record.frames().len() as u64,
            entry["frames"].as_u64().unwrap(),
            "{file}"
        );
        let mut input_duration_ms = 0.0_f64;
        let frame_rate = entry["frame_rate"].as_f64().unwrap();
        assert!(frame_rate.is_finite() && frame_rate > 0.0, "{file}");
        let expected_delta_bits = (1000.0_f32 / frame_rate as f32).to_bits();
        let encoded = record.encode().unwrap();
        let decoded = Recording::decode(&encoded).unwrap();
        assert_eq!(decoded.frames().len(), record.frames().len(), "{file}");
        for (a, b) in record.frames().iter().zip(decoded.frames()) {
            assert_eq!(a.delta.millis().to_bits(), b.delta.millis().to_bits());
            assert_eq!(a.keys, b.keys);
            assert_eq!(a.delta.millis().to_bits(), expected_delta_bits, "{file}");
            input_duration_ms += f64::from(a.delta.millis());
        }
        assert_eq!(
            input_duration_ms,
            entry["input_duration_ms"].as_f64().unwrap(),
            "{file}"
        );
        assert_eq!(record.duration_millis(), input_duration_ms, "{file}");
        total += record.frames().len();
    }
    let mut actual_files = BTreeSet::new();
    tas_files(&root, &root, &mut actual_files);
    assert_eq!(
        actual_files, manifest_files,
        "unlisted or missing TAS files"
    );
    assert_eq!(total as u64, summary["total_frames"].as_u64().unwrap());
    assert_eq!(
        total_bytes as u64,
        summary["total_compressed_bytes"].as_u64().unwrap()
    );
}
