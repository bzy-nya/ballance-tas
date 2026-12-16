//! Loading checks only; these do not establish original-game execution parity.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use virtools_runtime::session::Session;

fn resources(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            resources(&path, files);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("nmo") || e.eq_ignore_ascii_case("cmo"))
        {
            files.push(path);
        }
    }
}
#[test]
fn original_resources_load_into_a_shared_namespace_with_all_graphs_and_lazy_operations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let mut files = Vec::new();
    resources(&root, &mut files);
    files.sort();
    assert!(files.len() >= 50);
    let mut session = Session::default();
    let mut objects = 0;
    let mut operations = 0;
    let mut members = 0;
    for path in files {
        let key = path.strip_prefix(&root).unwrap().to_str().unwrap();
        let resource =
            virtools_runtime::assets::scene::decode(&std::fs::read(&path).unwrap()).unwrap();
        objects += resource.objects.len();
        members += resource
            .structures
            .values()
            .map(|s| s.members.len())
            .sum::<usize>();
        operations += resource.operations.len();
        session
            .load(key, Arc::new(resource), None)
            .unwrap_or_else(|error| panic!("{key}: {error}"));
    }
    let scene = session.scene();
    let scene = scene.borrow();
    let ids: BTreeSet<_> = scene.objects().map(|o| o.id).collect();
    let file_slots: BTreeSet<_> = scene
        .resources
        .values()
        .flat_map(|r| r.mapping.iter().copied())
        .collect();
    assert_eq!(file_slots.len(), objects);
    let mut expected = file_slots.clone();
    scene.include_structured_members(&mut expected);
    assert!(members > 0);
    assert_eq!(expected.len(), objects + members);
    assert_eq!(ids, expected);
    assert!(operations > 10);
    for object in scene.objects() {
        if file_slots.contains(&object.id) {
            assert_eq!(
                scene.resolve(&object.resource, object.local).unwrap(),
                object.id
            );
        } else {
            assert_eq!(object.class, 3);
            assert!(session.parameters().contains(object.id));
        }
        for script in object.scripts() {
            assert_eq!(scene.script_owner(*script), Some(object.id));
        }
    }
}
