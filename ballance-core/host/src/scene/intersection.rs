//! Separating-axis tests for authored oriented boxes, including hierarchy bounds.
use super::*;

struct OrientedBox {
    center: [f32; 3],
    axes: [[f32; 3]; 3],
    half_extents: [f32; 3],
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f64 {
    let a = a.map(f64::from);
    let b = b.map(f64::from);
    (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
}

impl SceneContext {
    fn oriented_box(&self, id: u32, hierarchy: bool) -> Result<OrientedBox> {
        let object = self.object(id)?;
        let m = object
            .matrix
            .ok_or_else(|| Error("object has no entity transform".into()))?;
        let mut bounds = self.mesh_bounding_box(object.current_mesh, m, true)?;
        if hierarchy && self.children.get(&id).is_some_and(|c| !c.is_empty()) {
            let inverse = inverse(m)?;
            for child in self.descendants(id)? {
                let transform = multiply(self.matrix(child)?, inverse);
                let b = self.bounding_box(child, true)?;
                for mask in 0..8 {
                    let p = point(
                        transform,
                        std::array::from_fn(|i| b[i + if mask & (1 << i) != 0 { 3 } else { 0 }]),
                    );
                    for i in 0..3 {
                        bounds[i] = bounds[i].max(p[i]);
                        bounds[i + 3] = bounds[i + 3].min(p[i]);
                    }
                }
            }
        }
        let local_center = std::array::from_fn(|i| (bounds[i] + bounds[i + 3]) * 0.5);
        let axes = [m[0], m[1], m[2]].map(|row| [row[0], row[1], row[2]]);
        let lengths = axes.map(|row| dot(row, row).sqrt() as f32);
        let half_extents = std::array::from_fn(|i| {
            ((f64::from(bounds[i]) - f64::from(bounds[i + 3])) * f64::from(lengths[i]) * 0.5) as f32
        });
        let axes = std::array::from_fn(|i| {
            if lengths[i] == 0.0 {
                return std::array::from_fn(|j| f32::from(i == j));
            }
            axes[i].map(|component| (f64::from(component) / f64::from(lengths[i])) as f32)
        });
        Ok(OrientedBox {
            center: point(m, local_center),
            axes,
            half_extents,
        })
    }

    pub fn boxes_intersect(
        &self,
        a: u32,
        hierarchy_a: bool,
        b: u32,
        hierarchy_b: bool,
    ) -> Result<bool> {
        let a = self.oriented_box(a, hierarchy_a)?;
        let b = self.oriented_box(b, hierarchy_b)?;
        // VxIntersect::OBBOBB projects onto the normalized matrix rows.
        // The authored fan volumes include slightly skewed transforms, so
        // replacing those rows with perpendicular face normals shifts their
        // entry and exit boundaries.
        let offset = std::array::from_fn(|i| b.center[i] - a.center[i]);
        let extent_a = a.half_extents.map(f64::from);
        let extent_b = b.half_extents.map(f64::from);
        let mut in_a = [0.; 3];
        let mut rotation = [[0.; 3]; 3];
        let mut abs_rotation = [[0.; 3]; 3];
        for (i, axis) in a.axes.into_iter().enumerate() {
            // A separating row can reject the pair before projecting the
            // remaining axes, which is common for per-frame group scans.
            in_a[i] = f64::from(dot(axis, offset) as f32);
            rotation[i] = b.axes.map(|other| dot(axis, other) as f32);
            abs_rotation[i] = rotation[i].map(|v| f64::from(v.abs()));
            let ra = extent_a[i];
            let rb = (0..3)
                .map(|j| extent_b[j] * abs_rotation[i][j])
                .sum::<f64>();
            if in_a[i].abs() > ra + rb {
                return Ok(false);
            }
        }
        for j in 0..3 {
            let ra = (0..3)
                .map(|i| extent_a[i] * abs_rotation[i][j])
                .sum::<f64>();
            let rb = extent_b[j];
            if dot(offset, b.axes[j]).abs() > ra + rb {
                return Ok(false);
            }
        }
        // Project onto the nine cross products of one edge from each box.
        for i in 0..3 {
            let i1 = (i + 1) % 3;
            let i2 = (i + 2) % 3;
            for j in 0..3 {
                let j1 = (j + 1) % 3;
                let j2 = (j + 2) % 3;
                let distance =
                    in_a[i2] * f64::from(rotation[i1][j]) - in_a[i1] * f64::from(rotation[i2][j]);
                let ra = extent_a[i1] * abs_rotation[i2][j] + extent_a[i2] * abs_rotation[i1][j];
                let rb = extent_b[j1] * abs_rotation[i][j2] + extent_b[j2] * abs_rotation[i][j1];
                if distance.abs() > ra + rb {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
