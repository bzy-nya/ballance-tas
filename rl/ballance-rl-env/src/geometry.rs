//! Objective, zero-human-prior 3D static collision geometry spatial index
//! and objective level landmarks extracted directly from the physics world & scene.
//!
//! 100% read-only: never mutates `PhysicsWorld` or alters simulation determinism.
use crate::reference::Sim;
use ballance_physics::world::Shape;
use std::collections::HashMap;

/// Compact world-space triangle with precomputed plane equation for microsecond queries.
#[derive(Clone, Copy)]
struct WorldTri {
    v0: [f32; 3],
    e1: [f32; 3], // v1 - v0
    e2: [f32; 3], // v2 - v0
    normal: [f32; 3],
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    min_z: f32,
    max_z: f32,
}

#[inline]
fn xform_point(m: &[[f32; 4]; 4], p: [f64; 3]) -> [f32; 3] {
    let x = p[0] as f32;
    let y = p[1] as f32;
    let z = p[2] as f32;
    [
        x * m[0][0] + y * m[1][0] + z * m[2][0] + m[3][0],
        x * m[0][1] + y * m[1][1] + z * m[2][1] + m[3][1],
        x * m[0][2] + y * m[1][2] + z * m[2][2] + m[3][2],
    ]
}

fn collect_shape_tris(shape: &Shape, m: &[[f32; 4]; 4], out: &mut Vec<WorldTri>) {
    match shape {
        Shape::TriangleMesh(mesh) | Shape::Convex(mesh) => {
            for tri in mesh.triangles() {
                let v0 = xform_point(m, tri.vertices[0]);
                let v1 = xform_point(m, tri.vertices[1]);
                let v2 = xform_point(m, tri.vertices[2]);
                let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
                let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
                let nx = e1[1] * e2[2] - e1[2] * e2[1];
                let ny = e1[2] * e2[0] - e1[0] * e2[2];
                let nz = e1[0] * e2[1] - e1[1] * e2[0];
                let nlen = (nx * nx + ny * ny + nz * nz).sqrt();
                if nlen < 1e-7 {
                    continue;
                }
                let inv = 1.0 / nlen;
                out.push(WorldTri {
                    v0,
                    e1,
                    e2,
                    normal: [nx * inv, ny * inv, nz * inv],
                    min_x: v0[0].min(v1[0]).min(v2[0]),
                    max_x: v0[0].max(v1[0]).max(v2[0]),
                    min_y: v0[1].min(v1[1]).min(v2[1]),
                    max_y: v0[1].max(v1[1]).max(v2[1]),
                    min_z: v0[2].min(v1[2]).min(v2[2]),
                    max_z: v0[2].max(v1[2]).max(v2[2]),
                });
            }
        }
        Shape::Compound(parts) => {
            for part in parts {
                collect_shape_tris(part, m, out);
            }
        }
        Shape::Sphere(_) => {}
    }
}

/// 2D XZ spatial hash grid over all static fixed collision triangles in the level.
/// Shared via `Arc<StaticLevelMap>` across all parallel workers (< 5 MB RAM).
pub struct StaticLevelMap {
    cell_size: f32,
    inv_cell: f32,
    tris: Vec<WorldTri>,
    /// Flat CSR storage for zero-allocation cache-friendly cell iteration.
    grid: HashMap<(i32, i32), (u32, u32)>,
    cell_indices: Vec<u32>,
    pub total_tris: usize,
    pub total_cells: usize,
    pub min_floor_y: f32,
}

impl StaticLevelMap {
    pub fn build_from_sim(sim: &Sim, cell_size: f32) -> Self {
        let mut tris = Vec::with_capacity(16_384);
        for body in sim.physics_world().bodies() {
            if !body.fixed || !body.collision_enabled {
                continue;
            }
            let m = body.matrix();
            collect_shape_tris(&body.shape, &m, &mut tris);
        }
        let inv_cell = 1.0 / cell_size;
        let mut buckets: HashMap<(i32, i32), Vec<u32>> = HashMap::with_capacity(4096);
        let mut min_floor_y = f32::INFINITY;
        for (idx, t) in tris.iter().enumerate() {
            let x0 = (t.min_x * inv_cell).floor() as i32;
            let x1 = (t.max_x * inv_cell).floor() as i32;
            let z0 = (t.min_z * inv_cell).floor() as i32;
            let z1 = (t.max_z * inv_cell).floor() as i32;
            // Guard against huge skybox/degenerate meshes
            if (x1 - x0) > 64 || (z1 - z0) > 64 {
                continue;
            }
            if t.normal[1].abs() >= 0.25 && t.min_y > -500.0 && t.min_y < min_floor_y {
                min_floor_y = t.min_y;
            }
            for cx in x0..=x1 {
                for cz in z0..=z1 {
                    buckets.entry((cx, cz)).or_default().push(idx as u32);
                }
            }
        }
        if !min_floor_y.is_finite() {
            min_floor_y = -20.0;
        }
        let total_cells = buckets.len();
        let mut cell_indices = Vec::with_capacity(tris.len() * 2);
        let mut grid = HashMap::with_capacity(total_cells);
        for (key, list) in buckets {
            let start = cell_indices.len() as u32;
            cell_indices.extend_from_slice(&list);
            let len = list.len() as u32;
            grid.insert(key, (start, len));
        }
        let total_tris = tris.len();
        Self {
            cell_size,
            inv_cell,
            tris,
            grid,
            cell_indices,
            total_tris,
            total_cells,
            min_floor_y,
        }
    }

    /// Vertical probe at `(x, z)` starting at `ref_y + 2.5` looking downward to `ref_y - 12.0`.
    /// Returns `(normalized_dy, has_floor)` where `normalized_dy = ((floor_y - ref_y) / 6.0).clamp(-2.0, 2.0)`.
    /// If no floor triangle exists under `(x, z)` within the vertical band, returns `(-2.0, 0.0)`.
    #[inline]
    pub fn probe_floor(&self, x: f32, z: f32, ref_y: f32) -> (f32, f32) {
        let cx = (x * self.inv_cell).floor() as i32;
        let cz = (z * self.inv_cell).floor() as i32;
        let Some(&(start, len)) = self.grid.get(&(cx, cz)) else {
            return (-2.0, 0.0);
        };
        let y_top = ref_y + 2.5;
        let y_bot = ref_y - 12.0;
        let mut best_y = f32::NEG_INFINITY;
        let slice = &self.cell_indices[start as usize..(start + len) as usize];
        for &ti in slice {
            let t = &self.tris[ti as usize];
            if x < t.min_x || x > t.max_x || z < t.min_z || z > t.max_z {
                continue;
            }
            if t.max_y < y_bot || t.min_y > y_top || t.max_y <= best_y {
                continue;
            }
            // Must be a walkable/sloped surface, not a vertical wall (|ny| >= 0.25)
            if t.normal[1].abs() < 0.25 {
                continue;
            }
            // 2D barycentric test in XZ plane
            let dx = x - t.v0[0];
            let dz = z - t.v0[2];
            let det = t.e1[0] * t.e2[2] - t.e1[2] * t.e2[0];
            if det.abs() < 1e-8 {
                continue;
            }
            let inv_det = 1.0 / det;
            let u = (dx * t.e2[2] - dz * t.e2[0]) * inv_det;
            if !(-1e-4..=1.0001).contains(&u) {
                continue;
            }
            let v = (t.e1[0] * dz - t.e1[2] * dx) * inv_det;
            if v < -1e-4 || u + v > 1.0001 {
                continue;
            }
            let y = t.v0[1] + u * t.e1[1] + v * t.e2[1];
            if y <= y_top && y >= y_bot && y > best_y {
                best_y = y;
            }
        }
        if best_y.is_finite() {
            (((best_y - ref_y) / 6.0).clamp(-2.0, 2.0), 1.0)
        } else {
            (-2.0, 0.0)
        }
    }

    /// Purely physical void check over a 3x3 cell neighborhood (12x12 units): returns `true` if
    /// ANY static walkable triangle exists below `ref_y + 1.0` inside that 12x12 XZ footprint.
    /// Zero false positives on narrow rails or airship drops!
    #[inline]
    pub fn has_any_floor_in_3x3(&self, x: f32, z: f32, ref_y: f32) -> bool {
        let cx0 = (x * self.inv_cell).floor() as i32;
        let cz0 = (z * self.inv_cell).floor() as i32;
        let y_top = ref_y + 1.0;
        for dx in -1..=1 {
            for dz in -1..=1 {
                let Some(&(start, len)) = self.grid.get(&(cx0 + dx, cz0 + dz)) else {
                    continue;
                };
                let slice = &self.cell_indices[start as usize..(start + len) as usize];
                for &ti in slice {
                    let t = &self.tris[ti as usize];
                    if t.min_y <= y_top && t.normal[1].abs() >= 0.25 {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Horizontal raycast from `(ox, oy, oz)` along unit XZ direction `(dx, dz)` up to `max_dist`.
    /// Uses 2D DDA grid stepping over our spatial hash grid + Moller-Trumbore intersection.
    /// Returns normalized hit distance `dist / max_dist` in `[0.0, 1.0]` (`1.0` = clear).
    #[inline]
    pub fn raycast_wall_xz(
        &self,
        ox: f32,
        oy: f32,
        oz: f32,
        dx: f32,
        dz: f32,
        max_dist: f32,
    ) -> f32 {
        let mut cx = (ox * self.inv_cell).floor() as i32;
        let mut cz = (oz * self.inv_cell).floor() as i32;

        let step_x = if dx > 1e-6 {
            1
        } else if dx < -1e-6 {
            -1
        } else {
            0
        };
        let step_z = if dz > 1e-6 {
            1
        } else if dz < -1e-6 {
            -1
        } else {
            0
        };

        let t_delta_x = if step_x != 0 {
            (self.cell_size / dx).abs()
        } else {
            f32::INFINITY
        };
        let t_delta_z = if step_z != 0 {
            (self.cell_size / dz).abs()
        } else {
            f32::INFINITY
        };

        let mut t_max_x = if step_x > 0 {
            (((cx + 1) as f32) * self.cell_size - ox) / dx
        } else if step_x < 0 {
            ((cx as f32) * self.cell_size - ox) / dx
        } else {
            f32::INFINITY
        };
        let mut t_max_z = if step_z > 0 {
            (((cz + 1) as f32) * self.cell_size - oz) / dz
        } else if step_z < 0 {
            ((cz as f32) * self.cell_size - oz) / dz
        } else {
            f32::INFINITY
        };

        let mut best_t = max_dist;
        // Max 6 cells (~24 units) for max_dist=10.0
        for _ in 0..8 {
            if let Some(&(start, len)) = self.grid.get(&(cx, cz)) {
                let slice = &self.cell_indices[start as usize..(start + len) as usize];
                for &ti in slice {
                    let t = &self.tris[ti as usize];
                    if oy < t.min_y - 0.05 || oy > t.max_y + 0.05 {
                        continue;
                    }
                    // Moller-Trumbore with ray dir = (dx, 0, dz)
                    // pvec = dir x e2 = (-dz * e2.y, dz * e2.x - dx * e2.z, dx * e2.y)
                    let px = -dz * t.e2[1];
                    let py = dz * t.e2[0] - dx * t.e2[2];
                    let pz = dx * t.e2[1];
                    let det = t.e1[0] * px + t.e1[1] * py + t.e1[2] * pz;
                    if det.abs() < 1e-7 {
                        continue;
                    }
                    let inv_det = 1.0 / det;
                    let tx = ox - t.v0[0];
                    let ty = oy - t.v0[1];
                    let tz = oz - t.v0[2];
                    let u = (tx * px + ty * py + tz * pz) * inv_det;
                    if !(0.0..=1.0).contains(&u) {
                        continue;
                    }
                    // qvec = tvec x e1
                    let qx = ty * t.e1[2] - tz * t.e1[1];
                    let qy = tz * t.e1[0] - tx * t.e1[2];
                    let qz = tx * t.e1[1] - ty * t.e1[0];
                    let v = (dx * qx + dz * qz) * inv_det;
                    if v < 0.0 || u + v > 1.0 {
                        continue;
                    }
                    let hit_t = (t.e2[0] * qx + t.e2[1] * qy + t.e2[2] * qz) * inv_det;
                    if hit_t > 0.05 && hit_t < best_t {
                        best_t = hit_t;
                    }
                }
            }
            let next_cell_t = t_max_x.min(t_max_z);
            if best_t <= next_cell_t || next_cell_t > max_dist {
                break;
            }
            if t_max_x < t_max_z {
                cx += step_x;
                t_max_x += t_delta_x;
            } else {
                cz += step_z;
                t_max_z += t_delta_z;
            }
        }
        (best_t / max_dist).clamp(0.0, 1.0)
    }
}

/// Objective landmark metadata extracted directly from the level scene (zero human TAS prior).
#[derive(Clone, Debug)]
pub struct ObjectivePickup {
    pub pos: [f32; 3],
    pub is_life: bool,
}

#[derive(Clone, Debug)]
pub struct LevelLandmarks {
    pub pickups: Vec<ObjectivePickup>,
    pub checkpoints: Vec<[f32; 3]>,
    pub finish_pos: [f32; 3],
}

impl LevelLandmarks {
    /// Extract checkpoints, finish platform, and pickups directly from the level's scene objects
    /// (with fallback to physical trigger coords if script-named).
    pub fn extract_from_sim(
        sim: &Sim,
        fallback_pickups: &[([f32; 3], bool)],
        fallback_checkpoints: &[[f32; 3]],
        fallback_finish: Option<[f32; 3]>,
    ) -> Self {
        let scene = sim.runtime_state().scene().borrow();
        let mut checkpoints: Vec<(String, [f32; 3])> = Vec::new();
        let mut finish_pos: Option<[f32; 3]> = None;
        let mut scene_pickups: Vec<(String, [f32; 3], bool)> = Vec::new();

        for obj in scene.objects() {
            let name = String::from_utf8_lossy(&obj.name);
            let Ok(m) = scene.matrix(obj.id) else {
                continue;
            };
            let pos = [m[3][0], m[3][1], m[3][2]];
            if !pos[0].is_finite() || !pos[1].is_finite() || !pos[2].is_finite() {
                continue;
            }
            if name.starts_with("PC_TwoFlames") || name.starts_with("PC_Check") {
                checkpoints.push((name.into_owned(), pos));
            } else if name.contains("PE_Levelende")
                || name.contains("PE_Balloon")
                || name.contains("Levelende")
            {
                if finish_pos.is_none() || name.contains("Ziel") || name == "PE_Levelende" {
                    finish_pos = Some(pos);
                }
            } else if name.starts_with("P_Extra_Life") && !name.contains("Anim") {
                scene_pickups.push((name.into_owned(), pos, true));
            } else if name.starts_with("P_Extra_Point") && !name.contains("Anim") {
                scene_pickups.push((name.into_owned(), pos, false));
            }
        }
        checkpoints.sort_by(|a, b| a.0.cmp(&b.0));
        scene_pickups.sort_by(|a, b| a.0.cmp(&b.0));

        // Deduplicate checkpoints within 4.0 units
        let mut dedup_cps: Vec<[f32; 3]> = Vec::new();
        for (_, pos) in checkpoints {
            let dup = dedup_cps.iter().any(|p| {
                (p[0] - pos[0]).powi(2) + (p[1] - pos[1]).powi(2) + (p[2] - pos[2]).powi(2) < 16.0
            });
            if !dup {
                dedup_cps.push(pos);
            }
        }
        let cp_positions = if !fallback_checkpoints.is_empty() {
            fallback_checkpoints.to_vec()
        } else {
            dedup_cps
        };

        // Deduplicate near-identical pickup child sub-objects within 2.0 units
        let mut dedup_pickups: Vec<ObjectivePickup> = Vec::new();
        for (_, pos, is_life) in scene_pickups {
            let dup = dedup_pickups.iter().any(|p| {
                let d2 = (p.pos[0] - pos[0]).powi(2)
                    + (p.pos[1] - pos[1]).powi(2)
                    + (p.pos[2] - pos[2]).powi(2);
                d2 < 4.0
            });
            if !dup {
                dedup_pickups.push(ObjectivePickup { pos, is_life });
            }
        }
        // If scene sub-object naming yielded different count than actual collectible count,
        // prefer the exact physical pickup coordinates discovered during level bootstrap.
        let pickups = if !fallback_pickups.is_empty() && dedup_pickups.len() != fallback_pickups.len() {
            fallback_pickups
                .iter()
                .map(|&(pos, is_life)| ObjectivePickup { pos, is_life })
                .collect()
        } else {
            dedup_pickups
        };

        let finish_pos = fallback_finish
            .or(finish_pos)
            .or_else(|| cp_positions.last().copied())
            .unwrap_or([0.0, 0.0, 0.0]);

        Self {
            pickups,
            checkpoints: cp_positions,
            finish_pos,
        }
    }
}
