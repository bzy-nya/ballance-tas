//! Sphere/triangle feature queries and a deterministic mesh BVH. Geometry is
//! supplied by physicalization, rather than all visible scene objects.
use super::math::*;
use crate::{Error, Result};
use rayon::prelude::*;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Triangle {
    pub vertices: [V; 3],
    pub feature: u32,
}
impl Triangle {
    pub fn bounds(&self) -> Aabb {
        let mut a = Aabb::empty();
        for p in self.vertices {
            a.include(p);
        }
        a
    }
    pub fn normal(&self) -> V {
        unit(cross(
            sub(self.vertices[1], self.vertices[0]),
            sub(self.vertices[2], self.vertices[0]),
        ))
    }
    pub(super) fn contains_projection(&self, p: V) -> bool {
        let [a, b, c] = self.vertices;
        let q = sub(b, a);
        let r = sub(c, a);
        let d = sub(p, a);
        let qq = dot(q, q);
        let rr = dot(r, r);
        let qr = dot(q, r);
        let determinant = qq * rr - qr * qr;
        let u = dot(q, d) * rr - dot(r, d) * qr;
        let v = dot(r, d) * qq - dot(q, d) * qr;
        u >= 0. && v >= 0. && u + v <= determinant
    }
    pub fn closest(&self, p: V) -> V {
        self.closest_feature(p).0
    }
    #[inline(always)]
    pub(super) fn closest_feature(&self, p: V) -> (V, super::proximity::Feature) {
        use super::proximity::Feature;
        let [a, b, c] = self.vertices;
        let ab = sub(b, a);
        let ac = sub(c, a);
        let ap = sub(p, a);
        let d1 = dot(ab, ap);
        let d2 = dot(ac, ap);
        if d1 <= 0.0 && d2 <= 0.0 {
            return (a, Feature::Vertex(0));
        }
        let bp = sub(p, b);
        let d3 = dot(ab, bp);
        let d4 = dot(ac, bp);
        if d3 >= 0.0 && d4 <= d3 {
            return (b, Feature::Vertex(1));
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            return (add(a, scale(ab, d1 / (d1 - d3))), Feature::Edge(0));
        }
        let cp = sub(p, c);
        let d5 = dot(ab, cp);
        let d6 = dot(ac, cp);
        if d6 >= 0.0 && d5 <= d6 {
            return (c, Feature::Vertex(2));
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            return (add(a, scale(ac, d2 / (d2 - d6))), Feature::Edge(2));
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            return (
                add(b, scale(sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6)))),
                Feature::Edge(1),
            );
        }
        let inverse = 1.0 / (va + vb + vc);
        (
            add(a, add(scale(ab, vb * inverse), scale(ac, vc * inverse))),
            Feature::Face(0),
        )
    }
}

/// A conservative second test for triangles whose mesh-space AABB overlaps
/// a convex body. Only used for read-only contact probes, never for CCD.
pub(super) struct HullTriangleFilter {
    rotation: M,
    offset: V,
    half: V,
}

impl HullTriangleFilter {
    pub(super) fn new(bounds: Aabb, hull: (V, M), surface: (V, M), range: f64) -> Self {
        let (origin, basis) = hull;
        let (other, rotation) = surface;
        // Project both shapes onto the hull axes. Projecting the box too
        // avoids assuming the sampled basis is exactly orthonormal.
        let axes: M = std::array::from_fn(|i| basis.map(|row| row[i]));
        let project = |m: M| axes.map(|axis| inverse(m, axis));
        let bounds = bounds.projected(project(basis));
        let center = scale(add(bounds.min, bounds.max), 0.5);
        let half = scale(sub(bounds.max, bounds.min), 0.5);
        Self {
            rotation: project(rotation),
            offset: sub(transform(axes, sub(other, origin)), center),
            // Include the entire contact shell and one extra shell of slack
            // for rounding in the original single-precision feature tests.
            half: std::array::from_fn(|i| {
                half[i] + 2. * range * axes[i].map(f64::abs).iter().sum::<f64>()
            }),
        }
    }

    #[inline]
    pub(super) fn separates(&self, triangle: &Triangle) -> bool {
        let [a, b, c] = triangle
            .vertices
            .map(|p| add(self.offset, transform(self.rotation, p)));
        let h = self.half;
        // Separating axes of the box and the triangle face.
        for i in 0..3 {
            if (a[i] > h[i] && b[i] > h[i] && c[i] > h[i])
                || (a[i] < -h[i] && b[i] < -h[i] && c[i] < -h[i])
            {
                return true;
            }
        }
        let normal = cross(sub(b, a), sub(c, a));
        if dot(normal, a).abs() > dot(normal.map(f64::abs), h) {
            return true;
        }
        // Each edge crossed with a box axis reduces to a 2D projection.
        // The edge endpoints have the same projection. Keep touching pairs.
        for (p, q, r) in [(a, b, c), (b, c, a), (c, a, b)] {
            let edge = sub(q, p);
            for (i, j) in [(0, 1), (1, 2), (2, 0)] {
                let radius = h[i] * edge[j].abs() + h[j] * edge[i].abs();
                let u = p[i] * edge[j] - p[j] * edge[i];
                let v = r[i] * edge[j] - r[j] * edge[i];
                if (u > radius && v > radius) || (u < -radius && v < -radius) {
                    return true;
                }
            }
        }
        false
    }
}

/// A prepared BVH node with a half-open triangle range and optional child indices.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MeshNodeImage {
    bounds: Aabb,
    pub start: usize,
    pub end: usize,
    pub children: Option<[usize; 2]>,
}

impl MeshNodeImage {
    pub fn new([min, max]: [V; 2], start: usize, end: usize, children: Option<[usize; 2]>) -> Self {
        Self {
            bounds: Aabb { min, max },
            start,
            end,
            children,
        }
    }

    pub fn bounds(&self) -> [V; 2] {
        [self.bounds.min, self.bounds.max]
    }
}
#[derive(Debug, Clone)]
pub(super) struct CompactLeaf {
    center: [f32; 3],
    radius: f32,
    extent: V,
}
impl CompactLeaf {
    pub(super) fn new(triangle: &Triangle) -> Self {
        Self::from_bounds(triangle.bounds())
    }
    pub(super) fn from_bounds(bounds: Aabb) -> Self {
        let center = std::array::from_fn(|i| bounds.min[i] * 0.5 + bounds.max[i] * 0.5);
        let dx = bounds.max[0] - center[0];
        let dy = bounds.max[1] - center[1];
        let dz = bounds.max[2] - center[2];
        let sq = (dx * dx + dy * dy) + dz * dz;
        if dx >= 0.0
            && dy >= 0.0
            && dz >= 0.0
            && dx.is_finite()
            && dy.is_finite()
            && dz.is_finite()
            && sq > 0.0
            && sq.is_normal()
            && sq < 1e70
        {
            let r = sq.sqrt();
            let r_err = r * 1e-12 + 1e-300;
            let r_lo = (r - r_err) as f32;
            let r_hi = (r + r_err) as f32;
            if r_lo.to_bits() == r_hi.to_bits() && r_lo.is_normal() {
                let radius = r_lo;
                let step = r * 0.004;
                let stored_step_val = f64::from(radius) * 0.004;
                let stored_step_err = stored_step_val * 1e-12 + 1e-300;
                let ss_lo = (stored_step_val - stored_step_err) as f32;
                let ss_hi = (stored_step_val + stored_step_err) as f32;
                if ss_lo.to_bits() == ss_hi.to_bits() && ss_lo.is_normal() && step > 0.0 {
                    let stored_step = ss_lo;
                    let d = [dx, dy, dz];
                    let mut size = [0u32; 3];
                    let mut ok = true;
                    for i in 0..3 {
                        if d[i] == 0.0 {
                            size[i] = 1;
                        } else {
                            let q = d[i] / step;
                            let q_err = q * 1e-11 + 1e-11;
                            let lo = q - q_err;
                            let hi = q + q_err;
                            if lo >= 0.0 && hi < 256.0 && (lo as u32) == (hi as u32) {
                                size[i] = ((lo as u32) + 1).min(255);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        // `size[i]` has <= 8 bits and `stored_step` has <= 24 bits,
                        // so their product has <= 32 bits and is exact in f64 when normal.
                        let extent = size.map(|v| f64::from(v) * f64::from(stored_step));
                        if extent.iter().all(|v| v.is_normal()) {
                            return Self {
                                center: center.map(|v| v as f32),
                                radius,
                                extent,
                            };
                        }
                    }
                }
            }
        }
        Self::from_bounds_slow(bounds)
    }
    #[cold]
    #[inline(never)]
    fn from_bounds_slow(bounds: Aabb) -> Self {
        use crate::numerics::{load, square_root, store_double, store_single};
        use rustc_apfloat::Round;
        let center = std::array::from_fn(|i| bounds.min[i] * 0.5 + bounds.max[i] * 0.5);
        let delta = sub(bounds.max, center).map(load);
        let square = ((delta[0] * delta[0]) + (delta[1] * delta[1])) + (delta[2] * delta[2]);
        let radius = store_double(square_root(square));
        let step = load(radius) * load(0.004);
        let size = std::array::from_fn::<_, 3, _>(|i| {
            (((load(bounds.max[i]) - load(center[i])) / step)
                .to_i128_r(32, Round::TowardZero, &mut false)
                .value
                + 1)
            .clamp(0, 255) as u32
        });
        let radius = radius as f32;
        let stored_step = store_single(load(f64::from(radius)) * load(0.004));
        Self {
            center: center.map(|v| v as f32),
            radius,
            extent: size.map(|v| store_double(load(f64::from(v)) * load(f64::from(stored_step)))),
        }
    }
    #[inline]
    pub(super) fn intersects(&self, center: V, radius: f64) -> bool {
        // Binary64 bounds suffice away from the comparison boundary. The
        // sphere and box tests below use nonnegative terms; 16 ulps cover
        // the differences in the rounded differences, squares and sums.
        const PAD: f64 = 16. * f64::EPSILON;
        let dx = (f64::from(self.center[0]) - center[0]).abs();
        let dy = (f64::from(self.center[1]) - center[1]).abs();
        let dz = (f64::from(self.center[2]) - center[2]).abs();
        let sphere = f64::from(self.radius) + radius;
        let square = (dx * dx + dy * dy) + dz * dz;
        let limit = sphere * sphere;
        let hi = 1. + PAD;
        if square > limit * hi {
            return false;
        }
        let rx = self.extent[0] + radius;
        let ry = self.extent[1] + radius;
        let rz = self.extent[2] + radius;
        if dx > rx * hi || dy > ry * hi || dz > rz * hi {
            return false;
        }
        let lo = 1. - PAD;
        if square < limit * lo && dx < rx * lo && dy < ry * lo && dz < rz * lo {
            return true;
        }
        self.intersects_slow(center, radius)
    }

    #[cold]
    #[inline(never)]
    fn intersects_slow(&self, center: V, radius: f64) -> bool {
        use crate::numerics::load;
        let d =
            std::array::from_fn::<_, 3, _>(|i| load(f64::from(self.center[i])) - load(center[i]));
        let square = ((d[2] * d[2]) + (d[1] * d[1])) + (d[0] * d[0]);
        let range = load(f64::from(self.radius)) + load(radius);
        square <= (range * range)
            && (0..3).all(|i| d[i].abs() < (load(self.extent[i]) + load(radius)))
    }
}
#[derive(Debug, Clone)]
struct TerminalGeometrySlot {
    feature: u32,
    triangle: usize,
    geometry: OnceLock<Box<super::poly_query::TriangleGeometry>>,
}

#[derive(Debug, Clone)]
struct TerminalGeometryTable {
    slots: Vec<TerminalGeometrySlot>,
    /// Direct map `feature -> slot index` when feature IDs are compact.
    dense: Vec<u32>,
}

impl TerminalGeometryTable {
    #[inline]
    fn index(&self, feature: u32) -> Option<usize> {
        if self.dense.is_empty() {
            self.slots
                .binary_search_by_key(&feature, |s| s.feature)
                .ok()
        } else {
            let &index = self.dense.get(feature as usize)?;
            (index != u32::MAX).then_some(index as usize)
        }
    }
}

#[inline]
fn f32_down(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) > v { f.next_down() } else { f }
}

#[inline]
fn f32_up(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) < v { f.next_up() } else { f }
}

/// 4-wide SoA BVH node with outward-rounded `f32` conservative child bounds.
/// Exactly 128 bytes (2 cache lines) for fast iterative SIMD traversal.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
struct QbvhNode {
    min_x: [f32; 4],
    min_y: [f32; 4],
    min_z: [f32; 4],
    max_x: [f32; 4],
    max_y: [f32; 4],
    max_z: [f32; 4],
    /// When `count[i] == 0`, index of internal `QbvhNode`; otherwise start index in `triangles`.
    child: [u32; 4],
    /// `0` for internal `QbvhNode`, `> 0` for leaf triangle count.
    count: [u32; 4],
}

impl QbvhNode {
    fn empty() -> Self {
        Self {
            min_x: [f32::INFINITY; 4],
            min_y: [f32::INFINITY; 4],
            min_z: [f32::INFINITY; 4],
            max_x: [f32::NEG_INFINITY; 4],
            max_y: [f32::NEG_INFINITY; 4],
            max_z: [f32::NEG_INFINITY; 4],
            child: [0; 4],
            count: [0; 4],
        }
    }
}

fn build_qbvh(nodes: &[MeshNodeImage]) -> Vec<QbvhNode> {
    if nodes.is_empty() || nodes[0].children.is_none() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity((nodes.len() + 2) / 3);
    fn collapse(nodes: &[MeshNodeImage], bin_idx: usize, out: &mut Vec<QbvhNode>) -> u32 {
        let qidx = out.len() as u32;
        out.push(QbvhNode::empty());
        let [left, right] = nodes[bin_idx].children.unwrap();
        let mut children = [0usize; 4];
        let mut n = 0usize;
        if let Some([ll, lr]) = nodes[left].children {
            children[n] = ll;
            children[n + 1] = lr;
            n += 2;
        } else {
            children[n] = left;
            n += 1;
        }
        if let Some([rl, rr]) = nodes[right].children {
            children[n] = rl;
            children[n + 1] = rr;
            n += 2;
        } else {
            children[n] = right;
            n += 1;
        }
        let mut qnode = QbvhNode::empty();
        for i in 0..n {
            let c = &nodes[children[i]];
            qnode.min_x[i] = f32_down(c.bounds.min[0]);
            qnode.min_y[i] = f32_down(c.bounds.min[1]);
            qnode.min_z[i] = f32_down(c.bounds.min[2]);
            qnode.max_x[i] = f32_up(c.bounds.max[0]);
            qnode.max_y[i] = f32_up(c.bounds.max[1]);
            qnode.max_z[i] = f32_up(c.bounds.max[2]);
            if c.children.is_some() {
                qnode.child[i] = collapse(nodes, children[i], out);
                qnode.count[i] = 0;
            } else {
                qnode.child[i] = c.start as u32;
                qnode.count[i] = (c.end - c.start) as u32;
            }
        }
        out[qidx as usize] = qnode;
        qidx
    }
    collapse(nodes, 0, &mut out);
    out
}

#[derive(Debug, Clone)]
pub struct CollisionMesh {
    pub vertices: Vec<V>,
    triangles: Vec<Triangle>,
    triangle_bounds: Vec<Aabb>,
    nodes: Vec<MeshNodeImage>,
    qbvh: Vec<QbvhNode>,
    pub bounds: Aabb,
    compact_leaf: OnceLock<CompactLeaf>,
    compact_tree: OnceLock<super::ledge_order::Tree>,
    topology: OnceLock<super::poly_query::Topology>,
    terminal_geometry: OnceLock<TerminalGeometryTable>,
}

/// Prepared collision geometry in its original query order. Import it with
/// `CollisionMesh::from_image`, which validates the tree before use.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct MeshImage {
    pub vertices: Vec<V>,
    pub triangles: Vec<Triangle>,
    pub nodes: Vec<MeshNodeImage>,
}

impl CollisionMesh {
    pub fn image(&self) -> MeshImage {
        MeshImage {
            vertices: self.vertices.clone(),
            triangles: self.triangles.clone(),
            nodes: self.nodes.clone(),
        }
    }

    pub fn from_image(image: MeshImage) -> Result<Self> {
        let MeshImage {
            vertices,
            triangles,
            nodes,
        } = image;
        let finite = |v: &f64| v.is_finite();
        if vertices.is_empty()
            || triangles.is_empty()
            || !vertices.iter().flatten().all(finite)
            || !triangles
                .iter()
                .flat_map(|t| t.vertices.iter().flatten())
                .all(finite)
            || nodes
                .first()
                .is_none_or(|n| n.start != 0 || n.end != triangles.len())
        {
            return Err(Error("invalid prepared collision mesh".into()));
        }
        let mut parents = vec![false; nodes.len()];
        for (index, node) in nodes.iter().enumerate() {
            let valid_bounds = node
                .bounds
                .min
                .iter()
                .zip(node.bounds.max)
                .all(|(min, max)| min.is_finite() && max.is_finite() && *min <= max);
            if !valid_bounds || node.start >= node.end || node.end > triangles.len() {
                return Err(Error("invalid prepared collision bounds".into()));
            }
            if let Some([left, right]) = node.children {
                if left <= index
                    || right <= left
                    || right >= nodes.len()
                    || parents[left]
                    || parents[right]
                    || nodes[left].start != node.start
                    || nodes[left].end != nodes[right].start
                    || nodes[right].end != node.end
                {
                    return Err(Error("invalid prepared collision tree".into()));
                }
                parents[left] = true;
                parents[right] = true;
            }
        }
        if !parents[1..].iter().all(|parent| *parent) {
            return Err(Error("unreachable prepared collision node".into()));
        }
        let bounds = nodes[0].bounds;
        let qbvh = build_qbvh(&nodes);
        Ok(Self {
            vertices,
            triangle_bounds: triangles.iter().map(Triangle::bounds).collect(),
            triangles,
            nodes,
            qbvh,
            bounds,
            compact_leaf: OnceLock::new(),
            compact_tree: OnceLock::new(),
            topology: OnceLock::new(),
            terminal_geometry: OnceLock::new(),
        })
    }

    pub fn new(positions: &[V], indices: &[[u16; 3]]) -> Result<Self> {
        if positions.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error("non-finite collision mesh".into()));
        }
        let mut triangles = Vec::new();
        for (feature, idx) in indices.iter().enumerate() {
            if idx.iter().any(|&i| usize::from(i) >= positions.len()) {
                return Err(Error("collision index out of bounds".into()));
            }
            let vertices = idx.map(|i| positions[usize::from(i)]);
            if length(cross(
                sub(vertices[1], vertices[0]),
                sub(vertices[2], vertices[0]),
            )) > 1e-12
            {
                triangles.push(Triangle {
                    vertices,
                    feature: feature as u32,
                });
            }
        }
        if triangles.is_empty() {
            return Err(Error(
                "collision mesh has no nondegenerate triangles".into(),
            ));
        }
        let mut result = Self {
            vertices: positions.to_vec(),
            triangles,
            triangle_bounds: Vec::new(),
            nodes: vec![],
            qbvh: Vec::new(),
            bounds: Aabb::empty(),
            compact_leaf: OnceLock::new(),
            compact_tree: OnceLock::new(),
            topology: OnceLock::new(),
            terminal_geometry: OnceLock::new(),
        };
        result.build(0, result.triangles.len());
        result.bounds = result.nodes[0].bounds;
        result.qbvh = build_qbvh(&result.nodes);
        // The tree build reorders triangles. Compute the terminal bounds in
        // that order so ordinary scans reuse the same geometry as IVP's
        // precomputed compact-ledge bounds (0x10038bfb).
        result.triangle_bounds = result.triangles.iter().map(Triangle::bounds).collect();
        Ok(result)
    }

    pub(super) fn compact_bounds_intersect(&self, center: V, radius: f64) -> bool {
        // The polygon surface manager reads precomputed node bounds when
        // create_exact_mindists scans either side (0x10016650).
        let built = self.nodes[0].bounds;
        if self.bounds.min.map(f64::to_bits) == built.min.map(f64::to_bits)
            && self.bounds.max.map(f64::to_bits) == built.max.map(f64::to_bits)
        {
            self.compact_leaf
                .get_or_init(|| CompactLeaf::from_bounds(built))
                .intersects(center, radius)
        } else {
            CompactLeaf::from_bounds(self.bounds).intersects(center, radius)
        }
    }

    fn build(&mut self, start: usize, end: usize) -> usize {
        let bounds = self.triangles[start..end]
            .iter()
            .fold(Aabb::empty(), |a, t| a.union(t.bounds()));
        let id = self.nodes.len();
        self.nodes.push(MeshNodeImage {
            bounds,
            start,
            end,
            children: None,
        });
        if end - start > 8 {
            let extent = sub(bounds.max, bounds.min);
            let axis = (0..3)
                .max_by(|&a, &b| extent[a].total_cmp(&extent[b]))
                .unwrap();
            self.triangles[start..end].sort_by(|a, b| {
                let center = |t: &Triangle| t.vertices.iter().map(|v| v[axis]).sum::<f64>();
                center(a)
                    .total_cmp(&center(b))
                    .then(a.feature.cmp(&b.feature))
            });
            let middle = (start + end) / 2;
            let a = self.build(start, middle);
            let b = self.build(middle, end);
            self.nodes[id].children = Some([a, b]);
        }
        id
    }
    pub fn query(&self, bounds: Aabb, out: &mut Vec<Triangle>) {
        self.query_each(bounds, &mut |triangle| out.push(*triangle));
    }
    pub fn query_each(&self, bounds: Aabb, visit: &mut impl FnMut(&Triangle)) {
        if !self.nodes[0].bounds.overlaps(bounds) {
            return;
        }
        if self.qbvh.is_empty() {
            let start = self.nodes[0].start;
            let end = self.nodes[0].end;
            let tbounds = &self.triangle_bounds[start..end];
            let tris = &self.triangles[start..end];
            for (tb, tri) in tbounds.iter().zip(tris) {
                if tb.overlaps(bounds) {
                    visit(tri);
                }
            }
            return;
        }
        let qmin_x = f32_down(bounds.min[0]);
        let qmin_y = f32_down(bounds.min[1]);
        let qmin_z = f32_down(bounds.min[2]);
        let qmax_x = f32_up(bounds.max[0]);
        let qmax_y = f32_up(bounds.max[1]);
        let qmax_z = f32_up(bounds.max[2]);
        let mut stack = [std::mem::MaybeUninit::<(u32, u32)>::uninit(); 64];
        let mut sp = 1usize;
        stack[0].write((0, 0));
        while sp > 0 {
            sp -= 1;
            // SAFETY: every slot below `sp` was initialized via `write` before incrementing `sp`.
            let (idx, count) = unsafe { stack[sp].assume_init() };
            if count > 0 {
                let start = idx as usize;
                let end = start + count as usize;
                let tbounds = &self.triangle_bounds[start..end];
                let tris = &self.triangles[start..end];
                for (tb, tri) in tbounds.iter().zip(tris) {
                    if tb.overlaps(bounds) {
                        visit(tri);
                    }
                }
                continue;
            }
            let node = &self.qbvh[idx as usize];
            let mut hit = [false; 4];
            for i in 0..4 {
                hit[i] = (node.min_x[i] <= qmax_x)
                    & (node.max_x[i] >= qmin_x)
                    & (node.min_y[i] <= qmax_y)
                    & (node.max_y[i] >= qmin_y)
                    & (node.min_z[i] <= qmax_z)
                    & (node.max_z[i] >= qmin_z);
            }
            // Push in reverse order so LIFO pops in exact left-to-right DFS order.
            if sp + 4 <= stack.len() {
                for i in (0..4).rev() {
                    if hit[i] {
                        stack[sp].write((node.child[i], node.count[i]));
                        sp += 1;
                    }
                }
            } else {
                // Pathological depth fallback: preserve exact order recursively.
                self.query_qbvh_recursive(
                    idx as usize,
                    bounds,
                    qmin_x,
                    qmin_y,
                    qmin_z,
                    qmax_x,
                    qmax_y,
                    qmax_z,
                    visit,
                );
            }
        }
    }
    #[cold]
    #[allow(clippy::too_many_arguments)]
    fn query_qbvh_recursive(
        &self,
        idx: usize,
        bounds: Aabb,
        qmin_x: f32,
        qmin_y: f32,
        qmin_z: f32,
        qmax_x: f32,
        qmax_y: f32,
        qmax_z: f32,
        visit: &mut impl FnMut(&Triangle),
    ) {
        let node = &self.qbvh[idx];
        for i in 0..4 {
            if node.min_x[i] <= qmax_x
                && node.max_x[i] >= qmin_x
                && node.min_y[i] <= qmax_y
                && node.max_y[i] >= qmin_y
                && node.min_z[i] <= qmax_z
                && node.max_z[i] >= qmin_z
            {
                if node.count[i] > 0 {
                    let start = node.child[i] as usize;
                    let end = start + node.count[i] as usize;
                    for index in start..end {
                        if self.triangle_bounds[index].overlaps(bounds) {
                            visit(&self.triangles[index]);
                        }
                    }
                } else {
                    self.query_qbvh_recursive(
                        node.child[i] as usize,
                        bounds,
                        qmin_x,
                        qmin_y,
                        qmin_z,
                        qmax_x,
                        qmax_y,
                        qmax_z,
                        visit,
                    );
                }
            }
        }
    }
    #[cfg(test)]
    fn query_node_exact(&self, node: usize, bounds: Aabb, out: &mut Vec<Triangle>) {
        let n = &self.nodes[node];
        if !n.bounds.overlaps(bounds) {
            return;
        }
        if let Some([a, b]) = n.children {
            self.query_node_exact(a, bounds, out);
            self.query_node_exact(b, bounds, out);
        } else {
            for index in n.start..n.end {
                if self.triangle_bounds[index].overlaps(bounds) {
                    out.push(self.triangles[index]);
                }
            }
        }
    }
    fn compact_tree(&self) -> &super::ledge_order::Tree {
        self.compact_tree
            .get_or_init(|| super::ledge_order::Tree::new(&self.triangles))
    }
    pub(super) fn ledge_ranks(&self) -> &std::collections::BTreeMap<u32, usize> {
        self.compact_tree().ranks()
    }
    /// Internal spheres can reject a query that intersects a leaf's enlarged
    /// bounds. Preserve the complete compact-tree query (0x1000b950).
    #[cfg(test)]
    pub(super) fn query_terminal_sphere(&self, center: V, radius: f64) -> Vec<Triangle> {
        let mut out = Vec::new();
        self.query_terminal_sphere_into(center, radius, &mut out);
        out
    }
    pub(super) fn query_terminal_sphere_into(
        &self,
        center: V,
        radius: f64,
        out: &mut Vec<Triangle>,
    ) {
        self.compact_tree().query_into(center, radius, out);
    }
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }
    pub fn triangles(&self) -> &[Triangle] {
        &self.triangles
    }
    pub(super) fn topology(&self) -> super::poly_query::TopologyView<'_> {
        self.hull_topology().view()
    }

    pub(super) fn hull_topology(&self) -> &super::poly_query::Topology {
        self.topology
            .get_or_init(|| super::poly_query::Topology::hull(self))
    }

    fn terminal_table(&self) -> &TerminalGeometryTable {
        self.terminal_geometry.get_or_init(|| {
            let mut slots = self
                .triangles
                .iter()
                .enumerate()
                .map(|(index, triangle)| TerminalGeometrySlot {
                    feature: triangle.feature,
                    triangle: index,
                    geometry: OnceLock::new(),
                })
                .collect::<Vec<_>>();
            slots.sort_unstable_by_key(|slot| slot.feature);
            let dense = if let Some(last) = slots.last()
                && (last.feature as usize) < slots.len().saturating_mul(2).saturating_add(64)
            {
                let mut dense = vec![u32::MAX; last.feature as usize + 1];
                for (slot_idx, slot) in slots.iter().enumerate() {
                    dense[slot.feature as usize] = slot_idx as u32;
                }
                dense
            } else {
                Vec::new()
            };
            TerminalGeometryTable { slots, dense }
        })
    }

    /// A persistent contact already identifies its triangle. Use the same
    /// feature index as the convex walker and keep the BVH's leaf AABB test.
    pub(super) fn query_feature(
        &self,
        bounds: Aabb,
        feature: u32,
        visit: &mut impl FnMut(&Triangle),
    ) {
        let table = self.terminal_table();
        let Some(index) = table.index(feature) else {
            return;
        };
        let slots = &table.slots;
        if (index > 0 && slots[index - 1].feature == feature)
            || slots.get(index + 1).is_some_and(|s| s.feature == feature)
        {
            // Imported meshes can reuse a feature number. Keep traversal
            // order for those rows, including ties on the contact key.
            self.query_each(bounds, &mut |triangle| {
                if triangle.feature == feature {
                    visit(triangle);
                }
            });
            return;
        }
        let i = slots[index].triangle;
        if self.triangle_bounds[i].overlaps(bounds) {
            visit(&self.triangles[i]);
        }
    }

    pub(super) fn terminal_geometry(
        &self,
        triangle: &Triangle,
    ) -> Option<&super::poly_query::TriangleGeometry> {
        let table = self.terminal_table();
        let index = table.index(triangle.feature)?;
        let slot = &table.slots[index];
        let bits = |vertices: [V; 3]| vertices.map(|p| p.map(f64::to_bits));
        (bits(triangle.vertices) == bits(self.triangles[slot.triangle].vertices)).then(|| {
            slot.geometry
                .get_or_init(|| {
                    Box::new(super::poly_query::TriangleGeometry::new(triangle.vertices))
                })
                .as_ref()
        })
    }

    /// Deterministic incremental convex hull for Physicalize's point-cloud
    /// input. It is a Rust hull builder, not IVP's compact-ledge binary format.
    pub fn convex(points: &[V]) -> Result<Self> {
        Self::convex_with_storage(points, false)
    }

    pub fn compact_convex(points: &[V]) -> Result<Self> {
        Self::convex_with_storage(points, true)
    }

    fn convex_with_storage(points: &[V], compact: bool) -> Result<Self> {
        let mut p: Vec<V> = Vec::new();
        for &v in points {
            if v.iter().any(|x| !x.is_finite()) {
                return Err(Error("non-finite hull vertex".into()));
            }
            if !p.contains(&v) {
                p.push(v);
            }
        }
        if p.len() < 4 || p.len() > u16::MAX as usize {
            return Err(Error("invalid convex point count".into()));
        }
        let indices: Vec<_> = super::hull::build(&p)?
            .into_iter()
            .map(|f| f.map(|i| i as u16))
            .collect();
        if compact {
            // Hull topology is constructed from the double input. Only the
            // finalized compact ledge converts its points to single precision.
            for point in &mut p {
                *point = point.map(|coordinate| f64::from(coordinate as f32));
            }
        }
        Self::new(&p, &indices)
    }
}

/// Convex SAT against either another hull or a single triangle. The normal
/// points from B toward A. Axes include face normals and edge cross products.
pub fn convex_contact(
    a: &[V],
    faces_a: &[Triangle],
    b: &[V],
    faces_b: &[Triangle],
) -> Option<(V, V, f64)> {
    ConvexQuery::new(a, faces_a).contact(&ConvexQuery::new(b, faces_b))
}

// Return a point in the triangle near the projected query point. Clamping
// barycentric weights keeps this a convex combination even outside the face;
// the query only needs an interior witness, not the exact closest point.
fn triangle_witness(face: &Triangle, p: V) -> Option<(V, f64)> {
    let [a, b, c] = face.vertices;
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let aa = dot(ab, ab);
    let bb = dot(ac, ac);
    let cross = dot(ab, ac);
    let pa = dot(ap, ab);
    let pb = dot(ap, ac);
    let det = aa * bb - cross * cross;
    if !det.is_finite() || det <= 0. {
        return None;
    }
    let v = (bb * pa - cross * pb) / det;
    let w = (aa * pb - cross * pa) / det;
    let weights = [1. - v - w, v, w].map(|v| v.max(0.));
    let sum = weights.iter().sum::<f64>();
    if !sum.is_finite() || sum <= 0. {
        return None;
    }
    let point = (0..3).fold([0.; 3], |p, i| {
        add(p, scale(face.vertices[i], weights[i] / sum))
    });
    let magnitude = face
        .vertices
        .iter()
        .flatten()
        .map(|v| v.abs())
        .fold(1., f64::max);
    if magnitude >= 1e100 || point.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some((point, magnitude * 64. * f64::EPSILON))
}

/// Geometry prepared at one pose for a convex SAT query.
struct ConvexQuery<'a> {
    vertices: &'a [V],
    faces: &'a [Triangle],
    center: V,
    inner_radius: f64,
    face_axes: Vec<(V, (f64, f64))>,
    edges: Vec<V>,
    ordered_vertices: Vec<V>,
}
fn hull_edges(faces: &[Triangle]) -> Vec<V> {
    let mut edges = Vec::new();
    if faces.len() <= 32 {
        for face in faces {
            for i in 0..3 {
                let edge = unit(sub(face.vertices[(i + 1) % 3], face.vertices[i]));
                if !edges.iter().any(|&e| dot(e, edge).abs() > 0.999999) {
                    edges.push(edge);
                }
            }
        }
        return edges;
    }
    let mut edge_buckets = [usize::MAX; 128];
    let mut links: Vec<(usize, usize)> = Vec::with_capacity(faces.len() * 2);
    let mut unit_edges = true;
    for face in faces {
        for i in 0..3 {
            let edge = unit(sub(face.vertices[(i + 1) % 3], face.vertices[i]));
            // For unit vectors, |dot| > .999999 requires the x
            // coordinates (possibly negated) to differ by < .0015.
            // Buckets are 1/64 wide; checking adjacent buckets therefore
            // retains every possible match. The original dot predicate
            // decides membership, and insertion order stays unchanged.
            unit_edges &= (0.99999999..=1.00000001).contains(&dot(edge, edge));
            let bucket = |x: f64| (((x + 1.0) * 64.0) as usize).min(127);
            let bin = bucket(edge[0]);
            let duplicate = if unit_edges {
                (bin.saturating_sub(1)..=(bin + 1).min(127)).any(|bin| {
                    let mut cursor = edge_buckets[bin];
                    while cursor != usize::MAX {
                        let (i, next) = links[cursor];
                        if dot(edges[i], edge).abs() > 0.999999 {
                            return true;
                        }
                        cursor = next;
                    }
                    false
                })
            } else {
                edges.iter().any(|e: &V| dot(*e, edge).abs() > 0.999999)
            };
            if !duplicate {
                let i = edges.len();
                edges.push(edge);
                links.push((i, edge_buckets[bin]));
                edge_buckets[bin] = links.len() - 1;
                let opposite = bucket(-edge[0]);
                if opposite != bin {
                    links.push((i, edge_buckets[opposite]));
                    edge_buckets[opposite] = links.len() - 1;
                }
            }
        }
    }
    edges
}
impl<'a> ConvexQuery<'a> {
    fn new(vertices: &'a [V], faces: &'a [Triangle]) -> Self {
        let center = mean(vertices);
        let mut inner_radius = if faces.len() >= 4 { f64::INFINITY } else { 0.0 };
        let mut face_axes = Vec::with_capacity(faces.len());
        for face in faces {
            let normal = face.normal();
            inner_radius = inner_radius.min(dot(normal, sub(face.vertices[0], center)));
            face_axes.push((normal, project(vertices, normal)));
        }
        let edges = hull_edges(faces);
        // Stay strictly inside the face planes despite world-transform rounding.
        let rounding = vertices
            .iter()
            .flatten()
            .map(|v| v.abs())
            .fold(1.0, f64::max)
            * 1e-9;
        Self {
            vertices,
            faces,
            center,
            inner_radius: (inner_radius - rounding).max(0.0),
            face_axes,
            edges,
            ordered_vertices: projection_order(vertices),
        }
    }

    fn contact(&self, b: &ConvexQuery<'_>) -> Option<(V, V, f64)> {
        let direction = sub(self.center, b.center);
        let mut best = (f64::INFINITY, [0.0, 1.0, 0.0]);
        let test = |mut axis: V,
                    (amin, amax): (f64, f64),
                    (bmin, bmax): (f64, f64),
                    best: &mut (f64, V)| {
            let penetration = (amax - bmin).min(bmax - amin);
            if penetration < -0.02 {
                return false;
            }
            if penetration < best.0 {
                if dot(axis, direction) < 0.0 {
                    axis = scale(axis, -1.0);
                }
                *best = (penetration, axis);
            }
            true
        };
        // A triangle's centroid can be far from the contacting region.
        // An interior witness gives a tighter sphere/point overlap lower
        // bound. Subtract its rounding envelope before using it for pruning.
        let (bound_direction, bound_radius) = if b.faces.len() == 1 {
            triangle_witness(&b.faces[0], self.center)
                .map(|(p, error)| (sub(self.center, p), self.inner_radius - error))
                .unwrap_or((direction, self.inner_radius + b.inner_radius))
        } else {
            (direction, self.inner_radius + b.inner_radius)
        };
        let inner_overlap = |axis: V| bound_radius - dot(bound_direction, axis).abs();
        for &(axis, range) in &self.face_axes {
            if inner_overlap(axis) >= best.0 {
                continue;
            }
            if !test(axis, range, project(b.vertices, axis), &mut best) {
                return None;
            }
        }
        for &(axis, range) in &b.face_axes {
            if inner_overlap(axis) >= best.0 {
                continue;
            }
            if !test(axis, project(self.vertices, axis), range, &mut best) {
                return None;
            }
        }
        // Reject separated face axes before generating edge cross products.
        let initial_best = best;
        let scan_edges = |edges: &[V]| {
            let mut best = initial_best;
            for &a in edges {
                for &b_edge in &b.edges {
                    let axis = cross(a, b_edge);
                    let bound = bound_radius - best.0 - 1e-12;
                    let projection = dot(bound_direction, axis);
                    if bound > 0.0 && projection * projection <= bound * bound * dot(axis, axis) {
                        continue;
                    }
                    if length(axis) > 1e-8 {
                        let axis = unit(axis);
                        if inner_overlap(axis) >= best.0 {
                            continue;
                        }
                        if let Some((ar, br)) = bounded_projection(self, b, axis, best.0)
                            && !test(axis, ar, br, &mut best)
                        {
                            return None;
                        }
                    }
                }
            }
            Some(best)
        };
        if self.edges.len() * b.edges.len() > 20000 {
            // Each chunk begins with the same face-axis bound. Collect in edge
            // order and keep the first equal minimum, matching sequential SAT.
            let chunks: Vec<_> = self.edges.par_chunks(64).map(scan_edges).collect();
            for result in chunks {
                let candidate = result?;
                if candidate.0 < best.0 {
                    best = candidate;
                }
            }
        } else {
            best = scan_edges(&self.edges)?;
        }
        let (penetration, normal) = best;
        if !penetration.is_finite() {
            return None;
        }
        let min = self
            .vertices
            .iter()
            .map(|p| dot(*p, normal))
            .fold(f64::INFINITY, f64::min);
        let (sum, count) = self
            .vertices
            .iter()
            .copied()
            .filter(|p| dot(*p, normal) <= min + 0.03)
            .fold(([0.; 3], 0usize), |(sum, count), p| {
                (add(sum, p), count + 1)
            });
        let mut point = scale(sum, 1. / count as f64);
        if b.faces.len() == 1 {
            point = b.faces[0].closest(point);
        }
        Some((point, normal, penetration))
    }
}
fn mean(points: &[V]) -> V {
    scale(
        points.iter().copied().fold([0.0; 3], add),
        1.0 / points.len() as f64,
    )
}
fn project(points: &[V], axis: V) -> (f64, f64) {
    points
        .iter()
        .map(|p| dot(*p, axis))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), v| {
            (min.min(v), max.max(v))
        })
}

// Spread the first thirty-two samples across the cloud. Remaining vertices retain
// their original order. This is only a projection bound, never a reduced hull.
fn projection_order(vertices: &[V]) -> Vec<V> {
    projection_order_indices(vertices)
        .into_iter()
        .map(|i| vertices[i])
        .collect()
}
fn projection_order_indices(vertices: &[V]) -> Vec<usize> {
    if vertices.len() <= 8 {
        return (0..vertices.len()).collect();
    }
    let mut selected = vec![false; vertices.len()];
    let mut distances = vec![f64::INFINITY; vertices.len()];
    let mut order = Vec::with_capacity(vertices.len());
    let mut next = 0;
    for _ in 0..32.min(vertices.len()) {
        selected[next] = true;
        order.push(next);
        for (i, &p) in vertices.iter().enumerate() {
            let d = sub(p, vertices[next]);
            distances[i] = distances[i].min(dot(d, d));
        }
        next = (0..vertices.len())
            .filter(|&i| !selected[i])
            .max_by(|&a, &b| distances[a].total_cmp(&distances[b]).then(b.cmp(&a)))
            .unwrap_or(0);
    }
    order.extend(
        vertices
            .iter()
            .enumerate()
            .filter(|(i, _)| !selected[*i])
            .map(|(i, _)| i),
    );
    order
}

// Subset projection intervals only widen as points are added. Once both overlap
// depths reach the current best, this axis cannot separate or improve the SAT
// result. Otherwise compute its complete, original-order projections.
fn bounded_projection(
    a: &ConvexQuery<'_>,
    b: &ConvexQuery<'_>,
    axis: V,
    best: f64,
) -> Option<((f64, f64), (f64, f64))> {
    // Triangle/box queries have a tiny partner. Complete that projection
    // once, then stream the other hull without per-vertex optional lookups.
    // These are still subset bounds; no axis is skipped unless its full
    // overlap cannot improve the current best.
    if a.vertices.len().min(b.vertices.len()) <= 8 {
        let swapped = a.vertices.len() < b.vertices.len();
        let (long, short) = if swapped { (b, a) } else { (a, b) };
        let sr = project(short.vertices, axis);
        let mut lr = (f64::INFINITY, f64::NEG_INFINITY);
        for &p in &long.ordered_vertices {
            let v = dot(p, axis);
            lr = (lr.0.min(v), lr.1.max(v));
            if (lr.1 - sr.0).min(sr.1 - lr.0) >= best {
                return None;
            }
        }
        if lr.0 == 0. || lr.1 == 0. {
            lr = project(long.vertices, axis);
        }
        return Some(if swapped { (sr, lr) } else { (lr, sr) });
    }
    let mut ar = (f64::INFINITY, f64::NEG_INFINITY);
    let mut br = ar;
    for i in 0..a.ordered_vertices.len().max(b.ordered_vertices.len()) {
        if let Some(&p) = a.ordered_vertices.get(i) {
            let v = dot(p, axis);
            ar = (ar.0.min(v), ar.1.max(v));
        }
        if let Some(&p) = b.ordered_vertices.get(i) {
            let v = dot(p, axis);
            br = (br.0.min(v), br.1.max(v));
        }
        if (ar.1 - br.0).min(br.1 - ar.0) >= best {
            return None;
        }
    }
    let ar = if ar.0 == 0.0 || ar.1 == 0.0 {
        project(a.vertices, axis)
    } else {
        ar
    };
    let br = if br.0 == 0.0 || br.1 == 0.0 {
        project(b.vertices, axis)
    } else {
        br
    };
    Some((ar, br))
}

// Exhaustive Rust baseline for preparation/cache optimization, not IVP parity.
#[cfg(test)]
fn uncached_convex_contact(
    a: &[V],
    faces_a: &[Triangle],
    b: &[V],
    faces_b: &[Triangle],
) -> Option<(V, V, f64)> {
    let center = |p: &[V]| scale(p.iter().copied().fold([0.0; 3], add), 1.0 / p.len() as f64);
    let direction = sub(center(a), center(b));
    let mut axes = Vec::new();
    let mut edges_a = Vec::new();
    let mut edges_b = Vec::new();
    for (faces, edges) in [(faces_a, &mut edges_a), (faces_b, &mut edges_b)] {
        for face in faces {
            axes.push(face.normal());
            for i in 0..3 {
                let edge = unit(sub(face.vertices[(i + 1) % 3], face.vertices[i]));
                if !edges.iter().any(|e: &V| dot(*e, edge).abs() > 0.999999) {
                    edges.push(edge);
                }
            }
        }
    }
    for a in edges_a {
        for &b in &edges_b {
            let v = cross(a, b);
            if length(v) > 1e-8 {
                axes.push(unit(v));
            }
        }
    }
    let mut best = f64::INFINITY;
    let mut normal = [0.0, 1.0, 0.0];
    for mut axis in axes {
        let range = |points: &[V]| {
            points
                .iter()
                .map(|p| dot(*p, axis))
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), v| {
                    (min.min(v), max.max(v))
                })
        };
        let (amin, amax) = range(a);
        let (bmin, bmax) = range(b);
        let penetration = (amax - bmin).min(bmax - amin);
        if penetration < -0.02 {
            return None;
        }
        if penetration < best {
            best = penetration;
            if dot(axis, direction) < 0.0 {
                axis = scale(axis, -1.0);
            }
            normal = axis;
        }
    }
    if !best.is_finite() {
        return None;
    }
    let min = a
        .iter()
        .map(|p| dot(*p, normal))
        .fold(f64::INFINITY, f64::min);
    let points: Vec<_> = a
        .iter()
        .copied()
        .filter(|p| dot(*p, normal) <= min + 0.03)
        .collect();
    let mut point = center(&points);
    if faces_b.len() == 1 {
        point = faces_b[0].closest(point);
    }
    Some((point, normal, best))
}

/// First root at which a moving point reaches a sphere. No hit is returned
/// for a separating overlap; existing overlaps are resolved by contact solve.
pub fn sphere_toi(offset: V, velocity: V, radius: f64, max_time: f64) -> Option<f64> {
    let a = dot(velocity, velocity);
    let b = dot(offset, velocity);
    let c = dot(offset, offset) - radius * radius;
    if a < 1e-20 || b >= 0.0 {
        return None;
    }
    if c <= 1e-10 {
        return Some(0.0);
    }
    let discriminant = b * b - a * c;
    if discriminant < 0.0 {
        return None;
    }
    let t = c / (-b + discriminant.sqrt());
    if t >= 0.0 && t <= max_time {
        Some(t)
    } else {
        None
    }
}

pub(super) fn physics_plane(triangle: &Triangle) -> V {
    physics_plane_refined(triangle, 4)
}
fn physics_plane_refined(triangle: &Triangle, refinements: usize) -> V {
    use crate::numerics::{load, store_double};
    let (raw, square) = plane_normal(triangle);
    let inverse = super::ccd::inverse_sqrt(square, refinements);
    raw.map(|v| store_double(load(v) * inverse))
}

pub(super) fn physics_planes(triangle: &Triangle) -> [V; 2] {
    use crate::numerics::{load, store_double};
    let (raw, square) = plane_normal(triangle);
    // calc_next_event_BF and its PF distance sampler use four and three
    // refinements respectively (0x1002b370 and 0x1002a9c0). The fourth
    // iteration starts from the unspilled PC64 result of the third.
    let fast = super::ccd::inverse_sqrt(square, 3);
    let full = super::ccd::refine_inverse_sqrt(fast, square * load(0.5));
    [full, fast].map(|inverse| raw.map(|v| store_double(load(v) * inverse)))
}

fn plane_normal(triangle: &Triangle) -> (V, crate::numerics::Extended) {
    use crate::numerics::{load, store_double};
    let a = sub(triangle.vertices[1], triangle.vertices[0]);
    let b = sub(triangle.vertices[2], triangle.vertices[0]);
    let raw = std::array::from_fn::<_, 3, _>(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        store_double((load(a[j]) * load(b[k])) - (load(a[k]) * load(b[j])))
    });
    let square = raw.map(load);
    let square = ((square[0] * square[0]) + (square[1] * square[1])) + (square[2] * square[2]);
    (raw, square)
}
fn plane_dot(a: V, b: V) -> crate::numerics::Extended {
    use crate::numerics::load;
    ((load(a[2]) * load(b[2])) + (load(a[1]) * load(b[1]))) + (load(a[0]) * load(b[0]))
}
pub fn triangle_toi(
    center: V,
    velocity: V,
    radius: f64,
    triangle: &Triangle,
    max_time: f64,
) -> Option<f64> {
    use crate::numerics::{load, store_double};
    let n = physics_plane(triangle);
    let distance = plane_dot(sub(center, triangle.vertices[0]), n);
    let vn = store_double(plane_dot(velocity, n));
    let mut best = max_time + 1.0;
    if vn.abs() > 1e-14 {
        for side in [-1.0, 1.0] {
            if side * vn >= 0.0 {
                continue;
            }
            let time = store_double((load(side * radius) - distance) / load(vn));
            if time >= 0.0 && time <= max_time {
                let point = sub(add(center, scale(velocity, time)), scale(n, side * radius));
                if length(sub(triangle.closest(point), point)) < 1e-7 {
                    best = best.min(time);
                }
            }
        }
    }
    if let Some(t) = triangle_edge_toi(center, velocity, radius, triangle, max_time) {
        best = best.min(t);
    }
    (best <= max_time).then_some(best)
}
pub(super) fn triangle_edge_toi(
    center: V,
    velocity: V,
    radius: f64,
    triangle: &Triangle,
    max_time: f64,
) -> Option<f64> {
    let mut best = max_time + 1.;
    for i in 0..3 {
        let a = triangle.vertices[i];
        let b = triangle.vertices[(i + 1) % 3];
        let edge = sub(b, a);
        let square = dot(edge, edge);
        let offset = sub(center, a);
        let projected_offset = sub(offset, scale(edge, dot(offset, edge) / square));
        let projected_velocity = sub(velocity, scale(edge, dot(velocity, edge) / square));
        if let Some(t) = sphere_toi(projected_offset, projected_velocity, radius, max_time) {
            let along = dot(add(offset, scale(velocity, t)), edge) / square;
            if (0.0..=1.0).contains(&along) {
                best = best.min(t);
            }
        }
        if let Some(t) = sphere_toi(offset, velocity, radius, max_time) {
            best = best.min(t);
        }
    }
    (best <= max_time).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hull_filter_keeps_touching_triangles_and_rejects_separated_edges() {
        let pose = ([0.; 3], rotation([0., 0., 0., 1.]));
        let bounds = Aabb {
            min: [-1.; 3],
            max: [1.; 3],
        };
        let filter = HullTriangleFilter::new(bounds, pose, pose, 0.);
        let diagonal = |d| Triangle {
            vertices: [[d, 0., 0.], [0., d, 0.], [d, d, 0.]],
            feature: 0,
        };
        // Same plane, overlapping AABBs. Only an edge axis separates them.
        assert!(!filter.separates(&diagonal(2.)));
        assert!(filter.separates(&diagonal(2.1)));
        // All projections on box axes overlap. Only the triangle normal
        // distinguishes a plane through the corner from a separated one.
        let plane = |d| Triangle {
            vertices: [[d, 0., 0.], [0., d, 0.], [0., 0., d]],
            feature: 0,
        };
        assert!(!filter.separates(&plane(3.)));
        assert!(filter.separates(&plane(3.5)));
        assert!(!filter.separates(&Triangle {
            vertices: [[1., 0., 0.]; 3],
            feature: 0
        }));
    }

    #[test]
    fn hull_filter_uses_relative_poses_and_keeps_the_contact_shell() {
        let bounds = Aabb {
            min: [0., -0.1, -0.1],
            max: [2., 0.1, 0.1],
        };
        let turn = [[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]];
        let hull = ([10., 4., 0.], turn);
        let surface = ([9., 5., 0.], rotation([0., 0., 0., 1.]));
        let filter = HullTriangleFilter::new(bounds, hull, surface, 0.045);
        let triangle = |x| Triangle {
            vertices: [[x, -1., 0.], [x, 1., 0.], [x, 0., 1.]],
            feature: 1,
        };
        assert!(!filter.separates(&triangle(1.145)));
        assert!(filter.separates(&triangle(1.25)));
    }

    #[test]
    fn persistent_feature_queries_match_filtered_mesh_traversal() {
        // Reverse the spatial order so a dense feature id is not a BVH index.
        let vertices: Vec<V> = (0..16)
            .rev()
            .flat_map(|x| {
                let x = f64::from(x);
                [[x, 0., 0.], [x, 1., 0.], [x, 0., 1.]]
            })
            .collect();
        let faces: Vec<_> = (0..16).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect();
        let mesh = CollisionMesh::new(&vertices, &faces).unwrap();
        let mut image = mesh.image();
        image.triangles[0].feature = u32::MAX;
        image.triangles[15].feature = u32::MAX;
        for mesh in [mesh, CollisionMesh::from_image(image).unwrap()] {
            for bounds in [mesh.bounds, Aabb::point([0.; 3]).expanded(3.)] {
                for feature in (0..=16).chain([u32::MAX]) {
                    let mut expected = Vec::new();
                    mesh.query_each(bounds, &mut |t| {
                        if t.feature == feature {
                            expected.push(t.vertices);
                        }
                    });
                    let mut actual = Vec::new();
                    mesh.query_feature(bounds, feature, &mut |t| actual.push(t.vertices));
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn terminal_geometry_reuses_only_the_same_vertex_bits() {
        let mesh =
            CollisionMesh::new(&[[0.; 3], [1., 0., 0.], [0., 1., 0.]], &[[0, 1, 2]]).unwrap();
        let mut triangle = mesh.triangles()[0];
        let original = mesh.terminal_geometry(&triangle).unwrap();
        assert!(std::ptr::eq(
            original,
            mesh.terminal_geometry(&triangle).unwrap()
        ));
        triangle.vertices[0][0] = -0.;
        assert!(mesh.terminal_geometry(&triangle).is_none());
    }

    #[test]
    fn terminal_admission_uses_the_quantized_box_outside_the_triangle_aabb() {
        // Retail 0x1000b950 returns this ledge: the stored radius is
        // 1.4142135381698608, with extent bytes [177, 1, 177]. In particular
        // a flat triangle's compact box still has a nonzero Y extent.
        let mesh =
            CollisionMesh::new(&[[0., 0., 0.], [2., 0., 0.], [0., 0., 2.]], &[[0, 1, 2]]).unwrap();
        let center = [1., 0.004, 1.];
        let radius = 0.0001;
        let mut geometric = Vec::new();
        mesh.query(Aabb::point(center).expanded(radius), &mut geometric);
        assert!(geometric.is_empty());
        assert_eq!(
            mesh.query_terminal_sphere(center, radius)
                .iter()
                .map(|t| t.feature)
                .collect::<Vec<_>>(),
            [0]
        );
        assert!(
            mesh.query_terminal_sphere([1., 0.006, 1.], radius)
                .is_empty()
        );
    }

    #[test]
    fn prepared_edges_match_full_scan_at_varied_poses() {
        let points = (0..128)
            .map(|i| {
                let y = 1. - 2. * (i as f64 + 0.5) / 128.;
                let radius = (1. - y * y).sqrt();
                let angle = i as f64 * 2.399963229728653;
                [radius * angle.cos(), y, radius * angle.sin()]
            })
            .collect::<Vec<_>>();
        let mesh = CollisionMesh::convex(&points).unwrap();
        for case in 0..192 {
            let mut q = [0., 0., 0., 1.];
            rotate(&mut q, [0.3, 0.7, -0.2], case as f64 * 0.173);
            let r = rotation(q);
            let magnitude = [0., 1e-15, 1., 1000., 1e8, 1e12, 1e50, 1e101][case % 8];
            let origin = [magnitude, -magnitude * 0.71, magnitude * 0.13];
            let point = |v| add(origin, transform(r, v));
            let vertices = mesh.vertices.iter().copied().map(point).collect::<Vec<_>>();
            let faces = mesh
                .triangles()
                .iter()
                .map(|f| Triangle {
                    vertices: f.vertices.map(point),
                    feature: f.feature,
                })
                .collect::<Vec<_>>();
            let prepared = ConvexQuery::new(&vertices, &faces);
            let mut reference_edges: Vec<V> = Vec::new();
            for face in &faces {
                for i in 0..3 {
                    let edge = unit(sub(face.vertices[(i + 1) % 3], face.vertices[i]));
                    if !reference_edges
                        .iter()
                        .any(|&e| dot(e, edge).abs() > 0.999999)
                    {
                        reference_edges.push(edge);
                    }
                }
            }
            assert_eq!(
                prepared
                    .edges
                    .iter()
                    .map(|v| v.map(f64::to_bits))
                    .collect::<Vec<_>>(),
                reference_edges
                    .iter()
                    .map(|v| v.map(f64::to_bits))
                    .collect::<Vec<_>>(),
                "edge pose {case}"
            );
        }
    }

    #[test]
    fn prepared_sat_matches_uncached_contacts_bit_for_bit() {
        let mut state = 123456789u32;
        let mut random = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(state) / f64::from(u32::MAX) * 2.0 - 1.0
        };
        let mut points: Vec<_> = (0..40).map(|_| [random(), random(), random()]).collect();
        points.push([0.0; 3]); // Preserve unused interior points and their order.
        let hull = CollisionMesh::convex(&points).unwrap();
        let prepared = ConvexQuery::new(&hull.vertices, hull.triangles());
        let bits = |contact: Option<(V, V, f64)>| {
            contact.map(|(p, n, d)| (p.map(f64::to_bits), n.map(f64::to_bits), d.to_bits()))
        };
        let mut hits = 0;
        let mut misses = 0;
        for case in 0..2048 {
            let offset = [random() * 2.0, random() * 2.0, random() * 2.0];
            let vertices: Vec<_> = if case % 2 == 0 {
                (0..3)
                    .map(|_| add(offset, [random(), random(), random()]))
                    .collect()
            } else {
                hull.vertices.iter().map(|p| add(*p, offset)).collect()
            };
            let faces: Vec<_> = if case % 2 == 0 {
                vec![Triangle {
                    vertices: [vertices[0], vertices[1], vertices[2]],
                    feature: 0,
                }]
            } else {
                hull.triangles()
                    .iter()
                    .map(|f| Triangle {
                        vertices: f.vertices.map(|p| add(p, offset)),
                        feature: f.feature,
                    })
                    .collect()
            };
            let expected =
                uncached_convex_contact(&hull.vertices, hull.triangles(), &vertices, &faces);
            let actual = prepared.contact(&ConvexQuery::new(&vertices, &faces));
            if actual.is_some() {
                hits += 1;
            } else {
                misses += 1;
            }
            assert_eq!(bits(actual), bits(expected), "SAT case {case}");
        }
        assert!(hits > 100 && misses > 100, "hits={hits}, misses={misses}");
    }

    #[test]
    fn qbvh_matches_exact_binary_bvh_in_identical_order() {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let grid = 12usize;
        for y in 0..=grid {
            for x in 0..=grid {
                let xf = x as f64 * 1.123_456_789_012_345;
                let yf = y as f64 * 0.987_654_321_098_765;
                let zf = ((x * 7 + y * 13) % 11) as f64 * 0.17;
                vertices.push([xf, zf, yf]);
            }
        }
        let stride = grid + 1;
        for y in 0..grid {
            for x in 0..grid {
                let i = (y * stride + x) as u16;
                indices.push([i, i + 1, i + stride as u16]);
                indices.push([i + 1, i + stride as u16 + 1, i + stride as u16]);
            }
        }
        let mesh = CollisionMesh::new(&vertices, &indices).unwrap();
        assert!(!mesh.qbvh.is_empty());
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed as f64) / (u64::MAX as f64)
        };
        for _ in 0..500 {
            let cx = next() * 14.0 - 1.0;
            let cy = next() * 2.5 - 0.5;
            let cz = next() * 13.0 - 1.0;
            let rx = next() * 2.0 + 1e-7;
            let ry = next() * 1.0 + 1e-7;
            let rz = next() * 2.0 + 1e-7;
            let query = Aabb {
                min: [cx - rx, cy - ry, cz - rz],
                max: [cx + rx, cy + ry, cz + rz],
            };
            let mut exact = Vec::new();
            mesh.query_node_exact(0, query, &mut exact);
            let mut fast = Vec::new();
            mesh.query(query, &mut fast);
            let exact_ids: Vec<u32> = exact.iter().map(|t| t.feature).collect();
            let fast_ids: Vec<u32> = fast.iter().map(|t| t.feature).collect();
            assert_eq!(fast_ids, exact_ids);
        }
    }

    #[test]
    fn compact_leaf_from_bounds_matches_extended_bit_for_bit() {
        let mut seed = 0xfeed_face_cafe_babe_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed as f64) / (u64::MAX as f64)
        };
        let cases = [
            // Flat horizontal floor triangle bounds
            Aabb {
                min: [-10.0, 2.5, -10.0],
                max: [10.0, 2.5, 10.0],
            },
            // Axis-aligned segment (hits q == 250.0 exact boundary)
            Aabb {
                min: [1.0, 2.0, 3.0],
                max: [5.0, 2.0, 3.0],
            },
            // Degenerate point
            Aabb {
                min: [3.0, 4.0, 5.0],
                max: [3.0, 4.0, 5.0],
            },
            // Near-cancellation large coordinates
            Aabb {
                min: [1000.0, -500.0, 250.0],
                max: [1000.001, -499.999, 250.002],
            },
        ];
        for bounds in cases {
            let fast = CompactLeaf::from_bounds(bounds);
            let slow = CompactLeaf::from_bounds_slow(bounds);
            assert_eq!(fast.center.map(f32::to_bits), slow.center.map(f32::to_bits));
            assert_eq!(fast.radius.to_bits(), slow.radius.to_bits());
            assert_eq!(fast.extent.map(f64::to_bits), slow.extent.map(f64::to_bits));
        }
        for i in 0..3000 {
            let mut min = [0.0; 3];
            let mut max = [0.0; 3];
            for axis in 0..3 {
                let base = (next() - 0.5) * 200.0;
                let span = if i % 5 == 0 && axis == i % 3 {
                    0.0
                } else {
                    next() * 20.0
                };
                min[axis] = base;
                max[axis] = base + span;
            }
            let bounds = Aabb { min, max };
            let fast = CompactLeaf::from_bounds(bounds);
            let slow = CompactLeaf::from_bounds_slow(bounds);
            assert_eq!(fast.center.map(f32::to_bits), slow.center.map(f32::to_bits));
            assert_eq!(fast.radius.to_bits(), slow.radius.to_bits());
            assert_eq!(fast.extent.map(f64::to_bits), slow.extent.map(f64::to_bits));
        }
    }
}
