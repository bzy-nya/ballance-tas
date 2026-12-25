//! Stream the authored particle primitive. Motion, lifetime and emission stay
//! in the runtime; camera-facing geometry is rebuilt only for presentation.
use super::{
    RenderAssets, fixed,
    scene::{self, SceneView},
};
use ballance_host::scene::SceneContext;
use bevy::prelude::*;
use bevy::{asset::RenderAssetUsages, mesh::Indices, render::render_resource::PrimitiveTopology};
use std::collections::{HashMap, HashSet};

pub(crate) fn parameter_id(scene: &SceneContext, emitter: u32, slot: usize) -> Option<u32> {
    let object = scene.object(emitter).ok()?;
    let source = scene.resources.get(&object.resource)?;
    let behavior = source.source.operands(object.local)?;
    let local = *behavior.input_parameters.get(slot)?;
    source.mapping.get(local as usize).copied()
}
use ballance_host::scene::particles::Particle;

#[derive(Clone, Copy, PartialEq, Eq)]
struct RenderKey {
    texture: Option<u32>,
    mode: i32,
    blend: [i32; 2],
}
struct Instance {
    entity: Entity,
    mesh: Handle<Mesh>,
    key: RenderKey,
    pose: (Transform, Visibility),
}
#[derive(Component)]
pub struct GameParticle;

#[derive(Default)]
pub struct ParticleView {
    instances: HashMap<u32, Instance>,
    revision: u64,
}
impl ParticleView {
    pub fn drain(&mut self) -> Vec<Entity> {
        self.instances.drain().map(|(_, v)| v.entity).collect()
    }
}

fn material(key: RenderKey, texture: Option<Handle<Image>>) -> fixed::FixedMaterial {
    let [src, dst] = key.blend;
    let simple = matches!(key.mode, 1 | 2);
    let opaque = dst == 1 && (simple || matches!(src, 2 | 3 | 5));
    let mut material = fixed::FixedMaterial {
        texture,
        alpha: if opaque {
            AlphaMode::Opaque
        } else {
            AlphaMode::Blend
        },
        blend: (!opaque).then_some([src as u8, dst as u8]),
        depth_write: opaque && !simple,
        ..default()
    };
    material.surface.settings.w = 4.;
    // Tag luminous additive/spark particles (1) vs soft alpha particles (2)
    // so ray-tracing mode can add bloom glow without affecting smoke/clouds.
    material.surface.alpha_test.w = if dst == 2 || simple { 1 } else { 2 };
    material
}

fn geometry(
    mode: i32,
    particles: &[Particle],
    camera: &Transform,
    origin: Vec3,
    frames: i32,
    delta_ms: f32,
) -> Option<Mesh> {
    let topology = match mode {
        1 => PrimitiveTopology::PointList,
        2 => PrimitiveTopology::LineList,
        3 | 5 | 7 | 9 => PrimitiveTopology::TriangleList,
        _ => return None,
    };
    let mut positions = Vec::new();
    let mut colors = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    let grid = (frames.max(1) as f32).sqrt().ceil() as i32;
    let step = 1. / grid as f32;
    let pack_color = |color: [f32; 4]| color.map(|c| (c.clamp(0., 1.) * 255.).trunc() / 255.);
    for p in particles {
        let center = scene::position(p.position) - origin;
        let velocity = scene::position(p.velocity);
        let color = pack_color(p.color);
        let old_color = pack_color(std::array::from_fn(|k| {
            p.color[k] - p.color_delta[k] * delta_ms
        }));
        let old = center - velocity * delta_ms;
        let frame = p.texture_frame.clamp(0, frames.max(1) - 1);
        let (u, v) = ((frame % grid) as f32 * step, (frame / grid) as f32 * step);
        let uv = [[u, v], [u + step, v], [u + step, v + step], [u, v + step]];
        let base = positions.len() as u32;
        match mode {
            1 => {
                positions.push(center.to_array());
                colors.push(color);
                uvs.push([0., 0.]);
                indices.push(base);
            }
            2 => {
                positions.extend([old.to_array(), (center + velocity * p.angle).to_array()]);
                colors.extend([old_color, color]);
                uvs.extend([[0., 0.]; 2]);
                indices.extend([base, base + 1]);
            }
            5 => {
                let head = center + velocity * p.angle;
                let along = (head - old).normalize_or_zero();
                // Reflection reverses cross products from CK's handedness.
                let across = camera.back().cross(along).normalize_or_zero();
                let old_size = p.size - p.size_delta * delta_ms;
                positions.extend([
                    (head + (along + across) * p.size).to_array(),
                    (head + (along - across) * p.size).to_array(),
                    (old - (along + across) * old_size).to_array(),
                    (old + (-along + across) * old_size).to_array(),
                ]);
                colors.extend([color, color, old_color, old_color]);
                uvs.extend(uv);
                indices.extend([base, base + 2, base + 1, base, base + 3, base + 2]);
            }
            _ => {
                let (s, c) = p.angle.sin_cos();
                let (right, up) = if mode == 9 {
                    (Vec3::new(c, 0., s), Vec3::new(s, 0., -c))
                } else {
                    (
                        camera.right().as_vec3() * c - camera.up().as_vec3() * s,
                        camera.right().as_vec3() * s + camera.up().as_vec3() * c,
                    )
                };
                let (x, y) = (right * p.size * 0.5, up * p.size * 0.5);
                if mode == 7 {
                    positions.extend([
                        (center + y).to_array(),
                        (center + x - y).to_array(),
                        (center - x - y).to_array(),
                    ]);
                    colors.extend([color; 3]);
                    uvs.extend([[u + step * 0.5, v], [u + step, v + step], [u, v + step]]);
                    indices.extend([base, base + 2, base + 1]);
                } else {
                    positions.extend([
                        (center - x + y).to_array(),
                        (center + x + y).to_array(),
                        (center + x - y).to_array(),
                        (center - x - y).to_array(),
                    ]);
                    colors.extend([color; 4]);
                    uvs.extend(uv);
                    indices.extend([base, base + 2, base + 1, base, base + 3, base + 2]);
                }
            }
        }
    }
    let normals = vec![camera.back().to_array(); positions.len()];
    let mut mesh = Mesh::new(topology, RenderAssetUsages::default());
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    Some(mesh)
}

impl ParticleView {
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
        parameters: &ballance_host::scene::parameters::ParameterContext,
        delta: f32,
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
        for (&id, emitter) in &scene.emitters {
            if !emitter.visible || emitter.particles.is_empty() {
                continue;
            }
            let key = RenderKey {
                texture: emitter.texture,
                mode: emitter.render_mode,
                blend: [emitter.source_blend, emitter.destination_blend],
            };
            let owner = scene.object(emitter.owner).ok();
            let origin = owner
                .and_then(|o| o.matrix)
                .map_or(Vec3::ZERO, |m| scene::position([m[3][0], m[3][1], m[3][2]]));
            let parameter = |slot| parameters.read(parameter_id(scene, id, slot)?).ok();
            let frames = parameter(32).and_then(|v| v.as_int().ok()).unwrap_or(1);
            let dt = if parameter(34).and_then(|v| v.boolean().ok()) == Some(false) {
                parameter(35)
                    .and_then(|v| v.as_word().ok())
                    .map(f32::from_bits)
                    .unwrap_or(delta)
            } else {
                delta
            };
            let Some(mesh) = geometry(key.mode, &emitter.particles, camera, origin, frames, dt)
            else {
                view.warn(format!("Unsupported particle render mode {}", key.mode));
                continue;
            };
            retained.insert(id);
            if self.instances.get(&id).is_some_and(|i| i.key != key) {
                if let Some(old) = self.instances.remove(&id) {
                    commands.entity(old.entity).despawn();
                }
            }
            let pose = (
                Transform::from_translation(origin),
                if owner.is_some_and(|o| o.hidden) {
                    Visibility::Hidden
                } else {
                    Visibility::Visible
                },
            );
            if let Some(instance) = self.instances.get_mut(&id) {
                if meshes
                    .get(&instance.mesh)
                    .is_some_and(|current| *current != mesh)
                    && let Some(mut current) = meshes.get_mut(&instance.mesh)
                {
                    *current = mesh;
                }
                if instance.pose != pose {
                    commands.entity(instance.entity).insert(pose);
                    instance.pose = pose;
                }
            } else {
                let mut color_key = false;
                let texture = if matches!(key.mode, 1 | 2) {
                    None
                } else {
                    key.texture
                        .and_then(|id| scene.object(id).ok())
                        .and_then(|o| {
                            scene
                                .resources
                                .get(&o.resource)
                                .map(|r| (r.source.clone(), o.local))
                        })
                        .and_then(|(s, id)| {
                            color_key =
                                s.texture(id).is_some_and(|t| t.transparent_color.is_some());
                            view.image(&s, id, images, bevy::image::ImageAddressMode::ClampToEdge)
                        })
                };
                let mut material = material(key, texture);
                material.color_key(color_key);
                let mesh = meshes.add(mesh);
                let entity = commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        fixed::FixedMaterial3d(materials.add(material)),
                        pose,
                        bevy::camera::visibility::NoFrustumCulling,
                        GameParticle,
                    ))
                    .id();
                self.instances.insert(
                    id,
                    Instance {
                        entity,
                        mesh,
                        key,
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
    use bevy::mesh::VertexAttributeValues;
    fn particle() -> Particle {
        Particle {
            position: [10., 20., -30.],
            velocity: [1., 0., 0.],
            color: [1.; 4],
            color_delta: [0.; 4],
            size: 2.,
            size_delta: 0.,
            life_ms: 100.,
            angle: 0.,
            angular_speed: 0.,
            texture_frame: 5,
            texture_time: 0.,
            texture_interval: 0.,
        }
    }
    #[test]
    fn fast_sprites_use_a_triangle_and_the_selected_atlas_cell() {
        let mesh = geometry(
            7,
            &[particle()],
            &Transform::IDENTITY,
            Vec3::new(10., 20., 30.),
            9,
            4.,
        )
        .unwrap();
        assert_eq!(mesh.count_vertices(), 3);
        let VertexAttributeValues::Float32x3(p) = mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
        else {
            panic!()
        };
        assert_eq!(p, &[[0., 1., 0.], [1., -1., 0.], [-1., -1., 0.]]);
        let VertexAttributeValues::Float32x2(uv) = mesh.attribute(Mesh::ATTRIBUTE_UV_0).unwrap()
        else {
            panic!()
        };
        assert!((uv[0][0] - 5. / 6.).abs() < 0.00001 && (uv[0][1] - 1. / 3.).abs() < 0.00001);
    }
    #[test]
    fn oriented_particles_and_lines_use_velocity_history_not_billboard_squares() {
        let line = geometry(
            2,
            &[particle()],
            &Transform::IDENTITY,
            Vec3::new(10., 20., 30.),
            1,
            4.,
        )
        .unwrap();
        assert_eq!(line.primitive_topology(), PrimitiveTopology::LineList);
        let VertexAttributeValues::Float32x3(p) = line.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
        else {
            panic!()
        };
        assert_eq!(p, &[[-4., 0., 0.], [0., 0., 0.]]);
        let ribbon = geometry(
            5,
            &[particle()],
            &Transform::IDENTITY,
            Vec3::new(10., 20., 30.),
            1,
            4.,
        )
        .unwrap();
        let VertexAttributeValues::Float32x3(p) =
            ribbon.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            p,
            &[[2., 2., 0.], [2., -2., 0.], [-6., -2., 0.], [-6., 2., 0.]]
        );
    }
    #[test]
    fn native_blending_controls_depth_writes_and_both_factors() {
        let key = RenderKey {
            texture: None,
            mode: 7,
            blend: [2, 1],
        };
        let solid = material(key, None);
        assert!(solid.depth_write && solid.blend.is_none());
        let glow = material(
            RenderKey {
                blend: [5, 2],
                ..key
            },
            None,
        );
        assert!(!glow.depth_write && glow.blend == Some([5, 2]));
    }
}
