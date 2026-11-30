use virtools_runtime::assets::nmo::Document;

const EXAMPLE: &[u8] = include_bytes!("../../fixtures/assets/two-nodes.nmo");

#[test]
fn independent_container_decodes_file_indices_flags_and_graph_order() {
    let document = Document::decode(EXAMPLE).unwrap();
    assert_eq!(document.objects.len(), 4);
    assert_eq!(document.objects[0].saved_id, 1);
    assert_eq!(document.objects[0].name, b"root");
    assert!(document.managers.is_empty());
    assert!(document.dependencies.is_empty());
    let graph = virtools_runtime::assets::behavior::decode(&document).unwrap();
    assert_eq!(graph.behaviors.len(), 2);
    assert_eq!(graph.ports.len(), 2);
    let root = &graph.behaviors[&0];
    assert_eq!(root.children, [1]);
    assert_eq!(root.input_ports, [2]);
    assert_eq!(root.output_ports, [3]);
    assert_eq!(root.prototype, None);
    let block = &graph.behaviors[&1];
    assert_eq!(block.prototype, Some([0x12345678, 0x9abcdef0]));
    assert_eq!(block.version, Some(0x10000));
    assert_eq!(graph.ports[&2].flags, 0x101);
    assert_eq!(graph.ports[&3].flags, 2);
}

#[test]
fn malformed_container_and_graph_are_rejected() {
    for length in 0..EXAMPLE.len() {
        assert!(
            Document::decode(&EXAMPLE[..length]).is_err(),
            "truncated at {length}"
        );
    }
    let mut bad = EXAMPLE.to_vec();
    *bad.last_mut().unwrap() ^= 1;
    assert!(Document::decode(&bad).is_err());
    let mut document = Document::decode(EXAMPLE).unwrap();
    document.objects[2].class_id = 32;
    assert!(virtools_runtime::assets::behavior::decode(&document).is_err());
    let mut document = Document::decode(EXAMPLE).unwrap();
    let chunk = document.objects[0].chunk.as_mut().unwrap();
    chunk.data = [1_u32, 3, 99, 2, 3, 99]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert!(chunk.sections().is_err());
}
