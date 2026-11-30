//! Physicalization reads the authored mesh references and manager surface key.
use super::*;
use crate::physics::{
    BodyParameters,
    world::{BodyDefinition, Material, collision::CollisionMesh},
};
use ballance_host::rigid_body::{CollisionShape, RigidBody};
use std::sync::Arc;
impl LevelHost {
    fn collision_shape(
        &self,
        collision_scale: [f64; 3],
        meshes: &[(bool, &ballance_host::assets::geometry::Mesh)],
        immutable_sources: bool,
    ) -> Result<Shape> {
        #[cfg(feature = "ballance-runtime")]
        if let Some(cache) = &self.surface_cache {
            let pkey = immutable_sources
                .then(|| crate::resources::native::surfaces::ptr_key(collision_scale, meshes));
            if let Some(ref pk) = pkey
                && let Some(shape) = cache.get_by_ptr(pk)
            {
                return Ok(shape);
            }
            let key = crate::resources::native::surfaces::fingerprint(collision_scale, meshes);
            if let Some(shape) = cache.get(&key) {
                if let Some(pk) = pkey {
                    cache.record_ptr(pk, &shape);
                }
                return Ok(shape);
            }
            let shape = build_mesh_shape(collision_scale, meshes)?;
            cache.record(key, &shape);
            if let Some(pk) = pkey {
                cache.record_ptr(pk, &shape);
            }
            return Ok(shape);
        }
        let _ = immutable_sources;
        build_mesh_shape(collision_scale, meshes)
    }

    pub(super) fn physicalize(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<BlockResult> {
        let id = r
            .target(c)?
            .ok_or_else(|| Error("null physicalize target".into()))?;
        let physicalize = c.input_active(0)?;
        if !self.prepare_body(id, physicalize)? {
            let signal = usize::from(!physicalize);
            c.consume_input(signal)?;
            c.activate_output(signal)?;
            return Ok(BlockResult::Done);
        }
        c.consume_input(0)?;
        let fixed = c.input_value(0)?.as_word()? != 0;
        let friction = c.input_value(1)?.float()?;
        let elasticity = c.input_value(2)?.float()?;
        let mass = c.input_value(3)?.float()?;
        let group = String::from_utf8(c.input_value(4)?.string()?.to_vec())
            .map_err(|_| Error("non-UTF8 physics collision group".into()))?;
        let frozen = c.input_value(5)?.as_word()? != 0;
        let mut collision_enabled = c.input_value(6)?.as_word()? != 0;
        let auto_center = c.input_value(7)?.as_word()? != 0;
        let damping = c.input_value(8)?.float()?;
        let angular = c.input_value(9)?.float()?;
        let surface = c.input_value(10)?.string()?.to_vec();
        let convex = c.local_value(0)?.as_int()?.max(0) as usize;
        // Saved prototypes both with and without a ball-count channel occur
        // in the same resource. Resolve the declared local-parameter schema;
        // resource revisions and node IDs do not choose the layout.
        let (balls, concave, shift) = match c.behavior.local_parameters.len() {
            3 => (
                0,
                c.local_value(1)?.as_int()?.max(0) as usize,
                c.local_value(2)?.vector()?,
            ),
            4 => (
                c.local_value(1)?.as_int()?.max(0) as usize,
                c.local_value(2)?.as_int()?.max(0) as usize,
                c.local_value(3)?.vector()?,
            ),
            _ => {
                return Err(Error(
                    "unsupported Physicalize local-parameter schema".into(),
                ));
            }
        };
        if c.behavior.input_parameters.len() != 11 + convex + 2 * balls + concave {
            return Err(Error(
                "Physicalize shape channels do not match their declared counts".into(),
            ));
        }
        let shape = if balls > 0 || surface.is_empty() {
            if surface.is_empty() {
                collision_enabled = false;
            }
            let radius = if balls > 0 {
                c.input_value(11 + convex + 2 * (balls - 1) + 1)?.float()?
            } else {
                1.0
            };
            CollisionShape::Sphere { radius }
        } else {
            let concave_start = 11 + convex + 2 * balls;
            CollisionShape::Mesh {
                surface,
                convex: (11..11 + convex).map(|i| i as u32).collect(),
                concave: (concave_start..concave_start + concave)
                    .map(|i| i as u32)
                    .collect(),
            }
        };
        let settings = RigidBody {
            fixed,
            friction,
            elasticity,
            mass,
            group,
            frozen,
            collision: collision_enabled,
            mass_center: (!auto_center).then_some(shift),
            linear_damping: damping,
            angular_damping: angular,
            shape,
        };
        self.install_body(id, &settings, &r.scene.borrow(), |slot| {
            c.input_value(slot as usize)?.object_id()
        })?;
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    }

    pub(super) fn prepare_body(&mut self, id: u32, enabled: bool) -> Result<bool> {
        let now = std::time::Instant::now();
        let exists = self.world.body(id).is_ok();
        let elapsed = now.elapsed().as_secs_f32() * 1000.;
        self.profiler.lookups = self.profiler.lookups.saturating_add(1);
        self.profiler.last_lookup_ms = elapsed;
        self.profiler.longest_lookup_ms = self.profiler.longest_lookup_ms.max(elapsed);
        if enabled {
            self.profiler.physicalizations = self.profiler.physicalizations.saturating_add(1);
            Ok(!exists)
        } else {
            self.profiler.dephysicalizations = self.profiler.dephysicalizations.saturating_add(1);
            self.remove_body(id)?;
            Ok(false)
        }
    }

    pub(super) fn install_body(
        &mut self,
        id: u32,
        settings: &RigidBody,
        scene: &SceneContext,
        mut mesh_id: impl FnMut(u32) -> Result<Option<u32>>,
    ) -> Result<()> {
        let matrix = scene.matrix(id)?;
        // Physics_RT's Physicalize calls CK3dEntity::GetScale(..., TRUE)
        // (retail 0x100023cb..0x100023d9), i.e. the local axes. Parent
        // transforms may cancel this scale in the world matrix; the collision
        // surface still uses the local scale when its vertices are built.
        let local = scene.local_matrix(id)?;
        let collision_scale = physical_scale(&local);
        let scale = scene_scale(&matrix);
        if scale
            .into_iter()
            .map(f64::from)
            .chain(collision_scale)
            .any(|s| !s.is_finite() || s <= 1e-15)
        {
            return Err(Error("singular physicalized transform".into()));
        }
        let shape = match &settings.shape {
            CollisionShape::Sphere { radius } => Shape::Sphere(f64::from(*radius)),
            CollisionShape::CurrentMesh | CollisionShape::CurrentConcaveMesh => {
                let mesh = scene
                    .object(id)?
                    .current_mesh
                    .ok_or_else(|| Error("physicalized object has no mesh".into()))?;
                let surface = &scene.object(mesh)?.name;
                if let Some(shape) = self.surfaces.get(surface) {
                    shape.clone()
                } else {
                    let convex = matches!(settings.shape, CollisionShape::CurrentMesh);
                    let immutable = !scene.generated_meshes.contains_key(&mesh);
                    let shape = self.collision_shape(
                        collision_scale,
                        &[(convex, scene.mesh(mesh)?.0)],
                        immutable,
                    )?;
                    std::sync::Arc::make_mut(&mut self.surfaces)
                        .insert(surface.clone(), shape.clone());
                    shape
                }
            }
            CollisionShape::Mesh {
                surface,
                convex,
                concave,
            } => {
                if let Some(existing) = self.surfaces.get(surface) {
                    existing.clone()
                } else {
                    let mut meshes = Vec::with_capacity(convex.len() + concave.len());
                    let mut immutable = true;
                    for (parts, is_convex) in [(convex, true), (concave, false)] {
                        for &part in parts {
                            if let Some(id) = mesh_id(part)? {
                                immutable &= !scene.generated_meshes.contains_key(&id);
                                meshes.push((is_convex, scene.mesh(id)?.0));
                            }
                        }
                    }
                    let shape = self.collision_shape(collision_scale, &meshes, immutable)?;
                    std::sync::Arc::make_mut(&mut self.surfaces)
                        .insert(surface.clone(), shape.clone());
                    shape
                }
            }
        };
        self.world
            .insert(BodyDefinition {
                id,
                body: BodyParameters {
                    position: std::array::from_fn(|i| f64::from(matrix[3][i])),
                    orientation: physics_orientation(&matrix),
                    mass: settings.mass,
                    linear_damping: settings.linear_damping,
                    angular_damping: [settings.angular_damping; 3],
                    ..Default::default()
                },
                shape,
                material: Material {
                    friction: settings.friction,
                    elasticity: settings.elasticity,
                },
                fixed: settings.fixed,
                frozen: settings.frozen,
                collision_enabled: settings.collision,
                group: settings.group.clone(),
            })
            .map_err(physics_error)?;
        if let Some(shift) = settings.mass_center {
            self.world
                .override_mass_center(id, shift.map(f64::from))
                .map_err(physics_error)?;
        }
        Ok(())
    }
}

pub(super) fn scene_scale(matrix: &ballance_host::scene::Matrix) -> [f32; 3] {
    std::array::from_fn(|i| length(std::array::from_fn(|j| f64::from(matrix[i][j]))) as f32)
}

#[cfg(test)]
mod tests {
    use super::physics_orientation;

    #[test]
    fn physicalize_preserves_the_original_f32_quaternion_boundary() {
        let matrix = [
            [-1., 0., -8.742278e-8, 0.],
            [0., 1., 0., 0.],
            [8.742278e-8, 0., -1., 0.],
            [0., 0., 0., 1.],
        ];
        // Raw VxQuaternion before IVP's normalization. Pre-normalizing a
        // binary64 quaternion changes its later w component in the game capture.
        assert_eq!(
            physics_orientation(&matrix),
            [0., 1., 0., f64::from(4.371139e-8_f32)]
        );
    }

    #[test]
    fn physicalize_does_not_strip_scale_or_normalize_the_quaternion() {
        let matrix = [
            [2., 0., 0., 0.],
            [0., 2., 0., 0.],
            [0., 0., 2., 0.],
            [0., 0., 0., 1.],
        ];
        assert_eq!(
            physics_orientation(&matrix),
            [0., 0., 0., 1.3228756189346313]
        );
    }
}

fn build_mesh_shape(
    collision_scale: [f64; 3],
    meshes: &[(bool, &ballance_host::assets::geometry::Mesh)],
) -> Result<Shape> {
    let mut parts = Vec::with_capacity(meshes.len());
    for &(is_convex, mesh) in meshes {
        let positions: Vec<V> = mesh
            .positions
            .iter()
            .map(|p| {
                std::array::from_fn(|i| {
                    if is_convex {
                        f64::from(p[i]) * collision_scale[i]
                    } else {
                        f64::from(p[i] * collision_scale[i] as f32)
                    }
                })
            })
            .collect();
        parts.push(if is_convex {
            Shape::Convex(Arc::new(
                CollisionMesh::compact_convex(&positions).map_err(physics_error)?,
            ))
        } else {
            Shape::TriangleMesh(Arc::new(
                CollisionMesh::new(&positions, &mesh.triangles).map_err(physics_error)?,
            ))
        });
    }
    Ok(if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        Shape::Compound(parts)
    })
}
