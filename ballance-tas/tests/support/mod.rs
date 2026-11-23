//! Data-only reference pack access, shared by integration tests.
use std::io::{BufReader, Read, copy, sink};

pub fn reference_json(name: &str) -> serde_json::Value {
    reference_json_in("SR04_315944aed766-env-A.reference.tar.gz", name)
}

pub fn reference_json_in(pack: &str, name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/reference")
        .join(pack);
    let mut stream = BufReader::new(flate2::read::GzDecoder::new(
        std::fs::File::open(path).expect("reference pack"),
    ));
    loop {
        let mut header = [0; 512];
        stream
            .read_exact(&mut header)
            .expect("reference tar header");
        assert!(
            header.iter().any(|&b| b != 0),
            "missing reference member {name}"
        );
        let end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let member = std::str::from_utf8(&header[..end]).unwrap();
        let size = std::str::from_utf8(&header[124..136])
            .unwrap()
            .trim_matches(['\0', ' ']);
        let size = u64::from_str_radix(size, 8).expect("reference member size");
        if member == name {
            return serde_json::from_reader((&mut stream).take(size)).expect("reference JSON");
        }
        copy(
            &mut (&mut stream).take(size.div_ceil(512) * 512),
            &mut sink(),
        )
        .unwrap();
    }
}
