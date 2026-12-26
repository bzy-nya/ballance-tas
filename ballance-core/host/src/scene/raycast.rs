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
