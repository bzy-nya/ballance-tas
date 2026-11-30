#![cfg(feature = "virtools")]
use ballance_core::resources::ResourcePack;
use ballance_host::scene::{SceneContext, identity};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use virtools_runtime::assets::scene::SceneResource;

fn resource(file: &str) -> Arc<SceneResource> {
    static RESOURCES: OnceLock<ResourcePack> = OnceLock::new();
    RESOURCES
        .get_or_init(|| {
            ResourcePack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")).unwrap()
        })
        .original_resource(file)
        .unwrap()
}

#[test]
fn module_instances_remap_objects_and_parameter_cells_without_sharing_state() {
    let model = resource("3D Entities/PH/PC_TwoFlames.nmo");
    let query = virtools_runtime::query::Query::new(&model);
    let root = query.script(b"PC_TwoFlames_MF Script").unwrap();
    let flame = model.find(b"PC_TwoFlames_Flame_Big", 33).unwrap();
    let proximity = query
        .unique(
            query
                .nodes(root, [0x2a2a63ca, 0x00826175])
                .unwrap()
                .into_iter()
                .filter(|&id| {
                    let reference = query.input_source(id, 2).unwrap();
                    model
                        .parameters
                        .value(reference)
                        .is_ok_and(|value| value.object_id().ok() == Some(Some(flame)))
                }),
            "checkpoint proximity referencing the big flame",
        )
        .unwrap();
    let reference_input = query.behavior(proximity).unwrap().input_parameters[2];
    let mut scene = SceneContext::default();
    let mut placed = identity();
    placed[3] = [10.0, 20.0, 30.0, 1.0];
    scene.load("first", model.scene.clone(), None).unwrap();
    scene
        .load("second", model.scene.clone(), Some(placed))
        .unwrap();
    let a = scene.find("first", b"PC_TwoFlames_Flame_Big", 33).unwrap();
    let b = scene.find("second", b"PC_TwoFlames_Flame_Big", 33).unwrap();
    assert_ne!(a, b);
    let ea =
        virtools_runtime::behavior::Executor::from_scene(&scene, "first", model.clone()).unwrap();
    let eb =
        virtools_runtime::behavior::Executor::from_scene(&scene, "second", model.clone()).unwrap();
    assert_eq!(
        ea.parameters()
            .read(reference_input)
            .unwrap()
            .entity()
            .unwrap(),
        Some(a)
    );
    assert_eq!(
        eb.parameters()
            .read(reference_input)
            .unwrap()
            .entity()
            .unwrap(),
        Some(b)
    );
    assert_eq!(scene.matrix(b).unwrap()[3][0], 10.0);
    assert_eq!(scene.matrix(b).unwrap()[3][2], 30.0);
    assert!((scene.matrix(b).unwrap()[3][1] - 21.494846).abs() < 1e-5);
    let original_a = scene.matrix(a).unwrap();
    scene.set_matrix(b, identity(), false).unwrap();
    assert_eq!(scene.matrix(a).unwrap(), original_a);
    scene.restore(b, false).unwrap();
    assert_eq!(scene.matrix(b).unwrap()[3][0], 10.0);
    assert!(scene.load("first", model.scene.clone(), None).is_err());
}
