//! Live mesh queries in entity-local coordinates, with world-space hit results.
use super::*;
#[derive(Debug, Clone)]
pub struct RayHit {
    pub object: u32,
    pub face: usize,
    pub nearest_vertex: u16,
    pub point: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub distance: f32,
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
}
fn normalize(vector: [f32; 3]) -> [f32; 3] {
    let length = dot(vector, vector).sqrt();
    if length > 0.0 {
        vector.map(|x| x / length)
    } else {
        vector
    }
}

/// Conservative slab intersection test between a local-space ray `(start, dir)`
/// on `t in [0, t_upper]` and a mesh's local AABB (`[max_x, max_y, max_z, min_x, min_y, min_z]`).
/// Uses `f64` arithmetic with a conservative padding margin so grazing/boundary
/// hits and non-finite/degenerate inputs are never falsely rejected.
fn ray_intersects_local_aabb(
    start: [f32; 3],
    dir: [f32; 3],
    bounds: [f32; 6],
    t_upper: f64,
) -> bool {
    if !start
        .iter()
        .chain(&dir)
        .chain(&bounds)
        .all(|v| v.is_finite())
        || t_upper.is_nan()
    {
        return true;
    }
    let mut t_min = -1e-4_f64;
    let mut t_max = t_upper;
    for i in 0..3 {
        let min_v = f64::from(bounds[3 + i]);
        let max_v = f64::from(bounds[i]);
        let scale = min_v.abs().max(max_v.abs()).max(1.0);
        let pad = scale * 1e-4;
        let lo = min_v - pad;
        let hi = max_v + pad;
        let s = f64::from(start[i]);
        let d = f64::from(dir[i]);
        if d == 0.0 {
            if s < lo || s > hi {
                return false;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t0 = (lo - s) * inv_d;
            let mut t1 = (hi - s) * inv_d;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            if !t0.is_finite() || !t1.is_finite() {
                continue;
            }
            t_min = t_min.max(t0);
            t_max = t_max.min(t1);
            if t_min > t_max {
                return false;
            }
        }
    }
    true
}

/// Conservative upper bound on the local ray parameter `t` such that
/// `|point(matrix, start + dir * t) - origin|^2 < nearest` can still hold.
fn conservative_local_t_upper(
    matrix: Matrix,
    origin: [f32; 3],
    start: [f32; 3],
    dir: [f32; 3],
    nearest: f32,
) -> f64 {
    if !nearest.is_finite() || !origin.iter().all(|v| v.is_finite()) {
        return f64::INFINITY;
    }
    let w_dir = vector(matrix, dir);
    let w_dir_len = (f64::from(w_dir[0]).powi(2)
        + f64::from(w_dir[1]).powi(2)
        + f64::from(w_dir[2]).powi(2))
    .sqrt();
    if !w_dir_len.is_finite() || w_dir_len <= 1e-9 {
        return f64::INFINITY;
    }
    let w_start = point(matrix, start);
    let w_err = ((f64::from(w_start[0]) - f64::from(origin[0])).powi(2)
        + (f64::from(w_start[1]) - f64::from(origin[1])).powi(2)
        + (f64::from(w_start[2]) - f64::from(origin[2])).powi(2))
    .sqrt();
    if !w_err.is_finite() {
        return f64::INFINITY;
    }
    let max_dist = f64::from(nearest.max(0.0)).sqrt();
    (max_dist + w_err + 1e-2) / (w_dir_len * 0.99)
}
impl SceneContext {
    pub fn display_size(&self) -> Option<[f32; 2]> {
        let driver = self
            .system
            .drivers
            .get(self.system.current_driver as usize)?;
        let mode = driver.modes.get(self.system.current_mode as usize)?;
        Some([mode.width as f32, mode.height as f32])
    }

    pub fn screen_raycast(&self, position: [f32; 2]) -> Result<Option<RayHit>> {
        let Some([width, height]) = self.display_size() else {
            return Ok(None);
        };
        let [x, y] = position;
        if !(0.0..=width).contains(&x) || !(0.0..=height).contains(&y) {
            return Ok(None);
        }
        let Some(id) = self
            .environment
            .get("active_camera")
            .and_then(|v| v.object_id().ok().flatten())
        else {
            return Ok(None);
        };
        let Some(camera) = self.camera(id)? else {
            return Ok(None);
        };
        let mut pose = self.matrix(id)?;
        let object = self.object(id)?;
        if object.class == 35
            && let Some(resource) = self.resources.get(&object.resource)
            && let Some(local) = resource.source.camera_target(object.local)
            && let Some(target) = resource.mapping.get(local as usize)
            && let Ok(target) = self.matrix(*target)
        {
            let offset = std::array::from_fn(|i| target[3][i] - pose[3][i]);
            let right = cross([0., 1., 0.], offset);
            if dot(right, right) > 0.0 {
                pose = super::orientation_matrix(pose, [right, cross(offset, right), offset], None);
            }
        }
        let right = normalize(pose[0][..3].try_into().unwrap());
        let up = normalize(pose[1][..3].try_into().unwrap());
        let forward = normalize(pose[2][..3].try_into().unwrap());
        let x = 2.0 * x / width - 1.0;
        let y = (1.0 - 2.0 * y / height) * height / width;
        let mut origin: [f32; 3] = pose[3][..3].try_into().unwrap();
        let direction = if camera.projection == 0 {
            let zoom = camera.orthographic_zoom.max(f32::EPSILON);
            for i in 0..3 {
                origin[i] += (x * right[i] + y * up[i]) / zoom;
            }
            forward
        } else {
            let lens = (camera.horizontal_fov * 0.5).tan();
            normalize(std::array::from_fn(|i| {
                forward[i] + lens * (x * right[i] + y * up[i])
            }))
        };
        let objects = self
            .objects()
            .filter(|object| {
                !object.hidden
                    && object.current_mesh.is_some()
                    && self
                        .resources
                        .get(&object.resource)
                        .and_then(|resource| resource.source.entities.get(&object.local))
                        .is_none_or(|entity| entity.pickable)
            })
            .map(|object| object.id);
        self.raycast(objects, origin, direction, camera.far, Some(id), true)
    }

    pub fn raycast(
        &self,
        objects: impl IntoIterator<Item = u32>,
        origin: [f32; 3],
        direction: [f32; 3],
        depth: f32,
        skip: Option<u32>,
        skip_hidden: bool,
    ) -> Result<Option<RayHit>> {
        let mut best = None;
        let mut nearest = depth * depth;
        for id in objects {
            let Ok(object) = self.object(id) else {
                continue;
            };
            if skip == Some(id) || (skip_hidden && object.hidden) {
                continue;
            }
            let Some(mesh_id) = object.current_mesh else {
                continue;
            };
            let matrix = self.matrix(id)?;
            let inv = inverse(matrix)?;
            let start = point(inv, origin);
            let dir = vector(inv, direction);
            let (mesh, mapping) = self.mesh(mesh_id)?;
            if mesh.triangles.is_empty() {
                continue;
            }
            if mesh.triangles.len() >= 4 || !self.generated_meshes.contains_key(&mesh_id) {
                let bounds = self.mesh_bounding_box(Some(mesh_id), matrix, true)?;
                let t_upper = conservative_local_t_upper(matrix, origin, start, dir, nearest);
                if !ray_intersects_local_aabb(start, dir, bounds, t_upper) {
                    continue;
                }
            }
            // 0 = unknown, 1 = one-sided, 2 = two-sided. Avoids repeated
            // BTreeMap lookups on every back-facing triangle of a mesh.
            let mut two_sided_cache = [0u8; 32];
            for (face, indices) in mesh.triangles.iter().enumerate() {
                let [a, b, c] = indices.map(|i| mesh.positions[i as usize]);
                let edge1 = sub(b, a);
                let edge2 = sub(c, a);
                let p = cross(dir, edge2);
                let determinant = dot(edge1, p);
                if determinant == 0.0 {
                    continue;
                }
                if determinant < 0.0 {
                    let two_sided = if let Some(&mat_slot) = mesh.material_indices.get(face) {
                        let slot = mat_slot as usize;
                        if slot < two_sided_cache.len() && two_sided_cache[slot] != 0 {
                            two_sided_cache[slot] == 2
                        } else {
                            let material = mesh
                                .materials
                                .get(slot)
                                .and_then(|id| *id)
                                .and_then(|id| mapping.get(id as usize))
                                .and_then(|id| self.object(*id).ok());
                            let flag = if let Some(material) = material {
                                if let Some(value) = material.properties.get("two_sided") {
                                    value.boolean()?
                                } else {
                                    self.resources[&material.resource]
                                        .source
                                        .material(material.local)
                                        .is_some_and(|m| m.flags & 1 != 0)
                                }
                            } else {
                                false
                            };
                            if slot < two_sided_cache.len() {
                                two_sided_cache[slot] = if flag { 2 } else { 1 };
                            }
                            flag
                        }
                    } else {
                        false
                    };
                    if !two_sided {
                        continue;
                    }
                }
                let t = sub(start, a);
                let u = dot(t, p) / determinant;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let q = cross(t, edge1);
                let v = dot(dir, q) / determinant;
                if v < 0.0 || u + v > 1.0 {
                    continue;
                }
                let distance = dot(edge2, q) / determinant;
                if distance < 0.0 {
                    continue;
                }
                let local = std::array::from_fn(|i| start[i] + dir[i] * distance);
                let world = point(matrix, local);
                let delta = sub(world, origin);
                let distance2 = dot(delta, delta);
                if distance2 >= nearest {
                    continue;
                }
                nearest = distance2;
                let lengths = [a, b, c].map(|p| {
                    let d = sub(p, local);
                    dot(d, d)
                });
                let vertex = if lengths[0] < lengths[1] {
                    if lengths[0] < lengths[2] { 0 } else { 2 }
                } else if lengths[1] < lengths[2] {
                    1
                } else {
                    2
                };
                let normal = if mesh.normals.len() == mesh.positions.len() {
                    std::array::from_fn(|i| {
                        (1.0 - u - v) * mesh.normals[indices[0] as usize][i]
                            + u * mesh.normals[indices[1] as usize][i]
                            + v * mesh.normals[indices[2] as usize][i]
                    })
                } else {
                    cross(edge1, edge2)
                };
                let mut normal = vector(matrix, normal);
                let length = dot(normal, normal).sqrt();
                if length > 0.0 {
                    normal.iter_mut().for_each(|v| *v /= length);
                }
                best = Some(RayHit {
                    object: id,
                    face,
                    nearest_vertex: indices[vertex],
                    point: world,
                    normal,
                    uv: std::array::from_fn(|i| {
                        let [a, b, c] = indices
                            .map(|index| mesh.uvs.get(index as usize).map_or(0., |uv| uv[i]));
                        (1.0 - u - v) * a + u * b + v * c
                    }),
                    distance: distance2.sqrt(),
                });
            }
        }
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{
        geometry::{Entity, Mesh},
        scene::{ObjectSlot, SceneResource},
    };

    /// Brute-force triangle raycast without local-AABB pre-rejection for exact parity testing.
    fn raycast_bruteforce(
        scene: &SceneContext,
        objects: &[u32],
        origin: [f32; 3],
        direction: [f32; 3],
        depth: f32,
    ) -> Result<Option<RayHit>> {
        let mut best = None;
        let mut nearest = depth * depth;
        for &id in objects {
            let object = scene.object(id)?;
            if object.hidden {
                continue;
            }
            let Some(mesh_id) = object.current_mesh else {
                continue;
            };
            let matrix = scene.matrix(id)?;
            let inv = inverse(matrix)?;
            let start = point(inv, origin);
            let dir = vector(inv, direction);
            let (mesh, _) = scene.mesh(mesh_id)?;
            for (face, indices) in mesh.triangles.iter().enumerate() {
                let [a, b, c] = indices.map(|i| mesh.positions[i as usize]);
                let edge1 = sub(b, a);
                let edge2 = sub(c, a);
                let p = cross(dir, edge2);
                let determinant = dot(edge1, p);
                if determinant <= 0.0 {
                    continue;
                }
                let t = sub(start, a);
                let u = dot(t, p) / determinant;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let q = cross(t, edge1);
                let v = dot(dir, q) / determinant;
                if v < 0.0 || u + v > 1.0 {
                    continue;
                }
                let distance = dot(edge2, q) / determinant;
                if distance < 0.0 {
                    continue;
                }
                let local = std::array::from_fn(|i| start[i] + dir[i] * distance);
                let world = point(matrix, local);
                let delta = sub(world, origin);
                let distance2 = dot(delta, delta);
                if distance2 >= nearest {
                    continue;
                }
                nearest = distance2;
                let lengths = [a, b, c].map(|p| {
                    let d = sub(p, local);
                    dot(d, d)
                });
                let vertex = if lengths[0] < lengths[1] {
                    if lengths[0] < lengths[2] { 0 } else { 2 }
                } else if lengths[1] < lengths[2] {
                    1
                } else {
                    2
                };
                let mut normal = vector(matrix, cross(edge1, edge2));
                let length = dot(normal, normal).sqrt();
                if length > 0.0 {
                    normal.iter_mut().for_each(|v| *v /= length);
                }
                best = Some(RayHit {
                    object: id,
                    face,
                    nearest_vertex: indices[vertex],
                    point: world,
                    normal,
                    uv: [0., 0.],
                    distance: distance2.sqrt(),
                });
            }
        }
        Ok(best)
    }

    fn build_raycast_scene() -> (SceneContext, Vec<u32>) {
        // Two saved meshes: a unit box (12 triangles) and a flat coplanar quad (2 triangles)
        // plus an empty mesh to exercise empty-triangle handling.
        let mut source = SceneResource::default();
        source.objects = vec![
            ObjectSlot {
                class: 33,
                name: b"box".to_vec(),
            },
            ObjectSlot {
                class: 32,
                name: b"box_mesh".to_vec(),
            },
            ObjectSlot {
                class: 33,
                name: b"quad".to_vec(),
            },
            ObjectSlot {
                class: 32,
                name: b"quad_mesh".to_vec(),
            },
            ObjectSlot {
                class: 33,
                name: b"empty".to_vec(),
            },
            ObjectSlot {
                class: 32,
                name: b"empty_mesh".to_vec(),
            },
        ];
        Arc::get_mut(&mut source.bindings)
            .unwrap()
            .reserved
            .extend(0..6);
        // Box with non-uniform scale + rotation + translation.
        let rot = rotation_matrix([0., 1., 0.], 0.4);
        let mut box_mat = rot;
        for j in 0..3 {
            box_mat[0][j] *= 2.0;
            box_mat[1][j] *= 0.5;
            box_mat[2][j] *= 1.5;
        }
        box_mat[3] = [3.0, -1.0, 2.0, 1.0];
        let mut quad_mat = identity();
        quad_mat[3] = [-4.0, 0.0, 0.0, 1.0];
        source.entities.insert(
            0,
            Entity {
                pickable: true,
                world_matrix: box_mat,
                parent: None,
                current_mesh: Some(1),
                meshes: vec![Some(1)],
            },
        );
        source.entities.insert(
            2,
            Entity {
                pickable: true,
                world_matrix: quad_mat,
                parent: None,
                current_mesh: Some(3),
                meshes: vec![Some(3)],
            },
        );
        source.entities.insert(
            4,
            Entity {
                pickable: true,
                world_matrix: identity(),
                parent: None,
                current_mesh: Some(5),
                meshes: vec![Some(5)],
            },
        );
        source.meshes.insert(
            1,
            Mesh {
                flags: 0,
                positions: vec![
                    [-1., -1., -1.],
                    [1., -1., -1.],
                    [1., 1., -1.],
                    [-1., 1., -1.],
                    [-1., -1., 1.],
                    [1., -1., 1.],
                    [1., 1., 1.],
                    [-1., 1., 1.],
                ],
                normals: vec![],
                uvs: vec![],
                colors: vec![],
                triangles: vec![
                    [0, 1, 2],
                    [0, 2, 3],
                    [4, 6, 5],
                    [4, 7, 6],
                    [0, 4, 5],
                    [0, 5, 1],
                    [3, 2, 6],
                    [3, 6, 7],
                    [0, 3, 7],
                    [0, 7, 4],
                    [1, 5, 6],
                    [1, 6, 2],
                ],
                material_indices: vec![],
                materials: vec![],
            },
        );
        // Flat coplanar quad in XZ plane (`min_y == max_y == 0.0`).
        source.meshes.insert(
            3,
            Mesh {
                flags: 0,
                positions: vec![
                    [-1., 0., -1.],
                    [1., 0., -1.],
                    [1., 0., 1.],
                    [-1., 0., 1.],
                ],
                normals: vec![],
                uvs: vec![],
                colors: vec![],
                triangles: vec![[0, 2, 1], [0, 3, 2]],
                material_indices: vec![],
                materials: vec![],
            },
        );
        source.meshes.insert(
            5,
            Mesh {
                flags: 0,
                positions: vec![],
                normals: vec![],
                uvs: vec![],
                colors: vec![],
                triangles: vec![],
                material_indices: vec![],
                materials: vec![],
            },
        );

        let mut scene = SceneContext::default();
        scene.load("raytest", Arc::new(source), None).unwrap();
        let ids = vec![
            scene.resolve("raytest", 0).unwrap(),
            scene.resolve("raytest", 2).unwrap(),
            scene.resolve("raytest", 4).unwrap(),
        ];
        (scene, ids)
    }

    #[test]
    fn local_aabb_pre_rejection_matches_bruteforce_across_interior_grazing_and_miss_cases() {
        let (scene, ids) = build_raycast_scene();
        let cases: &[([f32; 3], [f32; 3], f32)] = &[
            // Interior hit on scaled/rotated box.
            ([3.0, 5.0, 2.0], [0.0, -1.0, 0.0], 20.0),
            // Non-unit ray direction hitting box.
            ([3.0, 5.0, 2.0], [0.0, -10.0, 0.0], 20.0),
            ([3.0, 5.0, 2.0], [0.0, -0.05, 0.0], 20.0),
            // Exact vertical hit on flat quad (zero-component X/Z dir, flat Y AABB).
            ([-4.0, 3.0, 0.0], [0.0, -1.0, 0.0], 10.0),
            // Grazing edges & corners of flat quad.
            ([-5.0, 3.0, -1.0], [0.0, -1.0, 0.0], 10.0),
            ([-3.0, 3.0, 1.0], [0.0, -1.0, 0.0], 10.0),
            ([-4.0, 0.0, 0.0], [0.0, -1.0, 0.0], 10.0),
            // Depth boundary just past and just short of flat quad at y = 0 from y = 3.
            ([-4.0, 3.0, 0.0], [0.0, -1.0, 0.0], 3.0001),
            ([-4.0, 3.0, 0.0], [0.0, -1.0, 0.0], 2.9999),
            // Misses: wrong direction, beside AABB, zero direction, non-finite depth.
            ([-4.0, 3.0, 0.0], [0.0, 1.0, 0.0], 10.0),
            ([100.0, 5.0, 100.0], [0.0, -1.0, 0.0], 50.0),
            ([-4.0, 3.0, 0.0], [0.0, 0.0, 0.0], 10.0),
            ([-4.0, 3.0, 0.0], [0.0, -1.0, 0.0], f32::INFINITY),
            ([-4.0, 3.0, 0.0], [0.0, -1.0, 0.0], f32::NAN),
            ([f32::NAN, 3.0, 0.0], [0.0, -1.0, 0.0], 10.0),
        ];
        for &(origin, direction, depth) in cases {
            let fast = scene
                .raycast(ids.iter().copied(), origin, direction, depth, None, true)
                .unwrap();
            let reference = raycast_bruteforce(&scene, &ids, origin, direction, depth).unwrap();
            match (fast, reference) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    assert_eq!(a.object, b.object, "case {origin:?} {direction:?} {depth}");
                    assert_eq!(a.face, b.face, "case {origin:?} {direction:?} {depth}");
                    assert_eq!(
                        a.nearest_vertex, b.nearest_vertex,
                        "case {origin:?} {direction:?} {depth}"
                    );
                    assert_eq!(
                        a.point.map(f32::to_bits),
                        b.point.map(f32::to_bits),
                        "case {origin:?} {direction:?} {depth}"
                    );
                    assert_eq!(
                        a.normal.map(f32::to_bits),
                        b.normal.map(f32::to_bits),
                        "case {origin:?} {direction:?} {depth}"
                    );
                    assert_eq!(
                        a.distance.to_bits(),
                        b.distance.to_bits(),
                        "case {origin:?} {direction:?} {depth}"
                    );
                }
                (fast, reference) => panic!(
                    "AABB pre-rejection mismatch for origin={origin:?} dir={direction:?} depth={depth}: fast={fast:?} ref={reference:?}"
                ),
            }
        }
        // Verify distant miss actually rejects at the AABB stage.
        assert!(!ray_intersects_local_aabb(
            [100.0, 5.0, 100.0],
            [0.0, -1.0, 0.0],
            [1.0, 1.0, 1.0, -1.0, -1.0, -1.0],
            50.0,
        ));
    }
}
