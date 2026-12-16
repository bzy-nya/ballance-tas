use super::{
    compare::{self, Sample},
    stream::WorldReader,
};
use std::io::Cursor;

fn record(out: &mut Vec<u8>, seq: u32, frame: u32, kind: u32, id: u32, key: u32, data: &[u8]) {
    for v in [seq, frame, kind, id, key, data.len() as u32] {
        out.extend(v.to_le_bytes());
    }
    out.extend(data);
}
fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn frame(out: &mut Vec<u8>, seq: u32, display: u32, update: bool) {
    record(out, seq, display, 1, 0, 0, &[0; 20]);
    record(out, seq, display, 6, 77, 0, &words(&[41, 0]));
    record(
        out,
        seq,
        display,
        9,
        77,
        0x4000,
        &words(&[0x3000, 0x4000, 0]),
    );
    if update {
        record(out, seq, display, 16, 77, 0, b"crate");
        let mut object = vec![0; 0xc0];
        object[0xa4..0xa8].copy_from_slice(&0x5000u32.to_le_bytes());
        record(out, seq, display, 11, 77, 0x4000, &object);
        let mut core = vec![0; 0x300];
        core[0x60] = 8;
        core[0xa4..0xa8].copy_from_slice(&1f32.to_le_bytes());
        core[0xb8..0xc0].copy_from_slice(&1.0000000000000002f64.to_le_bytes());
        record(out, seq, display, 12, 77, 0x5000, &core);
        let matrix: Vec<_> = (0..16)
            .flat_map(|i| {
                if i % 5 == 0 {
                    1f32.to_le_bytes()
                } else {
                    0f32.to_le_bytes()
                }
            })
            .collect();
        record(out, seq, display, 7, 77, 0x6000, &matrix);
    }
    record(out, seq, display, 2, 0, 0, &words(&[1, 0, 0, 0]));
}
fn fixture() -> Vec<u8> {
    let mut data = b"BTASWRL2".to_vec();
    frame(&mut data, 1, 0, true);
    frame(&mut data, 2, 1, false);
    frame(&mut data, 3, 2, false);
    let count = 16;
    record(&mut data, 3, 2, 255, 0, 0, &words(&[3, 0, 0, count]));
    data
}
#[test]
fn incremental_stream_retains_blocks_and_exact_stored_precision() {
    let mut reader = WorldReader::new(Cursor::new(fixture()), -1, false).unwrap();
    let first = reader.next_frame().unwrap().unwrap();
    assert_eq!(first.input_index, 0);
    assert_eq!(first.bodies[0].id, 77);
    assert_eq!(
        first.bodies[0].fields["core.velocity"].bits[0],
        u64::from(1f32.to_bits())
    );
    assert_eq!(
        first.bodies[0].fields["core.last_psi_position"].bits[0],
        1.0000000000000002f64.to_bits()
    );
    assert_eq!(first.bodies[0].fields["sleeping"], Sample::boolean(true));
    let next = reader.next_frame().unwrap().unwrap();
    assert_eq!(next.input_index, 1);
    assert_eq!(first.bodies[0].fields, next.bodies[0].fields);
    assert!(reader.next_frame().unwrap().is_none());
    assert!(reader.footer_verified);
}
#[test]
fn matches_objects_across_process_ids_and_reports_every_difference_at_first_input() {
    let mut reader = WorldReader::new(Cursor::new(fixture()), -1, false).unwrap();
    let reference = reader.next_frame().unwrap().unwrap();
    let mut actual = reference.bodies.clone();
    actual[0].id = 1234;
    assert!(compare::compare(&reference, &actual).unwrap().is_none());
    actual[0].fields.get_mut("core.velocity").unwrap().bits[0] += 1;
    actual[0]
        .fields
        .insert("sleeping".into(), Sample::boolean(false));
    let d = compare::compare(&reference, &actual).unwrap().unwrap();
    assert_eq!(d["input_index"], 0);
    assert_eq!(d["bodies"][0]["fields"].as_object().unwrap().len(), 2);
    assert_eq!(d["bodies"][0]["actual_id"], 1234);
    assert_eq!(
        d["bodies"][0]["fields"]["core.velocity"]["actual"]["bits"][0],
        "0x3f800001"
    );
}
#[test]
fn signed_zero_membership_and_ambiguous_names_are_not_silently_accepted() {
    let mut reader = WorldReader::new(Cursor::new(fixture()), -1, false).unwrap();
    let reference = reader.next_frame().unwrap().unwrap();
    let mut actual = reference.bodies.clone();
    actual[0].fields.get_mut("core.velocity").unwrap().bits[1] = u64::from((-0f32).to_bits());
    assert!(compare::compare(&reference, &actual).unwrap().is_some());
    actual[0].name = "different crate".into();
    actual[0].name_bytes = b"different crate".to_vec();
    let d = compare::compare(&reference, &actual).unwrap().unwrap();
    assert_eq!(d["missing_bodies"][0]["name"], "crate");
    assert_eq!(d["unexpected_bodies"][0]["name"], "different crate");
    actual = reference.bodies.clone();
    actual.push(actual[0].clone());
    assert!(
        compare::compare(&reference, &actual)
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
}
#[test]
fn rejects_missing_frames_truncated_payloads_and_unfinished_streams() {
    let mut gap = b"BTASWRL2".to_vec();
    frame(&mut gap, 1, 0, true);
    frame(&mut gap, 3, 1, false);
    assert!(
        WorldReader::new(Cursor::new(gap), -1, false)
            .unwrap()
            .next_frame()
            .is_err()
    );
    let mut gap = b"BTASWRL2".to_vec();
    frame(&mut gap, 1, 0, true);
    frame(&mut gap, 2, 2, false);
    assert!(
        WorldReader::new(Cursor::new(gap), -1, false)
            .unwrap()
            .next_frame()
            .is_err()
    );
    let mut data = fixture();
    data.truncate(60);
    assert!(
        WorldReader::new(Cursor::new(data), -1, false)
            .unwrap()
            .next_frame()
            .is_err()
    );
    let mut data = b"BTASWRL2".to_vec();
    frame(&mut data, 1, 1, true);
    let mut reader = WorldReader::new(Cursor::new(data), -1, false).unwrap();
    reader.next_frame().unwrap();
    assert!(reader.next_frame().is_err());
}
fn optional_reference_pack(pack: &str) -> Option<std::path::PathBuf> {
    let default_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/reference");
    let path = super::reference_pack_path(&default_dir, pack);
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("BALLANCE_REQUIRE_REFERENCE_PACKS")
        .is_some_and(|v| !v.is_empty() && v != "0")
    {
        panic!("missing required reference pack: {}", path.display());
    }
    eprintln!("skipping test: missing reference pack {}", path.display());
    None
}

fn assert_native_world_prefix(pack: &str, frames: usize) {
    let Some(path) = optional_reference_pack(pack) else {
        return;
    };
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let report = super::compare_pack_with_addresses(
        &assets,
        &path,
        frames,
        true,
        false,
        false,
        ballance_core::runtime::GameplayRuntime::Rules,
    )
    .unwrap();
    assert_eq!(
        report["status"], "matched_prefix_to_limit",
        "{pack}: {}",
        report["first_difference"]
    );
    assert_eq!(report["matched_frames"], frames, "{pack}");
}

#[test]
fn native_controller_storage_preserves_initial_mechanism_order() {
    // At input 136 the two P_Modul_41 mechanisms distinguish a change in
    // controller-slot allocation even when the player trajectory still matches.
    assert_native_world_prefix("HS10_965387af7a79-env-A.reference.tar.gz", 150);
}

#[test]
fn headless_replay_preserves_pendulum_damping_after_sector_activation() {
    // Omitting the copied menu material changes activation order. At input 453
    // the slow-unit damping then affects a different P_Modul_26 rope and sack.
    for pack in [
        "HS12_02b04d02b259-env-A.reference.tar.gz",
        "SR12_9354091d7b91-env-A.reference.tar.gz",
    ] {
        assert_native_world_prefix(pack, 500);
    }
}

#[test]
fn archived_world_includes_sleeping_obstacles_before_player_birth() {
    let Some(path) = optional_reference_pack("HS01_37c3b04d633b-env-A.reference.tar.gz") else {
        return;
    };
    let mut reader = WorldReader::new(
        super::archive::Member::open(&path, "raw/original-world.bin").unwrap(),
        -1,
        false,
    )
    .unwrap();
    let f = loop {
        let f = reader.next_frame().unwrap().unwrap();
        if f.input_index == 243 {
            break f;
        }
    };
    assert_eq!(f.bodies.len(), 45);
    let b = f.bodies.iter().find(|b| b.name == "P_Box_MF").unwrap();
    assert_eq!(b.fields["fixed"], Sample::boolean(false));
    assert_eq!(b.fields["sleeping"], Sample::boolean(true));
    assert!(!f.bodies.iter().any(|b| b.name == "Ball_Wood"));
}

#[test]
fn matrices_and_non_utf8_identities_keep_exact_bits_and_bytes() {
    let mut reader = WorldReader::new(Cursor::new(fixture()), -1, true).unwrap();
    let mut reference = reader.next_frame().unwrap().unwrap();
    assert_eq!(reference.bodies[0].fields["world_matrix"].bits.len(), 16);
    reference.bodies[0].name_bytes = b"crate\xff".to_vec();
    let mut actual = reference.bodies.clone();
    assert!(compare::compare(&reference, &actual).unwrap().is_none());
    actual[0].name_bytes = b"crate\xfe".to_vec();
    assert!(
        compare::compare(&reference, &actual).unwrap().unwrap()["missing_bodies"]
            .as_array()
            .unwrap()
            .len()
            == 1
    );
    actual = reference.bodies.clone();
    actual[0].fields.get_mut("world_matrix").unwrap().bits[12] = u64::from((-0f32).to_bits());
    let d = compare::compare(&reference, &actual).unwrap().unwrap();
    assert!(d["bodies"][0]["fields"].get("world_matrix").is_some());
}

#[test]
fn body_removal_does_not_retain_cached_membership() {
    let mut bytes = b"BTASWRL2".to_vec();
    frame(&mut bytes, 1, 1, true);
    record(&mut bytes, 2, 2, 1, 0, 0, &[0; 20]);
    record(&mut bytes, 2, 2, 2, 0, 0, &words(&[0, 0, 0, 0]));
    let mut reader = WorldReader::new(Cursor::new(bytes), -1, false).unwrap();
    assert_eq!(reader.next_frame().unwrap().unwrap().bodies.len(), 1);
    assert!(reader.next_frame().unwrap().unwrap().bodies.is_empty());
}

#[test]
fn reused_ck_id_uses_the_current_entity_matrix() {
    let mut bytes = b"BTASWRL2".to_vec();
    record(&mut bytes, 1, 0, 1, 0, 0, &[0; 20]);
    record(&mut bytes, 1, 0, 6, 77, 0, &words(&[41, 0]));
    record(&mut bytes, 1, 0, 7, 77, 0x7000, &[0; 64]);
    record(&mut bytes, 1, 0, 2, 0, 0, &words(&[0, 0, 0, 0]));
    record(&mut bytes, 2, 1, 1, 0, 0, &[0; 20]);
    record(&mut bytes, 2, 1, 2, 0, 0, &words(&[0, 0, 0, 0]));

    let mut missing_delta = bytes.clone();
    frame(&mut missing_delta, 3, 2, true);
    // Without a matrix record in the new lifetime, its physical body can
    // be decoded, but its old entity's matrix cannot fill the gap.
    let matrix_record = missing_delta.len() - (24 + 16) - (24 + 64);
    missing_delta.drain(matrix_record..matrix_record + 24 + 64);
    let mut reader = WorldReader::new(Cursor::new(missing_delta), -1, true).unwrap();
    assert!(reader.next_frame().unwrap().unwrap().bodies.is_empty());
    assert!(
        reader
            .next_frame()
            .err()
            .unwrap()
            .to_string()
            .contains("missing live entity matrix for 77")
    );

    frame(&mut bytes, 3, 2, true);
    let mut reader = WorldReader::new(Cursor::new(bytes), -1, true).unwrap();
    assert!(reader.next_frame().unwrap().unwrap().bodies.is_empty());
    let current = reader.next_frame().unwrap().unwrap();
    assert_eq!(
        current.bodies[0].fields["world_matrix"].bits[0],
        u64::from(1f32.to_bits())
    );
}

#[test]
fn static_creation_movement_state_is_not_misreported_as_sleep() {
    let mut data = fixture();
    let mut p = 8;
    while p < data.len() {
        let kind = u32::from_le_bytes(data[p + 8..p + 12].try_into().unwrap());
        let size = u32::from_le_bytes(data[p + 20..p + 24].try_into().unwrap()) as usize;
        if kind == 12 {
            data[p + 24 + 0x60] = 16;
            break;
        }
        p += 24 + size;
    }
    let frame = WorldReader::new(Cursor::new(data), -1, false)
        .unwrap()
        .next_frame()
        .unwrap()
        .unwrap();
    assert_eq!(frame.bodies[0].fields["sleeping"], Sample::boolean(false));
}

#[test]
fn repeated_terminal_label_requires_callback_and_unchanged_native_cursor() {
    let mut data = b"BTASWRL2".to_vec();
    let mut cursor = [0; 0x44];
    cursor[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
    cursor[0x38..0x3c].copy_from_slice(&0x8000u32.to_le_bytes());
    cursor[0x3c..0x40].copy_from_slice(&0x8010u32.to_le_bytes());
    record(&mut data, 1, 1, 23, 0, 0, &cursor);
    frame(&mut data, 1, 1, true);
    record(&mut data, 2, 1, 60, 0, 0, &words(&[26, 1]));
    frame(&mut data, 2, 1, false);
    let count = 14;
    record(&mut data, 2, 1, 255, 0, 0, &words(&[2, 1, 0, count]));
    let mut reader = WorldReader::new(Cursor::new(data), -1, false).unwrap();
    assert_eq!(reader.next_frame().unwrap().unwrap().input_index, 0);
    assert!(reader.next_frame().unwrap().is_none());
    assert_eq!(reader.terminal_non_input_frames, 1);
    let mut unloaded = b"BTASWRL2".to_vec();
    record(&mut unloaded, 1, 1, 23, 0, 0, &cursor);
    frame(&mut unloaded, 1, 1, true);
    record(&mut unloaded, 2, 1, 60, 0, 0, &words(&[26, 1]));
    record(&mut unloaded, 2, 1, 23, 0, 0, &[0; 0x44]);
    frame(&mut unloaded, 2, 1, false);
    record(&mut unloaded, 2, 1, 255, 0, 0, &words(&[2, 1, 0, 15]));
    let mut reader = WorldReader::new(Cursor::new(unloaded), -1, false).unwrap();
    reader.next_frame().unwrap();
    assert!(reader.next_frame().unwrap().is_none());
    assert_eq!(reader.terminal_non_input_frames, 1);
    let mut invalid = b"BTASWRL2".to_vec();
    frame(&mut invalid, 1, 1, true);
    frame(&mut invalid, 2, 1, false);
    let mut reader = WorldReader::new(Cursor::new(invalid), -1, false).unwrap();
    reader.next_frame().unwrap();
    assert!(reader.next_frame().is_err());
}

#[test]
fn repeated_gui_label_preserves_the_last_consumed_input() {
    let mut data = b"BTASWRL2".to_vec();
    let mut cursor = [0; 0x44];
    cursor[0x34..0x40].copy_from_slice(&words(&[1, 0x8000, 0x8010]));
    record(&mut data, 1, 1, 23, 0, 0, &cursor);
    frame(&mut data, 1, 1, true);

    cursor[0x34..0x38].copy_from_slice(&2u32.to_le_bytes());
    record(&mut data, 2, 1, 23, 0, 0, &cursor);
    frame(&mut data, 2, 1, false);

    record(&mut data, 3, 1, 23, 0, 0, &[0; 0x44]);
    frame(&mut data, 3, 1, false);
    record(&mut data, 3, 1, 255, 0, 0, &words(&[3, 0, 0, 19]));

    let mut reader = WorldReader::new(Cursor::new(data), -1, false).unwrap();
    assert_eq!(reader.next_frame().unwrap().unwrap().input_index, 0);
    assert_eq!(reader.next_frame().unwrap().unwrap().input_index, 1);
    assert!(reader.next_frame().unwrap().is_none());
    assert_eq!(reader.terminal_non_input_frames, 1);
    assert!(reader.footer_verified);
}

#[test]
#[ignore = "requires local/research/physics-rt/physics-rt-map.json"]
fn decoded_fields_match_the_pinned_mapping_catalog() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../local/research/physics-rt/physics-rt-map.json");
    let catalog: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(catalog["binary"]["sha256"], super::RETAIL_SHA256);
    let core = catalog["structures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "RetailCore")
        .unwrap();
    for f in super::stream::CORE_FIELDS {
        let mapped = core["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == f.name)
            .unwrap();
        assert_eq!(mapped["offset"], f.offset);
        assert_eq!(mapped["type"], f.format);
        assert_eq!(mapped["count"], f.count);
        if f.name == "last_psi_matrix" {
            assert_eq!(mapped["row_stride"], 32);
        }
    }
}

#[test]
fn world_player_fields_agree_with_the_separately_captured_player_stream() {
    let Some(path) = optional_reference_pack("SR04_315944aed766-env-A.reference.tar.gz") else {
        return;
    };
    let cores = super::read_json_member(&path, "cores.json").unwrap();
    let original = cores["frames"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["input_index"] == 907)
        .unwrap();
    let mut reader = WorldReader::new(
        super::archive::Member::open(&path, "raw/original-world.bin").unwrap(),
        -1,
        false,
    )
    .unwrap();
    let frame = loop {
        let f = reader.next_frame().unwrap().unwrap();
        if f.input_index == 907 {
            break f;
        }
    };
    let player = frame.bodies.iter().find(|b| b.name == "Ball_Wood").unwrap();
    fn flatten(v: &serde_json::Value, out: &mut Vec<f64>) {
        if let Some(a) = v.as_array() {
            for v in a {
                flatten(v, out);
            }
        } else {
            out.push(v.as_f64().unwrap());
        }
    }
    for f in super::stream::CORE_FIELDS {
        let mut values = Vec::new();
        flatten(&original[f.name], &mut values);
        let bits: Vec<u64> = values
            .into_iter()
            .map(|v| {
                if f.format == "f32" {
                    u64::from((v as f32).to_bits())
                } else {
                    v.to_bits()
                }
            })
            .collect();
        assert_eq!(
            player.fields[&format!("core.{}", f.name)].bits,
            bits,
            "{}",
            f.name
        );
    }
}

#[test]
#[ignore = "stream the complete archived SR04 world, including respawns and footer"]
fn complete_archived_world_stream_has_no_gaps_and_reaches_its_footer() {
    let Some(path) = optional_reference_pack("SR04_315944aed766-env-A.reference.tar.gz") else {
        return;
    };
    let mut reader = WorldReader::new(
        super::archive::Member::open(&path, "raw/original-world.bin").unwrap(),
        -1,
        false,
    )
    .unwrap();
    let mut frames = 0;
    while let Some(frame) = reader.next_frame().unwrap() {
        assert_eq!(frame.input_index, frames);
        frames += 1;
    }
    assert!(frames > 33000);
    assert!(reader.footer_verified);
    eprintln!(
        "Full original-world stream: {frames} aligned inputs, {} process frames, {} records",
        reader.frames, reader.records
    );
}
