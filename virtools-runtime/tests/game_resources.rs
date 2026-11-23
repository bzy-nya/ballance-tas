//! Loading checks only; these do not establish original-game execution parity.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use virtools_runtime::{assets::scene::SceneResource, session::Session};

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
    for path in files {
        let key = path.strip_prefix(&root).unwrap().to_str().unwrap();
        let resource = SceneResource::decode(&std::fs::read(&path).unwrap()).unwrap();
        objects += resource.document.objects.len();
        operations += resource.operations.len();
        session
            .load(key, Arc::new(resource), None)
            .unwrap_or_else(|error| panic!("{key}: {error}"));
    }
    let scene = session.scene();
    let scene = scene.borrow();
    let ids: BTreeSet<_> = scene.objects().map(|o| o.id).collect();
    assert_eq!(ids.len(), objects);
    assert!(operations > 10);
    for object in scene.objects() {
        assert_eq!(
            scene.resolve(&object.resource, object.local).unwrap(),
            object.id
        );
        for script in &object.scripts {
            assert_eq!(scene.script_owner(*script), Some(object.id));
        }
    }
}
