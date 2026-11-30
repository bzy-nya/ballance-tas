use ballance_core::resources::ResourcePack;
use ballance_tas::compat::player_hotfix::skip_opening;
use std::path::Path;
use virtools_runtime::query::Query;

#[test]
fn player_skip_opening_changes_only_the_two_authored_destinations() {
    let original =
        ResourcePack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")).unwrap();
    let mut prepared = original.clone();
    let before = original.original_resource("base").unwrap();
    skip_opening(&mut prepared).unwrap();
    let after = prepared.original_resource("base").unwrap();
    let q = Query::new(&after);
    let root = q.script(b"Default Level").unwrap();
    let node = |name: &[u8]| {
        q.unique(
            q.behavior(root)
                .unwrap()
                .children
                .iter()
                .copied()
                .filter(|id| q.name(*id).unwrap() == name),
            "child",
        )
        .unwrap()
    };
    let sync = node(b"Synch to Screen");
    let loading = node(b"Main Loading");
    let preload = node(b"Preload Sound");
    let end = node(b"Intro Ende");
    assert_eq!(
        q.next(root, q.behavior(sync).unwrap().output_ports[0])
            .unwrap(),
        loading
    );
    assert_eq!(
        q.next(root, q.behavior(preload).unwrap().output_ports[0])
            .unwrap(),
        q.next(root, q.behavior(end).unwrap().output_ports[0])
            .unwrap()
    );
    let changed: Vec<_> = before
        .graph
        .links
        .iter()
        .filter(|(id, link)| **link != after.graph.links[id])
        .collect();
    assert_eq!(changed.len(), 2);
    for (id, link) in changed {
        let next = &after.graph.links[id];
        assert_eq!(link.source_port, next.source_port);
        assert_eq!(link.initial_delay, next.initial_delay);
        assert_eq!(link.current_delay, next.current_delay);
    }
    assert_eq!(before.graph.behaviors, after.graph.behaviors);
    assert_eq!(
        before.graph,
        original.original_resource("base").unwrap().graph
    );
}
