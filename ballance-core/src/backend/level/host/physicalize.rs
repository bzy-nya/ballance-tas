//! Physicalization reads the authored mesh references and manager surface key.
use super::*;
use crate::backend::{
    BodyParameters,
    world::{BodyDefinition, Material, collision::CollisionMesh},
};
use std::sync::Arc;
impl LevelHost {
    pub(super) fn physicalize(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<BlockResult> {
        let id = r
            .target(c)?
            .ok_or_else(|| Error("null physicalize target".into()))?;
        let physicalize = c.input_active(0)?;
        let now = std::time::Instant::now();
        let has_body = self.world.body(id).is_ok();
        let elapsed_ms = now.elapsed().as_secs_f32() * 1000.;
        self.profiler.lookups = self.profiler.lookups.saturating_add(1);
        self.profiler.last_lookup_ms = elapsed_ms;
        self.profiler.longest_lookup_ms = self.profiler.longest_lookup_ms.max(elapsed_ms);
        if !physicalize {
            self.profiler.dephysicalizations = self.profiler.dephysicalizations.saturating_add(1);
            self.remove_body(id)?;
            c.consume_input(1)?;
            c.activate_output(1)?;
            return Ok(BlockResult::Done);
        }
        self.profiler.physicalizations = self.profiler.physicalizations.saturating_add(1);
        c.consume_input(0)?;
        if has_body {
            c.activate_output(0)?;
            return Ok(BlockResult::Done);
        }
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
        let scene = r.scene.borrow();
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
        let shape = if balls > 0 || surface.is_empty() {
            if surface.is_empty() {
                collision_enabled = false;
            }
            // Original physics_RT takes the final declared radius; the saved
            // position channels are not used by its IVP ball constructor.
            let radius = if balls > 0 {
                c.input_value(11 + convex + 2 * (balls - 1) + 1)?.float()?
            } else {
                1.0
            };
            Shape::Sphere(f64::from(radius))
        } else if let Some(shape) = self.surfaces.get(&surface) {
            shape.clone()
        } else {
            let mut meshes = Vec::new();
            for (count, offset, is_convex) in [
                (convex, 11, true),
                (concave, 11 + convex + 2 * balls, false),
            ] {
                for i in 0..count {
                    let Some(mesh) = c.input_value(offset + i)?.object_id()? else {
                        continue;
                    };
                    let (mesh, _) = scene.mesh(mesh)?;
                    meshes.push((is_convex, mesh));
                }
            }
            let digest = self
                .surface_cache
                .as_ref()
                .map(|_| super::super::surfaces::fingerprint(collision_scale, &meshes));
            let prepared = self
                .surface_cache
                .as_ref()
                .zip(digest)
                .and_then(|(cache, digest)| cache.get(&digest));
            let shape = if let Some(prepared) = prepared {
                prepared
            } else {
                let mut parts = Vec::with_capacity(meshes.len());
                for (is_convex, mesh) in meshes {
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
                        Shape::Convex(Arc::new(CollisionMesh::compact_convex(&positions)?))
                    } else {
                        Shape::TriangleMesh(Arc::new(CollisionMesh::new(
                            &positions,
                            &mesh.triangles,
                        )?))
                    });
                }
                let shape = if parts.len() == 1 {
                    parts.pop().unwrap()
                } else {
                    Shape::Compound(parts)
                };
                if let Some((cache, digest)) = self.surface_cache.as_ref().zip(digest) {
                    cache.record(digest, &shape);
                }
                shape
            };
            self.surfaces.insert(surface, shape.clone());
            shape
        };
        self.world.insert(BodyDefinition {
            id,
            body: BodyParameters {
                position: std::array::from_fn(|i| f64::from(matrix[3][i])),
                orientation: physics_orientation(&matrix),
                mass,
                linear_damping: damping,
                angular_damping: [angular; 3],
                ..Default::default()
            },
            shape,
            material: Material {
                friction,
                elasticity,
            },
            fixed,
            frozen,
            collision_enabled,
            group,
        })?;
        if !auto_center {
            self.world.override_mass_center(id, shift.map(f64::from))?;
        }
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    }
}

pub(super) fn scene_scale(matrix: &virtools_runtime::context::Matrix) -> [f32; 3] {
    std::array::from_fn(|i| length(std::array::from_fn(|j| f64::from(matrix[i][j]))) as f32)
}

fn physical_scale(matrix: &virtools_runtime::context::Matrix) -> [f64; 3] {
    use crate::backend::numerics::{load, square_root, store_single};
    std::array::from_fn(|axis| {
        let [x, y, z] = std::array::from_fn::<_, 3, _>(|i| load(f64::from(matrix[axis][i])));
        let square = ((x * x) + (y * y)) + (z * z);
        // CK2_3D 0x1000bf17..0x1000bf1f passes a float squared length to
        // the square-root helper. GetScale is at 0x10007b06 in that image.
        f64::from(store_single(square_root(load(f64::from(store_single(
            square,
        ))))))
    })
}

// Physics_RT transposes the saved f32 matrix and calls VxQuaternion::FromMatrix
// with its default "already normalized" flag. It neither divides the basis by
// a freshly computed scale nor normalizes the resulting f32 quaternion itself.
// Retain x87 intermediates until each component's original f32 memory write.
fn physics_orientation(matrix: &virtools_runtime::context::Matrix) -> [f64; 4] {
    use crate::backend::numerics::{load, square_root, store_single};
    let m: [[_; 3]; 3] =
        std::array::from_fn(|i| std::array::from_fn(|j| load(f64::from(matrix[j][i]))));
    let trace = (m[1][1] + m[2][2]) + m[0][0];
    let mut q = [0.; 4];
    if trace >= load(0.) {
        let root = square_root(trace + load(1.));
        q[3] = store_single(root * load(0.5));
        let factor = load(0.5) / root;
        q[0] = store_single((m[2][1] - m[1][2]) * factor);
        q[1] = store_single((m[0][2] - m[2][0]) * factor);
        q[2] = store_single((m[1][0] - m[0][1]) * factor);
    } else {
        let mut i = 0;
        if m[1][1] > m[0][0] {
            i = 1;
        }
        if m[2][2] > m[i][i] {
            i = 2;
        }
        let j = (i + 1) % 3;
        let k = (j + 1) % 3;
        let root = square_root((m[i][i] - (m[k][k] + m[j][j])) + load(1.));
        q[i] = store_single(root * load(0.5));
        let factor = load(0.5) / root;
        q[j] = store_single((m[j][i] + m[i][j]) * factor);
        q[k] = store_single((m[k][i] + m[i][k]) * factor);
        q[3] = store_single((m[k][j] - m[j][k]) * factor);
    }
    q.map(f64::from)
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
