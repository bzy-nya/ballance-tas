//! CKSprite3D is a material-backed quad, independent of CKMesh. Billboard
//! modes replace orientation at draw time without modifying simulation state.
use super::{
    RenderAssets, fixed,
    scene::{self, SceneView},
};
use ballance_host::assets::appearance::Sprite3d;
use ballance_host::scene::SceneContext;
use bevy::prelude::*;
use bevy::{
    asset::RenderAssetUsages, image::ImageAddressMode, mesh::Indices,
    render::render_resource::PrimitiveTopology,
};
use std::collections::{HashMap, HashSet};

fn sprite_mesh(sprite: &Sprite3d) -> Mesh {
    let half_size = Vec2::from_array(sprite.half_size);
    let lo = (Vec2::from_array(sprite.offset) - Vec2::ONE) * half_size;
    let hi = lo + 2. * half_size;
    let [left, top, right, bottom] = sprite.uv;
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![
            [lo.x, lo.y, 0.],
            [lo.x, hi.y, 0.],
            [hi.x, hi.y, 0.],
            [hi.x, lo.y, 0.],
        ],
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0., 0., 1.]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[left, bottom], [left, top], [right, top], [right, bottom]],
    );
    mesh.insert_indices(Indices::U32(vec![0, 2, 1, 0, 3, 2]));
    mesh
}
fn sprite_transform(sprite: &Sprite3d, matrix: [[f32; 4]; 4], camera: &Transform) -> Transform {
    let authored = scene::transform(matrix);
    if sprite.mode == 3 {
        return authored;
    }
    let rotation = match sprite.mode {
        1 => {
            let up = Vec3::new(0., camera.up().y, camera.up().z)
                .try_normalize()
                .unwrap_or(Vec3::Y);
            Quat::from_mat3(&Mat3::from_cols(Vec3::X, up, Vec3::X.cross(up)))
        }
        2 => {
            let right = camera
                .forward()
                .cross(Vec3::Y)
                .try_normalize()
                .unwrap_or(Vec3::X);
            Quat::from_mat3(&Mat3::from_cols(right, Vec3::Y, right.cross(Vec3::Y)))
        }
        _ => camera.rotation,
    };
    Transform {
        translation: authored.translation,
        rotation,
        scale: Vec3::ONE,
    }
}
#[derive(Component)]
pub struct GameSprite;
struct Instance {
    entity: Entity,
    material: Handle<fixed::FixedMaterial>,
    sprite: Sprite3d,
    pose: (Transform, Visibility),
}
#[derive(Default)]
pub struct SpriteView {
    instances: HashMap<u32, Instance>,
    revision: u64,
}
impl SpriteView {
    fn drain(&mut self) -> Vec<Entity> {
        self.instances.drain().map(|(_, i)| i.entity).collect()
    }
}
impl SpriteView {
    pub fn reset(&mut self, revision: u64, live: bool, commands: &mut Commands) {
        if self.revision != revision || !live {
            for entity in self.drain() {
                commands.entity(entity).despawn();
            }
            self.revision = revision;
        }
    }

    pub fn render(
        &mut self,
        view: &mut SceneView,
        scene: &SceneContext,
        sprite_ids: &[u32],
        camera: &Transform,
        commands: &mut Commands,
        assets: RenderAssets<'_>,
    ) {
        let RenderAssets {
            meshes,
            materials,
            images,
        } = assets;
        let mut retained = HashSet::new();
        for &id in sprite_ids {
            let Ok(object) = scene.object(id) else {
                continue;
            };
            let Some(matrix) = object.matrix else {
                continue;
            };
            let Some(source) = scene.resources.get(&object.resource) else {
                continue;
            };
            let Some(sprite) = source.source.sprite_3d(object.local) else {
                continue;
            };
            let Some(material_object) = sprite
                .material
                .and_then(|slot| scene.resolve(&object.resource, slot).ok())
                .and_then(|id| scene.object(id).ok())
            else {
                continue;
            };
            let material_source = &scene.resources[&material_object.resource].source;
            let Some(authored) = material_source.material(material_object.local) else {
                continue;
            };
            let mut material = fixed::FixedMaterial::authored(authored, true);
            // Native sprite batches use material diffuse as vertex diffuse.
            material.surface.settings.y = 2.;
            material.properties(&material_object.properties);
            let address = match authored.modes >> 28 {
                2 => ImageAddressMode::MirrorRepeat,
                3 | 4 => ImageAddressMode::ClampToEdge,
                _ => ImageAddressMode::Repeat,
            };
            material.texture = authored
                .texture
                .and_then(|id| view.image(material_source, id, images, address));
            material.color_key(
                authored
                    .texture
                    .and_then(|id| material_source.texture(id))
                    .is_some_and(|t| t.transparent_color.is_some()),
            );
            if material.blend.is_some_and(|[_, dst]| dst == 2) {
                material.surface.alpha_test.w = 1;
            }
            retained.insert(object.id);
            if self
                .instances
                .get(&object.id)
                .is_some_and(|i| i.sprite != sprite)
            {
                if let Some(old) = self.instances.remove(&object.id) {
                    commands.entity(old.entity).despawn();
                }
            }
            let pose = (
                sprite_transform(&sprite, matrix, camera),
                if object.hidden {
                    Visibility::Hidden
                } else {
                    Visibility::Visible
                },
            );
            if let Some(instance) = self.instances.get_mut(&object.id) {
                if materials
                    .get(&instance.material)
                    .is_some_and(|current| *current != material)
                    && let Some(mut current) = materials.get_mut(&instance.material)
                {
                    *current = material;
                }
                if instance.pose != pose {
                    commands.entity(instance.entity).insert(pose);
                    instance.pose = pose;
                }
            } else {
                let handle = materials.add(material);
                let entity = commands
                    .spawn((
                        GameSprite,
                        Mesh3d(meshes.add(sprite_mesh(&sprite))),
                        fixed::FixedMaterial3d(handle.clone()),
                        pose,
                    ))
                    .id();
                self.instances.insert(
                    object.id,
                    Instance {
                        entity,
                        material: handle,
                        sprite,
                        pose,
                    },
                );
            }
        }
        let removed = self
            .instances
            .keys()
            .filter(|id| !retained.contains(id))
            .copied()
            .collect::<Vec<_>>();
        for id in removed {
            if let Some(old) = self.instances.remove(&id) {
                commands.entity(old.entity).despawn();
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::resources::ResourcePack;
    use std::path::Path;
    #[test]
    fn pack_only_reward_cores_reach_the_renderer() {
        use bevy::ecs::world::CommandQueue;
        use std::fs;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let original = ResourcePack::load(&root).unwrap();
        let installation = tempfile::tempdir().unwrap();
        let runtime = installation.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        for file in fs::read_dir(root.join("runtime")).unwrap() {
            let file = file.unwrap();
            if file.path().extension().is_some_and(|ext| ext == "pack") {
                fs::copy(file.path(), runtime.join(file.file_name())).unwrap();
            }
        }
        let native = ResourcePack::load_native_level(installation.path(), 1).unwrap();
        let mut scene = SceneContext::default();
        let mut ids = Vec::new();
        let mut cores = Vec::new();
        for (resource, count) in [("P_Extra_Life", 1), ("P_Extra_Point", 7)] {
            let source = original.resource(resource).unwrap();
            let compiled = native.resource(resource).unwrap();
            let sprites = &source.presentation.sprites_3d;
            assert_eq!(sprites.len(), count);
            scene.load(resource, compiled.clone(), None).unwrap();
            for (&slot, &sprite) in sprites {
                assert_eq!(compiled.sprite_3d(slot), Some(sprite));
                assert_eq!(sprite.mode, 0);
                let id = scene.resolve(resource, slot).unwrap();
                if sprite.half_size == [0.5; 2] {
                    cores.push(id);
                    scene.object_mut(id).unwrap().hidden = false;
                }
                ids.push(id);
            }
        }
        assert_eq!(cores.len(), 2);

        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut view = SceneView::new(&root).unwrap();
        let mut sprites = SpriteView::default();
        let (mut meshes, mut materials, mut images) = Default::default();
        sprites.render(
            &mut view,
            &scene,
            &ids,
            &Transform::IDENTITY,
            &mut Commands::new(&mut queue, &world),
            RenderAssets {
                meshes: &mut meshes,
                materials: &mut materials,
                images: &mut images,
            },
        );
        queue.apply(&mut world);
        assert_eq!(sprites.instances.len(), ids.len());
        for core in cores {
            let draw = &sprites.instances[&core];
            assert!(world.get::<GameSprite>(draw.entity).is_some());
            assert_eq!(
                world.get::<Visibility>(draw.entity),
                Some(&Visibility::Visible)
            );
            let mesh = &world.get::<Mesh3d>(draw.entity).unwrap().0;
            assert_eq!(meshes.get(mesh).unwrap().count_vertices(), 4);
            let material = materials.get(&draw.material).unwrap();
            assert!(material.texture.is_some());
            if material.blend.is_some() {
                assert_eq!(material.surface.settings.z, 0.);
            } else {
                assert_eq!(material.surface.settings.z, 0.5);
                assert_eq!(material.alpha, AlphaMode::Mask(0.5));
            }
        }
    }
    #[test]
    fn billboard_uses_the_current_camera_without_inheriting_parent_scale() {
        let sprite = Sprite3d {
            mode: 0,
            half_size: [1.; 2],
            offset: [0.; 2],
            uv: [0., 0., 1., 1.],
            material: Some(0),
        };
        let matrix = [
            [20., 0., 0., 0.],
            [0., 20., 0., 0.],
            [0., 0., 20., 0.],
            [10., 20., 30., 1.],
        ];
        let camera = Transform::from_xyz(20., 10., 5.).looking_at(Vec3::ZERO, Vec3::Y);
        let draw = sprite_transform(&sprite, matrix, &camera);
        assert_eq!(draw.translation, Vec3::new(10., 20., -30.));
        assert_eq!(draw.rotation, camera.rotation);
        assert_eq!(draw.scale, Vec3::ONE);
        assert_eq!(sprite_mesh(&sprite).count_vertices(), 4);
    }
}
