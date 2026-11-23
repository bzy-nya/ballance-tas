//! Real installed snapshot and fixed column-major records; no game parity claim.
use virtools_runtime::{
    assets::table::{Cell, Column, ColumnType, Table},
    database::{DatabaseManager, decode_array, encode_arrays},
    system::VirtualFiles,
};
const SNAPSHOT: &[u8] = include_bytes!("../../assets/Database.tdb");

#[test]
fn virtual_file_fingerprints_follow_instance_local_writes() {
    let mut files = VirtualFiles::default();
    files.insert(b"C:\\test.bin", b"abc".as_slice());
    let mut other = files.clone();
    other.insert(b"c:/test.bin", b"".as_slice());
    assert_eq!(
        files.fingerprints().next().unwrap().1,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        other.fingerprints().next().unwrap().1,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(&*files.get(b"c:/TEST.bin").unwrap(), b"abc");
    assert!(other.get(b"c:/test.bin").unwrap().is_empty());
}
#[test]
fn installed_database_reencodes_to_the_original_encrypted_bytes() {
    let names: Vec<_> = (1..=12)
        .map(|n| format!("DB_Highscore_Lv{n:02}").into_bytes())
        .chain([b"DB_Levelfreischaltung".to_vec(), b"DB_Options".to_vec()])
        .collect();
    let tables: Vec<_> = names
        .iter()
        .map(|name| decode_array(SNAPSHOT, true, name).unwrap().unwrap())
        .collect();
    assert_eq!(tables[0].rows.len(), 10);
    assert_eq!(
        tables[0].columns.iter().map(|c| c.kind).collect::<Vec<_>>(),
        [ColumnType::String, ColumnType::Integer]
    );
    assert_eq!(
        tables[0].rows[0],
        [Cell::String(b"Mr. Default".to_vec()), Cell::Integer(4000)]
    );
    assert_eq!(tables[12].rows.len(), 12);
    assert_eq!(tables[13].columns.len(), 11);
    assert_eq!(
        encode_arrays(
            names.iter().zip(&tables).map(|(n, t)| (n.as_slice(), t)),
            true
        )
        .unwrap(),
        SNAPSHOT
    );
    assert!(decode_array(SNAPSHOT, true, b"absent").unwrap().is_none());
}
#[test]
fn column_major_plaintext_roundtrips_raw_float_bits_and_non_utf8_strings() {
    let table = Table {
        columns: vec![
            Column {
                name: b"id".to_vec(),
                kind: ColumnType::Integer,
            },
            Column {
                name: b"value".to_vec(),
                kind: ColumnType::Float,
            },
            Column {
                name: b"name".to_vec(),
                kind: ColumnType::String,
            },
        ],
        rows: vec![
            vec![
                Cell::Integer(-7),
                Cell::Float(-0.0),
                Cell::String(vec![0xff, 0xfe]),
            ],
            vec![
                Cell::Integer(9),
                Cell::Float(f32::from_bits(0x7fc12345)),
                Cell::String(vec![]),
            ],
        ],
        order: 0,
        column_index: 0,
        key_column: 0,
    };
    for crypted in [false, true] {
        let encoded = encode_arrays([(b"test".as_slice(), &table)], crypted).unwrap();
        let decoded = decode_array(&encoded, crypted, b"test").unwrap().unwrap();
        assert_eq!(
            encode_arrays([(b"test".as_slice(), &decoded)], crypted).unwrap(),
            encoded
        );
        assert_eq!(decoded.rows[0][0], Cell::Integer(-7));
        assert_eq!(decoded.rows[0][2], Cell::String(vec![0xff, 0xfe]));
        let Cell::Float(value) = decoded.rows[0][1] else {
            panic!("float expected")
        };
        assert_eq!(value.to_bits(), 0x80000000);
    }
    let encoded = encode_arrays([(b"test".as_slice(), &table)], false).unwrap();
    for end in 1..encoded.len() {
        assert!(
            decode_array(&encoded[..end], false, b"test").is_err(),
            "truncated at {end}"
        );
    }
    let mut malformed = encoded.clone();
    malformed[9..13].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(decode_array(&malformed, false, b"test").is_err());
}
#[test]
fn manager_clear_resets_filename_and_file_writes_are_instance_local() {
    let mut manager = DatabaseManager::default();
    manager.set_properties(b"a.tdb", false);
    manager.set_properties(b"", true);
    assert_eq!(manager.filename.as_deref(), Some(b"a.tdb".as_slice()));
    assert!(!manager.crypted);
    assert!(manager.register(b"first"));
    assert!(!manager.register(b"first"));
    assert!(manager.register(b"First"));
    manager.clear();
    assert!(manager.registered.is_empty());
    assert!(manager.filename.is_none());
    let mut files = VirtualFiles::default();
    files.insert(b"C:\\Game\\Database.tdb", SNAPSHOT);
    let mut other = files.clone();
    other.insert(b"c:/game/database.TDB", vec![1, 2, 3]);
    assert_eq!(&*files.get(b"c:/GAME/database.tdb").unwrap(), SNAPSHOT);
    assert_eq!(&*other.get(b"C:\\GAME\\DATABASE.TDB").unwrap(), &[1, 2, 3]);
}
