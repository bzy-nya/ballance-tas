//! CKSprite3D is a material-backed quad, independent of CKMesh. Billboard
//! modes replace orientation at draw time without modifying simulation state.
use super::{
    RenderAssets, fixed,
    scene::{self, SceneView},
};
use ballance_core::{Error, Result};
use bevy::prelude::*;
use bevy::{
    asset::RenderAssetUsages, image::ImageAddressMode, mesh::Indices,
    render::render_resource::PrimitiveTopology,
};
use std::collections::{HashMap, HashSet};
use virtools_runtime::assets::nmo::Object;
use virtools_runtime::context::SceneContext;

#[derive(Clone, Debug, PartialEq)]
struct Sprite {
    mode: u32,
    half_size: Vec2,
    offset: Vec2,
    uv: [f32; 4],
    material: u32,
}
impl Sprite {
    fn decode(object: &Object) -> Result<Option<Self>> {
        if object.class_id != 37 {
            return Ok(None);
        }
        let Some(data) = object
            .chunk
            .as_ref()
            .map(|c| c.section(0x400000))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let (words, rest) = data.as_chunks::<4>();
        if words.len() != 10 || !rest.is_empty() {
            return Err(Error("invalid Sprite3D data".into()));
        }
        let word = |i: usize| u32::from_le_bytes(words[i]);
        let scalar = |i| f32::from_bits(word(i));
        if (1..9).any(|i| !scalar(i).is_finite()) || word(0) > 3 {
            return Err(Error("invalid Sprite3D geometry".into()));
        }
        Ok(Some(Self {
            mode: word(0),
            half_size: Vec2::new(scalar(1), scalar(2)),
            offset: Vec2::new(scalar(3), scalar(4)),
            uv: [scalar(5), scalar(6), scalar(7), scalar(8)],
            material: word(9),
        }))
    }
    fn mesh(&self) -> Mesh {
        let lo = (self.offset - Vec2::ONE) * self.half_size;
        let hi = lo + 2. * self.half_size;
        let [left, top, right, bottom] = self.uv;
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
    fn transform(&self, matrix: [[f32; 4]; 4], camera: &Transform) -> Transform {
        let authored = scene::transform(matrix);
        if self.mode == 3 {
            return authored;
        }
        let rotation = match self.mode {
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
}
#[derive(Component)]
pub struct GameSprite;
struct Instance {
    entity: Entity,
    material: Handle<fixed::FixedMaterial>,
    sprite: Sprite,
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
            let sprite =
                match Sprite::decode(&source.source.document.objects[object.local as usize]) {
                    Ok(Some(s)) => s,
                    Ok(None) => continue,
                    Err(error) => {
                        view.warn(error.to_string());
                        continue;
                    }
                };
            let Some(material_object) = scene
                .resolve(&object.resource, sprite.material)
                .ok()
                .and_then(|id| scene.object(id).ok())
            else {
                continue;
            };
            let material_source = &scene.resources[&material_object.resource].source;
            let Ok(Some(authored)) = material_source.material(material_object.local) else {
                continue;
            };
            let mut material = fixed::FixedMaterial::authored(&authored, true);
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
                    .and_then(|id| material_source.texture(id).ok().flatten())
                    .is_some_and(|t| t.transparent_color.is_some()),
            );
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
            if let Some(instance) = self.instances.get(&object.id) {
                if let Some(mut current) = materials.get_mut(&instance.material) {
                    if *current != material {
                        *current = material;
                    }
                }
                commands.entity(instance.entity).insert((
                    sprite.transform(matrix, camera),
                    if object.hidden {
                        Visibility::Hidden
                    } else {
                        Visibility::Visible
                    },
                ));
            } else {
                let handle = materials.add(material);
                let entity = commands
                    .spawn((
                        GameSprite,
                        Mesh3d(meshes.add(sprite.mesh())),
                        MeshMaterial3d(handle.clone()),
                        sprite.transform(matrix, camera),
                        if object.hidden {
                            Visibility::Hidden
                        } else {
                            Visibility::Visible
                        },
                    ))
                    .id();
                self.instances.insert(
                    object.id,
                    Instance {
                        entity,
                        material: handle,
                        sprite,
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
    fn reward_sprites_decode_authored_dimensions_and_materials() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::load(&root).unwrap();
        for (resource, count) in [("P_Extra_Life", 1), ("P_Extra_Point", 7)] {
            let source = pack.resource(resource).unwrap();
            let sprites = source
                .document
                .objects
                .iter()
                .filter_map(|o| Sprite::decode(o).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(sprites.len(), count);
            assert!(sprites.iter().all(
                |s| s.mode == 0 && source.document.objects[s.material as usize].class_id == 30
            ));
            assert_eq!(
                sprites
                    .iter()
                    .filter(|s| s.half_size == Vec2::splat(0.5))
                    .count(),
                1
            );
        }
    }
    #[test]
    fn billboard_uses_the_current_camera_without_inheriting_parent_scale() {
        let sprite = Sprite {
            mode: 0,
            half_size: Vec2::ONE,
            offset: Vec2::ZERO,
            uv: [0., 0., 1., 1.],
            material: 0,
        };
        let matrix = [
            [20., 0., 0., 0.],
            [0., 20., 0., 0.],
            [0., 0., 20., 0.],
            [10., 20., 30., 1.],
        ];
        let camera = Transform::from_xyz(20., 10., 5.).looking_at(Vec3::ZERO, Vec3::Y);
        let draw = sprite.transform(matrix, &camera);
        assert_eq!(draw.translation, Vec3::new(10., 20., -30.));
        assert_eq!(draw.rotation, camera.rotation);
        assert_eq!(draw.scale, Vec3::ONE);
        assert_eq!(sprite.mesh().count_vertices(), 4);
    }
}
