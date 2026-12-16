//! Directed closest-feature walks. Flat minima retain the incoming features.
use super::{
    Body,
    collision::{CollisionMesh, Triangle},
    math::*,
    polyhedron::{Closest, Feature},
};
use crate::numerics::Extended;
use crate::numerics::{
    add as wide_add, load, mul, spill_double, store_double, store_single, sub as wide_sub,
};
use crate::numerics::{sub_double, sub_double_spilled};
use std::{
    cell::{Cell, OnceCell, UnsafeCell},
    collections::BTreeMap,
    mem::MaybeUninit,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Handle {
    pub kind: u8,
    pub edge: usize,
    pub first: bool,
}

impl Handle {
    // Contact keys ignore edge direction but distinguish the two sides of a triangle.
    fn region(self, edges: &[(usize, usize, usize)], face: impl FnOnce() -> u64) -> u64 {
        let (a, b, _) = edges[self.edge];
        match self.kind {
            0 => a as u64,
            1 => (1 << 62) | ((a.min(b) as u64) << 16) | a.max(b) as u64,
            _ => (2 << 62) | face(),
        }
    }

    pub(super) fn hull_region(self, hull: &CollisionMesh) -> u64 {
        let topology = hull.hull_topology();
        self.region(&topology.edges, || {
            u64::from(topology.face_features[self.edge / 3])
        })
    }

    pub(super) fn triangle_region(self, triangle: &Triangle) -> u64 {
        self.region(&TERMINAL_EDGES, || {
            (u64::from(self.edge >= 3) << 61) | u64::from(triangle.feature)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edge {
    side: usize,
    index: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    PP(Edge, Edge),
    PK(Edge, Edge),
    PF(Edge, Edge),
    KK(Edge, Edge),
    FF(Edge, Edge),
}

type LoopFeature = (usize, usize, u8);

struct LoopCheck {
    unchecked: u8,
    seen: Vec<[LoopFeature; 2]>,
}

impl LoopCheck {
    fn new(invalid: bool) -> Self {
        // recalc_mindist starts at 20 (0x100199a1). Rechecking an
        // invalid mindist starts at zero (0x1001985d).
        Self {
            unchecked: if invalid { 0 } else { 20 },
            seen: Vec::new(),
        }
    }

    #[inline]
    fn repeated(&mut self, frames: &[Frame<'_>; 2], features: [(Edge, u8); 2]) -> bool {
        if self.unchecked != 0 {
            self.unchecked -= 1;
            return false;
        }
        self.record(frames, features)
    }

    #[cold]
    fn record(&mut self, frames: &[Frame<'_>; 2], features: [(Edge, u8); 2]) -> bool {
        // check_loop_hash (0x100196f0) compares an unordered pair of
        // directed edges with their statuses. A terminal triangle's
        // edge table is shared in Rust, so identify its backing points.
        let mut key = features.map(|(edge, status)| {
            let points = frames[edge.side].topology.points.as_ptr();
            (points as usize, edge.index, status)
        });
        if key[0] < key[1] {
            key.swap(0, 1);
        }
        if self.seen.len() == 256 || self.seen.iter().rev().any(|saved| *saved == key) {
            return true;
        }
        self.seen.push(key);
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryFailure {
    Intrusion(Option<[Handle; 2]>),
    Backside,
}
#[derive(Debug, Clone)]
pub(super) struct Topology {
    points: Vec<V>,
    edges: Vec<(usize, usize, usize)>,
    face_features: Box<[u32]>,
    pierces: Vec<usize>,
    face_checks: Box<[FaceChecks]>,
    edge_cache: Box<[EdgeCache]>,
}

const TERMINAL_EDGES: [(usize, usize, usize); 6] = [
    (0, 1, 3),
    (1, 2, 5),
    (2, 0, 4),
    (1, 0, 0),
    (0, 2, 2),
    (2, 1, 1),
];

fn next_edge(e: usize) -> usize {
    e / 3 * 3 + (e + 1) % 3
}

fn prev_edge(e: usize) -> usize {
    e / 3 * 3 + (e + 2) % 3
}

fn edge_points(points: &[V], edges: &[(usize, usize, usize)], edge: usize) -> [V; 2] {
    [points[edges[edge].0], points[edges[edge].1]]
}

fn face_points(points: &[V], edges: &[(usize, usize, usize)], edge: usize) -> [V; 3] {
    [edge, next_edge(edge), prev_edge(edge)].map(|e| points[edges[e].0])
}

fn compute_edge_side_planes(
    points: &[V],
    edges: &[(usize, usize, usize)],
    edge: usize,
) -> EdgeSidePlanes {
    // Leave_PK forms both unnormalized planes from K's first vertex
    // (0x10032eec–0x10033031). The neighboring triangle reverses K.
    let [start, end] = edge_points(points, edges, edge);
    let corner = |e| points[edges[prev_edge(e)].0];
    let step = |point| difference_double(point, start);
    let direction = step(end);
    let wide = [
        compact_cross(direction, step(corner(edge))),
        compact_cross(step(corner(edges[edge].2)), direction),
    ];
    let double = wide.map(|v| v.map(store_double));
    EdgeSidePlanes { wide, double }
}

fn compute_directed_face(
    points: &[V],
    edges: &[(usize, usize, usize)],
    edge: usize,
) -> DirectedFace {
    // The normal depends on the directed local vertices alone
    // (0x10021280 and 0x10031c92–0x10031cb9).
    let normal = compact_face_normal(face_points(points, edges, edge));
    let square = store_single(dot_ordered(normal, normal, [0, 2, 1]));
    let inverse_length = spill_double(super::ccd::inverse_sqrt(load(f64::from(square)), 3));
    DirectedFace {
        normal,
        normal_f64: normal.map(store_double),
        inverse_length,
    }
}

fn compute_normalized_edge_direction(
    points: &[V],
    edges: &[(usize, usize, usize)],
    edge: usize,
) -> V {
    // calc_next_event_KK writes all three local differences as f64,
    // then calls fast_normize (0x1002b7a7–0x1002b84e).
    let [start, end] = edge_points(points, edges, edge);
    normalize_compact_vector(difference_double(end, start)).map(store_double)
}

fn compute_point_pair_sector_edge(
    points: &[V],
    edges: &[(usize, usize, usize)],
    edge: usize,
) -> PointPairSectorEdge {
    let [start, end] = edge_points(points, edges, edge);
    let [x, y, z] = difference_wide(end, start);
    // calc_next_event_PP (0x1002c10f–0x1002c15e) reloads X for
    // the squared length and adds X and Z before Y. It writes
    // independent f64 and f32 copies of the same x87 result.
    let d = [spill_double(x), y, z];
    let square = dot_ordered(d, d, [0, 2, 1]);
    let inverse = super::ccd::inverse_sqrt(load(f64::from(store_single(square))), 3);
    PointPairSectorEdge {
        axis: d.map(|axis| store_double(mul(spill_double(axis), inverse))),
        square: store_double(square),
        inverse,
    }
}

fn compute_gradient_scales(
    points: &[V],
    edges: &[(usize, usize, usize)],
    edge: usize,
) -> GradientScales {
    let [target, origin] = edge_points(points, edges, edge);
    let step = difference_wide(target, origin);
    // p_minimize_PP (0x1003264d–0x100326c9) normalizes the positive
    // gradient using the f32 squared length of this incoming edge.
    let point_sq = store_single(dot_ordered(step, step, [2, 1, 0]));
    let point = super::ccd::inverse_sqrt(load(f64::from(point_sq)), 3);
    // Leave_PF stores Z as f64 only before the squared length (0x1003117f–0x100311d4).
    let face_step = [step[0], step[1], spill_double(step[2])];
    let face_sq = store_single(dot_ordered(face_step, face_step, [0, 1, 2]));
    let face = super::ccd::inverse_sqrt(load(f64::from(face_sq)), 3);
    // calc_next_event_PF (0x1002b1e4–0x1002b245) spills Y before squaring.
    let pf_step = difference_wide(origin, target);
    let pf_edge = [pf_step[0], spill_double(pf_step[1]), pf_step[2]];
    let pf_sq = store_single(dot_ordered(pf_edge, pf_edge, [0, 1, 2]));
    let point_face = super::ccd::inverse_sqrt(load(f64::from(pf_sq)), 3);
    GradientScales {
        point,
        face,
        point_face,
    }
}

#[derive(Debug, Clone)]
struct EdgeCache {
    plane: FacePlane,
    face: DirectedFace,
    gradients: GradientScales,
    distance: EdgeDistance,
    side_planes: EdgeSidePlanes,
    normalized_direction: V,
    point_pair_sector: PointPairSectorEdge,
}

impl EdgeCache {
    fn new(points: &[V], edges: &[(usize, usize, usize)], edge: usize) -> Self {
        let face = compute_directed_face(points, edges, edge);
        let plane = FacePlane::new(face.normal, points[edges[edge].0]);
        Self {
            plane,
            face,
            gradients: compute_gradient_scales(points, edges, edge),
            distance: EdgeDistance::new(edge_points(points, edges, edge)),
            side_planes: compute_edge_side_planes(points, edges, edge),
            normalized_direction: compute_normalized_edge_direction(points, edges, edge),
            point_pair_sector: compute_point_pair_sector_edge(points, edges, edge),
        }
    }
}

impl Topology {
    pub fn hull(mesh: &CollisionMesh) -> Self {
        let mut faces = mesh.triangles().to_vec();
        faces.sort_by_key(|t| t.feature);
        let mut edges = Vec::new();
        let mut directed = BTreeMap::new();
        for face in &faces {
            for i in 0..3 {
                let a = mesh
                    .vertices
                    .iter()
                    .position(|p| *p == face.vertices[i])
                    .unwrap();
                let b = mesh
                    .vertices
                    .iter()
                    .position(|p| *p == face.vertices[(i + 1) % 3])
                    .unwrap();
                directed.insert((a, b), edges.len());
                edges.push((a, b, 0));
            }
        }
        for edge in &mut edges {
            edge.2 = directed[&(edge.1, edge.0)];
        }
        let mut pierces = vec![usize::MAX; edges.len() / 3];
        let normals: Vec<_> = (0..pierces.len())
            .map(|face| {
                let point = |i: usize| mesh.vertices[edges[3 * face + i].0];
                norm(cross(sub(point(1), point(0)), sub(point(2), point(0))), 3)
            })
            .collect();
        for i in 0..pierces.len() {
            if pierces[i] != usize::MAX {
                continue;
            }
            let mut best = 0.;
            let mut selected = i;
            for (j, &normal) in normals.iter().enumerate() {
                let score = dot_wide(normals[i], normal);
                if score < best {
                    best = score;
                    selected = j;
                }
            }
            pierces[i] = selected;
            pierces[selected] = i;
        }
        let points = mesh.vertices.clone();
        let face_checks = (0..pierces.len())
            .map(|face| FaceChecks::new(face_points(&points, &edges, face * 3)))
            .collect();
        let edge_cache = (0..edges.len())
            .map(|edge| EdgeCache::new(&points, &edges, edge))
            .collect();
        Self {
            points,
            edges,
            face_features: faces.iter().map(|face| face.feature).collect(),
            pierces,
            face_checks,
            edge_cache,
        }
    }

    pub fn view(&self) -> TopologyView<'_> {
        TopologyView {
            points: &self.points,
            edges: &self.edges,
            pierces: &self.pierces,
            face_checks: &self.face_checks,
            edge_cache: &self.edge_cache,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TopologyView<'a> {
    points: &'a [V],
    edges: &'a [(usize, usize, usize)],
    pierces: &'a [usize],
    face_checks: &'a [FaceChecks],
    edge_cache: &'a [EdgeCache],
}

impl<'a> TopologyView<'a> {
    #[cfg(test)]
    fn triangle(triangle: &'a Triangle) -> Self {
        Self::terminal(triangle, None)
    }

    pub(super) fn terminal(triangle: &'a Triangle, geometry: Option<&'a TriangleGeometry>) -> Self {
        // Two directed faces of one terminal ledge. The pivot and opposite
        // edges are constant, so only the points need to come from the mesh.
        Self {
            points: &triangle.vertices,
            edges: &TERMINAL_EDGES,
            pierces: &[1, 0],
            face_checks: geometry.map_or(&[], |g| g.face_checks.as_slice()),
            edge_cache: geometry.map_or(&[], |g| g.edge_cache.as_slice()),
        }
    }
    fn next(&self, e: usize) -> usize {
        next_edge(e)
    }
    pub(super) fn edge_vertices(&self, edge: usize) -> [V; 2] {
        edge_points(self.points, self.edges, edge)
    }
    fn with_edge_distance<T>(
        &self,
        edge: usize,
        use_distance: impl FnOnce(&EdgeDistance) -> T,
    ) -> T {
        // The direction and reciprocal in quad_dist_edge_to_point_K_space
        // read only the edge's local vertices (0x10021420–0x1002151f).
        match self.edge_cache.get(edge) {
            Some(cached) => use_distance(&cached.distance),
            None => use_distance(&EdgeDistance::new(self.edge_vertices(edge))),
        }
    }
    fn with_edge_side_planes<T>(
        &self,
        edge: usize,
        use_planes: impl FnOnce(&EdgeSidePlanes) -> T,
    ) -> T {
        match self.edge_cache.get(edge) {
            Some(cached) => use_planes(&cached.side_planes),
            None => use_planes(&compute_edge_side_planes(self.points, self.edges, edge)),
        }
    }
    fn face(&self, edge: usize) -> [V; 3] {
        face_points(self.points, self.edges, edge)
    }

    pub(super) fn normalized_edge_direction(&self, edge: usize) -> V {
        match self.edge_cache.get(edge) {
            Some(cached) => cached.normalized_direction,
            None => compute_normalized_edge_direction(self.points, self.edges, edge),
        }
    }

    pub(super) fn edge_faces(&self, edge: usize) -> [[V; 3]; 2] {
        [edge, self.opposite(edge)].map(|edge| self.face(edge))
    }

    pub(super) fn edge_face_normals(&self, edge: usize) -> [V; 2] {
        // calc_next_event_KK checks the opposing side before the directed
        // side, using calc_hesse_vec_object_not_normized and fast_normize
        // for each adjacent face (0x1002bc5f–0x1002bc6e).
        [self.opposite(edge), edge].map(|edge| self.face_normal(edge))
    }

    pub(super) fn face_normal(&self, edge: usize) -> V {
        self.with_face_plane(edge, |plane| plane.normal)
    }

    fn cached_directed_face(&self, edge: usize) -> Option<&DirectedFace> {
        self.edge_cache.get(edge).map(|cached| &cached.face)
    }

    fn with_face_plane<T>(&self, edge: usize, use_plane: impl FnOnce(&FacePlane) -> T) -> T {
        match self.edge_cache.get(edge) {
            Some(cached) => use_plane(&cached.plane),
            None => {
                let normal = compact_face_normal(self.face(edge));
                use_plane(&FacePlane::new(normal, self.points[self.edges[edge].0]))
            }
        }
    }
    pub(super) fn point_sector_edges(&self, edge: usize) -> impl Iterator<Item = usize> {
        let first = self.opposite(self.prev(edge));
        std::iter::successors(Some(first), move |&current| {
            (current != edge).then(|| self.opposite(self.prev(current)))
        })
    }

    pub(super) fn point_pair_sector_edge(&self, edge: usize) -> PointPairSectorEdge {
        match self.edge_cache.get(edge) {
            Some(cached) => cached.point_pair_sector,
            None => compute_point_pair_sector_edge(self.points, self.edges, edge),
        }
    }

    fn prev(&self, e: usize) -> usize {
        prev_edge(e)
    }
    fn opposite(&self, e: usize) -> usize {
        self.edges[e].2
    }
    fn neighbors(&self, edge: usize) -> impl Iterator<Item = usize> {
        let end = self.prev(edge);
        let first = (self.edges.len() != 1).then(|| self.prev(self.opposite(end)));
        std::iter::successors(first, move |&current| {
            (current != end).then(|| self.prev(self.opposite(current)))
        })
        .take(self.edges.len())
    }

    pub(super) fn point_face_gradient_scale(&self, incident: usize) -> Option<Extended> {
        self.edge_cache.get(incident).map(|cached| cached.gradients.point_face)
    }

    fn point_gradient_scale(&self, neighbor: usize) -> Extended {
        match self.edge_cache.get(neighbor) {
            Some(cached) => cached.gradients.point,
            None => {
                let [target, origin] = self.edge_vertices(neighbor);
                let step = difference_wide(target, origin);
                let square = store_single(dot_ordered(step, step, [2, 1, 0]));
                super::ccd::inverse_sqrt(load(f64::from(square)), 3)
            }
        }
    }

    fn face_neighbor_gradient(
        &self,
        neighbor: usize,
        direction_f64: V,
        direction_wide: &mut Option<[Extended; 3]>,
    ) -> Option<Extended> {
        // Leave_PF keeps all three vertex differences wide through the
        // first projection. It stores Z as f64 only before the squared
        // length (0x1003117f–0x100311d4).
        let [target, origin] = self.edge_vertices(neighbor);
        let s0 = target[0] - origin[0];
        let s1 = target[1] - origin[1];
        let s2 = target[2] - origin[2];
        let p2 = s2 * direction_f64[2];
        let p1 = s1 * direction_f64[1];
        let p0 = s0 * direction_f64[0];
        let proj = (p2 + p1) + p0;
        let mag = p2.abs() + p1.abs() + p0.abs();
        if proj.is_finite() && mag.is_finite() && proj > mag * (16. * f64::EPSILON) + 1e-100 {
            return None;
        }
        let direction = *direction_wide.get_or_insert_with(|| direction_f64.map(load));
        let step = difference_wide(target, origin);
        let projection = dot_ordered(step, direction, [2, 1, 0]);
        if projection >= load(0.) {
            return None;
        }
        let scale = match self.edge_cache.get(neighbor) {
            Some(cached) => cached.gradients.face,
            None => {
                let step = [step[0], step[1], spill_double(step[2])];
                let square = store_single(dot_ordered(step, step, [0, 1, 2]));
                super::ccd::inverse_sqrt(load(f64::from(square)), 3)
            }
        };
        Some(mul(spill_double(projection), scale))
    }
}

#[derive(Debug, Clone, Copy)]
struct GradientScales {
    point: Extended,
    face: Extended,
    point_face: Extended,
}

#[derive(Debug, Clone)]
struct EdgeSidePlanes {
    wide: [[Extended; 3]; 2],
    double: [V; 2],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PointPairSectorEdge {
    pub axis: V,
    pub square: f64,
    pub inverse: Extended,
}

#[derive(Debug, Clone, Copy)]
struct DirectedFace {
    normal: [Extended; 3],
    normal_f64: V,
    inverse_length: Extended,
}

// These coefficients read only the compact ledge's local vertices
// (calc_unscaled_qr_vals_F_space at 0x10020ad0 and the PF/PP walks).
// Precomputed once inside the terminal triangle's single outer `OnceLock`.
#[derive(Debug, Clone)]
pub(super) struct TriangleGeometry {
    face_checks: [FaceChecks; 2],
    edge_cache: [EdgeCache; 6],
}

impl TriangleGeometry {
    pub(super) fn new(vertices: [V; 3]) -> Self {
        let face_checks = std::array::from_fn(|face| {
            FaceChecks::new(face_points(&vertices, &TERMINAL_EDGES, face * 3))
        });
        let edge_cache =
            std::array::from_fn(|edge| EdgeCache::new(&vertices, &TERMINAL_EDGES, edge));
        Self {
            face_checks,
            edge_cache,
        }
    }
}

#[derive(Debug, Clone)]
struct FaceChecks {
    origin: V,
    double_edges: [V; 2],
    double_gram: [f64; 4],
    bounded_coefficients: bool,
    q: [Extended; 3],
    r: [Extended; 3],
    qq: Extended,
    rr: Extended,
    qr: Extended,
    determinant: Extended,
}

impl FaceChecks {
    fn new([a, b, c]: [V; 3]) -> Self {
        let q = difference_wide(a, b);
        let r = difference_wide(c, b);
        let qq = spill_double(dot_ordered(q, q, [2, 0, 1]));
        let rr = spill_double(dot_ordered(r, r, [2, 1, 0]));
        let qr = spill_double(dot_ordered(r, q, [2, 1, 0]));
        let determinant = spill_double(wide_sub(mul(qq, rr), mul(qr, qr)));
        let double_edges = [q.map(store_double), r.map(store_double)];
        let double_gram = [qq, rr, qr, determinant].map(store_double);
        Self {
            origin: b,
            bounded_coefficients: double_gram
                .iter()
                .chain(double_edges.iter().flatten())
                .all(|n| n.abs() < 1e100),
            double_edges,
            double_gram,
            q,
            r: r.map(spill_double),
            qq,
            rr,
            qr,
            determinant,
        }
    }
}

#[derive(Debug, Clone)]
struct FacePlane {
    normal: V,
    baseline: Extended,
    baseline_f64: f64,
}

impl FacePlane {
    fn new(normal: [Extended; 3], origin: V) -> Self {
        let normal = normalize_compact_vector(normal);
        let baseline = dot_ordered(origin.map(load), normal, [1, 2, 0]);
        Self {
            normal: normal.map(store_double),
            baseline,
            baseline_f64: store_double(baseline),
        }
    }
}

struct HessePlane {
    normal: [Extended; 3],
    offset: Extended,
}

impl HessePlane {
    fn new([start, next, previous]: [V; 3]) -> Self {
        // calc_hesse_object calls the float-point Hesse constructor
        // (0x1000e680). It stores the next displacement, then uses the
        // wide Z component in the offset before scaling all four fields.
        let [x, y, z] = cross_wide(
            difference_double(next, start),
            difference_wide(previous, start),
        );
        let normal = [spill_double(x), spill_double(y), z];
        let offset = spill_double(-dot_ordered(normal, start.map(load), [2, 1, 0]));
        let normal = normal.map(spill_double);
        let square = dot_ordered(normal, normal, [0, 1, 2]);
        let scale = load(1.) / crate::numerics::square_root(square);
        Self {
            normal: normal.map(|axis| spill_double(mul(axis, scale))),
            offset: spill_double(mul(offset, scale)),
        }
    }

    fn squared_distance(&self, point: V) -> Extended {
        // p_minimize_FF reads the normalized f64 plane (0x10019c4d–0x10019c78).
        let height = wide_add(
            dot_ordered(self.normal, point.map(load), [2, 1, 0]),
            self.offset,
        );
        mul(height, height)
    }
}

struct QueryFrameCache {
    vertex_mask: Cell<u8>,
    vertices: UnsafeCell<[MaybeUninit<(usize, V)>; 8]>,
    expanded_pose: OnceCell<ExpandedPose>,
    signed_diagonal: bool,
}

impl QueryFrameCache {
    #[inline]
    fn new(signed_diagonal: bool) -> Self {
        Self {
            vertex_mask: Cell::new(0),
            vertices: UnsafeCell::new([const { MaybeUninit::uninit() }; 8]),
            expanded_pose: OnceCell::new(),
            signed_diagonal,
        }
    }

    #[inline]
    fn get_vertex(&self, vertex: usize) -> Option<V> {
        let slot = vertex & 7;
        if (self.vertex_mask.get() & (1u8 << slot)) != 0 {
            // SAFETY: bit `slot` is only set after writing a valid `(usize, V)` into `slot`,
            // and `QueryFrameCache` is strictly stack-local within `query_topologies`.
            let (index, point) = unsafe { (*self.vertices.get())[slot].assume_init() };
            if index == vertex {
                return Some(point);
            }
        }
        None
    }

    #[inline]
    fn set_vertex(&self, vertex: usize, point: V) {
        let slot = vertex & 7;
        // SAFETY: no reference into `self.vertices` is live across this write.
        unsafe {
            (*self.vertices.get())[slot].write((vertex, point));
        }
        self.vertex_mask.set(self.vertex_mask.get() | (1u8 << slot));
    }
}

struct ExpandedPose {
    origin: [Extended; 3],
    rotation: [[Extended; 3]; 3],
}

struct Frame<'a> {
    origin: V,
    topology: TopologyView<'a>,
    rotation: M,
    // Attached only to the immutable pose pair created for one feature walk.
    other_space: Option<&'a QueryFrameCache>,
}

struct EdgeProjection {
    direction: [Extended; 3],
    lot: [Extended; 3],
    inverse_edge_square: Extended,
    square: Extended,
}

#[derive(Debug, PartialEq)]
enum PointEdgeCase {
    Face(usize),
    Backside,
    Edge([Extended; 3]),
}

impl EdgeProjection {
    fn has_separation(&self) -> bool {
        self.square > load(1e-19)
    }

    fn lot_in_world(&self, frame: &Frame<'_>) -> V {
        if self.has_separation() {
            frame.native_vector(
                compact_cross(self.direction, self.lot).map(store_double),
                false,
            )
        } else {
            // The zero-gap branch keeps the original cross product in Lot2.
            self.lot.map(store_double)
        }
    }

    fn halfspace(&self, lot_in_world: V) -> (f32, V) {
        if !self.has_separation() {
            // calc_an_orthogonal (0x1000f870) rotates the largest
            // component into its preceding axis before taking the cross.
            let axis = (0..2).rev().fold(2, |largest, axis| {
                if self.direction[axis].abs() > self.direction[largest].abs() {
                    axis
                } else {
                    largest
                }
            });
            let mut other = self.direction;
            other[axis] = -other[axis];
            other.swap(axis, (axis + 2) % 3);
            let orthogonal = compact_cross(other, self.direction).map(store_double);
            let size = dot_ordered(orthogonal.map(load), orthogonal.map(load), [0, 1, 2]);
            let normal = if size < load(1e-19) {
                orthogonal
            } else {
                norm(orthogonal, 3)
            };
            return (0., normal.map(|v| f64::from(v as f32)));
        }

        if let Some(result) = super::ccd::rounded_edge_projection(
            store_double(self.square),
            store_double(self.inverse_edge_square),
            lot_in_world,
            0.,
        ) {
            return result;
        }
        let square = spill_double(self.square);
        let inverse_length = spill_double(super::ccd::inverse_sqrt(square, 4));
        let scale = -mul(inverse_length, spill_double(self.inverse_edge_square));
        (
            store_single(mul(inverse_length, square)),
            lot_in_world.map(|v| f64::from(store_single(mul(load(v), scale)))),
        )
    }
}

impl Frame<'_> {
    fn point(&self, e: usize) -> V {
        self.topology.points[self.topology.edges[e].0]
    }

    fn edge_direction_in_other_space_f64(&self, edge: usize, other: &Frame<'_>) -> V {
        // transform_vec_other_space (0x10020810) sums Z, Y, X in both
        // matrices. Try certified double-double composition first; fall back
        // to exact PC64 only near an f64 rounding midpoint.
        let [start, end] = self.topology.edge_vertices(edge);
        let d = [
            crate::numerics::sub_to_double(end[0], start[0]),
            crate::numerics::sub_to_double(end[1], start[1]),
            crate::numerics::sub_to_double(end[2], start[2]),
        ];
        if let Some(certified) = transform_vec_between_certified(self.rotation, other.rotation, d) {
            return certified;
        }
        let local = d.map(load);
        let world = self
            .with_expanded_pose(|pose| pose.rotation.map(|row| dot_ordered(row, local, [2, 1, 0])));
        other.with_expanded_pose(|pose| {
            std::array::from_fn(|i| {
                let column = pose.rotation.map(|row| row[i]);
                store_double(dot_ordered(column, world, [2, 1, 0]))
            })
        })
    }

    fn face(&self, edge: usize) -> [V; 3] {
        self.topology.face(edge)
    }

    fn checks(&self, edge: usize, point: V) -> [f32; 3] {
        // calc_unscaled_qr_vals_F_space (0x10020ad0) always starts from
        // triangle edge zero and rotates the three rounded output checks.
        let face = edge / 3;
        let local;
        let checks = if let Some(cached) = self.topology.face_checks.get(face) {
            cached
        } else {
            local = FaceChecks::new(self.face(face * 3));
            &local
        };
        // The compact query publishes all three barycentric numerators to
        // binary32. Bound each step by the sum of its absolute products,
        // which remains valid for cancellation at a triangle boundary.
        let d = sub(point, checks.origin);
        let terms = checks.double_edges.map(|v| {
            let [x, y, z] = std::array::from_fn(|i| d[i] * v[i]);
            ((x + y) + z, x.abs() + y.abs() + z.abs())
        });
        let [(sq, aq), (sr, ar)] = terms;
        let [qq, rr, qr, determinant] = checks.double_gram;
        let q = rr * sq - sr * qr;
        let r = qq * sr - sq * qr;
        let q_abs = rr.abs() * aq + qr.abs() * ar;
        let r_abs = qq.abs() * ar + qr.abs() * aq;
        let numerators = [r, q, (determinant - q) - r];
        let bounds = [r_abs, q_abs, determinant.abs() + q_abs + r_abs];
        if checks.bounded_coefficients
            && numerators.iter().zip(bounds).all(|(&n, bound)| {
                let error = bound * (48. * f64::EPSILON) + 1e-100;
                n.is_finite() && ((n - error) as f32).to_bits() == ((n + error) as f32).to_bits()
            })
        {
            let mut checks = numerators.map(|n| n as f32);
            checks.rotate_left(edge % 3);
            return checks;
        }
        let point = difference_double(point, checks.origin);
        let sq = spill_double(dot_ordered(point, checks.q, [2, 1, 0]));
        let sr = spill_double(dot_ordered(point, checks.r, [2, 1, 0]));
        let q = wide_sub(mul(checks.rr, sq), mul(sr, checks.qr));
        let r = wide_sub(mul(checks.qq, sr), mul(sq, checks.qr));
        let mut checks = [r, q, wide_sub(wide_sub(checks.determinant, q), r)].map(store_single);
        checks.rotate_left(edge % 3);
        checks
    }
    fn edge_checks(&self, edge: usize, point: V) -> [f32; 2] {
        // calc_unscaled_s_val_K_space (0x10020a10) stores the second
        // endpoint's subtraction as doubles before the dot product.
        let [a, b] = self.topology.edge_vertices(edge);
        let direction = sub(b, a);
        let checks = [sub(a, point), sub(b, point)].map(|offset| {
            let [x, y, z] = std::array::from_fn(|i| offset[i] * direction[i]);
            let sum = (z + y) + x;
            let error = (x.abs() + y.abs() + z.abs()) * (16. * f64::EPSILON) + 1e-100;
            (sum, error)
        });
        // Compact vertices are binary32. The absolute product sum bounds
        // both endpoint subtractions and the ordered dot, including cancellation.
        if direction.iter().all(|v| v.abs() < 1e100)
            && checks.iter().all(|&(v, e)| {
                v.is_finite() && ((v - e) as f32).to_bits() == ((v + e) as f32).to_bits()
            })
        {
            return [(-checks[0].0) as f32, checks[1].0 as f32];
        }
        let direction = difference_wide(b, a);
        let first = difference_wide(a, point);
        let second = difference_double(b, point);
        [
            store_single(-dot_ordered(direction, first, [2, 1, 0])),
            store_single(dot_ordered(direction, second, [2, 1, 0])),
        ]
    }
    fn feature(&self, h: Handle) -> Feature {
        match h.kind {
            0 => Feature::Point(self.point(h.edge)),
            1 => Feature::Edge([self.point(h.edge), self.point(self.topology.next(h.edge))]),
            _ => Feature::Face(self.face(h.edge)),
        }
    }
    fn pierce(&self, edge: usize, point: V) -> usize {
        let mut face = self.topology.pierces[edge / 3] * 3;
        let mut visited = vec![false; self.topology.edges.len() / 3];
        loop {
            visited[face / 3] = true;
            let checks = self.checks(face, point);
            let mut at = face;
            let mut next = None;
            for check in checks {
                let opposite = self.topology.opposite(at);
                if check <= 0. && !visited[opposite / 3] {
                    next = Some(opposite);
                    break;
                }
                at = self.topology.next(at);
            }
            if let Some(next) = next {
                face = next;
            } else {
                return face;
            }
        }
    }
    fn vertex_in_other_space(&self, edge: usize, other: &Frame<'_>) -> V {
        // The compact ledge space transforms (0x10020710 and 0x100208f0,
        // ivp_compact_ledge_solver.cxx) keep the first row's z product
        // through translation. give_world_coords_AT spills before translation.
        let vertex = self.topology.edges[edge].0;
        if let Some(point) = self.other_space.and_then(|cache| cache.get_vertex(vertex)) {
            return point;
        }
        let p = self.topology.points[vertex];
        let world = if self.signed_diagonal() && p.iter().all(|axis| axis.is_finite()) {
            // Both forward transforms have exact products and partial sums
            // for this pose, so the extra row-X spill cannot change them.
            signed_diagonal_vertex_world(self.origin, self.rotation, p)
        } else {
            let x0 = crate::numerics::multiply_to_double(self.rotation[0][0], p[0]);
            let xy0 = crate::numerics::add_mul_to_double(x0, self.rotation[0][1], p[1]);
            let x1 = crate::numerics::multiply_to_double(self.rotation[1][0], p[0]);
            let xy1 = crate::numerics::add_mul_to_double(x1, self.rotation[1][1], p[1]);
            if let (Some(r0), Some(r1), Some(r2)) = (
                crate::numerics::add_mul_add_to_double(
                    xy0,
                    self.rotation[0][2],
                    p[2],
                    self.origin[0],
                ),
                crate::numerics::add_mul_add_to_double(
                    xy1,
                    self.rotation[1][2],
                    p[2],
                    self.origin[1],
                ),
                crate::numerics::dot3_add_to_double(self.rotation[2], p, self.origin[2]),
            ) {
                [r0, r1, r2]
            } else {
                let p = p.map(load);
                self.with_expanded_pose(|pose| {
                    std::array::from_fn(|axis| {
                        let [x, y, z] = std::array::from_fn(|i| mul(pose.rotation[axis][i], p[i]));
                        let xy = if axis < 2 {
                            spill_double(wide_add(spill_double(x), y))
                        } else {
                            wide_add(x, y)
                        };
                        store_double(wide_add(wide_add(xy, z), pose.origin[axis]))
                    })
                })
            }
        };
        let point = other.native_local(world);
        if let Some(cache) = self.other_space {
            cache.set_vertex(vertex, point);
        }
        point
    }
    fn with_expanded_pose<T>(&self, f: impl FnOnce(&ExpandedPose) -> T) -> T {
        // The compact-ledge transforms reload the same f64 pose from the
        // object cache (0x10020736–0x10020803). Reuse those exact FLD results
        // only for an immutable pose pair in one feature walk.
        let expand = || ExpandedPose {
            origin: self.origin.map(load),
            rotation: self.rotation.map(|row| row.map(load)),
        };
        match self.other_space {
            Some(cache) => f(cache.expanded_pose.get_or_init(expand)),
            None => f(&expand()),
        }
    }

    fn signed_diagonal(&self) -> bool {
        self.other_space.map_or_else(
            || signed_diagonal(&self.rotation),
            |cache| cache.signed_diagonal,
        )
    }

    fn native_local(&self, p: V) -> V {
        // The inverse transforms use wide differences, then add Z, Y, X
        // products (0x10018ca0 and 0x100207ae–0x10020803). In an exact
        // signed diagonal all the off-diagonal products are signed zeros.
        if self.signed_diagonal() && p.iter().chain(&self.origin).all(|axis| axis.is_finite()) {
            let d = [
                crate::numerics::sub_to_double(p[0], self.origin[0]),
                crate::numerics::sub_to_double(p[1], self.origin[1]),
                crate::numerics::sub_to_double(p[2], self.origin[2]),
            ];
            return std::array::from_fn(|i| {
                if d[i] == 0. {
                    // A sum of zeros is negative only if every product is negative.
                    if (0..3)
                        .all(|j| d[j].is_sign_negative() != self.rotation[j][i].is_sign_negative())
                    {
                        -0.
                    } else {
                        0.
                    }
                } else if self.rotation[i][i].is_sign_negative() {
                    -d[i]
                } else {
                    d[i]
                }
            });
        }
        if let Some(certified) =
            crate::numerics::transform_diff_to_double(p, self.origin, self.rotation)
        {
            return certified;
        }
        self.with_expanded_pose(|pose| {
            let d = difference_wide(p, self.origin);
            std::array::from_fn(|i| {
                let z = mul(d[2], pose.rotation[2][i]);
                let y = mul(d[1], pose.rotation[1][i]);
                let x = mul(d[0], pose.rotation[0][i]);
                store_double(wide_add(wide_add(z, y), x))
            })
        })
    }
    fn native_vector(&self, p: V, invert: bool) -> V {
        compact_vector(self.rotation, p, invert)
    }
    fn face_separation(&self, edge: usize, point: V) -> (f32, V) {
        // p_minimize_Leave_PF normalizes the directed face in object
        // space (0x10030fd4–0x10030fe0). The point and face projections
        // keep their x87 precision until the signed gap is stored as f32.
        self.topology.with_face_plane(edge, |plane| {
            let nf = plane.normal;
            let p2 = point[2] * nf[2];
            let p0 = point[0] * nf[0];
            let p1 = point[1] * nf[1];
            let gap = ((p2 + p0) + p1) - plane.baseline_f64;
            let mag = p2.abs() + p0.abs() + p1.abs() + plane.baseline_f64.abs();
            let err = mag * (16. * f64::EPSILON) + 1e-100;
            let distance = crate::numerics::certify_single(gap, err).unwrap_or_else(|| {
                let n = nf.map(load);
                let projection = dot_ordered(point.map(load), n, [2, 0, 1]);
                store_single(wide_sub(projection, plane.baseline))
            });
            (distance, self.native_vector(nf, false))
        })
    }

    fn point_edge_case(&self, edge: usize, point: V) -> PointEdgeCase {
        let opposite = self.topology.opposite(edge);
        let first = self.checks(edge, point)[0] > 0.;
        let second = self.checks(opposite, point)[0] > 0.;
        match (first, second) {
            (true, false) => return PointEdgeCase::Face(edge),
            (false, true) => return PointEdgeCase::Face(opposite),
            _ => {}
        }

        let origin = self.point(edge);
        let offset_f64 = sub(point, origin);
        let mut offset_wide = None;
        self.topology.with_edge_side_planes(edge, |planes| {
            // The retail comparison reads both projections after writing
            // them to f64 (0x10033036–0x100330ae).
            let mut side_sign = |i: usize| -> i8 {
                let pl = planes.double[i];
                let p2 = offset_f64[2] * pl[2];
                let p1 = offset_f64[1] * pl[1];
                let p0 = offset_f64[0] * pl[0];
                let s = (p2 + p1) + p0;
                let mag = p2.abs() + p1.abs() + p0.abs();
                let margin = mag * (16. * f64::EPSILON) + 1e-100;
                if s.is_finite() && mag.is_finite() {
                    if s > margin {
                        return 1;
                    }
                    if s < -margin {
                        return -1;
                    }
                }
                let offset = *offset_wide.get_or_insert_with(|| difference_double(point, origin));
                let value = store_double(dot_ordered(offset, planes.wide[i], [2, 1, 0]));
                if value > 0. {
                    1
                } else if value < 0. || value.is_nan() {
                    -1
                } else {
                    0
                }
            };
            if first {
                PointEdgeCase::Face(if side_sign(1) > 0 { opposite } else { edge })
            } else if side_sign(0) < 0 && side_sign(1) < 0 {
                PointEdgeCase::Backside
            } else {
                let offset = offset_wide.unwrap_or_else(|| difference_double(point, origin));
                PointEdgeCase::Edge(offset)
            }
        })
    }
    fn project_edge(&self, edge: usize, offset: [Extended; 3]) -> EdgeProjection {
        // p_minimize_Leave_PK (0x100331ce–0x1003331a) publishes the
        // local-space gap and a world-space normal for the hull halfspace.
        let [start, end] = self.topology.edge_vertices(edge);
        let direction = difference_double(end, start);
        let lot = compact_cross(direction, offset);
        let inverse_edge_square = load(1.) / dot_ordered(direction, direction, [0, 2, 1]);
        let square = mul(dot_ordered(lot, lot, [2, 1, 0]), inverse_edge_square);
        EdgeProjection {
            direction,
            lot,
            inverse_edge_square,
            square,
        }
    }
}

fn difference_wide(a: V, b: V) -> [Extended; 3] {
    std::array::from_fn(|i| sub_double(a[i], b[i]))
}

fn difference_double(a: V, b: V) -> [Extended; 3] {
    std::array::from_fn(|i| sub_double_spilled(a[i], b[i]))
}

fn point_pair_is_separated(a: V, b: V) -> bool {
    // p_minimize_PP (0x100323f9–0x10032444) tests the wide squared
    // distance before considering either point's neighboring edges.
    let delta = sub(a, b);
    if delta.iter().any(|axis| axis.is_nan()) {
        return false;
    }
    // A single component this far from zero exceeds the limit even after
    // binary64 rounding. Keep the x87 calculation near the boundary.
    if delta.iter().any(|axis| axis.abs() > 2e-6) {
        return true;
    }
    let wide = difference_wide(a, b);
    dot_ordered(wide, wide, [2, 1, 0]) > load(1e-12)
}

#[inline]
fn transform_vec_between_certified(ra: M, rb: M, d: V) -> Option<V> {
    #[cfg(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    ))]
    if crate::numerics::has_x86_v3() {
        // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
        return unsafe { transform_vec_between_certified_v3(ra, rb, d) };
    }
    transform_vec_between_certified_impl::<false>(ra, rb, d)
}

#[cfg(all(
    target_arch = "x86_64",
    not(all(
        target_feature = "avx2",
        target_feature = "fma",
        target_feature = "bmi2",
        target_feature = "lzcnt"
    ))
))]
#[target_feature(enable = "avx2,fma,bmi2,lzcnt")]
unsafe fn transform_vec_between_certified_v3(ra: M, rb: M, d: V) -> Option<V> {
    transform_vec_between_certified_impl::<true>(ra, rb, d)
}

#[inline(always)]
fn transform_vec_between_certified_impl<const HW_FMA: bool>(ra: M, rb: M, d: V) -> Option<V> {
    use crate::numerics::{
        certify_double_sum, exact_mul_ok, safe_f64_for_mul, two_prod_err_opt, two_sum,
    };

    let d_safe = safe_f64_for_mul(d[2]) & safe_f64_for_mul(d[1]) & safe_f64_for_mul(d[0]);
    let mut w_hi = [0.; 3];
    let mut w_lo = [0.; 3];
    let mut w_abs = [0.; 3];
    let mut w_safe = true;
    for r in 0..3 {
        let row = ra[r];
        let p2 = row[2] * d[2];
        let p1 = row[1] * d[1];
        let p0 = row[0] * d[0];
        let fast_ok =
            d_safe & safe_f64_for_mul(row[2]) & safe_f64_for_mul(row[1]) & safe_f64_for_mul(row[0]);
        if !fast_ok
            && (!exact_mul_ok(row[2], d[2], p2)
                || !exact_mul_ok(row[1], d[1], p1)
                || !exact_mul_ok(row[0], d[0], p0))
        {
            return None;
        }
        let e2 = two_prod_err_opt::<HW_FMA>(row[2], d[2], p2);
        let e1 = two_prod_err_opt::<HW_FMA>(row[1], d[1], p1);
        let e0 = two_prod_err_opt::<HW_FMA>(row[0], d[0], p0);
        let (s21, t21) = two_sum(p2, p1);
        if !fast_ok && !s21.is_finite() {
            return None;
        }
        let (hi, t0) = two_sum(s21, p0);
        if !fast_ok && !hi.is_finite() {
            return None;
        }
        w_hi[r] = hi;
        w_lo[r] = (t21 + t0) + ((e2 + e1) + e0);
        w_abs[r] = p2.abs() + p1.abs() + p0.abs() + s21.abs() + hi.abs();
        w_safe &= safe_f64_for_mul(hi);
    }
    let mut out = [0.; 3];
    for c in 0..3 {
        let m2 = rb[2][c];
        let m1 = rb[1][c];
        let m0 = rb[0][c];
        let q2 = m2 * w_hi[2];
        let q1 = m1 * w_hi[1];
        let q0 = m0 * w_hi[0];
        let fast_ok =
            w_safe & safe_f64_for_mul(m2) & safe_f64_for_mul(m1) & safe_f64_for_mul(m0);
        if !fast_ok
            && (!exact_mul_ok(m2, w_hi[2], q2)
                || !exact_mul_ok(m1, w_hi[1], q1)
                || !exact_mul_ok(m0, w_hi[0], q0))
        {
            return None;
        }
        let qe2 = two_prod_err_opt::<HW_FMA>(m2, w_hi[2], q2) + m2 * w_lo[2];
        let qe1 = two_prod_err_opt::<HW_FMA>(m1, w_hi[1], q1) + m1 * w_lo[1];
        let qe0 = two_prod_err_opt::<HW_FMA>(m0, w_hi[0], q0) + m0 * w_lo[0];
        let (u21, ut21) = two_sum(q2, q1);
        if !fast_ok && !u21.is_finite() {
            return None;
        }
        let (sum, ut0) = two_sum(u21, q0);
        let tail = (ut21 + ut0) + ((qe2 + qe1) + qe0);
        let uncertainty = (m2.abs() * w_abs[2]
            + m1.abs() * w_abs[1]
            + m0.abs() * w_abs[0]
            + q2.abs()
            + q1.abs()
            + q0.abs()
            + u21.abs()
            + sum.abs())
            * 2.0_f64.powi(-59);
        out[c] = certify_double_sum(sum, tail, uncertainty)?;
    }
    Some(out)
}

fn point_pair_plane([a, b]: [V; 2]) -> (f64, V) {
    let d = sub(a, b);
    let sq = (d[2] * d[2] + d[1] * d[1]) + d[0] * d[0];
    if sq > 1e-30 && sq < 1e100 {
        let dist = sq.sqrt();
        let inv = 1. / dist;
        let gap_err = dist * (32. * f64::EPSILON);
        if let Some(gap) = crate::numerics::certify_single(dist, gap_err) {
            let mut normal = [0.; 3];
            let mut ok = true;
            for i in 0..3 {
                if a[i].to_bits() == b[i].to_bits() && a[i].is_finite() {
                    normal[i] = 0.;
                } else {
                    let n = d[i] * inv;
                    let err = n.abs() * (32. * f64::EPSILON) + 1e-100;
                    if let Some(v) = crate::numerics::certify_single(n, err) {
                        normal[i] = f64::from(v);
                    } else {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                return (f64::from(gap), normal);
            }
        }
    }
    let delta = difference_wide(a, b);
    let square = dot_ordered(delta, delta, [2, 1, 0]);
    // p_minimize_PP keeps the squared gap and the refined inverse in x87
    // (0x1003244a–0x100324f3). The two polygon ledges have zero extra radius.
    let inverse = super::ccd::inverse_sqrt(square, 4);
    let gap = store_single(mul(square, inverse));
    let [x, y, z] = delta.map(|axis| mul(axis, inverse));
    // Y and Z pass through f64 scratch slots before the plane's f32 store.
    let normal = [x, spill_double(y), spill_double(z)].map(|axis| f64::from(store_single(axis)));
    (f64::from(gap), normal)
}

fn compact_face_normal([start, next, previous]: [V; 3]) -> [Extended; 3] {
    // calc_hesse_vec_object_not_normized (0x10021280) writes the
    // previous vertex displacement to f64 and keeps the next one wide
    // until the three cross product components are stored.
    compact_cross(
        difference_wide(next, start),
        difference_double(previous, start),
    )
}

fn normalize_compact_vector(normal: [Extended; 3]) -> [Extended; 3] {
    // IVP_U_Point::fast_normize keeps the squared length in x87
    // after storing the seed input (0x1000dd71–0x1000dd93).
    let square = dot_ordered(normal, normal, [0, 1, 2]);
    if square >= load(1e-19) {
        let inverse = super::ccd::inverse_sqrt(square, 3);
        normal.map(|axis| spill_double(mul(axis, inverse)))
    } else {
        normal
    }
}

#[inline(always)]
fn dot_ordered(a: [Extended; 3], b: [Extended; 3], [i, j, k]: [usize; 3]) -> Extended {
    wide_add(wide_add(mul(a[i], b[i]), mul(a[j], b[j])), mul(a[k], b[k]))
}

fn dot_wide(a: V, b: V) -> f64 {
    store_double(dot_ordered(a.map(load), b.map(load), [2, 1, 0]))
}
fn norm(v: V, steps: usize) -> V {
    let p = v.map(load);
    let square = wide_add(wide_add(mul(p[0], p[0]), mul(p[1], p[1])), mul(p[2], p[2]));
    let inverse = super::ccd::inverse_sqrt(square, steps);
    v.map(|v| store_double(mul(load(v), inverse)))
}
fn compact_cross(a: [Extended; 3], b: [Extended; 3]) -> [Extended; 3] {
    cross_wide(a, b).map(spill_double)
}

fn cross_wide(a: [Extended; 3], b: [Extended; 3]) -> [Extended; 3] {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        wide_sub(mul(a[j], b[k]), mul(a[k], b[j]))
    })
}

#[derive(Debug, Clone)]
struct EdgeDistance {
    start: V,
    direction: [Extended; 3],
    inverse_square: Extended,
}

impl EdgeDistance {
    fn new([start, end]: [V; 2]) -> Self {
        // quad_dist_edge_to_point_K_space spills the endpoint differences
        // and divides 1 by the squared length without a bias (0x1002151f).
        let direction = difference_double(end, start);
        let inverse_square = load(1.) / dot_ordered(direction, direction, [2, 0, 1]);
        Self {
            start,
            direction,
            inverse_square,
        }
    }

    fn squared_to_line(&self, point: V) -> Extended {
        let [x, y, z] = difference_wide(point, self.start);
        let offset = [spill_double(x), spill_double(y), z];
        // The cross product keeps Y in x87. The squared length adds Z and
        // Y before X (0x100214a9–0x10021539).
        let cross = std::array::from_fn::<_, 3, _>(|i| {
            let j = (i + 1) % 3;
            let k = (i + 2) % 3;
            let value = wide_sub(
                mul(offset[j], self.direction[k]),
                mul(offset[k], self.direction[j]),
            );
            if i == 1 { value } else { spill_double(value) }
        });
        mul(dot_ordered(cross, cross, [2, 1, 0]), self.inverse_square)
    }
}

fn point_segment_square(frame: &Frame<'_>, edge: usize, point: V) -> Extended {
    let checks = frame.edge_checks(edge, point);
    // calc_qlen_PK_K_space uses the sign bits to select the endpoint path,
    // then a floating comparison on check 0 to choose the endpoint.
    if inside(checks) {
        return frame
            .topology
            .with_edge_distance(edge, |line| line.squared_to_line(point));
    }
    let [start, end] = frame.topology.edge_vertices(edge);
    let endpoint = if checks[0] < 0. { start } else { end };
    let offset = difference_wide(point, endpoint);
    dot_ordered(offset, offset, [2, 1, 0])
}

fn closest_face_edge(frame: &Frame<'_>, mut edge: usize, point: V) -> Option<usize> {
    // p_minimize_PF compares each squared distance in x87, then spills
    // the winning minimum before visiting the next edge (0x10030cfc–0x10030d2f).
    let mut minimum = load(1e101);
    let mut chosen = None;
    for _ in 0..3 {
        let square = point_segment_square(frame, edge, point);
        if square < minimum {
            minimum = spill_double(square);
            chosen = Some(edge);
        }
        edge = frame.topology.next(edge);
    }
    chosen
}

fn closest_violated_face_edge(
    point_frame: &Frame<'_>,
    point_edge: usize,
    face_frame: &Frame<'_>,
    face_edge: usize,
    checks: [f32; 3],
) -> Option<usize> {
    let next = face_frame.topology.next(face_edge);
    let prev = face_frame.topology.prev(face_edge);
    let candidates = [face_edge, next, prev];
    // Leave_PF (0x10031331–0x10031423) dispatches a single strictly
    // negative check directly. Otherwise zero checks also enter the KK pass.
    let negative = checks.map(|check| check < 0. || check.is_nan());
    if negative.iter().filter(|&&violated| violated).count() == 1 {
        return candidates
            .into_iter()
            .zip(negative)
            .find_map(|(edge, violated)| violated.then_some(edge));
    }
    let mut minimum = load(1e101);
    let mut chosen = None;
    for (edge, check) in candidates.into_iter().zip(checks) {
        if check > 0. {
            continue;
        }
        let square = edge_pair_square(point_frame, point_edge, face_frame, edge);
        if square < minimum || square.is_nan() || minimum.is_nan() {
            minimum = spill_double(square);
            chosen = Some(edge);
        }
    }
    chosen
}

fn face_pair_seed(frames: &[Frame<'_>; 2], a: Edge, b: Edge) -> State {
    let edges = |e: Edge| {
        let topology = frames[e.side].topology;
        [
            e,
            Edge {
                index: topology.next(e.index),
                ..e
            },
            Edge {
                index: topology.prev(e.index),
                ..e
            },
        ]
    };
    let local = |p: Edge, e: Edge| frames[p.side].vertex_in_other_space(p.index, &frames[e.side]);
    let world = |e: Edge| {
        let frame = &frames[e.side];
        compact_vertex_world(frame.origin, frame.rotation, frame.point(e.index))
    };
    let mut seed = State::PP(a, b);
    let mut minimum = load(1e101);
    let mut select = |candidate: State, square: Extended, margin: f64| {
        // All four native passes branch on x87 C0, including unordered.
        if mul(square, load(margin)) < minimum || square.is_nan() || minimum.is_nan() {
            minimum = spill_double(square);
            seed = candidate;
        }
    };
    // p_minimize_FF (0x10019aa0) considers PP, PF, PK, KK in that order
    // and uses a strict comparison, with a margin after the PP pass.
    const MARGIN: f64 = 1. + 1e-12;
    let a_world = edges(a).map(|edge| (edge, world(edge)));
    let b_world = edges(b).map(|edge| (edge, world(edge)));
    for (p, point) in a_world {
        for (q, other) in b_world {
            let d = difference_wide(point, other);
            select(State::PP(p, q), dot_ordered(d, d, [2, 0, 1]), 1.);
        }
    }
    for (point_face, area) in [(a, b), (b, a)] {
        let frame = &frames[area.side];
        let plane = HessePlane::new(frame.face(area.index));
        for point in edges(point_face) {
            let p = local(point, area);
            if inside(frame.checks(area.index, p)) {
                select(State::PF(point, area), plane.squared_distance(p), MARGIN);
            }
        }
    }
    for (line_face, point_face) in [(a, b), (b, a)] {
        let frame = &frames[line_face.side];
        for point in edges(point_face) {
            let p = local(point, line_face);
            for edge in edges(line_face) {
                if inside(frame.edge_checks(edge.index, p)) {
                    let square = frame
                        .topology
                        .with_edge_distance(edge.index, |line| line.squared_to_line(p));
                    select(State::PK(point, edge), square, MARGIN);
                }
            }
        }
    }
    let [ka, kb] = [&frames[a.side], &frames[b.side]];
    for k in edges(a) {
        for l in edges(b) {
            let pair = edge_pair_checks(ka, k.index, kb, l.index);
            let [s, t] = pair.checks;
            if !inside(s) || !inside(t) {
                continue;
            }
            select(State::KK(k, l), pair.line_square(kb, l.index), MARGIN);
        }
    }
    seed
}

struct EdgePairChecks {
    checks: [[f32; 2]; 2],
    k_in_l: [V; 2],
    normal: V,
    parallel: bool,
}

impl EdgePairChecks {
    fn line_square(&self, frame: &Frame<'_>, edge: usize) -> Extended {
        let normal = self.normal.map(load);
        let denominator = dot_ordered(normal, normal, [0, 1, 2]);
        let start = self.k_in_l[0];
        if denominator > load(1e-24) {
            let k = dot_ordered(normal, start.map(load), [2, 1, 0]);
            let l = dot_ordered(normal, frame.point(edge).map(load), [2, 1, 0]);
            let height = wide_sub(k, l);
            mul(height, height) / denominator
        } else {
            // IVP_KK_Input::calc_quad_distance_edge_edge (0x10020e4a).
            point_segment_square(frame, edge, start)
        }
    }
}

fn edge_pair_square(k_frame: &Frame<'_>, k: usize, l_frame: &Frame<'_>, l: usize) -> Extended {
    let pair = edge_pair_checks(k_frame, k, l_frame, l);
    let [k_checks, l_checks] = pair.checks;
    let endpoint = |checks: [f32; 2]| {
        checks
            .iter()
            .position(|&check| check <= 0. || check.is_nan())
    };
    let l_points = [l, l_frame.topology.next(l)];
    let l_in_k = |index| l_frame.vertex_in_other_space(l_points[index], k_frame);
    // calc_qlen_KK (0x10021800) uses sign bits for the outside tests,
    // then numerical comparisons for the endpoint tests.
    if inside(l_checks) {
        return match endpoint(k_checks) {
            Some(i) => point_segment_square(l_frame, l, pair.k_in_l[i]),
            None => pair.line_square(l_frame, l),
        };
    }
    if inside(k_checks) {
        // At least one L check has its sign bit set.
        return point_segment_square(k_frame, k, l_in_k(endpoint(l_checks).unwrap()));
    }

    // When both projections are outside, compare L0, K0, L1, K1.
    // The saved minimum is rounded to f64 after each accepted endpoint.
    let mut minimum = load(1e101);
    for i in 0..2 {
        for square in [
            point_segment_square(k_frame, k, l_in_k(i)),
            point_segment_square(l_frame, l, pair.k_in_l[i]),
        ] {
            if square < minimum || square.is_nan() || minimum.is_nan() {
                minimum = spill_double(square);
            }
        }
    }
    minimum
}

fn edge_pair_checks(
    k_frame: &Frame<'_>,
    k: usize,
    l_frame: &Frame<'_>,
    l: usize,
) -> EdgePairChecks {
    let k_to_l =
        [k, k_frame.topology.next(k)].map(|edge| k_frame.vertex_in_other_space(edge, l_frame));
    let l_points = l_frame.topology.edge_vertices(l);
    let kv = k_frame.edge_direction_in_other_space_f64(k, l_frame);
    let lv = [
        crate::numerics::sub_to_double(l_points[1][0], l_points[0][0]),
        crate::numerics::sub_to_double(l_points[1][1], l_points[0][1]),
        crate::numerics::sub_to_double(l_points[1][2], l_points[0][2]),
    ];
    const PARALLEL_LIMIT: f64 = 9.999_999_999_999_999e-19;
    // Fast certified binary64 path for non-parallel edge pairs: both edge
    // vectors are already spilled to f64, and the four output checks are f32.
    if let (Some(nx), Some(ny), Some(nz)) = (
        crate::numerics::cross2_to_double(kv[1], lv[2], kv[2], lv[1]),
        crate::numerics::cross2_to_double(kv[2], lv[0], kv[0], lv[2]),
        crate::numerics::cross2_to_double(kv[0], lv[1], kv[1], lv[0]),
    ) {
        let normal_f64 = [nx, ny, nz];
        let norm2 = (nx * nx + ny * ny) + nz * nz;
        if norm2 > 2.0e-18 && norm2.is_finite() {
            let checks_f64 = |axis: V, edge: [V; 2], pt: V| -> Option<[f32; 2]> {
                let plane = [
                    crate::numerics::cross2_to_double(axis[1], nz, axis[2], ny)?,
                    crate::numerics::cross2_to_double(axis[2], nx, axis[0], nz)?,
                    crate::numerics::cross2_to_double(axis[0], ny, axis[1], nx)?,
                ];
                let proj = |p: V| {
                    let y = plane[1] * p[1];
                    let z = plane[2] * p[2];
                    let x = plane[0] * p[0];
                    ((y + z) + x, y.abs() + z.abs() + x.abs())
                };
                let (first, af) = proj(edge[0]);
                let (second, a_s) = proj(edge[1]);
                let (point, ap) = proj(pt);
                let span = first - second;
                let span_err = (af + a_s) * (32.0 * f64::EPSILON);
                let d0 = first - point;
                let d1 = point - second;
                let c0 = d0 * span;
                let c1 = d1 * span;
                let e0 = d0.abs() * span_err
                    + span.abs() * (af + ap) * (32.0 * f64::EPSILON)
                    + c0.abs() * (32.0 * f64::EPSILON)
                    + 1e-100;
                let e1 = d1.abs() * span_err
                    + span.abs() * (ap + a_s) * (32.0 * f64::EPSILON)
                    + c1.abs() * (32.0 * f64::EPSILON)
                    + 1e-100;
                if c0.is_finite()
                    && c1.is_finite()
                    && ((c0 - e0) as f32).to_bits() == ((c0 + e0) as f32).to_bits()
                    && ((c1 - e1) as f32).to_bits() == ((c1 + e1) as f32).to_bits()
                {
                    Some([c0 as f32, c1 as f32])
                } else {
                    None
                }
            };
            if let (Some(ck), Some(cl)) = (
                checks_f64(lv, k_to_l, l_points[0]),
                checks_f64(kv, l_points, k_to_l[0]),
            ) {
                return EdgePairChecks {
                    checks: [ck, cl],
                    k_in_l: k_to_l,
                    normal: normal_f64,
                    parallel: false,
                };
            }
        }
    }
    let k_vector = kv.map(load);
    let l_vector = lv.map(load);
    let normal = compact_cross(k_vector, l_vector);
    // IVP_KK_Input and calc_unscaled_KK_vals (0x10020c60, 0x10020e60)
    // compute the bounds in L's space, with f32 results for both endpoints.
    if dot_ordered(normal, normal, [0, 1, 2]) > load(PARALLEL_LIMIT) {
        let checks = |axis, edge: [V; 2], point: V| {
            let plane = compact_cross(axis, normal);
            let project = |p: V| dot_ordered(plane, p.map(load), [1, 2, 0]);
            let first = project(edge[0]);
            let second = project(edge[1]);
            let span = spill_double(wide_sub(first, second));
            let point = spill_double(project(point));
            let first_check = store_single(mul(wide_sub(first, point), span));
            [
                first_check,
                store_single(mul(wide_sub(point, spill_double(second)), span)),
            ]
        };
        return EdgePairChecks {
            checks: [
                checks(l_vector, k_to_l, l_points[0]),
                checks(k_vector, l_points, k_to_l[0]),
            ],
            k_in_l: k_to_l,
            normal: normal.map(store_double),
            parallel: false,
        };
    }

    // For parallel edges, the original evaluates 11 points on K then
    // nine on L (0x1002105f, 0x1002114f). Equal distances retain the
    // first candidate. The distance is to the infinite opposite edge.
    const SAMPLES: [f32; 11] = [
        -1., 0.5, 2., 0., 1., -0.001, 0.001, 0.999, 1.001, -0.000001, 0.000001,
    ];
    let l_to_k =
        [l, l_frame.topology.next(l)].map(|edge| l_frame.vertex_in_other_space(edge, k_frame));
    let mut closest = load(1e101);
    let mut winner = None;
    for (side, source, target, edge, samples) in [
        (0, k_to_l, l_frame, l, &SAMPLES[..]),
        (1, l_to_k, k_frame, k, &SAMPLES[..9]),
    ] {
        target.topology.with_edge_distance(edge, |line| {
            for &t in samples {
                let weight = load(f64::from(t));
                let complement = wide_sub(load(1.), weight);
                let point = std::array::from_fn(|i| {
                    let a = mul(complement, load(source[0][i]));
                    let b = mul(weight, load(source[1][i]));
                    store_double(if i == 2 {
                        wide_add(spill_double(a), spill_double(b))
                    } else {
                        wide_add(a, b)
                    })
                });
                let distance = line.squared_to_line(point);
                if distance < closest {
                    closest = spill_double(distance);
                    winner = Some((side, target, edge, point, t, complement));
                }
            }
        });
    }
    // Neither sampling loop reads the output checks before choosing the
    // minimum. Compute the endpoint checks once for the winning sample.
    let mut best = [[0.; 2]; 2];
    if let Some((side, target, edge, point, t, complement)) = winner {
        best[side] = [t, store_single(complement)];
        best[1 - side] = target.edge_checks(edge, point);
    }
    EdgePairChecks {
        checks: best,
        k_in_l: k_to_l,
        normal: normal.map(store_double),
        parallel: true,
    }
}

fn edge_pair_transition(
    frames: &[Frame<'_>; 2],
    k: Edge,
    l: Edge,
    pair: &EdgePairChecks,
) -> Option<State> {
    let [k_checks, l_checks] = pair.checks;
    let less_or_unordered = |a: f32, b: f32| a < b || a.is_nan() || b.is_nan();
    let next = |e: Edge| Edge {
        index: frames[e.side].topology.next(e.index),
        ..e
    };
    // p_minimize_KK (0x1003148c–0x1003151b) tests L's sign bits first.
    // With L inside, the numerical comparison of both K checks accepts -0.
    if inside(l_checks) {
        if less_or_unordered(k_checks[0], 0.) {
            return Some(State::PK(k, l));
        }
        if less_or_unordered(k_checks[1], 0.) {
            return Some(State::PK(next(k), l));
        }
        return None;
    }
    if inside(k_checks) {
        let point = if less_or_unordered(l_checks[0], 0.) {
            l
        } else {
            next(l)
        };
        return Some(State::PK(point, k));
    }

    // Both projections are outside. Recheck K's nearer endpoint first
    // (0x100315b8–0x1003178a), using its already-transformed coordinates.
    let k_end = usize::from(!less_or_unordered(k_checks[0], k_checks[1]));
    let l_end = usize::from(!less_or_unordered(l_checks[0], l_checks[1]));
    let points_k = [k, next(k)];
    let points_l = [l, next(l)];
    let pk = points_k[k_end];
    let pl = points_l[l_end];
    let fk = &frames[k.side];
    let fl = &frames[l.side];
    let kl = fl.edge_checks(l.index, pair.k_in_l[k_end]);
    if inside(kl) {
        return Some(State::PK(pk, l));
    }
    let lk = fk.edge_checks(k.index, fl.vertex_in_other_space(pl.index, fk));
    if inside(lk) {
        return Some(State::PK(pl, k));
    }
    // The product of two f32 checks fits in f64 exactly.
    let opposite = |a: f32, b: f32| {
        let product = f64::from(a) * f64::from(b);
        product < 0. || product.is_nan()
    };
    Some(if opposite(kl[0], l_checks[0]) {
        State::PP(pk, points_l[1 - l_end])
    } else if opposite(lk[0], k_checks[0]) {
        State::PP(pl, points_k[1 - k_end])
    } else {
        State::PP(pk, pl)
    })
}

pub(super) fn query(
    a: &Body,
    hull: &CollisionMesh,
    surface: &CollisionMesh,
    triangle: &Triangle,
    previous: Option<[Handle; 2]>,
    poses: [(V, M); 2],
    invalid: bool,
) -> Result<(Closest, [Handle; 2]), QueryFailure> {
    let geometry = surface.terminal_geometry(triangle);
    query_topologies(
        [hull.topology(), TopologyView::terminal(triangle, geometry)],
        poses,
        previous,
        invalid,
        walk_trace_origin(a, triangle.feature),
    )
}
pub(super) fn query_convex(
    hulls: [&CollisionMesh; 2],
    poses: [(V, M); 2],
    previous: Option<[Handle; 2]>,
    invalid: bool,
    trace_origin: Option<V>,
) -> Result<(Closest, [Handle; 2]), QueryFailure> {
    query_topologies(
        hulls.map(CollisionMesh::topology),
        poses,
        previous,
        invalid,
        trace_origin,
    )
}
pub(super) fn point_convex(
    point: &Body,
    body: &Body,
    hull: &CollisionMesh,
    previous: Option<[Handle; 2]>,
    time: f64,
) -> Option<(Closest, [Handle; 2])> {
    point_convex_query(point, body, hull, previous, time, false).ok()
}

pub(super) fn point_convex_query(
    point: &Body,
    body: &Body,
    hull: &CollisionMesh,
    previous: Option<[Handle; 2]>,
    time: f64,
    invalid: bool,
) -> Result<(Closest, [Handle; 2]), QueryFailure> {
    const POINT: TopologyView<'static> = TopologyView {
        points: &[[0.; 3]],
        edges: &[(0, 0, 0)],
        pierces: &[],
        face_checks: &[],
        edge_cache: &[],
    };
    query_topologies(
        [POINT, hull.topology()],
        [point, body].map(|body| body.query_pose(time, false)),
        previous,
        invalid,
        walk_trace_origin(point, 0),
    )
}
fn ordered_handles(features: [(Edge, u8); 2]) -> [Handle; 2] {
    let [(first, first_kind), (second, second_kind)] = features;
    let handles = [
        Handle {
            kind: first_kind,
            edge: first.index,
            first: true,
        },
        Handle {
            kind: second_kind,
            edge: second.index,
            first: false,
        },
    ];
    if first.side == 0 {
        handles
    } else {
        [handles[1], handles[0]]
    }
}

fn inside<const N: usize>(checks: [f32; N]) -> bool {
    checks.iter().all(|v| !v.is_sign_negative())
}

pub(super) fn walk_trace_origin(body: &Body, feature: u32) -> Option<V> {
    (super::trace::settings().query_walk
        && super::trace::settings().query_history == Some(body.id)
        && super::trace::settings().query_feature == Some(feature))
    .then(|| body.origin())
}

fn query_topologies(
    topologies: [TopologyView<'_>; 2],
    poses: [(V, M); 2],
    previous: Option<[Handle; 2]>,
    invalid: bool,
    trace_origin: Option<V>,
) -> Result<(Closest, [Handle; 2]), QueryFailure> {
    let cache = poses
        .each_ref()
        .map(|(_, rotation)| QueryFrameCache::new(signed_diagonal(rotation)));
    let frames: [Frame<'_>; 2] = std::array::from_fn(|side| {
        let (origin, rotation) = poses[side];
        Frame {
            origin,
            topology: topologies[side],
            rotation,
            other_space: Some(&cache[side]),
        }
    });
    let next = |e: Edge| Edge {
        side: e.side,
        index: frames[e.side].topology.next(e.index),
    };
    let opposite = |e: Edge| Edge {
        side: e.side,
        index: frames[e.side].topology.opposite(e.index),
    };
    let prev = |e: Edge| Edge {
        side: e.side,
        index: frames[e.side].topology.prev(e.index),
    };
    let coordinates =
        |p: Edge, f: Edge| frames[p.side].vertex_in_other_space(p.index, &frames[f.side]);
    let checks = |p: Edge, f: Edge| frames[f.side].checks(f.index, coordinates(p, f));
    let mut state = if let Some(h) = previous {
        let x = Edge {
            side: 0,
            index: h[0].edge,
        };
        let y = Edge {
            side: 1,
            index: h[1].edge,
        };
        let (first, second) = if h[0].first { (x, y) } else { (y, x) };
        match (h[0].kind, h[1].kind) {
            (0, 0) => State::PP(first, second),
            (0, 1) => State::PK(x, y),
            (1, 0) => State::PK(y, x),
            (0, 2) => State::PF(x, y),
            (2, 0) => State::PF(y, x),
            (2, 2) => State::FF(first, second),
            _ => State::KK(first, second),
        }
    } else {
        State::PP(Edge { side: 0, index: 0 }, Edge { side: 1, index: 0 })
    };
    let mut loop_check = LoopCheck::new(invalid);
    let mut recent = [state; 4];
    let mut recent_count = 0;
    let mut piercings = 0;
    let mut retained = None;
    let trace_walk = trace_origin.is_some();
    for _ in 0..1000 {
        if let Some(origin) = trace_origin {
            eprintln!("QUERY_WALK {state:?} position={origin:?}");
        }
        // The poses and topology stay fixed during a walk. An identical
        // ordered state between piercings repeats the same transitions until
        // the native loop list returns Intrusion.
        if recent[..recent_count.min(recent.len())].contains(&state) {
            return Err(QueryFailure::Intrusion(retained));
        }
        recent[recent_count % recent.len()] = state;
        recent_count += 1;
        let mut face_plane = None;
        let mut edge_plane = None;
        let mut point_edge_plane = None;
        let mut backside = None;
        let done = match state {
            State::FF(a, b) => {
                state = face_pair_seed(&frames, a, b);
                None
            }
            State::PP(x, y) => {
                if loop_check.repeated(&frames, [(x, 0), (y, 0)]) {
                    return Err(QueryFailure::Intrusion(retained));
                }
                // p_minimize_PP uses give_world_coords_AT then the cache's
                // inverse position transform (0x100323ac–0x100323f4).
                let [x_world, y_world] = [x, y].map(|edge| {
                    let frame = &frames[edge.side];
                    compact_vertex_world(frame.origin, frame.rotation, frame.point(edge.index))
                });
                if !point_pair_is_separated(x_world, y_world) {
                    return Err(QueryFailure::Intrusion(retained));
                }
                let mut best = load(0.);
                let mut selected = None;
                for (p, m, world) in [(y, x, y_world), (x, y, x_world)] {
                    let f = &frames[m.side];
                    let position = f.native_local(world);
                    let origin = f.point(m.index);
                    let offset_f64 = sub(position, origin);
                    let b2 = offset_f64[2] * origin[2];
                    let b1 = offset_f64[1] * origin[1];
                    let b0 = offset_f64[0] * origin[0];
                    let base_f64 = (b2 + b1) + b0;
                    let base_mag = b2.abs() + b1.abs() + b0.abs();
                    let mut wide_base: Option<([Extended; 3], Extended)> = None;
                    for neighbor in f.topology.neighbors(m.index) {
                        // p_minimize_PP (0x1003264d–0x100326c9) tests the
                        // unspilled gradient before computing inverse length.
                        let target = f.point(neighbor);
                        let t0 = offset_f64[0] * target[0];
                        let t1 = offset_f64[1] * target[1];
                        let t2 = offset_f64[2] * target[2];
                        let grad_f64 = ((t0 + t1) + t2) - base_f64;
                        let mag = t0.abs() + t1.abs() + t2.abs() + base_mag;
                        if grad_f64.is_finite()
                            && mag.is_finite()
                            && grad_f64 < -(mag * (32. * f64::EPSILON) + 1e-100)
                        {
                            continue;
                        }
                        let (offset, base) = *wide_base.get_or_insert_with(|| {
                            let offset = difference_double(position, origin);
                            let base =
                                spill_double(dot_ordered(offset, origin.map(load), [2, 1, 0]));
                            (offset, base)
                        });
                        let gradient =
                            wide_sub(dot_ordered(offset, target.map(load), [0, 1, 2]), base);
                        if gradient > load(0.) {
                            let length = f.topology.point_gradient_scale(neighbor);
                            let gradient = mul(spill_double(gradient), length);
                            if gradient > best {
                                best = spill_double(gradient);
                                selected = Some((
                                    p,
                                    Edge {
                                        side: m.side,
                                        index: neighbor,
                                    },
                                    position,
                                ));
                            }
                        }
                    }
                }
                if let Some((p, k, position)) = selected {
                    let [s0, s1] = frames[k.side].edge_checks(k.index, position);
                    // The original advances only on strictly positive s1
                    // (0x10032761–0x10032773).
                    if s1 > 0. {
                        state = if s0 < 0. {
                            State::PP(k, p)
                        } else {
                            State::PK(p, k)
                        };
                        continue;
                    }
                }
                let points = [(x, 0), (y, 0)];
                // A synthetic one-point topology represents a sphere in
                // point_convex. Its ball/point path supplies the radius.
                if frames.iter().any(|frame| frame.topology.edges.len() == 1) {
                    Some(points)
                } else {
                    let handles = ordered_handles(points);
                    let (distance, mut plane) = point_pair_plane([x_world, y_world]);
                    let mut points = [x_world, y_world];
                    if x.side != 0 {
                        points.swap(0, 1);
                        plane = plane.map(|axis| -axis);
                    }
                    return Ok((
                        Closest {
                            a: frames[0].feature(handles[0]),
                            b: frames[1].feature(handles[1]),
                            points,
                            distance,
                            first: x.side,
                            plane: Some(plane),
                        },
                        handles,
                    ));
                }
            }
            State::PF(p, f) => {
                let frame = &frames[f.side];
                let position = coordinates(p, f);
                let qr = frame.checks(f.index, position);
                if !inside(qr) {
                    let edge = closest_face_edge(frame, f.index, position)
                        .ok_or(QueryFailure::Backside)?;
                    state = State::PK(p, Edge { index: edge, ..f });
                    None
                } else {
                    if loop_check.repeated(&frames, [(p, 0), (f, 2)]) {
                        return Err(QueryFailure::Intrusion(retained));
                    }
                    let (distance, normal) = frame.face_separation(f.index, position);
                    let pf = &frames[p.side];
                    let mut in_point = pf.native_vector(normal, true);
                    if distance < 0. {
                        in_point = scale(in_point, -1.);
                    }
                    let mut in_point_wide = None;
                    let mut best = load(0.);
                    let mut selected = None;
                    for neighbor in pf.topology.neighbors(p.index) {
                        if let Some(gradient) = pf.topology.face_neighbor_gradient(
                            neighbor,
                            in_point,
                            &mut in_point_wide,
                        ) && (gradient < best || gradient.is_nan() || best.is_nan())
                        {
                            best = spill_double(gradient);
                            selected = Some(Edge {
                                side: p.side,
                                index: neighbor,
                            });
                        }
                    }
                    if let Some(p2) = selected {
                        let qr = checks(p2, f);
                        if inside(qr) {
                            state = State::PF(p2, f);
                        } else {
                            let edge = closest_violated_face_edge(pf, p2.index, frame, f.index, qr)
                                .ok_or(QueryFailure::Backside)?;
                            state = State::KK(p2, Edge { index: edge, ..f });
                        }
                        None
                    } else if distance < 0. {
                        backside = Some((p, f, position, false));
                        None
                    } else {
                        face_plane = Some((distance, normal));
                        Some([(p, 0), (f, 2)])
                    }
                }
            }
            State::PK(p, k) => {
                let frame = &frames[k.side];
                let position = coordinates(p, k);
                let [s0, s1] = frame.edge_checks(k.index, position);
                if s0 < 0. {
                    state = State::PP(p, k);
                    None
                } else if s1 < 0. {
                    state = State::PP(p, next(k));
                    None
                } else {
                    if loop_check.repeated(&frames, [(p, 0), (k, 1)]) {
                        return Err(QueryFailure::Intrusion(retained));
                    }
                    match frame.point_edge_case(k.index, position) {
                        PointEdgeCase::Face(index) => {
                            state = State::PF(p, Edge { index, ..k });
                            None
                        }
                        PointEdgeCase::Backside => {
                            // p_minimize_Leave_PK records the point in edge space
                            // and identifies the edge's backside (0x1003319c).
                            backside = Some((p, k, position, false));
                            None
                        }
                        PointEdgeCase::Edge(offset) => {
                            let projection = frame.project_edge(k.index, offset);
                            let world_lot = projection.lot_in_world(frame);
                            let pf = &frames[p.side];
                            let local_lot_f64 = pf.native_vector(world_lot, true);
                            let mut local_lot_wide = None;
                            let origin = pf.point(p.index);
                            let mut best =
                                spill_double(mul(load(1e-12), spill_double(projection.square)));
                            let mut selected = None;
                            for neighbor in pf.topology.neighbors(p.index) {
                                // p_minimize_Leave_PK (0x100333c7–0x1003343b)
                                // compares the signed projection before normalization.
                                let target = pf.point(neighbor);
                                let d0 = target[0] - origin[0];
                                let d1 = target[1] - origin[1];
                                let d2 = target[2] - origin[2];
                                let p2 = d2 * local_lot_f64[2];
                                let p1 = d1 * local_lot_f64[1];
                                let p0 = d0 * local_lot_f64[0];
                                let a_f64 = (p2 + p1) + p0;
                                let mag = p2.abs() + p1.abs() + p0.abs();
                                if a_f64.is_finite()
                                    && mag.is_finite()
                                    && a_f64 < -(mag * (16. * f64::EPSILON) + 1e-100)
                                {
                                    continue;
                                }
                                let local_lot =
                                    *local_lot_wide.get_or_insert_with(|| local_lot_f64.map(load));
                                let step = difference_wide(target, origin);
                                let angle = dot_ordered(step, local_lot, [2, 1, 0]);
                                if angle <= load(0.) {
                                    continue;
                                }
                                let square = store_single(dot_ordered(step, step, [0, 1, 2]));
                                let gradient = mul(
                                    super::ccd::inverse_sqrt(load(f64::from(square)), 3),
                                    spill_double(angle),
                                );
                                if gradient > best {
                                    best = spill_double(gradient);
                                    selected = Some(Edge {
                                        side: p.side,
                                        index: neighbor,
                                    });
                                }
                            }
                            if let Some(edge) = selected.filter(|edge| {
                                // The small-gradient guard checks L against K
                                // before reversing the order for the KK dispatch.
                                if best >= load(1e-8) {
                                    return true;
                                }
                                let check = edge_pair_checks(frame, k.index, pf, edge.index);
                                !check.parallel && check.checks[1][0] >= 0.
                            }) {
                                state = State::KK(edge, k);
                                None
                            } else {
                                point_edge_plane = Some(projection.halfspace(world_lot));
                                Some([(p, 0), (k, 1)])
                            }
                        }
                    }
                }
            }
            State::KK(k, l) => {
                let fk = &frames[k.side];
                let fl = &frames[l.side];
                let pair = edge_pair_checks(fk, k.index, fl, l.index);
                let [k_checks, l_checks] = pair.checks;
                if let Some(transition) = edge_pair_transition(&frames, k, l, &pair) {
                    state = transition;
                    None
                } else {
                    if loop_check.repeated(&frames, [(k, 1), (l, 1)]) {
                        return Err(QueryFailure::Intrusion(retained));
                    }
                    // Leave_KK reuses the rounded cross product and vertices
                    // produced by IVP_KK_Input (0x10020c60).
                    let h = pair.normal;
                    let delta_f64 = sub(fl.point(l.index), pair.k_in_l[0]);
                    let v1 = delta_f64[1] * h[1];
                    let v2 = delta_f64[2] * h[2];
                    let v0 = delta_f64[0] * h[0];
                    let val_f64 = (v1 + v2) + v0;
                    let val_err = (v1.abs() + v2.abs() + v0.abs()) * (16. * f64::EPSILON) + 1e-100;
                    let value =
                        crate::numerics::certify_single(val_f64, val_err).unwrap_or_else(|| {
                            let delta = difference_wide(fl.point(l.index), pair.k_in_l[0]);
                            store_single(dot_ordered(delta, h.map(load), [1, 2, 0]))
                        });
                    let side = usize::from(value.is_sign_negative());
                    let cases = [
                        (opposite(k), l),
                        (k, opposite(l)),
                        (opposite(l), k),
                        (l, opposite(k)),
                    ];
                    let cached_faces = cases.map(|(face, _)| {
                        frames[face.side].topology.cached_directed_face(face.index)
                    });
                    let normals = std::array::from_fn::<_, 4, _>(|i| {
                        let face = cases[i].0;
                        cached_faces[i].map_or_else(
                            || {
                                let n = compact_face_normal(frames[face.side].face(face.index));
                                (n, n.map(store_double))
                            },
                            |cached| (cached.normal, cached.normal_f64),
                        )
                    });
                    let positions = [
                        fl.vertex_in_other_space(l.index, fk),
                        fl.vertex_in_other_space(fl.topology.next(l.index), fk),
                        pair.k_in_l[0],
                        pair.k_in_l[1],
                    ];
                    // Leave_KK reads the reverse flags for the candidate's
                    // QR check and for the backside fallback. Compute each
                    // flag only on its first use, keeping the native dot.
                    let mut h_in_k: Option<V> = None;
                    let mut reverse_flags = [None; 4];
                    let mut reverse_for = |i: usize| {
                        *reverse_flags[i].get_or_insert_with(|| {
                            let ref_f64 = if i < 2 {
                                *h_in_k.get_or_insert_with(|| {
                                    fk.native_vector(fl.native_vector(h, false), true)
                                })
                            } else {
                                h
                            };
                            let nf = normals[i].1;
                            let p2 = ref_f64[2] * nf[2];
                            let p1 = ref_f64[1] * nf[1];
                            let p0 = ref_f64[0] * nf[0];
                            let s = (p2 + p1) + p0;
                            let margin =
                                (p2.abs() + p1.abs() + p0.abs()) * (16. * f64::EPSILON) + 1e-100;
                            let neg = if s.is_finite() && margin.is_finite() && s.abs() > margin {
                                s < 0.
                            } else {
                                store_single(dot_ordered(
                                    ref_f64.map(load),
                                    normals[i].0,
                                    [2, 1, 0],
                                ))
                                .is_sign_negative()
                            };
                            usize::from(neg) ^ (i >> 1) ^ side
                        })
                    };
                    let traced_reverse =
                        trace_walk.then(|| std::array::from_fn::<_, 4, _>(&mut reverse_for));
                    let mut minimum = -4e-12;
                    let mut selected = None;
                    for i in 0..4 {
                        let face = cases[i].0;
                        // Leave_KK spills all three differences before
                        // projecting the direction (0x10031c3d–0x10031c7d).
                        let pa = positions[i ^ side];
                        let pb = positions[1 ^ (i ^ side)];
                        let nf = normals[i].1;
                        if !trace_walk {
                            let d0 = pa[0] - pb[0];
                            let d1 = pa[1] - pb[1];
                            let d2 = pa[2] - pb[2];
                            let p1 = d1 * nf[1];
                            let p2 = d2 * nf[2];
                            let p0 = d0 * nf[0];
                            let s = (p1 + p2) + p0;
                            let margin =
                                (p1.abs() + p2.abs() + p0.abs()) * (16. * f64::EPSILON) + 1e-100;
                            if s.is_finite() && margin.is_finite() && s > margin {
                                continue;
                            }
                        }
                        let ds = difference_double(pa, pb);
                        let ns = normals[i].0;
                        let delta = dot_ordered(ds, ns, [1, 2, 0]);
                        // The retail sign test at 0x10031c81 bypasses both
                        // inverse lengths for a non-descending edge.
                        if !trace_walk && delta >= load(0.) {
                            continue;
                        }
                        let ni = cached_faces[i].map_or_else(
                            || {
                                let square = store_single(dot_ordered(ns, ns, [0, 2, 1]));
                                spill_double(super::ccd::inverse_sqrt(load(f64::from(square)), 3))
                            },
                            |cached| cached.inverse_length,
                        );
                        let d_square = store_single(dot_ordered(ds, ds, [2, 1, 0]));
                        let di = super::ccd::inverse_sqrt(load(f64::from(d_square)), 3);
                        let gradient = mul(mul(di, spill_double(delta)), ni);
                        let improves = delta < load(0.) && gradient < load(minimum);
                        if !improves && !trace_walk {
                            continue;
                        }
                        let reverse =
                            traced_reverse.map_or_else(|| reverse_for(i), |flags| flags[i]);
                        let index = (i ^ side) ^ reverse;
                        let point = cases[index].1;
                        if let Some(reverse) = traced_reverse {
                            eprintln!(
                                "QUERY_KK i={i} side={side} reverse={reverse:?} face={face:?} point={point:?} direction={:?} normal={:?} gradient={gradient} checks={:?}",
                                ds.map(store_double),
                                ns.map(store_double),
                                checks(point, face)
                            );
                        }
                        if improves {
                            let qr = frames[face.side].checks(face.index, positions[index]);
                            if qr[0] > 0. {
                                minimum = store_double(gradient);
                                // Keep min_qr with the selected plane, as at 0x10031d3a.
                                selected = Some((point, face, qr));
                            }
                        }
                    }
                    if let Some((p, f, qr)) = selected {
                        state = if inside(qr) {
                            State::PF(p, f)
                        } else if qr[2] >= 0. {
                            State::KK(p, next(f))
                        } else if qr[1] >= 0. {
                            State::KK(p, prev(f))
                        } else {
                            let point_frame = &frames[p.side];
                            let face_frame = &frames[f.side];
                            let following = next(f);
                            let preceding = prev(f);
                            // Leave_KK measures the opposite of the previous
                            // edge, then dispatches the previous edge itself
                            // (0x10031fa9–0x10032041).
                            let next_square = spill_double(edge_pair_square(
                                point_frame,
                                p.index,
                                face_frame,
                                following.index,
                            ));
                            let prev_square = edge_pair_square(
                                point_frame,
                                p.index,
                                face_frame,
                                face_frame.topology.opposite(preceding.index),
                            );
                            let chosen = if prev_square < next_square
                                || prev_square.is_nan()
                                || next_square.is_nan()
                            {
                                preceding
                            } else {
                                following
                            };
                            State::KK(p, chosen)
                        };
                        None
                    } else if let Some((other, face, endpoints, bounds)) =
                        if reverse_for(0) == 1 && reverse_for(1) == 1 {
                            Some((l, k, [positions[0], positions[1]], l_checks))
                        } else if reverse_for(2) == 1 && reverse_for(3) == 1 {
                            Some((k, l, [positions[2], positions[3]], k_checks))
                        } else {
                            None
                        }
                    {
                        // p_minimize_Leave_KK marks the other edge as a face,
                        // then interpolates that edge in backside space
                        // (0x10031dea–0x10031e93).
                        let [first, second] = bounds.map(|value| load(f64::from(value)));
                        let weight = spill_double(first / wide_add(first, second));
                        let complement = wide_sub(load(1.), weight);
                        let point = std::array::from_fn(|axis| {
                            let a = mul(load(endpoints[0][axis]), complement);
                            let b = mul(load(endpoints[1][axis]), weight);
                            // set_interpolate (0x1000dc40) spills both Z
                            // products before adding them.
                            store_double(if axis == 2 {
                                wide_add(spill_double(a), spill_double(b))
                            } else {
                                wide_add(a, b)
                            })
                        });
                        // Both synapses have face status after the pierce.
                        // Resumption uses the incoming KK side order.
                        backside = Some((other, face, point, true));
                        None
                    } else {
                        edge_plane = Some((h, value, l.side));
                        Some([(k, 1), (l, 1)])
                    }
                }
            }
        };
        if let Some((other, face, point, face_pair)) = backside {
            let frame = &frames[face.side];
            let pierced = Edge {
                index: frame.pierce(face.index, point),
                ..face
            };
            let first_is_pierced =
                face_pair && matches!(state, State::KK(k, _) if k.side == face.side);
            let (restart, handles) = if first_is_pierced {
                (
                    State::FF(pierced, other),
                    ordered_handles([(pierced, 2), (other, 2)]),
                )
            } else if face_pair {
                (
                    State::FF(other, pierced),
                    ordered_handles([(other, 2), (pierced, 2)]),
                )
            } else {
                (
                    State::PF(other, pierced),
                    ordered_handles([(other, 0), (pierced, 2)]),
                )
            };
            // recalc_mindist pierces up to twice (0x10019a19); the
            // invalid retry pierces once, retains the synapses, and queues
            // a rescue velocity (0x100198fd).
            piercings += 1;
            if invalid || piercings == 2 {
                return Err(QueryFailure::Intrusion(Some(handles)));
            }
            state = restart;
            retained = Some(handles);
            recent_count = 0;
        }
        if let Some(handles) = done {
            let first = handles[0].0.side;
            let canonical = ordered_handles(handles);
            let fa = frames[0].feature(canonical[0]);
            let fb = frames[1].feature(canonical[1]);
            let mut query = super::polyhedron::evaluate(poses[0], poses[1], fa, fb);
            query.first = first;
            if let Some((distance, normal)) = face_plane {
                query.distance = f64::from(distance);
                // Leave_PF stores its transformed plane as three floats
                // (0x1003107e–0x1003108f). Event admission reads those same
                // fields at mindist+0x68. Orient it towards canonical side A.
                query.plane = Some(normal.map(|axis| {
                    let axis = if axis.is_finite() {
                        axis as f32
                    } else {
                        store_single(load(axis))
                    };
                    f64::from(if first == 0 { axis } else { -axis })
                }));
            }
            if let Some((distance, normal)) = point_edge_plane {
                query.distance = f64::from(distance);
                query.plane = Some(normal.map(|axis| if first == 0 { axis } else { -axis }));
            }
            if let Some((h, value, side)) = edge_plane {
                // The mindist stores a rounded local-space plane distance,
                // rather than the length between reconstructed closest points.
                let world = frames[side].native_vector(h, false);
                let sign = if first == 0 { -1. } else { 1. };
                let sq_f64 = (h[2] * h[2] + h[1] * h[1]) + h[0] * h[0];
                let mut certified = None;
                if (1e-200..1e200).contains(&sq_f64) && value.is_finite() {
                    let inv = 1.0 / sq_f64.sqrt();
                    let val_f64 = f64::from(value);
                    let dist_raw = val_f64 * inv;
                    let dist_err = dist_raw.abs() * 1e-12 + f64::MIN_POSITIVE;
                    if let Some(d_f32) = crate::numerics::certify_single(dist_raw, dist_err) {
                        let signed_factor =
                            (if value.is_sign_negative() { -inv } else { inv }) * sign;
                        let mut plane = [0.0; 3];
                        let mut ok = true;
                        for i in 0..3 {
                            let c = world[i] * signed_factor;
                            if world[i] == 0.0 {
                                plane[i] = c;
                            } else if let Some(v) = crate::numerics::certify_single(
                                c,
                                c.abs() * 1e-12 + f64::MIN_POSITIVE,
                            ) {
                                plane[i] = f64::from(v);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            certified = Some((f64::from(d_f32.abs()), plane));
                        }
                    }
                }
                if let Some((dist, plane)) = certified {
                    query.distance = dist;
                    query.plane = Some(plane);
                } else {
                    let hs = h.map(load);
                    let square = store_double(dot_ordered(hs, hs, [2, 1, 0]));
                    let inverse = super::ccd::inverse_sqrt(load(square), 4);
                    query.distance =
                        f64::from(store_single(mul(load(f64::from(value)), inverse)).abs());
                    let factor = mul(
                        load(if value.is_sign_negative() { -1. } else { 1. }),
                        inverse,
                    );
                    query.plane = Some(world.map(|v| {
                        f64::from(store_single(mul(mul(load(v), factor), load(sign))))
                    }));
                }
            }
            return Ok((query, canonical));
        }
    }
    Err(QueryFailure::Intrusion(retained))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_regions_keep_vertex_indices_face_ids_and_winding() {
        let vertices = [[0.; 3], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        // The discarded degenerate triangle leaves a gap in the original face IDs.
        let faces = [[0, 0, 0], [2, 1, 0], [0, 1, 3], [1, 2, 3], [2, 0, 3]];
        let hull = CollisionMesh::new(&vertices, &faces).unwrap();
        let handle = |kind, edge| Handle {
            kind,
            edge,
            first: true,
        };
        assert_eq!(handle(0, 0).hull_region(&hull), 2);
        assert_eq!(handle(1, 0).hull_region(&hull), (1 << 62) | (1 << 16) | 2);
        assert_eq!(
            handle(1, 6).hull_region(&hull),
            handle(1, 0).hull_region(&hull)
        );
        assert_eq!(handle(2, 2).hull_region(&hull), (2 << 62) | 1);
        let triangle = Triangle {
            vertices: [vertices[2], vertices[1], vertices[0]],
            feature: 17,
        };
        assert_eq!(handle(0, 3).triangle_region(&triangle), 1);
        assert_eq!(handle(1, 3).triangle_region(&triangle), (1 << 62) | 1);
        assert_eq!(handle(2, 1).triangle_region(&triangle), (2 << 62) | 17);
        assert_eq!(
            handle(2, 5).triangle_region(&triangle),
            (2 << 62) | (1 << 61) | 17
        );
    }

    #[test]
    fn point_pair_sector_uses_independent_square_stores() {
        let triangle = Triangle {
            vertices: [
                [0.; 3],
                [1., 2.0_f64.powi(-12), 2.0_f64.powi(-30)],
                [0., 1., 0.],
            ],
            feature: 0,
        };
        let geometry = TriangleGeometry::new(triangle.vertices);
        let topology = TopologyView::terminal(&triangle, Some(&geometry));
        assert!(topology.point_sector_edges(0).eq([4, 0]));
        assert!(topology.point_sector_edges(4).eq([0, 4]));
        let edge = topology.point_pair_sector_edge(0);
        assert_eq!(edge.square.to_bits(), 0x3ff0_0000_1000_0000);
        assert_eq!(
            edge.axis.map(f64::to_bits),
            [
                0x3fef_ffff_e000_0030,
                0x3f2f_ffff_e000_0030,
                0x3e0f_ffff_e000_0030,
            ]
        );
        let cutoff = store_double(mul(mul(edge.inverse, load(edge.square)), load(-0.5)));
        assert_eq!(cutoff.to_bits(), 0xbfe0_0000_0000_0008);
    }

    #[test]
    fn point_pair_uses_the_retail_gap_and_plane_stores() {
        let a = [
            f64::from_bits(0x3fe6_83d7_1000_0000),
            f64::from_bits(0x3fe6_bd41_510f_2024),
            0.,
        ];
        let triangles = [1., -1.].map(|sign| Triangle {
            vertices: [[0.; 3], [sign, 0., 0.], [0., sign, 0.]],
            feature: 0,
        });
        let topologies = std::array::from_fn(|i| TopologyView::terminal(&triangles[i], None));
        let basis = rotation([0., 0., 0., 1.]);
        let (query, _) = query_topologies(
            topologies,
            [(a, basis), ([0.; 3], basis)],
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(query.points, [a, [0.; 3]]);
        assert_eq!((query.distance as f32).to_bits(), 0x3f80_0000);
        let normal = query.plane.unwrap().map(|axis| (axis as f32).to_bits());
        assert_eq!(normal, [0x3f34_1eb9, 0x3f35_ea0b, 0]);
    }

    #[test]
    fn point_pair_checks_the_retail_squared_distance_before_walking() {
        let mesh = CollisionMesh::new(
            &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            &[[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        )
        .unwrap();
        let rotation = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        for x in [0., 1e-6] {
            assert!(matches!(
                query_topologies(
                    [mesh.topology(); 2],
                    [([0.; 3], rotation), ([x, 0., 0.], rotation)],
                    None,
                    false,
                    None,
                ),
                Err(QueryFailure::Intrusion(None))
            ));
        }
        assert!(point_pair_is_separated(
            [1e-6_f64.next_up(), 0., 0.],
            [0.; 3]
        ));
        assert!(point_pair_is_separated([8e-7, 8e-7, 0.], [0.; 3]));
    }

    #[test]
    fn compact_point_transforms_keep_the_retail_translation_boundaries() {
        let triangle = Triangle {
            vertices: [[1., 2., 3.], [1., 0., 1.], [0.; 3]],
            feature: 0,
        };
        let topology = TopologyView::terminal(&triangle, None);
        let tiny = f64::from_bits(0x3ca0_0010_0000_0000);
        let diagonal = Frame {
            origin: [tiny, -3., 4.],
            topology,
            rotation: [[1., 0., 0.], [0., -1., 0.], [0., 0., -1.]],
            other_space: None,
        };
        let other = Frame {
            origin: [-tiny, 1., 2.],
            rotation: [[-1., 0., 0.], [0., 1., 0.], [0., 0., -1.]],
            ..diagonal
        };
        assert_eq!(diagonal.vertex_in_other_space(0, &other), [-1., -6., 1.]);

        let small = 2.0_f64.powi(-54);
        let skewed = Frame {
            origin: [-1., 0., 0.],
            rotation: [[1., 0., small], [0., 1., 0.], [0., 0., 1.]],
            ..diagonal
        };
        let identity = Frame {
            origin: [0.; 3],
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            ..diagonal
        };
        assert_eq!(
            compact_vertex_world(skewed.origin, skewed.rotation, skewed.point(1)),
            [0., 0., 1.]
        );
        assert_eq!(skewed.vertex_in_other_space(1, &identity), [small, 0., 1.]);

        let negative_zero = Frame {
            origin: [0.; 3],
            ..other
        };
        // For the first axis the three products are all negative zeros.
        let local = negative_zero.native_local([0., -1., -0.]);
        assert_eq!(local.map(f64::to_bits), [-0., -1., 0.].map(f64::to_bits));
    }

    #[test]
    fn point_edge_uses_the_same_origin_for_both_side_planes() {
        let mesh = CollisionMesh::new(
            &[[-2., -6., -5.], [5., -1., -2.], [3., 3., 2.], [5., 5., -5.]],
            &[[0, 1, 2], [1, 0, 3], [2, 1, 3], [0, 2, 3]],
        )
        .unwrap();
        let frame = Frame {
            origin: [0.; 3],
            topology: mesh.topology(),
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        };
        let point = [3.2500000000000004, 0., -3.875];
        let opposite = frame.topology.opposite(0);
        assert_eq!(frame.checks(0, point)[0], 231.75);
        assert_eq!(frame.checks(opposite, point)[0], 1235.25);
        let normal = compact_face_normal(frame.face(opposite)).map(store_double);
        assert!(dot_wide(sub(point, frame.point(opposite)), normal) > 0.);
        assert_eq!(frame.point_edge_case(0, point), PointEdgeCase::Face(0));
        assert_eq!(frame.point_edge_case(0, point), PointEdgeCase::Face(0));
    }

    #[test]
    fn point_face_neighbor_projection_keeps_wide_vertex_differences() {
        let triangle = Triangle {
            vertices: [[1., 1., 0.], [2.0_f64.powi(-54), 0., 0.], [0., 0., 1.]],
            feature: 0,
        };
        let normal = std::f64::consts::FRAC_1_SQRT_2;
        let direction = [normal, -normal, 0.];
        let geometry = TriangleGeometry::new(triangle.vertices);
        let topology = TopologyView::terminal(&triangle, Some(&geometry));
        let mut wide = None;
        let gradient = topology
            .face_neighbor_gradient(0, direction, &mut wide)
            .unwrap();
        // The native projection is negative before normalization. The
        // old binary64 subtraction rounds the X difference to exactly 1.
        assert_eq!(store_double(gradient).to_bits(), 0xbc7f_ff1f_fcef_ea8f);
        assert_eq!(
            topology.face_neighbor_gradient(0, direction, &mut wide),
            Some(gradient)
        );
    }

    #[test]
    fn edge_pair_keeps_k_when_its_endpoint_check_is_negative_zero() {
        let triangle_k = Triangle {
            vertices: [[0., 0., 1.], [1., 0., 1.], [0., 1., 1.]],
            feature: 0,
        };
        let triangle_l = Triangle {
            vertices: [[0., -1., 0.], [0., 1., 0.], [1., 0., 0.]],
            feature: 0,
        };
        let frames = [&triangle_k, &triangle_l].map(|triangle| Frame {
            origin: [0.; 3],
            topology: TopologyView::triangle(triangle),
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        });
        let k = Edge { side: 0, index: 0 };
        let l = Edge { side: 1, index: 0 };
        let mut pair = edge_pair_checks(&frames[0], k.index, &frames[1], l.index);
        assert_eq!(
            pair.checks[0].map(f32::to_bits),
            [(-0.0f32).to_bits(), 16.0f32.to_bits()]
        );
        assert_eq!(pair.checks[1], [8., 8.]);
        assert_eq!(edge_pair_transition(&frames, k, l, &pair), None);
        pair.checks[0] = [1., -0.];
        assert_eq!(edge_pair_transition(&frames, k, l, &pair), None);
        pair.checks[0] = [-0., -1.];
        assert_eq!(
            edge_pair_transition(&frames, k, l, &pair),
            Some(State::PK(Edge { index: 1, ..k }, l))
        );
        pair.checks[0] = [-1., -0.];
        assert_eq!(
            edge_pair_transition(&frames, k, l, &pair),
            Some(State::PK(k, l))
        );
    }

    #[test]
    fn edge_pair_keeps_world_direction_in_x87_until_the_final_store() {
        let k = Triangle {
            vertices: [[0., 0., 0.], [3., 0., 0.], [0., 1., 0.]],
            feature: 0,
        };
        let l = Triangle {
            vertices: [[0., -1., 1.], [0., 1., 1.], [1., 0., 1.]],
            feature: 0,
        };
        let frames = [&k, &l].map(|triangle| Frame {
            origin: [0.; 3],
            topology: TopologyView::triangle(triangle),
            rotation: [[0.6, -0.8, 0.], [0.8, 0.6, 0.], [0., 0., 1.]],
            other_space: None,
        });
        let [k, l] = &frames;
        assert_eq!(
            k.edge_direction_in_other_space_f64(0, l).map(f64::to_bits),
            [3.0_f64.to_bits(), 0, 0],
        );
        let pair = edge_pair_checks(k, 0, l, 0);
        // 0x10020fa8–0x10020fb0 multiplies the exact zero by the
        // negative K span, preserving the resulting negative zero.
        assert_eq!(
            pair.checks.map(|checks| checks.map(f32::to_bits)),
            [[0x8000_0000, 0x44a2_0000], [0x4422_0000, 0x4422_0000],]
        );

        let tiny = -(1.0 + 2.0_f64.powi(-23)) * 2.0_f64.powi(-53);
        let triangle = Triangle {
            vertices: [[tiny, 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            feature: 0,
        };
        let k = Frame {
            topology: TopologyView::triangle(&triangle),
            ..*k
        };
        let [start, end] = k.topology.edge_vertices(0);
        assert_eq!(crate::numerics::sub_to_double(end[0], start[0]), 1.);
        assert!(1. - tiny > 1.);
    }

    #[test]
    fn leaving_point_face_uses_finite_edge_distances() {
        let point = Triangle {
            vertices: [[-5., -4., 3.], [-5., 1., 1.], [7., 7., 7.]],
            feature: 0,
        };
        let face = Triangle {
            vertices: [[0., 0., 0.], [4., 0., 0.], [0., 4., 0.]],
            feature: 0,
        };
        let [point, face] = [&point, &face].map(|triangle| Frame {
            origin: [0.; 3],
            topology: TopologyView::triangle(triangle),
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        });
        let position = point.vertex_in_other_space(0, &face);
        let checks = face.checks(0, position);
        assert_eq!(checks.map(f32::is_sign_negative), [true, false, true]);
        // The native KK distance and Leave_PF dispatch select the third
        // edge even though clamping the line projections favors the first.
        assert_eq!(
            store_double(edge_pair_square(&point, 0, &face, 0)),
            26.689655172413794
        );
        assert_eq!(store_double(edge_pair_square(&point, 0, &face, 2)), 26.);
        assert_eq!(
            closest_violated_face_edge(&point, 0, &face, 0, checks),
            Some(2)
        );
    }

    #[test]
    fn leaving_edge_pair_keeps_the_native_normal_and_direction_spills() {
        let delta = 2.0_f64.powi(-54);
        let vertices = [[-delta, 0., 0.], [1., 1., 0.], [1., 1., 1.]];
        let normal = compact_face_normal(vertices).map(|v| store_double(v).to_bits());
        assert_eq!(
            normal,
            [1.0_f64.to_bits(), (-1.0_f64).to_bits(), delta.to_bits()]
        );

        let tiny = -(1. + 2.0_f64.powi(-23)) * 2.0_f64.powi(-53);
        let direction = difference_double([1., 1., 0.], [tiny, 0., 0.]);
        let projection = dot_ordered(direction, [-1., 1., 0.].map(load), [1, 2, 0]);
        assert_eq!(store_double(projection).to_bits(), 0);
        assert!(-(1. - tiny) + 1. < 0.);
    }

    #[test]
    fn feature_loop_checks_start_after_the_native_allowance() {
        let a = Triangle {
            vertices: [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            feature: 0,
        };
        let b = Triangle {
            vertices: [[0., 0., 1.], [1., 0., 1.], [0., 1., 1.]],
            feature: 0,
        };
        let frames = [&a, &b].map(|triangle| Frame {
            origin: [0.; 3],
            topology: TopologyView::triangle(triangle),
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        });
        let pair = [
            (Edge { side: 0, index: 1 }, 0),
            (Edge { side: 1, index: 2 }, 1),
        ];
        let mut exact = LoopCheck::new(false);
        for _ in 0..20 {
            assert!(!exact.repeated(&frames, pair));
        }
        assert!(!exact.repeated(&frames, pair));
        assert!(exact.repeated(&frames, [pair[1], pair[0]]));

        let mut invalid = LoopCheck::new(true);
        assert!(!invalid.repeated(&frames, pair));
        assert!(invalid.repeated(&frames, pair));
    }

    #[test]
    fn pierced_faces_restart_with_the_original_directed_edge_pair() {
        let cube_side = TopologyView::triangle(&Triangle {
            vertices: [[2.5, 2.5, 2.5], [2.5, -2.5, 2.5], [2.5, -2.5, -2.5]],
            feature: 0,
        });
        let floor_side = TopologyView::triangle(&Triangle {
            vertices: [
                [-3.042224884033203, -2.0693435668945313, -1.0866928100585938],
                [-3.042224884033203, 2.9306564331054688, 3.9133071899414063],
                [-3.042224884033203, 2.9306564331054688, -1.0866928100585938],
            ],
            feature: 0,
        });
        let mut frames = [
            Frame {
                other_space: None,
                origin: [727.9403076171875, -23.663257598876953, -637.8235473632812],
                topology: cube_side,
                rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            },
            Frame {
                other_space: None,
                origin: [731.8535766601562, -29.448528289794922, -637.2813110351562],
                topology: floor_side,
                rotation: [
                    [-1.685873969314855e-7, 0., -0.9999999999999858],
                    [0., 1., 0.],
                    [0.9999999999999858, 0., -1.685873969314855e-7],
                ],
            },
        ];
        let a = Edge { side: 0, index: 1 };
        let b = Edge { side: 1, index: 1 };
        // Both edge indices are relative to their face. The native FF
        // dispatch (0x10019aa0) selected their matching directed KK pair.
        assert_eq!(face_pair_seed(&frames, a, b), State::KK(a, b));
        frames[0].origin = [727.9403076156417, -23.690777994383623, -637.814378539448];
        assert_eq!(
            face_pair_seed(&frames, a, b),
            State::PK(Edge { index: 2, ..a }, b)
        );
    }

    #[test]
    fn point_edge_query_provides_the_halfspace_plane() {
        let topology = TopologyView::triangle(&Triangle {
            vertices: [
                [3.2497076988220215, -2.7180352210998535, 0.4381769895553589],
                [3.616156578063965, 4.5589070320129395, -0.4381769895553589],
                [3.2497076988220215, 4.562158584594727, 0.4381769895553589],
            ],
            feature: 0,
        });
        let frame = Frame {
            other_space: None,
            origin: [0.; 3],
            topology,
            rotation: [
                [
                    0.7063695231538225,
                    -3.982883665900502e-6,
                    -0.7078432713133452,
                ],
                [
                    3.857267667165815e-5,
                    0.9999999987160011,
                    3.286557986681912e-5,
                ],
                [
                    0.7078432702735754,
                    -5.051865361727735e-5,
                    0.7063695224004753,
                ],
            ],
        };
        let point = [10.352272938986081, -2.483473146740653, 15.70562475589133];
        let projection =
            frame.project_edge(2, difference_wide(point, frame.point(2)).map(spill_double));
        let (gap, normal) = projection.halfspace(projection.lot_in_world(&frame));
        assert_eq!(gap.to_bits(), 0x4186_b5a2);
        assert_eq!(
            normal.map(|v| (v as f32).to_bits()),
            [0xbeb0_0ca8, 0x3841_3a05, 0x3f70_6400]
        );
    }

    #[test]
    fn nearly_parallel_edge_checks_match_original() {
        let fixed = TopologyView::triangle(&Triangle {
            vertices: [
                [1.9577789306640625, -2.0693435668945313, -1.0866928100585938],
                [1.9577789306640625, 2.9306564331054688, -6.086692810058594],
                [1.9577789306640625, 2.9306564331054688, -1.0866928100585938],
            ],
            feature: 0,
        });
        let cube = TopologyView::triangle(&Triangle {
            vertices: [[-2.5, 2.5, 2.5], [-2.5, -2.5, 2.5], [2.5, -2.5, 2.5]],
            feature: 0,
        });
        let k = Frame {
            other_space: None,
            origin: [731.8535766601562, -29.448528289794922, -637.2813110351562],
            topology: fixed,
            rotation: [
                [-1.685873969314855e-7, 0., -0.9999999999999858],
                [0., 1., 0.],
                [0.9999999999999858, 0., -1.685873969314855e-7],
            ],
        };
        let l = Frame {
            other_space: None,
            origin: [737.9403076171875, -23.663257598876953, -637.8274536132813],
            topology: cube,
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        };
        let checks = edge_pair_checks(&k, 5, &l, 1).checks;
        assert_eq!(
            checks.map(|edge| edge.map(f32::to_bits)),
            [[0xa1d8_a51a, 0x21d8_b106], [0xa1d8_ab10, 0x21d8_b6fc]],
        );
    }

    #[test]
    fn squared_edge_distances_keep_native_rounding_and_endpoint_selection() {
        // Outputs from 0x10021420 with compact f32 vertices and an f64 point.
        let short = EdgeDistance::new([[0.; 3], [2.0_f64.powi(-30), 0., 0.]]);
        assert_eq!(
            store_double(short.squared_to_line([2.0_f64.powi(-31), 3., 4.])),
            25.
        );
        let oblique = EdgeDistance::new([
            [
                -26.45842933654785,
                28.062265396118164,
                -0.059252627193927765,
            ],
            [-25.24519920349121, -21.55430793762207, 24.975820541381836],
        ]);
        let point = [12.36757714321697, 27.45821414396307, 27.723674056833424];
        assert_eq!(
            store_double(oblique.squared_to_line(point)).to_bits(),
            0x40a0_4d0f_4eb6_487f
        );

        let frame = Frame {
            topology: TopologyView::triangle(&Triangle {
                vertices: [[0.; 3], [1., 0., 0.], [0., 1., 0.]],
                feature: 0,
            }),
            origin: [0.; 3],
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        };
        // The parallel fallback at 0x10020e4a chooses the finite edge.
        for (x, expected) in [(-2., 29.), (0.5, 25.), (3., 29.)] {
            assert_eq!(
                store_double(point_segment_square(&frame, 0, [x, 3., 4.])),
                expected
            );
        }
    }

    #[test]
    fn outside_face_edge_choice_matches_native_minimum_store() {
        let triangle = Triangle {
            vertices: [[0.; 3], [1., 0., 0.], [0., 1., 0.]],
            feature: 0,
        };
        let frame = Frame {
            topology: TopologyView::triangle(&triangle),
            origin: [0.; 3],
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        };
        let point = [
            0xbfca_abd8_a206_a060,
            0xbfee_7876_a438_cc1d,
            0x3fd6_6d1b_db6a_d4c4,
        ]
        .map(f64::from_bits);
        let first = point_segment_square(&frame, 0, point);
        assert_eq!(first, point_segment_square(&frame, 2, point));
        assert!(first < spill_double(first));
        assert_eq!(closest_face_edge(&frame, 0, point), Some(2));
    }

    #[test]
    fn parallel_edge_checks_keep_the_first_equal_distance() {
        let first = TopologyView::triangle(&Triangle {
            vertices: [[0., 0., 0.], [2., 0., 0.], [0., -2., 0.]],
            feature: 0,
        });
        let second = TopologyView::triangle(&Triangle {
            vertices: [[1., 1., 0.], [3., 1., 0.], [1., -1., 0.]],
            feature: 0,
        });
        let frame = |topology| Frame {
            other_space: None,
            origin: [0.; 3],
            topology,
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        };
        assert_eq!(
            edge_pair_checks(&frame(first), 0, &frame(second), 0).checks,
            [[-1., 2.], [-6., 10.]],
        );
    }

    #[test]
    fn directed_feature_coordinates_match_original_near_face_boundaries() {
        let topology = TopologyView::triangle(&Triangle {
            vertices: [
                [-12.613624572753906, 5.000001907348633, -0.24308693408966064],
                [
                    -12.613622665405273,
                    1.430511474609375e-6,
                    -0.24308693408966064,
                ],
                [-12.613624572753906, 5.000001907348633, -5.243086814880371],
            ],
            feature: 0,
        });
        let frame = Frame {
            other_space: None,
            origin: [0.; 3],
            topology,
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        };
        let near_edge = [-12.62, 2.5000016689300546, -2.7430868742763993];
        let near_vertex = [-12.6, 5.000001907348635, -0.2430869340896606];
        assert_eq!(
            frame.checks(0, near_edge).map(f32::to_bits),
            [0x439c_4001, 0x34b1_3c44, 0x439c_4001]
        );
        assert_eq!(
            frame.checks(1, near_vertex).map(f32::to_bits),
            [0x441c_4001, 0x352e_64fb, 0x0000_0000]
        );
        assert_eq!(
            frame.edge_checks(2, near_vertex).map(f32::to_bits),
            [0x41c7_ffff, 0xa5a0_0000]
        );
    }

    #[test]
    fn point_face_gap_matches_original_at_contact_distance() {
        let topology = TopologyView::triangle(&Triangle {
            vertices: [
                [-12.613624572753906, 5.000001907348633, -0.24308693408966064],
                [
                    -12.613622665405273,
                    1.430511474609375e-6,
                    -0.24308693408966064,
                ],
                [-12.613624572753906, 5.000001907348633, -5.243086814880371],
            ],
            feature: 0,
        });
        let frame = Frame {
            other_space: None,
            origin: [841.290771484375, -73.48675537109375, -260.8902282714844],
            topology,
            rotation: [[-1., 0., 0.], [0., 1., 0.], [0., 0., -1.]],
        };
        // Local positions from calc_pos_other_space and stored mindist
        // lengths and normals from p_minimize_Leave_PF.
        for (point, expected_gap) in [
            (
                [-11.975344611325795, 4.1260195360957965, -0.7571458446378188],
                0x3f23_664b,
            ),
            (
                [-12.599694223277424, 4.117610024439827, -3.252530948903029],
                0x3c64_3ab5,
            ),
            (
                [-12.603624236658447, 4.117616999786705, -3.2588037159706573],
                0x3c23_d70a,
            ),
        ] {
            let (gap, normal) = frame.face_separation(1, point);
            assert_eq!(gap.to_bits(), expected_gap);
            assert_eq!(
                normal.map(|axis| (axis as f32).to_bits()),
                [0xbf80_0000, 0x34cc_cccc, 0]
            );
        }
    }

    #[test]
    fn point_face_gap_preserves_the_compact_face_cross_product() {
        let triangle = Triangle {
            vertices: [[-2.0_f64.powi(-54), 0., 0.], [1., 1., 0.], [1., 1., 1.]],
            feature: 0,
        };
        let geometry = TriangleGeometry::new(triangle.vertices);
        let frame = Frame {
            topology: TopologyView::terminal(&triangle, Some(&geometry)),
            origin: [0.; 3],
            rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            other_space: None,
        };
        let (gap, normal) = frame.face_separation(0, [0.5, 0.5, 0.25]);
        assert_eq!(gap.to_bits(), 0x2462_44f3);
        assert_eq!(
            normal.map(f64::to_bits),
            [
                0x3fe6_a09e_667f_3bcc,
                0xbfe6_a09e_667f_3bcc,
                0x3c86_a09e_667f_3bcc,
            ]
        );
        assert_eq!(
            normal.map(|axis| store_single(load(axis)).to_bits()),
            [0x3f35_04f3, 0xbf35_04f3, 0x2435_04f3,]
        );

        let point = TopologyView {
            points: &[[0.; 3]],
            edges: &[(0, 0, 0)],
            pierces: &[],
            face_checks: &[],
            edge_cache: &[],
        };
        let identity = frame.rotation;
        let poses = [([0.5, 0.5, 0.25], identity), ([0.; 3], identity)];
        let point_handle = Handle {
            kind: 0,
            edge: 0,
            first: true,
        };
        let face_handle = Handle {
            kind: 2,
            edge: 0,
            first: false,
        };
        for (sides, poses, handles, sign) in [
            (
                [point, frame.topology],
                poses,
                [point_handle, face_handle],
                0,
            ),
            (
                [frame.topology, point],
                [poses[1], poses[0]],
                [face_handle, point_handle],
                1 << 31,
            ),
        ] {
            let (closest, _) = query_topologies(sides, poses, Some(handles), false, None).unwrap();
            assert_eq!(closest.distance.to_bits(), f64::from(gap).to_bits());
            assert_eq!(
                closest.plane.unwrap().map(|axis| (axis as f32).to_bits()),
                [0x3f35_04f3, 0xbf35_04f3, 0x2435_04f3].map(|bits| bits ^ sign)
            );
        }
    }

    #[test]
    fn face_pair_seed_uses_the_original_normalized_hesse_plane() {
        let plane = HessePlane::new([[-2.0_f64.powi(-54), 0., 0.], [1., 1., 0.], [1., 1., 1.]]);
        assert_eq!(
            plane.normal.map(|v| store_double(v).to_bits()),
            [
                0x3fe6_a09e_667f_3bcd,
                0xbfe6_a09e_667f_3bcd,
                0xbc86_a09e_667f_3bcd,
            ]
        );
        assert_eq!(store_double(plane.offset).to_bits(), 0x3c86_a09e_667f_3bcd);
        assert_eq!(
            store_double(plane.squared_distance([0.5, 0.5, 0.25])).to_bits(),
            0x3912_0054_0188_0ab9
        );
    }
}
