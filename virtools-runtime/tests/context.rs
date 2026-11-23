use virtools_runtime::context::{SceneContext, identity};

#[test]
fn group_deletion_respects_dynamic_ownership_and_preserves_scenes() {
    let mut scene = SceneContext::default();
    let group = scene.create(23, b"group".to_vec(), "test", true).unwrap();
    let dynamic = scene.create(33, b"dynamic".to_vec(), "test", true).unwrap();
    let shared = scene.create(33, b"shared".to_vec(), "test", false).unwrap();
    let level = scene.create(21, b"level".to_vec(), "test", true).unwrap();
    let other_scene = scene.create(10, b"scene".to_vec(), "test", true).unwrap();
    scene.object_mut(group).unwrap().group = vec![dynamic, shared, level, other_scene];

    assert_eq!(
        scene.deletion_set(group, true).unwrap(),
        [group, dynamic].into()
    );
    scene.object_mut(group).unwrap().dynamic = false;
    assert_eq!(
        scene.deletion_set(group, true).unwrap(),
        [group, dynamic, shared].into()
    );
}

#[test]
fn hierarchy_translation_preserves_descendant_bases() {
    let mut scene = SceneContext::default();
    let parent = scene.create(33, b"parent".to_vec(), "test", false).unwrap();
    let child = scene.create(33, b"child".to_vec(), "test", false).unwrap();
    let grandchild = scene
        .create(33, b"grandchild".to_vec(), "test", false)
        .unwrap();
    scene.set_parent(child, Some(parent)).unwrap();
    scene.set_parent(grandchild, Some(child)).unwrap();
    let mut parent_matrix = identity();
    // Imported transforms need not be perfectly orthonormal. Inverting and
    // multiplying this basis on each translation used to rotate descendants.
    parent_matrix[0] = [0.599_999_96, 0.8, 0.000_002, 0.];
    parent_matrix[1] = [-0.800_000_1, 0.6, 0.000_001, 0.];
    parent_matrix[2] = [0.000_003, -0.000_002, 1.000_013_2, 0.];
    scene.set_matrix(parent, parent_matrix, false).unwrap();
    let mut child_matrix = parent_matrix;
    child_matrix[3] = [10., -7., 13., 1.];
    scene.set_matrix(child, child_matrix, false).unwrap();
    let mut grandchild_matrix = identity();
    grandchild_matrix[0][0] = 1.5;
    grandchild_matrix[3] = [-10., 3., 29., 1.];
    scene
        .set_matrix(grandchild, grandchild_matrix, false)
        .unwrap();
    // VxMath's cofactor inverse and per-parent affine product, evaluated
    // independently from the original DLL instructions. Local/world stores
    // introduce this one-time rounding; later translations must not drift.
    let composed_grandchild_basis = [
        [1.5, 1.1999842e-12, -5.684342e-14, 0.],
        [-6.5999133e-12, 1., 0., 0.],
        [-2.2737368e-13, 0., 1., 0.],
    ];
    for frame in 0..2000 {
        parent_matrix[3] = [frame as f32 * 0.03125, -2., frame as f32 * -0.0625, 1.];
        scene.set_matrix(parent, parent_matrix, true).unwrap();
        assert_eq!(scene.matrix(child).unwrap()[..3], child_matrix[..3]);
        assert_eq!(
            scene.matrix(grandchild).unwrap()[..3],
            composed_grandchild_basis
        );
    }
    let child = scene.matrix(child).unwrap();
    let grandchild = scene.matrix(grandchild).unwrap();
    assert_eq!(child[3], [72.46875, -9., -111.93749, 1.]);
    assert_eq!(grandchild[3], [52.468746, 1., -95.93749, 1.]);
}
