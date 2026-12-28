//! Persistent contact pressure and the two-dimensional friction spring.
//! Arithmetic follows Physics_RT's single-contact controllers; this state lives
//! with the contact, rather than being reset at each input or solver iteration.
use super::ccd::inverse_sqrt as inverse_sqrt_wide;
use super::{Body, Contact, ContactKey, collision::Triangle, math::*};
use crate::numerics::Extended as E;
use crate::numerics::{
    add, add_mul_to_double, add_single, add_to_double, certify_double_sum, certify_single,
    cross2_to_double, div_to_double, exact_mul_ok, load, load_single, mul, mul_single,
    multiply_to_double, spill_double, spill_single, square_root, store_double, store_single, sub,
    sub_double, sub_to_double, two_sum,
};
type F = [f32; 3];
fn f(v: f32) -> E {
    load_single(v)
}
fn div(a: E, b: E) -> E {
    a / b
}
use crate::numerics::dot_single as dot;
fn cross(a: F, b: F) -> [E; 3] {
    let mut p = std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        sub_double(
            f64::from(a[j]) * f64::from(b[k]),
            f64::from(a[k]) * f64::from(b[j]),
        )
    });
    p[2] = spill_single(p[2]);
    p
}
/// Certify `store_single(sub(load(a), load(b)))` for exact `f64` inputs `a` and `b`
/// (including exact 48-bit `f32 * f32` products). IEEE-754 subtraction of exact `f64`
/// inputs is correctly rounded, so `|d - exact| <= 0.5 ulp(d)` (and exact when `d == 0.`).
#[inline(always)]
fn sub_exact_to_single(a: f64, b: f64) -> Option<f32> {
    let d = a - b;
    if !d.is_finite() {
        return None;
    }
    if d == 0. {
        return Some(d as f32);
    }
    certify_single(d, d.abs() * (2. * f64::EPSILON) + f64::MIN_POSITIVE)
}

#[inline]
fn cross_store_single(a: F, b: F) -> F {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        let p1 = f64::from(a[j]) * f64::from(b[k]);
        let p2 = f64::from(a[k]) * f64::from(b[j]);
        sub_exact_to_single(p1, p2).unwrap_or_else(|| store_single(sub_double(p1, p2)))
    })
}
fn inverse_sqrt(square: f32) -> E {
    inverse_sqrt_wide(f(square), 3)
}
fn inverse_sqrt_double(square: f64) -> E {
    inverse_sqrt_wide(load(square), 4)
}
#[cold]
#[inline(never)]
fn normalize_slow(v: F) -> F {
    let square = add(
        add(mul_single(v[0], v[0]), mul_single(v[1], v[1])),
        mul_single(v[2], v[2]),
    );
    // IVP_U_Float_Point::normize (0x1000e030) leaves the input untouched
    // when the wide squared length is below P_DOUBLE_EPS.
    if square < load(1e-19) {
        return v;
    }
    super::ccd::normalized_single(v.map(f64::from), square, 3)
}
#[inline]
fn normalize(v: F) -> F {
    let [x, y, z] = v.map(f64::from);
    let sq = (x * x + y * y) + z * z;
    if sq.is_finite() {
        if sq < 0.99e-19 {
            return v;
        }
        if sq > 1.01e-19 {
            let inv = 1.0_f64 / sq.sqrt();
            if inv.is_finite() {
                let mut out = [0.0_f32; 3];
                let mut ok = true;
                for (i, &c) in [x, y, z].iter().enumerate() {
                    let p = c * inv;
                    if c == 0. {
                        out[i] = p as f32;
                    } else if let Some(val) = certify_single(
                        p,
                        p.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE,
                    ) {
                        out[i] = val;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return out;
                }
            }
        }
    }
    normalize_slow(v)
}
#[derive(Debug, Clone, Copy)]
enum SurfaceKind {
    Face,
    Edge,
    Vertex,
    Sphere,
}

#[derive(Clone, Copy)]
struct ContactTangent {
    raw: F,
    axes: Option<[F; 2]>,
}

impl ContactTangent {
    fn new(raw: F) -> Self {
        Self { raw, axes: None }
    }

    fn axes(&mut self, normal: F) -> [F; 2] {
        // recalc_friction_s_vals stores both axes (0x1001fb5a–0x1001fb96).
        // The subsequent controllers read those same rounded values.
        *self.axes.get_or_insert_with(|| {
            let first = normalize(self.raw);
            [first, cross_store_single(normal, first)]
        })
    }
}

impl std::fmt::Debug for ContactTangent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The cached axes are derived from the recorded contact normal and tangent.
        self.raw.fmt(formatter)
    }
}

#[derive(Clone)]
struct PolyContact {
    features: [super::polyhedron::Feature; 2],
    first: usize,
    point: V,
    face_normal: V,
    cached_face_matrix: Option<M>,
}

impl std::fmt::Debug for PolyContact {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The local normal is derived from the directed face vertices.
        let [a, b] = self.features;
        (a, b, self.first, self.point).fmt(formatter)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Friction {
    sphere: u32,
    plane_normal: V,
    plane_point: V,
    tangent: ContactTangent,
    spans: [f32; 2],
    last_time: f64,
    inverse_worst_mass: f32,
    pressure: f32,
    pull_since: i32,
    old_energy: f32,
    energy_change: f32,
    local_normal: V,
    vertices: [V; 3],
    broken: bool,
    // CP+0x60: polygon feature containment is rechecked after a spring has
    // slipped, rather than on every geometry refresh (0x1001ee70).
    check_geometry: bool,
    kind: SurfaceKind,
    separation: f32,
    poly: Option<PolyContact>,
}
impl Friction {
    pub fn body_id(&self) -> u32 {
        self.sphere
    }
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.last_time = (self.last_time - old_time).min(0.);
    }
    #[inline(never)]
    fn update_poly(&mut self, sphere: &Body, mesh: &Body, time: f64, cache_result: bool) {
        let Some(poly) = &mut self.poly else {
            return;
        };
        use super::polyhedron::Feature;
        let [a, b] = poly.features;
        let first = poly.first;
        let poses = [sphere, mesh].map(|body| body.query_pose(time, cache_result));
        let vertex_world = |side: usize, vertex| {
            let (origin, rotation) = poses[side];
            compact_vertex_world(origin, rotation, vertex)
        };
        // recalc_friction_s_vals dispatches on the saved synapse types
        // (0x1001f9ef–0x1001facd). PP, PF and PK use the native point
        // transform, and KK computes its own contact anchor.
        let point = match (a, b) {
            (Feature::Point(vertex), Feature::Point(other)) => {
                // Both vertices go through give_world_coords_AT. PP
                // keeps the first vertex as its anchor (0x1001f050).
                let point = vertex_world(0, vertex);
                let other = vertex_world(1, other);
                let (normal, distance, tangent) = point_pair_geometry(point, other);
                self.plane_normal = normal.map(|v| -f64::from(v));
                self.separation = distance;
                self.tangent = ContactTangent::new(tangent);
                point
            }
            (Feature::Point(vertex), Feature::Face(v))
            | (Feature::Face(v), Feature::Point(vertex)) => {
                let face = usize::from(matches!(b, Feature::Face(_)));
                let point = vertex_world(1 - face, vertex);
                let local = poly.face_normal;
                let (origin, matrix) = poses[face];
                let same_matrix = poly.cached_face_matrix.is_some_and(|prev| {
                    prev[0][0].to_bits() == matrix[0][0].to_bits()
                        && prev[0][1].to_bits() == matrix[0][1].to_bits()
                        && prev[0][2].to_bits() == matrix[0][2].to_bits()
                        && prev[1][0].to_bits() == matrix[1][0].to_bits()
                        && prev[1][1].to_bits() == matrix[1][1].to_bits()
                        && prev[1][2].to_bits() == matrix[1][2].to_bits()
                        && prev[2][0].to_bits() == matrix[2][0].to_bits()
                        && prev[2][1].to_bits() == matrix[2][1].to_bits()
                        && prev[2][2].to_bits() == matrix[2][2].to_bits()
                });
                if !same_matrix {
                    let edge = super::math::sub(v[1], v[0]);
                    // p_calc_friction_qr_PF keeps the directed face normal
                    // when the point crosses the plane (0x1001ef73).
                    self.plane_normal = compact_vector(matrix, local, false);
                    self.tangent = ContactTangent::new(super::impact::project(
                        matrix,
                        edge.map(|v| v as f32),
                        false,
                    ));
                    poly.cached_face_matrix = Some(matrix);
                }
                let local_point = point_face_local_point(matrix, point, origin);
                // recalc_friction_s_vals clamps a negative gap to zero
                // after updating the point and normal (0x1001fb31).
                self.separation = point_face_separation(local, local_point, v[0]);
                let triangle = Triangle {
                    vertices: v,
                    feature: 0,
                };
                self.broken |= std::mem::take(&mut self.check_geometry)
                    && !triangle.contains_projection(local_point);
                point
            }
            (Feature::Edge(x), Feature::Edge(y)) => {
                let recheck = std::mem::take(&mut self.check_geometry);
                let geometry = edge_contact(poses, [x, y], first, recheck);
                let point = geometry.0;
                self.plane_normal = geometry.1;
                self.tangent = ContactTangent::new(geometry.2);
                self.separation = geometry.3;
                // The impact system can refresh a row again after its
                // one-shot containment check. Keep it broken until removal.
                self.broken |= geometry.4;
                if super::trace::settings()
                    .ccd_samples
                    .is_some_and(|id| id == sphere.id || id == mesh.id)
                    && super::trace::settings()
                        .collision
                        .is_some_and(|t| time >= t && time < t + 0.001)
                {
                    let normal = geometry.1.map(|v| if first == 0 { -v } else { v });
                    eprintln!(
                        "EDGE_CONTACT {{\"time\":{time},\"a\":{},\"b\":{},\"positions\":{:?},\"rotations\":{:?},\"edges\":{:?},\"first\":{first},\"point\":{point:?},\"normal\":{normal:?},\"tangent\":{:?},\"gap\":{},\"recheck\":{recheck},\"broken\":{}}}",
                        sphere.id,
                        mesh.id,
                        poses.map(|p| p.0),
                        poses.map(|p| p.1),
                        [x, y],
                        geometry.2,
                        geometry.3,
                        geometry.4
                    );
                }
                point
            }
            (Feature::Point(vertex), Feature::Edge(edge)) => {
                let point = vertex_world(0, vertex);
                let (origin, matrix) = poses[1];
                let [a, b] = edge.map(|p| compact_vertex_world(origin, matrix, p));
                let recheck = std::mem::take(&mut self.check_geometry);
                let (normal, tangent, distance, broken) =
                    point_edge_contact(point, a, b, recheck);
                self.plane_normal = normal.map(|v| -f64::from(v));
                self.tangent = ContactTangent::new(tangent);
                self.separation = distance;
                self.broken |= broken;
                point
            }
            _ => {
                let query = super::polyhedron::evaluate(poses[0], poses[1], a, b);
                let delta = super::math::sub(query.points[0], query.points[1]);
                let normal = normalize(delta.map(|v| v as f32));
                self.plane_normal = normal.map(f64::from);
                let axis = match b {
                    Feature::Edge(v) => {
                        transform(poses[1].1, super::math::sub(v[1], v[0])).map(|v| v as f32)
                    }
                    _ => [1., 0., 0.],
                };
                self.tangent = ContactTangent::new(normalize(cross_store_single(axis, normal)));
                self.separation = query.distance as f32;
                query.points[usize::from(matches!(b, Feature::Point(_)))]
            }
        };
        poly.point = point;
    }

    #[cold]
    #[inline(never)]
    fn face_raw_distance_slow(&self, sphere_origin: V) -> f32 {
        let raw = sub(
            dot_double(self.plane_normal, sphere_origin),
            dot_double(self.plane_normal, self.plane_point),
        );
        store_single(raw)
    }

    fn update(&mut self, sphere: &Body, mesh: &Body, time: f64, cache_result: bool) {
        if self.poly.is_some() {
            self.update_poly(sphere, mesh, time, cache_result);
            return;
        }
        let sphere_origin = sphere.origin();
        let mesh_pose = || {
            if mesh.fixed {
                // The fixed side reads the original object cache
                // (p_calc_friction_qr_PF, call at 0x1001eeb6).
                mesh.query_pose(time, cache_result)
            } else {
                (mesh.origin(), mesh.orientation_basis())
            }
        };
        match self.kind {
            SurfaceKind::Sphere => {
                let (normal, distance, tangent) = point_pair_geometry(sphere_origin, mesh.origin());
                self.plane_normal = normal.map(|v| -f64::from(v));
                self.separation = store_single(sub(
                    f(distance),
                    add(f(sphere.radius() as f32), f(mesh.radius() as f32)),
                ))
                .max(0.);
                self.tangent = ContactTangent::new(tangent);
                self.broken = false;
            }
            SurfaceKind::Face => {
                let (mesh_origin, matrix) = mesh_pose();
                let center = inverse(matrix, super::math::sub(sphere_origin, mesh_origin));
                if !mesh.fixed {
                    self.plane_normal = transform(matrix, self.local_normal);
                    self.plane_point = add_world(mesh_origin, transform(matrix, self.vertices[0]));
                    self.tangent = ContactTangent::new(super::impact::project(
                        matrix,
                        super::math::sub(self.vertices[1], self.vertices[0]).map(|v| v as f32),
                        false,
                    ));
                }
                let raw_f32 = {
                    let n = self.plane_normal;
                    let s = sphere_origin;
                    let p = self.plane_point;
                    let a0 = n[0] * s[0];
                    let a1 = n[1] * s[1];
                    let a2 = n[2] * s[2];
                    let b0 = n[0] * p[0];
                    let b1 = n[1] * p[1];
                    let b2 = n[2] * p[2];
                    let d0 = (a2 + a1) + a0;
                    let d1 = (b2 + b1) + b0;
                    let diff = d0 - d1;
                    let mag = a0.abs()
                        + a1.abs()
                        + a2.abs()
                        + b0.abs()
                        + b1.abs()
                        + b2.abs()
                        + d0.abs()
                        + d1.abs();
                    let err = mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE;
                    if diff.is_finite() && err.is_finite() && diff + err <= 0. {
                        // Clamped to 0 after subtracting non-negative sphere radius.
                        Some(0.0_f32)
                    } else {
                        certify_single(diff, err)
                    }
                }
                .unwrap_or_else(|| self.face_raw_distance_slow(sphere_origin));
                self.separation = (raw_f32 - sphere.radius() as f32).max(0.);
                let triangle = Triangle {
                    vertices: self.vertices,
                    feature: 0,
                };
                self.broken = !triangle.contains_projection(center);
            }
            SurfaceKind::Edge => {
                let (mesh_origin, matrix) = mesh_pose();
                let a = compact_vertex_world(mesh_origin, matrix, self.vertices[0]);
                let b = compact_vertex_world(mesh_origin, matrix, self.vertices[1]);
                let (normal, tangent, distance, broken) =
                    point_edge_contact(sphere_origin, a, b, true);
                self.separation = (distance - sphere.radius() as f32).max(0.);
                self.plane_normal = normal.map(|v| -f64::from(v));
                self.tangent = ContactTangent::new(tangent);
                self.broken = broken;
            }
            SurfaceKind::Vertex => {
                let (mesh_origin, matrix) = mesh_pose();
                // recalc_friction_s_vals transforms the compact vertex at
                // 0x1001fa54–0x1001fa6b, then calls the shared PP geometry.
                let vertex = compact_vertex_world(mesh_origin, matrix, self.vertices[0]);
                let (normal, distance, tangent) = point_pair_geometry(sphere_origin, vertex);
                self.separation = (distance - sphere.radius() as f32).max(0.);
                self.plane_normal = normal.map(|v| -f64::from(v));
                self.tangent = ContactTangent::new(tangent);
                self.broken = false;
            }
        }
    }

    fn gap(&self, _sphere: &Body) -> f32 {
        self.separation
    }
    pub fn penetration_speed(&self, psi: f64) -> f64 {
        let penetration = load_single(self.separation);
        let minimum = load(super::COLLISION_DISTANCE);
        let speed = if penetration < minimum {
            mul(sub(minimum, penetration), load(1. / psi))
        } else {
            load(0.)
        };
        store_double(speed)
    }
    pub fn surface_contact(&self, sphere: &Body) -> (F, V) {
        let normal = self.plane_normal.map(|v| (-v) as f32);
        if let Some(poly) = &self.poly {
            return (normal, poly.point);
        }
        let origin = sphere.origin();
        let radius = f64::from(sphere.radius() as f32);
        let point =
            std::array::from_fn(|i| add_mul_to_double(origin[i], f64::from(normal[i]), radius));
        (normal, point)
    }

    pub fn triangle(
        triangle: &Triangle,
        mesh: &Body,
        sphere: &Body,
        outward: V,
        time: f64,
        entry: Option<super::proximity::Feature>,
    ) -> Self {
        let center = inverse(
            mesh.orientation_basis(),
            super::math::sub(sphere.origin(), mesh.origin()),
        );
        let vertices = triangle.vertices;
        let feature = triangle.closest_feature(center).1;
        use super::proximity::Feature;
        let (kind, (start, finish)) = match feature {
            Feature::Vertex(i) => (SurfaceKind::Vertex, (i % 3, (i + 1) % 3)),
            Feature::Edge(i) => {
                let endpoints = entry
                    .map(|f| f.advance(triangle, center))
                    .filter(|f| matches!(f, Feature::Edge(_)))
                    .map(|f| f.edge_vertices())
                    .filter(|&(a, b)| (a == i && b == (i + 1) % 3) || (b == i && a == (i + 1) % 3))
                    .unwrap_or((i, (i + 1) % 3));
                (SurfaceKind::Edge, endpoints)
            }
            Feature::Face(_) => {
                // A two-sided triangle retains a directed edge. Taking
                // just its first vertex switches the friction basis to
                // the other edge when the sphere is on the reverse face.
                let face = entry
                    .unwrap_or(Feature::Vertex(0))
                    .advance(triangle, center);
                (SurfaceKind::Face, face.edge_vertices())
            }
        };
        let [a, b, c] = [
            vertices[start],
            vertices[finish],
            vertices[3 - start - finish],
        ];
        let edge = super::math::sub(b, a);
        let local = local_face_normal([a, b, c]);
        let matrix = mesh.orientation_basis();
        let mut normal = transform(matrix, local);
        if super::math::dot(normal, outward) < 0. {
            normal = normal.map(|v| -v);
        }
        let tangent = super::impact::project(matrix, edge.map(|v| v as f32), false);
        let mut state = Self {
            sphere: sphere.id,
            plane_normal: normal,
            plane_point: add_world(mesh.origin(), transform(matrix, a)),
            tangent: ContactTangent::new(tangent),
            spans: [0.; 2],
            last_time: time,
            inverse_worst_mass: 0.,
            pressure: 0.,
            pull_since: 0,
            old_energy: 0.,
            energy_change: 0.,
            local_normal: if super::math::dot(transform(matrix, local), outward) < 0. {
                local.map(|v| -v)
            } else {
                local
            },
            vertices: [a, b, c],
            broken: false,
            check_geometry: true,
            kind,
            separation: 0.,
            poly: None,
        };
        state.update(sphere, mesh, time, false);
        state
    }
    pub fn spheres(a: &Body, b: &Body, time: f64) -> Self {
        // Physics_RT compares CK3dEntity addresses as unsigned values
        // (0x100164c1–0x100164d5).
        let (a, b) = if a.entity_address >= b.entity_address {
            (a, b)
        } else {
            (b, a)
        };
        let mut state = Self {
            sphere: a.id,
            plane_normal: [0.; 3],
            plane_point: [0.; 3],
            tangent: ContactTangent::new([0.; 3]),
            spans: [0.; 2],
            last_time: time,
            inverse_worst_mass: 0.,
            pressure: 0.,
            pull_since: 0,
            old_energy: 0.,
            energy_change: 0.,
            local_normal: [0.; 3],
            vertices: [[0.; 3]; 3],
            broken: false,
            check_geometry: true,
            kind: SurfaceKind::Sphere,
            separation: 0.,
            poly: None,
        };
        state.update(a, b, time, false);
        state
    }
    pub fn matches_polyhedron(&self, primary: u32, query: &super::polyhedron::Closest) -> bool {
        let features = if query.first == 0 {
            [query.a, query.b]
        } else {
            [query.b, query.a]
        };
        self.sphere == primary
            && self.poly.as_ref().is_some_and(|p| {
                p.first == 0
                    && p.features
                        .iter()
                        .zip(features)
                        .all(|(a, b)| a.same_geometry(b))
            })
    }

    pub fn polyhedron(a: &Body, b: &Body, query: super::polyhedron::Closest, time: f64) -> Self {
        use super::polyhedron::Feature;
        let (a, b, first_feature, second_feature, point) = if query.first == 0 {
            (a, b, query.a, query.b, query.points[0])
        } else {
            (b, a, query.b, query.a, query.points[1])
        };
        // IVP_Contact_Point computes the inverse face length once at
        // 0x1001a9cb–0x1001a9d6. The scaled local face normal is also
        // invariant for the lifetime of these directed vertices.
        let local_normal = match (first_feature, second_feature) {
            (_, Feature::Face(vertices)) | (Feature::Face(vertices), _) => {
                local_face_normal(vertices)
            }
            _ => [0.; 3],
        };
        let mut state = Self {
            sphere: a.id,
            plane_normal: [0.; 3],
            plane_point: query.points[1],
            tangent: ContactTangent::new([0.; 3]),
            spans: [0.; 2],
            last_time: time,
            pull_since: 0,
            old_energy: 0.,
            energy_change: 0.,
            inverse_worst_mass: 0.,
            pressure: 0.,
            local_normal: [0.; 3],
            vertices: [[0.; 3]; 3],
            broken: false,
            check_geometry: true,
            kind: SurfaceKind::Face,
            separation: 0.,
            poly: Some(PolyContact {
                features: [first_feature, second_feature],
                first: 0,
                point,
                face_normal: local_normal,
                cached_face_matrix: None,
            }),
        };
        state.update(a, b, time, false);
        state
    }
}

fn local_face_normal([a, b, c]: [V; 3]) -> V {
    let raw = cross_double(super::math::sub(b, a), super::math::sub(c, a));
    let square = add(
        add(mul(raw[0], raw[0]), mul(raw[1], raw[1])),
        mul(raw[2], raw[2]),
    );
    let inverse = spill_single(div(load(1.), square_root(square)));
    raw.map(|component| store_double(mul(component, inverse)))
}

#[cold]
#[inline(never)]
fn point_pair_geometry_slow(first: V, second: V) -> (F, f32, F) {
    // p_calc_friction_s_PP (0x1001f061–0x1001f07f) computes each
    // displacement in x87 and stores it in f64 before normalization.
    let p: [E; 3] = std::array::from_fn(|i| spill_double(sub(load(second[i]), load(first[i]))));
    let square = add(add(mul(p[0], p[0]), mul(p[1], p[1])), mul(p[2], p[2]));
    let (normal, distance) = if square < load(1e-19) || square.is_nan() {
        (p.map(store_single), 0.)
    } else {
        let inverse = inverse_sqrt_wide(square, 4);
        (
            p.map(|v| store_single(spill_double(mul(v, inverse)))),
            store_single(mul(square, inverse)),
        )
    };
    let (x, z) = if mul_single(normal[0], normal[0]) < f(0.9) {
        (1., 0.)
    } else {
        (0., 1.)
    };
    let tangent = normalize([
        store_single(mul(f(normal[1]), load(z))),
        store_single(sub(mul(f(normal[2]), load(x)), mul(f(normal[0]), load(z)))),
        // At 0x1001f11a the third component subtracts from positive zero.
        store_single(sub(load(0.), mul(f(normal[1]), load(x)))),
    ]);
    (normal, distance, tangent)
}

#[inline]
fn point_pair_geometry(first: V, second: V) -> (F, f32, F) {
    let p = [
        sub_to_double(second[0], first[0]),
        sub_to_double(second[1], first[1]),
        sub_to_double(second[2], first[2]),
    ];
    let sq = (p[0] * p[0] + p[1] * p[1]) + p[2] * p[2];
    if sq.is_finite() {
        let fast = if sq < 0.99e-19 {
            Some((p.map(|v| v as f32), 0.0_f32))
        } else if sq > 1.01e-19 {
            let dist = sq.sqrt();
            let inv = 1.0_f64 / dist;
            if dist.is_finite() && inv.is_finite() {
                (|| -> Option<(F, f32)> {
                    let mut normal = [0.0_f32; 3];
                    for i in 0..3 {
                        let prod = p[i] * inv;
                        normal[i] = if p[i] == 0. {
                            prod as f32
                        } else {
                            certify_single(
                                prod,
                                prod.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE,
                            )?
                        };
                    }
                    let distance = certify_single(
                        dist,
                        dist * 2.0_f64.powi(-45) + f64::MIN_POSITIVE,
                    )?;
                    Some((normal, distance))
                })()
            } else {
                None
            }
        } else {
            None
        };
        if let Some((normal, distance)) = fast {
            let n0_sq = f64::from(normal[0]) * f64::from(normal[0]);
            let raw_tangent = if n0_sq < f64::from(0.9_f32) {
                [
                    (f64::from(normal[1]) * 0.0) as f32,
                    (f64::from(normal[2]) - f64::from(normal[0]) * 0.0) as f32,
                    (0.0 - f64::from(normal[1])) as f32,
                ]
            } else {
                [
                    normal[1],
                    (f64::from(normal[2]) * 0.0 - f64::from(normal[0])) as f32,
                    (0.0 - f64::from(normal[1]) * 0.0) as f32,
                ]
            };
            return (normal, distance, normalize(raw_tangent));
        }
    }
    point_pair_geometry_slow(first, second)
}
fn add_world(a: V, b: V) -> V {
    super::math::add(a, b)
}
fn cross_double(a: V, b: V) -> [E; 3] {
    cross_wide(a.map(load), b.map(load))
}
fn cross_wide(a: [E; 3], b: [E; 3]) -> [E; 3] {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        sub(mul(a[j], b[k]), mul(a[k], b[j]))
    })
}
#[inline(always)]
fn dot3_comp_zyx_opt<const HW_FMA: bool>(a: V, b: V) -> Option<(f64, f64, f64)> {
    let p2 = a[2] * b[2];
    let p1 = a[1] * b[1];
    let p0 = a[0] * b[0];
    if !exact_mul_ok(a[2], b[2], p2)
        || !exact_mul_ok(a[1], b[1], p1)
        || !exact_mul_ok(a[0], b[0], p0)
    {
        return None;
    }
    let e2 = crate::numerics::two_prod_err_opt::<HW_FMA>(a[2], b[2], p2);
    let e1 = crate::numerics::two_prod_err_opt::<HW_FMA>(a[1], b[1], p1);
    let e0 = crate::numerics::two_prod_err_opt::<HW_FMA>(a[0], b[0], p0);
    let (s21, t21) = two_sum(p2, p1);
    if !s21.is_finite() {
        return None;
    }
    let (sum, t0) = two_sum(s21, p0);
    let tail = (t21 + t0) + ((e2 + e1) + e0);
    let mag = p2.abs() + p1.abs() + p0.abs() + s21.abs() + sum.abs();
    if !sum.is_finite() || !tail.is_finite() || !mag.is_finite() {
        return None;
    }
    Some((sum, tail, mag))
}

#[inline]
fn point_face_local_point(matrix: M, point: V, origin: V) -> V {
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
        return unsafe { point_face_local_point_v3(matrix, point, origin) };
    }
    point_face_local_point_impl::<false>(matrix, point, origin)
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
unsafe fn point_face_local_point_v3(matrix: M, point: V, origin: V) -> V {
    point_face_local_point_impl::<true>(matrix, point, origin)
}

#[inline(always)]
fn point_face_local_point_impl<const HW_FMA: bool>(matrix: M, point: V, origin: V) -> V {
    let (d0, de0) = two_sum(point[0], -origin[0]);
    let (d1, de1) = two_sum(point[1], -origin[1]);
    let (d2, de2) = two_sum(point[2], -origin[2]);
    let d = [d0, d1, d2];
    let de = [de0, de1, de2];
    let d_finite = d0.is_finite()
        && d1.is_finite()
        && d2.is_finite()
        && de0.is_finite()
        && de1.is_finite()
        && de2.is_finite();
    if d_finite {
        let mut out = [0.0_f64; 3];
        let mut ok = true;
        for axis in 0..3 {
            let m0 = matrix[0][axis];
            let m1 = matrix[1][axis];
            let m2 = matrix[2][axis];
            let p2 = m2 * d[2];
            let p1 = m1 * d[1];
            let p0 = m0 * d[0];
            if !exact_mul_ok(m2, d[2], p2)
                || !exact_mul_ok(m1, d[1], p1)
                || !exact_mul_ok(m0, d[0], p0)
            {
                ok = false;
                break;
            }
            let e2 = crate::numerics::two_prod_err_opt::<HW_FMA>(m2, d[2], p2) + m2 * de[2];
            let e1 = crate::numerics::two_prod_err_opt::<HW_FMA>(m1, d[1], p1) + m1 * de[1];
            let e0 = crate::numerics::two_prod_err_opt::<HW_FMA>(m0, d[0], p0) + m0 * de[0];
            let (s21, t21) = two_sum(p2, p1);
            let (sum, t0) = two_sum(s21, p0);
            let tail = (t21 + t0) + ((e2 + e1) + e0);
            let mag = p2.abs()
                + p1.abs()
                + p0.abs()
                + s21.abs()
                + sum.abs()
                + (m2.abs() * de[2].abs() + m1.abs() * de[1].abs() + m0.abs() * de[0].abs())
                    * 2.0_f64.powi(10);
            if p2 == 0. && p1 == 0. && p0 == 0. && de[0] == 0. && de[1] == 0. && de[2] == 0. {
                out[axis] = sum;
            } else if let Some(v) =
                certify_double_sum_allow_zero(sum, tail, mag * 2.0_f64.powi(-60))
            {
                out[axis] = v;
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return out;
        }
    }
    let offset = std::array::from_fn::<_, 3, _>(|axis| sub(load(point[axis]), load(origin[axis])));
    std::array::from_fn(|axis| {
        let [x, y, z] = std::array::from_fn(|row| mul(load(matrix[row][axis]), offset[row]));
        store_double(add(add(z, y), x))
    })
}

#[inline]
fn point_face_separation(local: V, local_point: V, v0: V) -> f32 {
    let a0 = local[0] * local_point[0];
    let a1 = local[1] * local_point[1];
    let a2 = local[2] * local_point[2];
    let b0 = local[0] * v0[0];
    let b1 = local[1] * v0[1];
    let b2 = local[2] * v0[2];
    let d_lp = (a2 + a1) + a0;
    let d_v0 = (b1 + b0) + b2;
    let diff = d_lp - d_v0;
    let mag = a0.abs()
        + a1.abs()
        + a2.abs()
        + b0.abs()
        + b1.abs()
        + b2.abs()
        + d_lp.abs()
        + d_v0.abs();
    let err = mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE;
    if diff.is_finite() && err.is_finite() {
        if diff + err <= 0. {
            return 0.;
        }
        if let Some(v) = certify_single(diff, err) {
            return v.max(0.);
        }
    }
    let [x, y, z] = std::array::from_fn(|axis| mul(load(local[axis]), load(v0[axis])));
    let face_offset = add(add(y, x), z);
    store_single(sub(dot_double(local, local_point), face_offset)).max(0.)
}

fn cross_double_spilled(a: V, b: V) -> V {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        cross2_to_double(a[j], b[k], a[k], b[j]).unwrap_or_else(|| {
            store_double(sub(
                mul(load(a[j]), load(b[k])),
                mul(load(a[k]), load(b[j])),
            ))
        })
    })
}

#[inline]
fn edge_fraction_fast(area: V, edge: [V; 2], point: V) -> Option<f64> {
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
        return unsafe { edge_fraction_fast_v3(area, edge, point) };
    }
    edge_fraction_fast_impl::<false>(area, edge, point)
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
unsafe fn edge_fraction_fast_v3(area: V, edge: [V; 2], point: V) -> Option<f64> {
    edge_fraction_fast_impl::<true>(area, edge, point)
}

#[inline(always)]
fn edge_fraction_fast_impl<const HW_FMA: bool>(area: V, edge: [V; 2], point: V) -> Option<f64> {
    let (st_s, st_e, st_m) = dot3_comp_zyx_opt::<HW_FMA>(area, edge[0])?;
    let (en_s, en_e, en_m) = dot3_comp_zyx_opt::<HW_FMA>(area, edge[1])?;
    let (pt_s, pt_e, pt_m) = dot3_comp_zyx_opt::<HW_FMA>(area, point)?;
    let (num_s, e_np) = two_sum(st_s, -pt_s);
    let num_e = e_np + (st_e - pt_e);
    let (den_s, e_ne) = two_sum(st_s, -en_s);
    let den_e = e_ne + (st_e - en_e);
    if !den_s.is_normal() || !num_s.is_finite() || !num_e.is_finite() || !den_e.is_finite() {
        return None;
    }
    let q = num_s / den_s;
    let q_abs_bits = q.abs().to_bits();
    let q_exp = q_abs_bits & 0x7ff0_0000_0000_0000;
    if !(64 << 52..0x7ff0_0000_0000_0000).contains(&q_exp) {
        return None;
    }
    let rem = crate::numerics::div_rem_exact_opt::<HW_FMA>(num_s, q, den_s) + (num_e - q * den_e);
    let num_unc = (st_m + pt_m + num_s.abs()) * 2.0_f64.powi(-60);
    let den_unc = (st_m + en_m + den_s.abs()) * 2.0_f64.powi(-60);
    let pc64_rcp_unc = (num_s.abs() + q.abs() * den_s.abs()) * 2.0_f64.powi(-61);
    let total_err = rem.abs()
        + (num_e.abs() + (q * den_e).abs()) * 2.0_f64.powi(-50)
        + num_unc
        + q.abs() * den_unc
        + pc64_rcp_unc
        + 2.0_f64.powi(-1020);
    let half_ulp = f64::from_bits(q_exp)
        * if q_abs_bits == q_exp {
            2.0_f64.powi(-54)
        } else {
            2.0_f64.powi(-53)
        };
    let bound = den_s.abs() * (half_ulp * (1. - 2.0_f64.powi(-8)));
    (total_err < bound).then_some(q)
}

#[inline]
fn edge_interpolate_fast(edge: [V; 2], s: f64) -> Option<V> {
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
        return unsafe { edge_interpolate_fast_v3(edge, s) };
    }
    edge_interpolate_fast_impl::<false>(edge, s)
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
unsafe fn edge_interpolate_fast_v3(edge: [V; 2], s: f64) -> Option<V> {
    edge_interpolate_fast_impl::<true>(edge, s)
}

#[inline(always)]
fn edge_interpolate_fast_impl<const HW_FMA: bool>(edge: [V; 2], s: f64) -> Option<V> {
    if !s.is_finite() {
        return None;
    }
    let (comp_s, comp_e) = two_sum(1.0, -s);
    if !comp_s.is_finite() || !comp_e.is_finite() {
        return None;
    }
    let mut out = [0.0_f64; 3];
    for i in 0..3 {
        let e0 = edge[0][i];
        let e1 = edge[1][i];
        let a_s = comp_s * e0;
        let b_s = s * e1;
        if !exact_mul_ok(comp_s, e0, a_s) || !exact_mul_ok(s, e1, b_s) {
            return None;
        }
        let a_e = crate::numerics::two_prod_err_opt::<HW_FMA>(comp_s, e0, a_s) + comp_e * e0;
        let b_e = crate::numerics::two_prod_err_opt::<HW_FMA>(s, e1, b_s);
        let a_unc = (a_s.abs() + comp_e.abs() * e0.abs() * 2.0_f64.powi(10)) * 2.0_f64.powi(-61);
        if i == 2 {
            let a_f64 = if a_s == 0. && a_e == 0. && comp_e == 0. {
                if a_s.to_bits() != 0 {
                    return None;
                }
                0.0
            } else {
                certify_double_sum_allow_zero(a_s, a_e, a_unc)?
            };
            let b_f64 = multiply_to_double(s, e1);
            out[2] = add_to_double(a_f64, b_f64);
        } else {
            let (sum, e_ab) = two_sum(a_s, b_s);
            let tail = e_ab + (a_e + b_e);
            let unc = a_unc + (b_s.abs() + sum.abs()) * 2.0_f64.powi(-60);
            if a_s == 0. && b_s == 0. && a_e == 0. && b_e == 0. && comp_e == 0. {
                if sum.to_bits() != 0 {
                    return None;
                }
                out[i] = 0.0;
            } else {
                out[i] = certify_double_sum_allow_zero(sum, tail, unc)?;
            }
        }
    }
    Some(out)
}

#[cold]
#[inline(never)]
fn point_edge_contact_slow(edge: F, offset: F, perpendicular: F, recheck: bool) -> (F, F, f32, bool) {
    let square = |v: F| {
        add(
            add(mul_single(v[0], v[0]), mul_single(v[1], v[1])),
            mul_single(v[2], v[2]),
        )
    };
    let inverse = spill_double(inverse_sqrt_double(store_double(dot(edge, edge))));
    let distance = mul(square_root(square(perpendicular)), inverse);
    let tangent = if mul(distance, distance) > load(1e-19) {
        let scale = div(inverse, distance);
        let [x, y, z] = perpendicular.map(|v| mul(f(v), scale));
        // The Z product passes through f64 before its f32 write.
        [
            store_single(x),
            store_single(y),
            store_single(spill_double(z)),
        ]
    } else {
        [1., 0., 0.]
    };
    let normal = normalize(cross_store_single(edge, tangent));
    // There is no f64 store before the segment bounds test
    // (0x1001f347–0x1001f390).
    let broken = recheck && {
        let along = mul(dot(edge, offset), mul(inverse, inverse));
        !(along >= load(0.) && along <= load(1.))
    };
    (normal, tangent, store_single(distance), broken)
}

fn point_edge_contact(point: V, a: V, b: V, recheck: bool) -> (F, F, f32, bool) {
    // p_calc_friction_s_PK rounds the difference vectors to f32,
    // sums the edge square Z, Y, X and stores its inverse length as
    // f64 (0x1001f19c–0x1001f213).
    let edge = std::array::from_fn(|i| {
        sub_exact_to_single(b[i], a[i])
            .unwrap_or_else(|| store_single(sub(load(b[i]), load(a[i]))))
    });
    let offset = std::array::from_fn(|i| {
        sub_exact_to_single(point[i], a[i])
            .unwrap_or_else(|| store_single(sub(load(point[i]), load(a[i]))))
    });
    let perpendicular = cross_store_single(edge, offset);
    let fast = (|| -> Option<(F, F, f32, bool)> {
        let e = edge.map(f64::from);
        let p = perpendicular.map(f64::from);
        let edge_sq = (e[2] * e[2] + e[1] * e[1]) + e[0] * e[0];
        let perp_sq = (p[0] * p[0] + p[1] * p[1]) + p[2] * p[2];
        if !(edge_sq > 1e-100) || !edge_sq.is_finite() || !perp_sq.is_finite() {
            return None;
        }
        let inv = 1.0_f64 / edge_sq.sqrt();
        let perp_len = perp_sq.sqrt();
        let dist = perp_len * inv;
        let dist_sq = dist * dist;
        if !inv.is_finite() || !dist.is_finite() || !dist_sq.is_finite() {
            return None;
        }
        let tangent = if dist_sq > 1.01e-19 {
            let scale = inv / dist;
            if !scale.is_finite() {
                return None;
            }
            let mut t = [0.0_f32; 3];
            for i in 0..3 {
                let prod = p[i] * scale;
                t[i] = if p[i] == 0. {
                    prod as f32
                } else {
                    certify_single(
                        prod,
                        prod.abs() * 2.0_f64.powi(-44) + f64::MIN_POSITIVE,
                    )?
                };
            }
            t
        } else if dist_sq < 0.99e-19 {
            [1., 0., 0.]
        } else {
            return None;
        };
        let dist_f32 = if perp_sq == 0. {
            0.0_f32
        } else {
            certify_single(dist, dist * 2.0_f64.powi(-44) + f64::MIN_POSITIVE)?
        };
        let broken = if recheck {
            let o = offset.map(f64::from);
            let t0 = e[0] * o[0];
            let t1 = e[1] * o[1];
            let t2 = e[2] * o[2];
            let dot_eo = (t2 + t1) + t0;
            let inv_sq = inv * inv;
            let along = dot_eo * inv_sq;
            let along_err =
                (t0.abs() + t1.abs() + t2.abs()) * inv_sq * 2.0_f64.powi(-44) + f64::MIN_POSITIVE;
            if !along.is_finite() || !along_err.is_finite() {
                return None;
            }
            if along + along_err < 0. || along - along_err > 1. {
                true
            } else if along - along_err > 0. && along + along_err < 1. {
                false
            } else {
                return None;
            }
        } else {
            false
        };
        let normal = normalize(cross_store_single(edge, tangent));
        Some((normal, tangent, dist_f32, broken))
    })();
    fast.unwrap_or_else(|| point_edge_contact_slow(edge, offset, perpendicular, recheck))
}

fn edge_contact(
    poses: [(V, M); 2],
    edges: [[V; 2]; 2],
    first: usize,
    recheck: bool,
) -> (V, V, F, f32, bool) {
    let world = |(origin, matrix): (V, M), edge: [V; 2]| {
        edge.map(|p| compact_vertex_world(origin, matrix, p))
    };
    let k = world(poses[first], edges[first]);
    let l = world(poses[1 - first], edges[1 - first]);
    let difference = |a: V, b: V| [sub_to_double(a[0], b[0]), sub_to_double(a[1], b[1]), sub_to_double(a[2], b[2])];
    let squared_length_wide = |v: V| {
        let v = v.map(load);
        add(add(mul(v[0], v[0]), mul(v[1], v[1])), mul(v[2], v[2]))
    };
    let normalize_edge = |[start, end]: [V; 2]| -> V {
        let direction = difference(end, start);
        let square = squared_length_wide(direction);
        // fast_normize (0x1000dd50) leaves a short edge unchanged.
        if square < load(1e-19) || square.is_nan() {
            return direction;
        }
        let inverse = inverse_sqrt_wide(square, 3);
        direction.map(|v| inverse.mul_to_double(v))
    };
    let kv = normalize_edge(k);
    let lv = normalize_edge(l);
    let normal = cross_double_spilled(kv, lv);
    let sq_approx = (normal[2] * normal[2] + normal[1] * normal[1]) + normal[0] * normal[0];
    if !(sq_approx > 1e-23) || !sq_approx.is_finite() {
        let square = dot_wide(normal.map(load), normal.map(load));
        if square <= load(1e-24) || square.is_nan() {
            // The parallel branch reads keeper_dist (0x1001f809). The
            // retail settings constructor initializes it to 0.023_f32.
            return (k[0], [1., 0., 0.], [0., 1., 0.], 0.023, true);
        }
    }
    let ka = cross_double_spilled(kv, normal);
    let la = cross_double_spilled(lv, normal);
    let fraction = |area: V, edge: [V; 2], point: V| -> f64 {
        edge_fraction_fast(area, edge, point).unwrap_or_else(|| {
            let area = area.map(load);
            let start = dot_wide(area, edge[0].map(load));
            let end = dot_wide(area, edge[1].map(load));
            store_double(mul(
                sub(start, dot_wide(area, point.map(load))),
                div(load(1.), sub(start, end)),
            ))
        })
    };
    let sl = fraction(ka, l, k[0]);
    let sk = fraction(la, k, l[0]);
    let interpolate = |edge: [V; 2], s: f64| -> V {
        edge_interpolate_fast(edge, s).unwrap_or_else(|| {
            let s = load(s);
            let complement = sub(load(1.), s);
            std::array::from_fn(|i| {
                let a = mul(complement, load(edge[0][i]));
                let b = mul(s, load(edge[1][i]));
                store_double(if i == 2 {
                    add(spill_double(a), spill_double(b))
                } else {
                    add(a, b)
                })
            })
        })
    };
    let pk = interpolate(k, sk);
    let pl = interpolate(l, sl);
    let delta = difference(pl, pk);
    let fast_dir_gap = (|| -> Option<(F, f32)> {
        let sq = (delta[0] * delta[0] + delta[1] * delta[1]) + delta[2] * delta[2];
        if !(sq > 1e-36 && sq.is_finite()) {
            return None;
        }
        let len = sq.sqrt();
        if !(len > 1e-18 && len.is_finite()) {
            return None;
        }
        let gap = certify_single(len, len * 2.0_f64.powi(-45) + f64::MIN_POSITIVE)?;
        let mut dir = [0.0_f32; 3];
        for i in 0..3 {
            let d = delta[i];
            if d == 0. {
                dir[i] = (d / len) as f32;
            } else {
                let q = d / len;
                dir[i] = certify_single(q, q.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE)?;
            }
        }
        Some((dir, gap))
    })();
    let (direction, gap) = fast_dir_gap.unwrap_or_else(|| {
        let length = square_root(squared_length_wide(delta));
        if length > load(1e-19) {
            let inverse = div(load(1.), length);
            (
                delta.map(|v| store_single(mul(load(v), inverse))),
                store_single(length),
            )
        } else {
            // The small-gap branch reads the f64 normal square saved before
            // the parallel test and explicitly clears the gap (0x1001f704).
            let square = dot_wide(normal.map(load), normal.map(load));
            let inverse = div(load(1.), square_root(spill_double(square)));
            (normal.map(|v| store_single(mul(load(v), inverse))), 0.)
        }
    });
    let toward_a = direction.map(|v| f64::from(if first == 0 { -v } else { v }));
    let outside = |fraction: f64| !(0. ..=1.).contains(&fraction);
    let broken = recheck && (outside(sl) || outside(sk));
    (pk, toward_a, kv.map(|v| v as f32), gap, broken)
}
#[derive(Debug)]
struct Core {
    matrix: M,
    point: F,
    #[cfg(test)]
    normal_cross: F,
    inverse_mass: f32,
    inverse_inertia: F,
    velocity: F,
    angular: F,
    fixed: bool,
    #[cfg(test)]
    second: bool,
}
impl Core {
    fn controller(body: &Body, #[allow(unused_variables)] second: bool) -> Self {
        // recalc_friction_s_vals branches around the contact calculations on
        // each fixed side (retail 0x1001fba4 and 0x1001fd7b).
        if body.fixed {
            return Self {
                matrix: [[0.; 3]; 3],
                point: [0.; 3],
                #[cfg(test)]
                normal_cross: [0.; 3],
                inverse_mass: 0.,
                inverse_inertia: [0.; 3],
                velocity: [0.; 3],
                angular: [0.; 3],
                fixed: true,
                #[cfg(test)]
                second,
            };
        }
        Self {
            matrix: body.motion.core_matrix(),
            point: [0.; 3],
            #[cfg(test)]
            normal_cross: [0.; 3],
            inverse_mass: 1.0_f32 / body.mass,
            inverse_inertia: body.inverse_inertia.map(|v| v as f32),
            velocity: body.velocity,
            angular: body.motion.core_angular(),
            fixed: false,
            #[cfg(test)]
            second,
        }
    }

    fn for_contact(body: &Body, point: V, second: bool) -> Self {
        let mut core = Self::controller(body, second);
        if !core.fixed {
            core.point = Self::local_point(body, core.matrix, point, second);
        }
        core
    }

    fn local_point(body: &Body, matrix: M, point: V, second: bool) -> F {
        // Both recalc branches keep these differences on the x87 stack
        // through the basis products (0x1001fbb0 and 0x1001fd87).
        let [px, py, pz] = point;
        let [cx, cy, cz] = body.motion.core_position;
        let delta = [px - cx, py - cy, pz - cz];
        if delta[0].is_finite() && delta[1].is_finite() && delta[2].is_finite() {
            let mut rounded = [0.; 3];
            if (0..3).all(|axis| {
                let x = matrix[0][axis] * delta[0];
                let y = matrix[1][axis] * delta[1];
                let z = matrix[2][axis] * delta[2];
                let sum = (x + y) + z;
                let mag = x.abs() + y.abs() + z.abs();
                if mag == 0.
                    && matrix[0][axis].is_finite()
                    && matrix[1][axis].is_finite()
                    && matrix[2][axis].is_finite()
                {
                    rounded[axis] = sum as f32;
                    return true;
                }
                let error = mag * (16. * f64::EPSILON) + f64::MIN_POSITIVE;
                rounded[axis] = sum as f32;
                sum.is_finite()
                    && ((sum - error) as f32).to_bits() == ((sum + error) as f32).to_bits()
            }) {
                return rounded;
            }
        }
        let dx = sub_double(px, cx);
        let dy = sub_double(py, cy);
        let dz = sub_double(pz, cz);
        let project = |axis, first_x| {
            let x = mul(load(matrix[0][axis]), dx);
            let y = mul(load(matrix[1][axis]), dy);
            let z = mul(load(matrix[2][axis]), dz);
            store_single(if first_x {
                add(add(x, y), z)
            } else {
                add(add(y, z), x)
            })
        };
        [project(0, false), project(1, second), project(2, second)]
    }

    fn normal_lever(matrix: M, point: F, normal: F, second: bool) -> F {
        // 0x1001fc30–0x1001fc8e and 0x1001fe07–0x1001fe65
        // project the normal and store only its Y and Z to f32.
        // Certify all five single stores before entering the PC64 path.
        // The X projection remains wide; carry its absolute product sum
        // into the two cross components that depend on it.
        let projection = |axis: usize| {
            let x = matrix[0][axis] * f64::from(normal[0]);
            let y = matrix[1][axis] * f64::from(normal[1]);
            let z = matrix[2][axis] * f64::from(normal[2]);
            ((x + y) + z, x.abs() + y.abs() + z.abs())
        };
        let round = |v: f64, magnitude: f64| {
            let bound = magnitude * (32. * f64::EPSILON) + 1e-100;
            (v.is_finite() && ((v - bound) as f32).to_bits() == ((v + bound) as f32).to_bits())
                .then_some(v as f32)
        };
        let rounded_projection = |axis| {
            let (v, magnitude) = projection(axis);
            if magnitude == 0.
                && matrix[0][axis].is_finite()
                && matrix[1][axis].is_finite()
                && matrix[2][axis].is_finite()
                && normal[0].is_finite()
                && normal[1].is_finite()
                && normal[2].is_finite()
            {
                return Some(v as f32);
            }
            round(v, magnitude)
        };
        if let (Some(ny), Some(nz)) = (rounded_projection(1), rounded_projection(2)) {
            let (nx, abs_x) = projection(0);
            let [px, py, pz] = point.map(f64::from);
            let (ny, nz) = (f64::from(ny), f64::from(nz));
            let nx_sign_exact = abs_x == 0.
                && matrix[0][0].is_finite()
                && matrix[1][0].is_finite()
                && matrix[2][0].is_finite()
                || (nx.is_finite() && nx.abs() > abs_x * (32. * f64::EPSILON));
            let x = {
                let a = nz * py;
                let b = ny * pz;
                if a == b && a.is_finite() {
                    Some((a - b) as f32)
                } else {
                    round(a - b, a.abs() + b.abs())
                }
            };
            let y = {
                let a = nx * pz;
                let b = nz * px;
                if a == 0. && b == 0. && nx_sign_exact && pz.is_finite() && px.is_finite() {
                    Some((a - b) as f32)
                } else {
                    round(a - b, abs_x * pz.abs() + b.abs())
                }
            };
            let z = {
                let a = ny * px;
                let b = nx * py;
                if a == 0. && b == 0. && nx_sign_exact && py.is_finite() && px.is_finite() {
                    Some((a - b) as f32)
                } else {
                    round(a - b, a.abs() + abs_x * py.abs())
                }
            };
            if let (Some(x), Some(y), Some(z)) = (x, y, z) {
                return [x, y, z];
            }
        }
        let [nx, ny, nz] = normal.map(f);
        let project = |axis| {
            [
                mul(load(matrix[0][axis]), nx),
                mul(load(matrix[1][axis]), ny),
                mul(load(matrix[2][axis]), nz),
            ]
        };
        let [x, y, z] = project(0);
        let nx = if second {
            add(add(x, y), z)
        } else {
            add(add(z, y), x)
        };
        let project_spilled = |axis| {
            let [x, y, z] = project(axis);
            spill_single(add(add(y, x), z))
        };
        let ny = project_spilled(1);
        let nz = project_spilled(2);
        let [px, py, pz] = point.map(f);
        [
            store_single(sub(mul(nz, py), mul(ny, pz))),
            store_single(sub(mul(nx, pz), mul(nz, px))),
            store_single(sub(spill_double(mul(ny, px)), spill_double(mul(nx, py)))),
        ]
    }
    #[cfg(test)]
    fn inverse_normal_mass(&self) -> E {
        if self.fixed {
            return load(0.);
        }
        let p = std::array::from_fn::<_, 3, _>(|i| {
            mul(
                mul_single(self.inverse_inertia[i], self.normal_cross[i]),
                f(self.normal_cross[i]),
            )
        });
        add(add(add(p[2], p[1]), p[0]), f(self.inverse_mass))
    }
    #[cold]
    #[inline(never)]
    fn surface_speed_slow(&self) -> F {
        let c = cross(self.angular, self.point);
        std::array::from_fn(|axis| {
            let mut v = add(
                add(
                    mul(c[2], load(self.matrix[axis][2])),
                    mul(c[1], load(self.matrix[axis][1])),
                ),
                mul(c[0], load(self.matrix[axis][0])),
            );
            if axis != 2 {
                v = spill_single(v);
            }
            let v = add(v, f(self.velocity[axis]));
            store_single(if axis == 2 { spill_double(v) } else { v })
        })
    }

    #[inline]
    fn surface_speed(&self) -> F {
        if self.fixed {
            return [0.; 3];
        }
        if let Some(speed) = self.surface_speed_fast() {
            return speed;
        }
        self.surface_speed_slow()
    }

    #[inline]
    fn surface_speed_fast(&self) -> Option<F> {
        let a = self.angular.map(f64::from);
        let p = self.point.map(f64::from);
        let p0a = a[1] * p[2];
        let p0b = a[2] * p[1];
        let c0 = p0a - p0b;
        if !c0.is_finite() {
            return None;
        }
        let c0_exact = c0 == 0.;
        let c0_err = c0.abs() * f64::EPSILON;

        let p1a = a[2] * p[0];
        let p1b = a[0] * p[2];
        let c1 = p1a - p1b;
        if !c1.is_finite() {
            return None;
        }
        let c1_exact = c1 == 0.;
        let c1_err = c1.abs() * f64::EPSILON;

        let p2a = a[0] * p[1];
        let p2b = a[1] * p[0];
        let c2_f32 = sub_exact_to_single(p2a, p2b)?;
        let c2 = f64::from(c2_f32);

        let mut out = [0.0_f32; 3];
        for axis in 0..3 {
            let m = self.matrix[axis];
            let vel = self.velocity[axis];
            if !vel.is_finite() {
                return None;
            }
            let t2 = c2 * m[2];
            let t1 = c1 * m[1];
            let t0 = c0 * m[0];
            let dot_v = (t2 + t1) + t0;
            let dot_exact_zero = t2 == 0.
                && t1 == 0.
                && t0 == 0.
                && m[0].is_finite()
                && m[1].is_finite()
                && m[2].is_finite()
                && (c1_exact || m[1] == 0.)
                && (c0_exact || m[0] == 0.);
            if axis != 2 {
                let spilled = if dot_exact_zero {
                    dot_v as f32
                } else {
                    let dot_err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                        + c1_err * m[1].abs()
                        + c0_err * m[0].abs()
                        + f64::MIN_POSITIVE;
                    certify_single(dot_v, dot_err)?
                };
                out[axis] = add_single(spilled, vel);
            } else if dot_exact_zero {
                out[2] = (dot_v + f64::from(vel)) as f32;
            } else {
                let dot_err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                    + c1_err * m[1].abs()
                    + c0_err * m[0].abs()
                    + f64::MIN_POSITIVE;
                let sum = dot_v + f64::from(vel);
                let total_err = dot_err + sum.abs() * (16. * f64::EPSILON);
                out[2] = certify_single(sum, total_err)?;
            }
        }
        Some(out)
    }
    #[cfg(test)]
    fn closing(&self, normal: F) -> E {
        if self.fixed {
            load(0.)
        } else {
            add(
                dot(self.angular, self.normal_cross),
                dot(self.velocity, normal),
            )
        }
    }
    #[cfg(test)]
    fn normal_push(&mut self, normal: F, impulse: f64) {
        if self.fixed {
            return;
        }
        normal_push_fields(
            self.second,
            self.inverse_mass,
            self.normal_cross,
            self.inverse_inertia,
            &mut self.velocity,
            &mut self.angular,
            normal,
            impulse,
        );
    }
    fn worst_mass(&self) -> E {
        if self.fixed {
            return load(0.);
        }
        let x = f(self.point[0] * self.point[0]);
        let y = f(self.point[1] * self.point[1]);
        let z = mul_single(self.point[2], self.point[2]);
        let sums = [spill_single(add(y, z)), spill_single(add(x, z)), add(x, y)];
        let v = std::array::from_fn::<_, 3, _>(|i| {
            store_single(mul(sums[i], f(self.inverse_inertia[i])))
        });
        div(
            load(1.),
            add(f(v[0].max(v[1]).max(v[2])), f(self.inverse_mass)),
        )
    }
}

#[inline]
fn inverse_normal_mass_fast(
    fixed: bool,
    inverse_mass: f32,
    inverse_inertia: F,
    normal_cross: F,
) -> Option<f32> {
    if fixed {
        return Some(0.);
    }
    let p0 = f64::from(inverse_inertia[0]) * f64::from(normal_cross[0]) * f64::from(normal_cross[0]);
    let p1 = f64::from(inverse_inertia[1]) * f64::from(normal_cross[1]) * f64::from(normal_cross[1]);
    let p2 = f64::from(inverse_inertia[2]) * f64::from(normal_cross[2]) * f64::from(normal_cross[2]);
    let im = f64::from(inverse_mass);
    let sum = ((p2 + p1) + p0) + im;
    let mag = p2.abs() + p1.abs() + p0.abs() + im.abs();
    if mag == 0. && sum.is_finite() {
        return Some(sum as f32);
    }
    certify_single(sum, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
}

#[inline]
fn inverse_normal_mass_wide(
    fixed: bool,
    inverse_mass: f32,
    inverse_inertia: F,
    normal_cross: F,
) -> E {
    if fixed {
        return load(0.);
    }
    let p = std::array::from_fn::<_, 3, _>(|i| {
        mul(
            mul_single(inverse_inertia[i], normal_cross[i]),
            f(normal_cross[i]),
        )
    });
    add(add(add(p[2], p[1]), p[0]), f(inverse_mass))
}

#[cfg(test)]
fn inverse_virtual_mass(cores: &[Core; 2]) -> f32 {
    // recalc_friction_s_vals writes the first contribution to the contact,
    // then adds the second and writes f32 again (0x1001fd33 and 0x1001ff1e).
    let first = inverse_normal_mass_fast(
        cores[0].fixed,
        cores[0].inverse_mass,
        cores[0].inverse_inertia,
        cores[0].normal_cross,
    )
    .unwrap_or_else(|| store_single(cores[0].inverse_normal_mass()));
    if cores[1].fixed {
        return first;
    }
    let p0 = f64::from(cores[1].inverse_inertia[0])
        * f64::from(cores[1].normal_cross[0])
        * f64::from(cores[1].normal_cross[0]);
    let p1 = f64::from(cores[1].inverse_inertia[1])
        * f64::from(cores[1].normal_cross[1])
        * f64::from(cores[1].normal_cross[1]);
    let p2 = f64::from(cores[1].inverse_inertia[2])
        * f64::from(cores[1].normal_cross[2])
        * f64::from(cores[1].normal_cross[2]);
    let im = f64::from(cores[1].inverse_mass);
    let sum = (((p2 + p1) + p0) + im) + f64::from(first);
    let mag = p2.abs() + p1.abs() + p0.abs() + im.abs() + f64::from(first).abs();
    certify_single(sum, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
        .unwrap_or_else(|| store_single(add(cores[1].inverse_normal_mass(), f(first))))
}

#[inline]
fn inverse_virtual_mass_normal(cores: &[NormalCore; 2]) -> f32 {
    let first = inverse_normal_mass_fast(
        cores[0].fixed,
        cores[0].inverse_mass,
        cores[0].inverse_inertia,
        cores[0].normal_cross,
    )
    .unwrap_or_else(|| {
        store_single(inverse_normal_mass_wide(
            cores[0].fixed,
            cores[0].inverse_mass,
            cores[0].inverse_inertia,
            cores[0].normal_cross,
        ))
    });
    if cores[1].fixed {
        return first;
    }
    let p0 = f64::from(cores[1].inverse_inertia[0])
        * f64::from(cores[1].normal_cross[0])
        * f64::from(cores[1].normal_cross[0]);
    let p1 = f64::from(cores[1].inverse_inertia[1])
        * f64::from(cores[1].normal_cross[1])
        * f64::from(cores[1].normal_cross[1]);
    let p2 = f64::from(cores[1].inverse_inertia[2])
        * f64::from(cores[1].normal_cross[2])
        * f64::from(cores[1].normal_cross[2]);
    let im = f64::from(cores[1].inverse_mass);
    let sum = (((p2 + p1) + p0) + im) + f64::from(first);
    let mag = p2.abs() + p1.abs() + p0.abs() + im.abs() + f64::from(first).abs();
    certify_single(sum, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE).unwrap_or_else(|| {
        store_single(add(
            inverse_normal_mass_wide(
                cores[1].fixed,
                cores[1].inverse_mass,
                cores[1].inverse_inertia,
                cores[1].normal_cross,
            ),
            f(first),
        ))
    })
}
fn inverse_worst_pair(cores: &[Core; 2]) -> f32 {
    let mass = if cores[0].fixed {
        cores[1].worst_mass()
    } else if cores[1].fixed {
        cores[0].worst_mass()
    } else {
        let [a, b] = cores.each_ref().map(|core| spill_double(core.worst_mass()));
        div(mul(a, b), add(a, b))
    };
    store_single(div(load(1.), mass))
}
struct Reaction {
    matrix: [[f64; 2]; 2],
    speed: [f32; 2],
    angular: [[[f32; 3]; 2]; 2],
    axes: [F; 2],
}
#[inline]
fn certified_add_scaled_single(value: f32, factor: f32, scale: f64) -> Option<f32> {
    if !value.is_finite() || !factor.is_finite() || !scale.is_finite() {
        return None;
    }
    let p = f64::from(factor) * scale;
    if factor == 0. || scale == 0. {
        return Some((f64::from(value) + p) as f32);
    }
    let sum = f64::from(value) + p;
    if !sum.is_finite() {
        return None;
    }
    let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-48) + 4. * f64::MIN_POSITIVE;
    certify_single(sum, err)
}

#[cold]
#[inline(never)]
fn add_scaled_vel_slow(value: f32, axis: f32, scale: f64, spill: bool) -> f32 {
    let v = add(f(value), mul(f(axis), load(scale)));
    store_single(if spill { spill_double(v) } else { v })
}

#[cold]
#[inline(never)]
fn add_scaled_ang_slow(value: f32, ang_resp: f32, impulse: f32, spill: bool) -> f32 {
    let v = add(f(value), mul_single(ang_resp, impulse));
    store_single(if spill { spill_double(v) } else { v })
}

#[inline]
fn certified_cross_projected<const NEED_PROJ2: bool>(
    offset: F,
    axis: F,
    matrix: M,
) -> Option<(F, f64, f64, f64)> {
    let o = offset.map(f64::from);
    let a = axis.map(f64::from);
    let p0a = o[1] * a[2];
    let p0b = o[2] * a[1];
    let (r0, r0_e) = two_sum(p0a, -p0b);
    let r0_exact = p0a == p0b && p0a.is_finite();
    let r0_err = if r0_exact {
        0.0
    } else {
        (p0a.abs() + p0b.abs()) * (2. * f64::EPSILON)
    };

    let p1a = o[2] * a[0];
    let p1b = o[0] * a[2];
    let (r1, r1_e) = two_sum(p1a, -p1b);
    let r1_exact = p1a == p1b && p1a.is_finite();
    let r1_err = if r1_exact {
        0.0
    } else {
        (p1a.abs() + p1b.abs()) * (2. * f64::EPSILON)
    };

    let p2a = o[0] * a[1];
    let p2b = o[1] * a[0];
    let r2_f32 = sub_exact_to_single(p2a, p2b)?;
    let r2 = f64::from(r2_f32);

    let mut out = [0.0_f32; 3];
    for i in 0..2 {
        let m2 = matrix[2][i];
        let m1 = matrix[1][i];
        let m0 = matrix[0][i];
        let t2 = r2 * m2;
        let t1 = r1 * m1;
        let t0 = r0 * m0;
        let val = (t2 + t1) + t0;
        if t2 == 0.
            && t1 == 0.
            && t0 == 0.
            && m2.is_finite()
            && m1.is_finite()
            && m0.is_finite()
            && (r1_exact || m1 == 0.)
            && (r0_exact || m0 == 0.)
        {
            out[i] = val as f32;
        } else {
            let err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                + r1_err * m1.abs()
                + r0_err * m0.abs()
                + f64::MIN_POSITIVE;
            out[i] = certify_single(val, err)?;
        }
    }
    let m22 = matrix[2][2];
    let m12 = matrix[1][2];
    let m02 = matrix[0][2];
    let t2 = r2 * m22;
    let t1 = r1 * m12;
    let t0 = r0 * m02;
    if !NEED_PROJ2 {
        let val = (t2 + t1) + t0;
        if t2 == 0.
            && t1 == 0.
            && t0 == 0.
            && m22.is_finite()
            && m12.is_finite()
            && m02.is_finite()
            && (r1_exact || m12 == 0.)
            && (r0_exact || m02 == 0.)
        {
            out[2] = val as f32;
        } else {
            let err2 = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                + r1_err * m12.abs()
                + r0_err * m02.abs()
                + f64::MIN_POSITIVE;
            out[2] = certify_single(val, err2)?;
        }
        return Some((out, 0., 0., 0.));
    }
    // Axis 2: compute compensated sum so k==0 can also certify `spill_double(proj2 * inv_inertia[2])`.
    if !exact_mul_ok(r2, m22, t2) || !exact_mul_ok(r1, m12, t1) || !exact_mul_ok(r0, m02, t0) {
        return None;
    }
    let e2 = crate::numerics::two_prod_err(r2, m22, t2);
    let e1 = crate::numerics::two_prod_err(r1, m12, t1) + r1_e * m12;
    let e0 = crate::numerics::two_prod_err(r0, m02, t0) + r0_e * m02;
    let (s21, et21) = two_sum(t2, t1);
    let (proj2_s, et0) = two_sum(s21, t0);
    let proj2_e = (et21 + et0) + ((e2 + e1) + e0);
    let proj2_abs = t2.abs()
        + t1.abs()
        + t0.abs()
        + s21.abs()
        + proj2_s.abs()
        + (r1_e.abs() * m12.abs() + r0_e.abs() * m02.abs()) * 2.0_f64.powi(10);
    if t2 == 0.
        && t1 == 0.
        && t0 == 0.
        && m22.is_finite()
        && m12.is_finite()
        && m02.is_finite()
        && (r1_exact || m12 == 0.)
        && (r0_exact || m02 == 0.)
    {
        out[2] = proj2_s as f32;
    } else {
        let err2 = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
            + r1_err * m12.abs()
            + r0_err * m02.abs()
            + f64::MIN_POSITIVE;
        out[2] = certify_single(proj2_s, err2)?;
    }
    Some((out, proj2_s, proj2_e, proj2_abs))
}

#[inline(always)]
fn f32_prod_sum_exact_pc64(a: f64, b: f64, err: f64) -> bool {
    if err == 0. {
        return true;
    }
    let ea = (a.to_bits() >> 52) & 0x7ff;
    let eb = (b.to_bits() >> 52) & 0x7ff;
    ea.abs_diff(eb) <= 15
}

#[inline(always)]
fn certify_double_sum_allow_zero(sum: f64, tail: f64, uncertainty: f64) -> Option<f64> {
    if sum == 0. {
        if tail == 0. && uncertainty == 0. && sum.to_bits() == 0 {
            return Some(0.);
        }
        return certify_double_sum(tail, 0., uncertainty);
    }
    certify_double_sum(sum, tail, uncertainty)
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn two_sum_neon(
    a: std::arch::aarch64::float64x2_t,
    b: std::arch::aarch64::float64x2_t,
) -> (
    std::arch::aarch64::float64x2_t,
    std::arch::aarch64::float64x2_t,
) {
    use std::arch::aarch64::*;
    unsafe {
        let s = vaddq_f64(a, b);
        let v = vsubq_f64(s, a);
        let e = vaddq_f64(vsubq_f64(a, vsubq_f64(s, v)), vsubq_f64(b, v));
        (s, e)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn certify_double_sum_neon(
    sum: std::arch::aarch64::float64x2_t,
    tail: std::arch::aarch64::float64x2_t,
    unc: std::arch::aarch64::float64x2_t,
) -> (
    std::arch::aarch64::float64x2_t,
    std::arch::aarch64::uint64x2_t,
) {
    use std::arch::aarch64::*;
    unsafe {
        let rounded = vaddq_f64(sum, tail);
        let ge = vcageq_f64(sum, tail);
        let big = vbslq_f64(ge, sum, tail);
        let sml = vbslq_f64(ge, tail, sum);
        let residual = vabsq_f64(vaddq_f64(vsubq_f64(big, rounded), sml));

        let exp_mask = vdupq_n_u64(0x7ff0_0000_0000_0000);
        let one_exp = vdupq_n_u64(1u64 << 52);
        let max_norm_exp = vdupq_n_u64(0x7fe0_0000_0000_0000);
        let abs_sum = vreinterpretq_u64_f64(vabsq_f64(sum));
        let abs_rnd = vreinterpretq_u64_f64(vabsq_f64(rounded));
        let sum_exp = vandq_u64(abs_sum, exp_mask);
        let binade = vandq_u64(abs_rnd, exp_mask);
        let sum_norm = vcltq_u64(vsubq_u64(sum_exp, one_exp), max_norm_exp);

        let is_pow2 = vceqq_u64(abs_rnd, binade);
        let shift = vbslq_u64(is_pow2, vdupq_n_u64(54u64 << 52), vdupq_n_u64(53u64 << 52));
        let half_ulp_bits = vsubq_u64(binade, shift);
        let binade_norm = vcltq_u64(
            vsubq_u64(half_ulp_bits, one_exp),
            vdupq_n_u64(0x7c80_0000_0000_0000),
        );
        let half_ulp = vreinterpretq_f64_u64(half_ulp_bits);
        let cert = vcltq_f64(vaddq_f64(residual, unc), half_ulp);
        let ok = vandq_u64(vandq_u64(sum_norm, binade_norm), cert);
        (rounded, ok)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn accumulate_normal_pair_neon<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    cur: std::arch::aarch64::float64x2_t,
    t_v: [std::arch::aarch64::float64x2_t; 3],
    r_v: [std::arch::aarch64::float64x2_t; 3],
    rn: [std::arch::aarch64::float64x2_t; 3],
    rc: [std::arch::aarch64::float64x2_t; 3],
    neg_sign: std::arch::aarch64::uint64x2_t,
) -> (
    std::arch::aarch64::float64x2_t,
    std::arch::aarch64::uint64x2_t,
) {
    use std::arch::aarch64::*;
    unsafe {
        let t0 = vmulq_f64(t_v[0], rn[0]);
        let t1 = vmulq_f64(t_v[1], rn[1]);
        let t2 = vmulq_f64(t_v[2], rn[2]);
        let r0 = vmulq_f64(r_v[0], rc[0]);
        let r1 = vmulq_f64(r_v[1], rc[1]);
        let r2 = vmulq_f64(r_v[2], rc[2]);

        let (t21, et1) = two_sum_neon(t2, t1);
        let (t_s, et2) = two_sum_neon(t21, t0);
        let t_err = vaddq_f64(et1, et2);
        let t_mag = vaddq_f64(vabsq_f64(t21), vabsq_f64(t_s));

        let (r21, er1) = two_sum_neon(r2, r1);
        let (r_s, er2) = two_sum_neon(r21, r0);
        let r_err = vaddq_f64(er1, er2);
        let r_mag = vaddq_f64(vabsq_f64(r21), vabsq_f64(r_s));

        if SPILL_ROT {
            let zero = vdupq_n_f64(0.0);
            let exp_mask = vdupq_n_u64(0x7ff0_0000_0000_0000);
            let r_finite = vcltq_u64(vreinterpretq_u64_f64(r_mag), exp_mask);
            let r_zero = vandq_u64(
                vandq_u64(vceqq_f64(r_s, zero), vceqq_f64(er1, zero)),
                vandq_u64(vceqq_f64(er2, zero), r_finite),
            );
            let r_unc = vmulq_f64(r_mag, vdupq_n_f64(2.0_f64.powi(-61)));
            let (r_cert, r_ok) = certify_double_sum_neon(r_s, r_err, r_unc);
            let r_spilled = vbslq_f64(r_zero, zero, r_cert);
            let r_all_ok = vorrq_u64(r_ok, r_zero);

            let (mut term_s, e_tr) = two_sum_neon(t_s, r_spilled);
            let mut term_err = vaddq_f64(e_tr, t_err);
            term_s = vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(term_s), neg_sign));
            term_err = vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(term_err), neg_sign));

            if FIRST_SIDE {
                let term_unc = vmulq_f64(
                    vaddq_f64(t_mag, vabsq_f64(term_s)),
                    vdupq_n_f64(2.0_f64.powi(-60)),
                );
                let (out, out_ok) = certify_double_sum_neon(term_s, term_err, term_unc);
                (out, vandq_u64(r_all_ok, out_ok))
            } else {
                let (sum, e_c) = two_sum_neon(cur, term_s);
                let tail = vaddq_f64(e_c, term_err);
                let unc = vmulq_f64(
                    vaddq_f64(vaddq_f64(t_mag, vabsq_f64(term_s)), vabsq_f64(sum)),
                    vdupq_n_f64(2.0_f64.powi(-59)),
                );
                let (out, out_ok) = certify_double_sum_neon(sum, tail, unc);
                (out, vandq_u64(r_all_ok, out_ok))
            }
        } else {
            let (mut term_s, e_tr) = two_sum_neon(t_s, r_s);
            let mut term_err = vaddq_f64(e_tr, vaddq_f64(t_err, r_err));
            term_s = vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(term_s), neg_sign));
            term_err = vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(term_err), neg_sign));
            let (sum, e_c) = two_sum_neon(cur, term_s);
            let tail = vaddq_f64(e_c, term_err);
            let unc = vmulq_f64(
                vaddq_f64(
                    vaddq_f64(t_mag, r_mag),
                    vaddq_f64(vabsq_f64(term_s), vabsq_f64(sum)),
                ),
                vdupq_n_f64(2.0_f64.powi(-59)),
            );
            certify_double_sum_neon(sum, tail, unc)
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn two_sum_avx2(
    a: std::arch::x86_64::__m256d,
    b: std::arch::x86_64::__m256d,
) -> (
    std::arch::x86_64::__m256d,
    std::arch::x86_64::__m256d,
) {
    use std::arch::x86_64::*;
    let s = _mm256_add_pd(a, b);
    let v = _mm256_sub_pd(s, a);
    let e = _mm256_add_pd(_mm256_sub_pd(a, _mm256_sub_pd(s, v)), _mm256_sub_pd(b, v));
    (s, e)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn certify_double_sum_avx2(
    sum: std::arch::x86_64::__m256d,
    tail: std::arch::x86_64::__m256d,
    unc: std::arch::x86_64::__m256d,
) -> (
    std::arch::x86_64::__m256d,
    std::arch::x86_64::__m256i,
) {
    use std::arch::x86_64::*;
    let sign_bit = _mm256_set1_pd(-0.0);
    let rounded = _mm256_add_pd(sum, tail);
    let abs_sum_f = _mm256_andnot_pd(sign_bit, sum);
    let abs_tail_f = _mm256_andnot_pd(sign_bit, tail);
    let ge = _mm256_cmp_pd::<_CMP_GE_OQ>(abs_sum_f, abs_tail_f);
    let big = _mm256_blendv_pd(tail, sum, ge);
    let sml = _mm256_blendv_pd(sum, tail, ge);
    let residual = _mm256_andnot_pd(
        sign_bit,
        _mm256_add_pd(_mm256_sub_pd(big, rounded), sml),
    );

    let zero_i = _mm256_setzero_si256();
    let exp_mask = _mm256_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
    let abs_sum = _mm256_castpd_si256(abs_sum_f);
    let abs_rnd = _mm256_castpd_si256(_mm256_andnot_pd(sign_bit, rounded));
    let sum_exp = _mm256_and_si256(abs_sum, exp_mask);
    let binade = _mm256_and_si256(abs_rnd, exp_mask);
    let sum_norm = _mm256_and_si256(
        _mm256_cmpgt_epi64(sum_exp, zero_i),
        _mm256_cmpgt_epi64(exp_mask, sum_exp),
    );

    let is_pow2 = _mm256_cmpeq_epi64(abs_rnd, binade);
    let shift53 = _mm256_set1_epi64x((53_u64 << 52) as i64);
    let shift54 = _mm256_set1_epi64x((54_u64 << 52) as i64);
    let shift = _mm256_castpd_si256(_mm256_blendv_pd(
        _mm256_castsi256_pd(shift53),
        _mm256_castsi256_pd(shift54),
        _mm256_castsi256_pd(is_pow2),
    ));
    let half_ulp_bits = _mm256_sub_epi64(binade, shift);
    let binade_norm = _mm256_and_si256(
        _mm256_cmpgt_epi64(binade, shift),
        _mm256_cmpgt_epi64(exp_mask, binade),
    );
    let half_ulp = _mm256_castsi256_pd(half_ulp_bits);
    let cert = _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_LT_OQ>(
        _mm256_add_pd(residual, unc),
        half_ulp,
    ));
    let ok = _mm256_and_si256(_mm256_and_si256(sum_norm, binade_norm), cert);
    (rounded, ok)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn accumulate_normal_quad_avx2<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    cur: std::arch::x86_64::__m256d,
    t_v: [std::arch::x86_64::__m256d; 3],
    r_v: [std::arch::x86_64::__m256d; 3],
    rn: [std::arch::x86_64::__m256d; 3],
    rc: [std::arch::x86_64::__m256d; 3],
    neg_sign: std::arch::x86_64::__m256d,
) -> (
    std::arch::x86_64::__m256d,
    std::arch::x86_64::__m256i,
) {
    use std::arch::x86_64::*;
    unsafe {
        let sign_bit = _mm256_set1_pd(-0.0);
        let t0 = _mm256_mul_pd(t_v[0], rn[0]);
        let t1 = _mm256_mul_pd(t_v[1], rn[1]);
        let t2 = _mm256_mul_pd(t_v[2], rn[2]);
        let r0 = _mm256_mul_pd(r_v[0], rc[0]);
        let r1 = _mm256_mul_pd(r_v[1], rc[1]);
        let r2 = _mm256_mul_pd(r_v[2], rc[2]);

        let (t21, et1) = two_sum_avx2(t2, t1);
        let (t_s, et2) = two_sum_avx2(t21, t0);
        let t_err = _mm256_add_pd(et1, et2);
        let t_mag = _mm256_add_pd(
            _mm256_andnot_pd(sign_bit, t21),
            _mm256_andnot_pd(sign_bit, t_s),
        );

        let (r21, er1) = two_sum_avx2(r2, r1);
        let (r_s, er2) = two_sum_avx2(r21, r0);
        let r_err = _mm256_add_pd(er1, er2);
        let r_mag = _mm256_add_pd(
            _mm256_andnot_pd(sign_bit, r21),
            _mm256_andnot_pd(sign_bit, r_s),
        );

        if SPILL_ROT {
            let zero = _mm256_setzero_pd();
            let exp_mask = _mm256_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
            let r_finite = _mm256_cmpgt_epi64(exp_mask, _mm256_castpd_si256(r_mag));
            let r_zero = _mm256_and_si256(
                _mm256_and_si256(
                    _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_EQ_OQ>(r_s, zero)),
                    _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_EQ_OQ>(er1, zero)),
                ),
                _mm256_and_si256(
                    _mm256_castpd_si256(_mm256_cmp_pd::<_CMP_EQ_OQ>(er2, zero)),
                    r_finite,
                ),
            );
            let r_unc = _mm256_mul_pd(r_mag, _mm256_set1_pd(2.0_f64.powi(-61)));
            let (r_cert, r_ok) = certify_double_sum_avx2(r_s, r_err, r_unc);
            let r_spilled = _mm256_blendv_pd(r_cert, zero, _mm256_castsi256_pd(r_zero));
            let r_all_ok = _mm256_or_si256(r_ok, r_zero);

            let (mut term_s, e_tr) = two_sum_avx2(t_s, r_spilled);
            let mut term_err = _mm256_add_pd(e_tr, t_err);
            term_s = _mm256_xor_pd(term_s, neg_sign);
            term_err = _mm256_xor_pd(term_err, neg_sign);

            if FIRST_SIDE {
                let term_unc = _mm256_mul_pd(
                    _mm256_add_pd(t_mag, _mm256_andnot_pd(sign_bit, term_s)),
                    _mm256_set1_pd(2.0_f64.powi(-60)),
                );
                let (out, out_ok) = certify_double_sum_avx2(term_s, term_err, term_unc);
                (out, _mm256_and_si256(r_all_ok, out_ok))
            } else {
                let (sum, e_c) = two_sum_avx2(cur, term_s);
                let tail = _mm256_add_pd(e_c, term_err);
                let unc = _mm256_mul_pd(
                    _mm256_add_pd(
                        _mm256_add_pd(t_mag, _mm256_andnot_pd(sign_bit, term_s)),
                        _mm256_andnot_pd(sign_bit, sum),
                    ),
                    _mm256_set1_pd(2.0_f64.powi(-59)),
                );
                let (out, out_ok) = certify_double_sum_avx2(sum, tail, unc);
                (out, _mm256_and_si256(r_all_ok, out_ok))
            }
        } else {
            let (mut term_s, e_tr) = two_sum_avx2(t_s, r_s);
            let mut term_err = _mm256_add_pd(e_tr, _mm256_add_pd(t_err, r_err));
            term_s = _mm256_xor_pd(term_s, neg_sign);
            term_err = _mm256_xor_pd(term_err, neg_sign);
            let (sum, e_c) = two_sum_avx2(cur, term_s);
            let tail = _mm256_add_pd(e_c, term_err);
            let unc = _mm256_mul_pd(
                _mm256_add_pd(
                    _mm256_add_pd(t_mag, r_mag),
                    _mm256_add_pd(
                        _mm256_andnot_pd(sign_bit, term_s),
                        _mm256_andnot_pd(sign_bit, sum),
                    ),
                ),
                _mm256_set1_pd(2.0_f64.powi(-59)),
            );
            certify_double_sum_avx2(sum, tail, unc)
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn two_sum_sse2(
    a: std::arch::x86_64::__m128d,
    b: std::arch::x86_64::__m128d,
) -> (
    std::arch::x86_64::__m128d,
    std::arch::x86_64::__m128d,
) {
    use std::arch::x86_64::*;
    let s = _mm_add_pd(a, b);
    let v = _mm_sub_pd(s, a);
    let e = _mm_add_pd(_mm_sub_pd(a, _mm_sub_pd(s, v)), _mm_sub_pd(b, v));
    (s, e)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn certify_double_sum_sse41(
    sum: std::arch::x86_64::__m128d,
    tail: std::arch::x86_64::__m128d,
    unc: std::arch::x86_64::__m128d,
) -> (
    std::arch::x86_64::__m128d,
    std::arch::x86_64::__m128i,
) {
    use std::arch::x86_64::*;
    let sign_bit = _mm_set1_pd(-0.0);
    let rounded = _mm_add_pd(sum, tail);
    let abs_sum_f = _mm_andnot_pd(sign_bit, sum);
    let abs_tail_f = _mm_andnot_pd(sign_bit, tail);
    let ge = _mm_cmp_pd::<_CMP_GE_OQ>(abs_sum_f, abs_tail_f);
    let big = _mm_blendv_pd(tail, sum, ge);
    let sml = _mm_blendv_pd(sum, tail, ge);
    let residual = _mm_andnot_pd(sign_bit, _mm_add_pd(_mm_sub_pd(big, rounded), sml));

    let zero_i = _mm_setzero_si128();
    let exp_mask = _mm_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
    let abs_sum = _mm_castpd_si128(abs_sum_f);
    let abs_rnd = _mm_castpd_si128(_mm_andnot_pd(sign_bit, rounded));
    let sum_exp = _mm_and_si128(abs_sum, exp_mask);
    let binade = _mm_and_si128(abs_rnd, exp_mask);
    let sum_norm = _mm_and_si128(
        _mm_cmpgt_epi64(sum_exp, zero_i),
        _mm_cmpgt_epi64(exp_mask, sum_exp),
    );

    let is_pow2 = _mm_cmpeq_epi64(abs_rnd, binade);
    let shift53 = _mm_set1_epi64x((53_u64 << 52) as i64);
    let shift54 = _mm_set1_epi64x((54_u64 << 52) as i64);
    let shift = _mm_castpd_si128(_mm_blendv_pd(
        _mm_castsi128_pd(shift53),
        _mm_castsi128_pd(shift54),
        _mm_castsi128_pd(is_pow2),
    ));
    let half_ulp_bits = _mm_sub_epi64(binade, shift);
    let binade_norm = _mm_and_si128(
        _mm_cmpgt_epi64(binade, shift),
        _mm_cmpgt_epi64(exp_mask, binade),
    );
    let half_ulp = _mm_castsi128_pd(half_ulp_bits);
    let cert = _mm_castpd_si128(_mm_cmp_pd::<_CMP_LT_OQ>(
        _mm_add_pd(residual, unc),
        half_ulp,
    ));
    let ok = _mm_and_si128(_mm_and_si128(sum_norm, binade_norm), cert);
    (rounded, ok)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn accumulate_normal_pair_avx2<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    cur: std::arch::x86_64::__m128d,
    t_v: [std::arch::x86_64::__m128d; 3],
    r_v: [std::arch::x86_64::__m128d; 3],
    rn: [std::arch::x86_64::__m128d; 3],
    rc: [std::arch::x86_64::__m128d; 3],
    neg_sign: std::arch::x86_64::__m128d,
) -> (
    std::arch::x86_64::__m128d,
    std::arch::x86_64::__m128i,
) {
    use std::arch::x86_64::*;
    unsafe {
        let sign_bit = _mm_set1_pd(-0.0);
        let t0 = _mm_mul_pd(t_v[0], rn[0]);
        let t1 = _mm_mul_pd(t_v[1], rn[1]);
        let t2 = _mm_mul_pd(t_v[2], rn[2]);
        let r0 = _mm_mul_pd(r_v[0], rc[0]);
        let r1 = _mm_mul_pd(r_v[1], rc[1]);
        let r2 = _mm_mul_pd(r_v[2], rc[2]);

        let (t21, et1) = two_sum_sse2(t2, t1);
        let (t_s, et2) = two_sum_sse2(t21, t0);
        let t_err = _mm_add_pd(et1, et2);
        let t_mag = _mm_add_pd(
            _mm_andnot_pd(sign_bit, t21),
            _mm_andnot_pd(sign_bit, t_s),
        );

        let (r21, er1) = two_sum_sse2(r2, r1);
        let (r_s, er2) = two_sum_sse2(r21, r0);
        let r_err = _mm_add_pd(er1, er2);
        let r_mag = _mm_add_pd(
            _mm_andnot_pd(sign_bit, r21),
            _mm_andnot_pd(sign_bit, r_s),
        );

        if SPILL_ROT {
            let zero = _mm_setzero_pd();
            let exp_mask = _mm_set1_epi64x(0x7ff0_0000_0000_0000_u64 as i64);
            let r_finite = _mm_cmpgt_epi64(exp_mask, _mm_castpd_si128(r_mag));
            let r_zero = _mm_and_si128(
                _mm_and_si128(
                    _mm_castpd_si128(_mm_cmp_pd::<_CMP_EQ_OQ>(r_s, zero)),
                    _mm_castpd_si128(_mm_cmp_pd::<_CMP_EQ_OQ>(er1, zero)),
                ),
                _mm_and_si128(
                    _mm_castpd_si128(_mm_cmp_pd::<_CMP_EQ_OQ>(er2, zero)),
                    r_finite,
                ),
            );
            let r_unc = _mm_mul_pd(r_mag, _mm_set1_pd(2.0_f64.powi(-61)));
            let (r_cert, r_ok) = certify_double_sum_sse41(r_s, r_err, r_unc);
            let r_spilled = _mm_blendv_pd(r_cert, zero, _mm_castsi128_pd(r_zero));
            let r_all_ok = _mm_or_si128(r_ok, r_zero);

            let (mut term_s, e_tr) = two_sum_sse2(t_s, r_spilled);
            let mut term_err = _mm_add_pd(e_tr, t_err);
            term_s = _mm_xor_pd(term_s, neg_sign);
            term_err = _mm_xor_pd(term_err, neg_sign);

            if FIRST_SIDE {
                let term_unc = _mm_mul_pd(
                    _mm_add_pd(t_mag, _mm_andnot_pd(sign_bit, term_s)),
                    _mm_set1_pd(2.0_f64.powi(-60)),
                );
                let (out, out_ok) = certify_double_sum_sse41(term_s, term_err, term_unc);
                (out, _mm_and_si128(r_all_ok, out_ok))
            } else {
                let (sum, e_c) = two_sum_sse2(cur, term_s);
                let tail = _mm_add_pd(e_c, term_err);
                let unc = _mm_mul_pd(
                    _mm_add_pd(
                        _mm_add_pd(t_mag, _mm_andnot_pd(sign_bit, term_s)),
                        _mm_andnot_pd(sign_bit, sum),
                    ),
                    _mm_set1_pd(2.0_f64.powi(-59)),
                );
                let (out, out_ok) = certify_double_sum_sse41(sum, tail, unc);
                (out, _mm_and_si128(r_all_ok, out_ok))
            }
        } else {
            let (mut term_s, e_tr) = two_sum_sse2(t_s, r_s);
            let mut term_err = _mm_add_pd(e_tr, _mm_add_pd(t_err, r_err));
            term_s = _mm_xor_pd(term_s, neg_sign);
            term_err = _mm_xor_pd(term_err, neg_sign);
            let (sum, e_c) = two_sum_sse2(cur, term_s);
            let tail = _mm_add_pd(e_c, term_err);
            let unc = _mm_mul_pd(
                _mm_add_pd(
                    _mm_add_pd(t_mag, r_mag),
                    _mm_add_pd(
                        _mm_andnot_pd(sign_bit, term_s),
                        _mm_andnot_pd(sign_bit, sum),
                    ),
                ),
                _mm_set1_pd(2.0_f64.powi(-59)),
            );
            certify_double_sum_sse41(sum, tail, unc)
        }
    }
}

/// Branchless Tier-1 certified f64 fast path (covers ~97% of matrix entries with
/// zero `fmov`/`ubfx`/branches; cancellation and zero cases fall through to `_tight`).
#[inline(always)]
fn accumulate_normal_matrix_entry_tier1<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    current: f64,
    t_f64: V,
    rn_f64: V,
    r_f64: V,
    rc_f64: V,
    negate: bool,
) -> Option<f64> {
    let t0 = t_f64[0] * rn_f64[0];
    let t1 = t_f64[1] * rn_f64[1];
    let t2 = t_f64[2] * rn_f64[2];
    let r0 = r_f64[0] * rc_f64[0];
    let r1 = r_f64[1] * rc_f64[1];
    let r2 = r_f64[2] * rc_f64[2];

    let (t21, et1) = two_sum(t2, t1);
    let (t_s, et2) = two_sum(t21, t0);
    let t_err = et1 + et2;
    let t_mag = t21.abs() + t_s.abs();

    let (r21, er1) = two_sum(r2, r1);
    let (mut r_s, er2) = two_sum(r21, r0);
    let mut r_err = er1 + er2;
    let r_mag = r21.abs() + r_s.abs();

    if SPILL_ROT {
        if r_s == 0. && er1 == 0. && er2 == 0. && r_mag.is_finite() {
            r_s = 0.;
        } else {
            r_s = certify_double_sum(r_s, r_err, r_mag * 2.0_f64.powi(-61))?;
        }
        r_err = 0.;
    }
    let (mut term_s, e_tr) = two_sum(t_s, r_s);
    let mut term_err = if SPILL_ROT {
        e_tr + t_err
    } else {
        e_tr + (t_err + r_err)
    };
    if negate {
        term_s = -term_s;
        term_err = -term_err;
    }
    if FIRST_SIDE {
        let unc = (t_mag + term_s.abs()) * 2.0_f64.powi(-60);
        certify_double_sum(term_s, term_err, unc)
    } else {
        let (sum, e_c) = two_sum(current, term_s);
        let tail = e_c + term_err;
        let unc = (t_mag + r_mag + term_s.abs() + sum.abs()) * 2.0_f64.powi(-59);
        certify_double_sum(sum, tail, unc)
    }
}

#[derive(Clone, Copy)]
struct NormalEntryTerms {
    translation: F,
    t_f64: V,
    row_normal: F,
    rn_f64: V,
    rotation: F,
    r_f64: V,
    row_normal_cross: F,
    rc_f64: V,
}

#[cold]
#[inline(never)]
fn accumulate_normal_matrix_entry_tight<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    current: f64,
    terms: NormalEntryTerms,
    negate: bool,
) -> f64 {
    if let Some(val) = accumulate_normal_matrix_entry_fast::<SPILL_ROT, FIRST_SIDE>(
        current,
        terms.t_f64,
        terms.rn_f64,
        terms.r_f64,
        terms.rc_f64,
        negate,
    ) {
        return val;
    }
    accumulate_normal_matrix_entry_slow(
        current,
        terms.translation,
        terms.row_normal,
        terms.rotation,
        terms.row_normal_cross,
        SPILL_ROT,
        negate,
    )
}

#[cold]
#[inline(never)]
fn accumulate_normal_matrix_entry_slow(
    current: f64,
    translation: F,
    row_normal: F,
    rotation: F,
    row_normal_cross: F,
    spill_rotation: bool,
    negate: bool,
) -> f64 {
    let sign = if negate { load(-1.) } else { load(1.) };
    let rot = dot(rotation, row_normal_cross);
    let rot = if spill_rotation {
        spill_double(rot)
    } else {
        rot
    };
    store_double(add(
        load(current),
        mul(add(dot(translation, row_normal), rot), sign),
    ))
}

#[cfg(test)]
#[inline]
fn accumulate_normal_matrix_entry(
    current: f64,
    translation: F,
    row_normal: F,
    rotation: F,
    row_normal_cross: F,
    spill_rotation: bool,
    negate: bool,
) -> f64 {
    let t_f64 = translation.map(f64::from);
    let rn_f64 = row_normal.map(f64::from);
    let r_f64 = rotation.map(f64::from);
    let rc_f64 = row_normal_cross.map(f64::from);
    let terms = NormalEntryTerms {
        translation,
        t_f64,
        row_normal,
        rn_f64,
        rotation,
        r_f64,
        row_normal_cross,
        rc_f64,
    };
    if spill_rotation {
        if let Some(v) = accumulate_normal_matrix_entry_tier1::<true, false>(
            current, t_f64, rn_f64, r_f64, rc_f64, negate,
        ) {
            return v;
        }
        accumulate_normal_matrix_entry_tight::<true, false>(current, terms, negate)
    } else {
        if let Some(v) = accumulate_normal_matrix_entry_tier1::<false, false>(
            current, t_f64, rn_f64, r_f64, rc_f64, negate,
        ) {
            return v;
        }
        accumulate_normal_matrix_entry_tight::<false, false>(current, terms, negate)
    }
}

#[inline]
fn accumulate_normal_matrix_entry_fast<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    current: f64,
    t_f64: V,
    rn_f64: V,
    r_f64: V,
    rc_f64: V,
    negate: bool,
) -> Option<f64> {
    if !FIRST_SIDE && !current.is_finite() {
        return None;
    }
    let t0 = t_f64[0] * rn_f64[0];
    let t1 = t_f64[1] * rn_f64[1];
    let t2 = t_f64[2] * rn_f64[2];
    let r0 = r_f64[0] * rc_f64[0];
    let r1 = r_f64[1] * rc_f64[1];
    let r2 = r_f64[2] * rc_f64[2];

    let (t21, et1) = two_sum(t2, t1);
    let (t_s, et2) = two_sum(t21, t0);
    let t_err = et1 + et2;

    let (r21, er1) = two_sum(r2, r1);
    let (mut r_s, er2) = two_sum(r21, r0);
    let mut r_err = er1 + er2;

    if !t_s.is_finite()
        || !t_err.is_finite()
        || !r_s.is_finite()
        || !r_err.is_finite()
        || !t21.is_finite()
        || !r21.is_finite()
    {
        return None;
    }

    let t_d1 = if f32_prod_sum_exact_pc64(t2, t1, et1) {
        0.0
    } else {
        t21.abs()
    };
    let t_err_round = if et1 == 0. || et2 == 0. {
        0.0
    } else {
        (et1.abs() + et2.abs()) * 2.0_f64.powi(-51)
    };
    let t_unc = if t_d1 == 0. && et1 == 0. && et2 == 0. {
        0.0
    } else {
        (t_d1 + t_s.abs() + t_err.abs()) * 2.0_f64.powi(-62) + t_err_round
    };

    let r_exact_zero = r_s == 0. && er1 == 0. && er2 == 0.;
    let mut r_unc = if r_exact_zero {
        0.0
    } else {
        let r_d1 = if f32_prod_sum_exact_pc64(r2, r1, er1) {
            0.0
        } else {
            r21.abs()
        };
        let r_err_round = if er1 == 0. || er2 == 0. {
            0.0
        } else {
            (er1.abs() + er2.abs()) * 2.0_f64.powi(-51)
        };
        if r_d1 == 0. && er1 == 0. && er2 == 0. {
            0.0
        } else {
            (r_d1 + r_s.abs() + r_err.abs()) * 2.0_f64.powi(-62) + r_err_round
        }
    };

    if SPILL_ROT {
        if r_exact_zero {
            r_s = 0.;
        } else {
            r_s = certify_double_sum_allow_zero(r_s, r_err, r_unc)?;
        }
        r_err = 0.;
        r_unc = 0.;
    }
    if t_s == 0. && et1 == 0. && et2 == 0. && r_exact_zero {
        return if FIRST_SIDE {
            Some(0.)
        } else {
            (current != 0. || current.to_bits() == 0).then_some(current)
        };
    }
    let (mut term_s, e_tr) = two_sum(t_s, r_s);
    let tr_err_sum = if SPILL_ROT { t_err } else { t_err + r_err };
    let mut term_err = e_tr + tr_err_sum;
    let term_err_round = if SPILL_ROT {
        if e_tr == 0. || t_err == 0. {
            0.0
        } else {
            (e_tr.abs() + t_err.abs()) * 2.0_f64.powi(-51)
        }
    } else if (e_tr == 0. && (t_err == 0. || r_err == 0.)) || (t_err == 0. && r_err == 0.) {
        0.0
    } else {
        (e_tr.abs() + t_err.abs() + r_err.abs()) * 2.0_f64.powi(-50)
    };
    let term_pc64_round = if t_unc == 0. && r_unc == 0. && e_tr == 0. && t_err == 0. && r_err == 0.
    {
        0.0
    } else {
        (term_s.abs() + term_err.abs()) * 2.0_f64.powi(-62)
    };
    let term_unc = t_unc + r_unc + term_pc64_round + term_err_round;
    if negate {
        term_s = -term_s;
        term_err = -term_err;
    }
    if FIRST_SIDE || current == 0. {
        if !FIRST_SIDE && current.to_bits() != 0 {
            return None;
        }
        if term_s == 0. && term_err == 0. && term_unc == 0. {
            return Some(0.);
        }
        return certify_double_sum_allow_zero(term_s, term_err, term_unc);
    }
    let (sum, e_c) = two_sum(current, term_s);
    let tail = e_c + term_err;
    let sum_err_round = if e_c == 0. || term_err == 0. {
        0.0
    } else {
        (e_c.abs() + term_err.abs()) * 2.0_f64.powi(-51)
    };
    let sum_pc64_round = if term_unc == 0. && e_c == 0. && term_err == 0. {
        0.0
    } else {
        (sum.abs() + tail.abs()) * 2.0_f64.powi(-62)
    };
    let unc = term_unc + sum_pc64_round + sum_err_round;
    if sum == 0. && tail == 0. && unc == 0. {
        return Some(0.);
    }
    certify_double_sum_allow_zero(sum, tail, unc)
}

impl Reaction {
    #[inline]
    fn new_fast(
        cores: &[Core; 2],
        point: V,
        positions: [V; 2],
        axes: [F; 2],
    ) -> Option<(Self, [f64; 3])> {
        let mut out = Self {
            matrix: [[0.; 2]; 2],
            speed: [0.; 2],
            angular: [[[0.; 3]; 2]; 2],
            axes,
        };
        let mut errs = [0.0_f64; 3]; // [e00, e01, e11]
        for (index, core) in cores.iter().enumerate() {
            if core.fixed {
                continue;
            }
            let pos = positions[index];
            let mut offset = [0.0_f32; 3];
            for i in 0..3 {
                offset[i] = sub_exact_to_single(point[i], pos[i])?;
            }
            let o = offset.map(f64::from);
            let m = core.matrix;
            let mut crosses = [[0.0_f32; 3]; 2];
            let mut proj2_k0 = 0.0_f64;
            let mut proj2_k0_err = 0.0_f64;
            let mut proj2_k0_exact_zero = false;
            for k in 0..2 {
                let ax = axes[k].map(f64::from);
                let p0a = o[1] * ax[2];
                let p0b = o[2] * ax[1];
                let r0 = p0a - p0b;
                if !r0.is_finite() {
                    return None;
                }
                let r0_exact = r0 == 0.;
                let r0_err = r0.abs() * f64::EPSILON;

                let p1a = o[2] * ax[0];
                let p1b = o[0] * ax[2];
                let r1 = p1a - p1b;
                if !r1.is_finite() {
                    return None;
                }
                let r1_exact = r1 == 0.;
                let r1_err = r1.abs() * f64::EPSILON;

                let p2a = o[0] * ax[1];
                let p2b = o[1] * ax[0];
                let r2_f32 = sub_exact_to_single(p2a, p2b)?;
                let r2 = f64::from(r2_f32);

                for i in 0..3 {
                    let m2 = m[2][i];
                    let m1 = m[1][i];
                    let m0 = m[0][i];
                    let t2 = r2 * m2;
                    let t1 = r1 * m1;
                    let t0 = r0 * m0;
                    let val = (t2 + t1) + t0;
                    let exact_zero = t2 == 0.
                        && t1 == 0.
                        && t0 == 0.
                        && m2.is_finite()
                        && m1.is_finite()
                        && m0.is_finite()
                        && (r1_exact || m1 == 0.)
                        && (r0_exact || m0 == 0.);
                    let err = if exact_zero {
                        0.0
                    } else {
                        (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                            + r1_err * m1.abs()
                            + r0_err * m0.abs()
                            + f64::MIN_POSITIVE
                    };
                    crosses[k][i] = if exact_zero {
                        val as f32
                    } else {
                        certify_single(val, err)?
                    };
                    if k == 0 && i == 2 {
                        proj2_k0 = val;
                        proj2_k0_err = err;
                        proj2_k0_exact_zero = exact_zero;
                    }
                }
                out.angular[index][k] = [
                    crosses[k][0] * core.inverse_inertia[0],
                    crosses[k][1] * core.inverse_inertia[1],
                    crosses[k][2] * core.inverse_inertia[2],
                ];
                if k == 0 {
                    let inv_iz = f64::from(core.inverse_inertia[2]);
                    if !inv_iz.is_finite() {
                        return None;
                    }
                    let iz_raw = proj2_k0 * inv_iz;
                    let iz_err = if proj2_k0_exact_zero || inv_iz == 0. {
                        0.0
                    } else {
                        proj2_k0_err * inv_iz.abs()
                            + iz_raw.abs() * (16. * f64::EPSILON)
                            + f64::MIN_POSITIVE
                    };
                    out.angular[index][0][2] = if proj2_k0_exact_zero || inv_iz == 0. {
                        iz_raw as f32
                    } else {
                        certify_single(iz_raw, iz_err)?
                    };
                    let c00 = f64::from(crosses[0][0]);
                    let c01 = f64::from(crosses[0][1]);
                    let c02 = f64::from(crosses[0][2]);
                    let t1 = (c01 * f64::from(core.inverse_inertia[1])) * c01;
                    let im = f64::from(core.inverse_mass);
                    let t2 = iz_raw * c02;
                    let t0 = c00 * f64::from(out.angular[index][0][0]);
                    let diag = ((t1 + im) + t2) + t0;
                    let next = if index == 0 {
                        diag
                    } else {
                        diag + out.matrix[0][0]
                    };
                    out.matrix[0][0] = next;
                    errs[0] += (t1.abs() + im.abs() + t2.abs() + t0.abs() + next.abs())
                        * (32. * f64::EPSILON)
                        + iz_err * c02.abs();
                } else {
                    let im = f64::from(core.inverse_mass);
                    let p2 = f64::from(out.angular[index][1][2]) * f64::from(crosses[1][2]);
                    let p1 = f64::from(out.angular[index][1][1]) * f64::from(crosses[1][1]);
                    let p0 = f64::from(out.angular[index][1][0]) * f64::from(crosses[1][0]);
                    let diag = ((im + p2) + p1) + p0;
                    let next11 = if index == 0 {
                        diag
                    } else {
                        out.matrix[1][1] + diag
                    };
                    out.matrix[1][1] = next11;
                    errs[2] += (im.abs() + p2.abs() + p1.abs() + p0.abs() + next11.abs())
                        * (32. * f64::EPSILON);

                    let q2 = f64::from(out.angular[index][1][2]) * f64::from(crosses[0][2]);
                    let q1 = f64::from(out.angular[index][1][1]) * f64::from(crosses[0][1]);
                    let q0 = f64::from(out.angular[index][1][0]) * f64::from(crosses[0][0]);
                    let off = (q2 + q1) + q0;
                    let next01 = if index == 0 {
                        off
                    } else {
                        out.matrix[0][1] + off
                    };
                    out.matrix[0][1] = next01;
                    errs[1] += (q2.abs() + q1.abs() + q0.abs() + next01.abs())
                        * (32. * f64::EPSILON);
                }

                let a0 = f64::from(core.angular[0]) * f64::from(crosses[k][0]);
                let a1 = f64::from(core.angular[1]) * f64::from(crosses[k][1]);
                let a2 = f64::from(core.angular[2]) * f64::from(crosses[k][2]);
                let v0 = f64::from(core.velocity[0]) * ax[0];
                let v1 = f64::from(core.velocity[1]) * ax[1];
                let v2 = f64::from(core.velocity[2]) * ax[2];
                let s = ((a2 + a1) + a0) + ((v2 + v1) + v0);
                let signed = if index == 0 { s } else { -s };
                let total = if index == 0 {
                    signed
                } else {
                    f64::from(out.speed[k]) + signed
                };
                let mag = a0.abs()
                    + a1.abs()
                    + a2.abs()
                    + v0.abs()
                    + v1.abs()
                    + v2.abs()
                    + total.abs();
                out.speed[k] = if mag == 0. && total.is_finite() {
                    total as f32
                } else {
                    certify_single(total, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)?
                };
            }
        }
        Some((out, errs))
    }

    #[cold]
    #[inline(never)]
    fn new(cores: &[Core; 2], point: V, positions: [V; 2], axes: [F; 2]) -> Self {
        let mut out = Self {
            matrix: [[0.; 2]; 2],
            speed: [0.; 2],
            angular: [[[0.; 3]; 2]; 2],
            axes,
        };
        for (index, core) in cores.iter().enumerate() {
            if core.fixed {
                continue;
            }
            let offset = std::array::from_fn(|i| {
                let a = point[i];
                let b = positions[index][i];
                sub_exact_to_single(a, b)
                    .unwrap_or_else(|| store_single(sub(load(a), load(b))))
            });
            let mut crosses = [[0.; 3]; 2];
            for k in 0..2 {
                let fast_proj = if k == 0 {
                    certified_cross_projected::<true>(offset, axes[0], core.matrix)
                } else {
                    certified_cross_projected::<false>(offset, axes[1], core.matrix)
                };
                let mut exact_proj2 = None;
                let proj2_comp = if let Some((c_f32, proj2_s, proj2_e, proj2_abs)) = fast_proj {
                    crosses[k] = c_f32;
                    Some((proj2_s, proj2_e, proj2_abs))
                } else {
                    let raw = cross(offset, axes[k]);
                    let projected_wide = std::array::from_fn::<_, 3, _>(|i| {
                        add(
                            add(
                                mul(raw[2], load(core.matrix[2][i])),
                                mul(raw[1], load(core.matrix[1][i])),
                            ),
                            mul(raw[0], load(core.matrix[0][i])),
                        )
                    });
                    crosses[k] = projected_wide.map(store_single);
                    exact_proj2 = Some(projected_wide[2]);
                    None
                };
                out.angular[index][k] =
                    std::array::from_fn(|i| crosses[k][i] * core.inverse_inertia[i]);
                if k == 0 {
                    let fast_k0 = proj2_comp.and_then(|(proj2_s, proj2_e, proj2_abs)| {
                        let inv_iz = f64::from(core.inverse_inertia[2]);
                        let iz_p = proj2_s * inv_iz;
                        if !exact_mul_ok(proj2_s, inv_iz, iz_p) {
                            return None;
                        }
                        let iz_f64 = if iz_p == 0. && proj2_e == 0. {
                            if iz_p.to_bits() != 0 {
                                return None;
                            }
                            0.
                        } else {
                            let iz_tail =
                                crate::numerics::two_prod_err(proj2_s, inv_iz, iz_p)
                                    + proj2_e * inv_iz;
                            let iz_unc =
                                (proj2_abs * inv_iz.abs() + iz_p.abs()) * 2.0_f64.powi(-60);
                            certify_double_sum(iz_p, iz_tail, iz_unc)?
                        };
                        let iz_f32 = iz_f64 as f32;
                        // diag = (((crosses[0][1]*inv_i1)*crosses[0][1] + inv_m) + iz*crosses[0][2]) + crosses[0][0]*ang[0][0]
                        let t1_a = f64::from(crosses[0][1]) * f64::from(core.inverse_inertia[1]);
                        let c01 = f64::from(crosses[0][1]);
                        let t1 = t1_a * c01;
                        if !exact_mul_ok(t1_a, c01, t1) {
                            return None;
                        }
                        let e_t1 = crate::numerics::two_prod_err(t1_a, c01, t1);
                        let im = f64::from(core.inverse_mass);
                        let (s1, e1) = two_sum(t1, im);
                        let c02 = f64::from(crosses[0][2]);
                        let t2 = iz_f64 * c02;
                        if !exact_mul_ok(iz_f64, c02, t2) {
                            return None;
                        }
                        let e_t2 = crate::numerics::two_prod_err(iz_f64, c02, t2);
                        let (s2, e2) = two_sum(s1, t2);
                        let t0 = f64::from(crosses[0][0]) * f64::from(out.angular[index][0][0]);
                        let (s3, e3) = two_sum(s2, t0);
                        let (sum, e4) = two_sum(s3, out.matrix[0][0]);
                        let tail = ((e1 + e2) + (e3 + e4)) + (e_t1 + e_t2);
                        let mag = t1.abs()
                            + im.abs()
                            + s1.abs()
                            + t2.abs()
                            + s2.abs()
                            + t0.abs()
                            + s3.abs()
                            + sum.abs();
                        let m00 = certify_double_sum(sum, tail, mag * 2.0_f64.powi(-60))?;
                        Some((iz_f32, m00))
                    });
                    if let Some((iz_f32, m00)) = fast_k0 {
                        out.angular[index][0][2] = iz_f32;
                        out.matrix[0][0] = m00;
                    } else {
                        let raw_proj2 = exact_proj2.unwrap_or_else(|| {
                            let raw = cross(offset, axes[0]);
                            add(
                                add(
                                    mul(raw[2], load(core.matrix[2][2])),
                                    mul(raw[1], load(core.matrix[1][2])),
                                ),
                                mul(raw[0], load(core.matrix[0][2])),
                            )
                        });
                        let iz = spill_double(mul(raw_proj2, f(core.inverse_inertia[2])));
                        out.angular[index][0][2] = store_single(iz);
                        let diag = add(
                            add(
                                add(
                                    mul(
                                        mul_single(crosses[0][1], core.inverse_inertia[1]),
                                        f(crosses[0][1]),
                                    ),
                                    f(core.inverse_mass),
                                ),
                                mul(iz, f(crosses[0][2])),
                            ),
                            mul_single(crosses[0][0], out.angular[index][0][0]),
                        );
                        out.matrix[0][0] = store_double(add(diag, load(out.matrix[0][0])));
                    }
                } else {
                    let m11_fast = {
                        let p2 = f64::from(out.angular[index][1][2]) * f64::from(crosses[1][2]);
                        let p1 = f64::from(out.angular[index][1][1]) * f64::from(crosses[1][1]);
                        let p0 = f64::from(out.angular[index][1][0]) * f64::from(crosses[1][0]);
                        let im = f64::from(core.inverse_mass);
                        let (s1, e1) = two_sum(im, p2);
                        let (s2, e2) = two_sum(s1, p1);
                        let (s3, e3) = two_sum(s2, p0);
                        let (sum, e4) = two_sum(out.matrix[1][1], s3);
                        let tail = ((e1 + e2) + e3) + e4;
                        let mag = im.abs()
                            + p2.abs()
                            + p1.abs()
                            + p0.abs()
                            + s1.abs()
                            + s2.abs()
                            + s3.abs()
                            + sum.abs();
                        certify_double_sum(sum, tail, mag * 2.0_f64.powi(-60))
                    };
                    out.matrix[1][1] = m11_fast.unwrap_or_else(|| {
                        store_double(add(
                            load(out.matrix[1][1]),
                            add(
                                add(
                                    add(
                                        f(core.inverse_mass),
                                        mul_single(out.angular[index][1][2], crosses[1][2]),
                                    ),
                                    mul_single(out.angular[index][1][1], crosses[1][1]),
                                ),
                                mul_single(out.angular[index][1][0], crosses[1][0]),
                            ),
                        ))
                    });
                    let m01_fast = {
                        let a = out.angular[index][1];
                        let b = crosses[0];
                        let p0 = f64::from(a[0]) * f64::from(b[0]);
                        let p1 = f64::from(a[1]) * f64::from(b[1]);
                        let p2 = f64::from(a[2]) * f64::from(b[2]);
                        let (s21, e21) = two_sum(p2, p1);
                        let (d_s, e0) = two_sum(s21, p0);
                        let d_e = e21 + e0;
                        if d_s == 0. && e21 == 0. && e0 == 0. {
                            (out.matrix[0][1] != 0. || out.matrix[0][1].to_bits() == 0)
                                .then_some(out.matrix[0][1])
                        } else if !s21.is_finite() || !d_s.is_finite() || !d_e.is_finite() {
                            None
                        } else {
                            let d1 = if f32_prod_sum_exact_pc64(p2, p1, e21) {
                                0.0
                            } else {
                                s21.abs()
                            };
                            let err_round = if e21 == 0. || e0 == 0. {
                                0.0
                            } else {
                                (e21.abs() + e0.abs()) * 2.0_f64.powi(-51)
                            };
                            let d_unc = if d1 == 0. && e21 == 0. && e0 == 0. {
                                0.0
                            } else {
                                (d1 + d_s.abs() + d_e.abs()) * 2.0_f64.powi(-62) + err_round
                            };
                            if out.matrix[0][1] == 0. {
                                if out.matrix[0][1].to_bits() != 0 {
                                    None
                                } else {
                                    certify_double_sum_allow_zero(d_s, d_e, d_unc)
                                }
                            } else {
                                let (sum, e_s) = two_sum(out.matrix[0][1], d_s);
                                let tail = d_e + e_s;
                                let sum_round = if d_e == 0. || e_s == 0. {
                                    0.0
                                } else {
                                    (d_e.abs() + e_s.abs()) * 2.0_f64.powi(-51)
                                };
                                let unc = d_unc
                                    + (sum.abs() + tail.abs()) * 2.0_f64.powi(-62)
                                    + sum_round;
                                certify_double_sum_allow_zero(sum, tail, unc)
                            }
                        }
                    };
                    out.matrix[0][1] = m01_fast.unwrap_or_else(|| {
                        store_double(add(
                            load(out.matrix[0][1]),
                            dot(out.angular[index][1], crosses[0]),
                        ))
                    });
                }
                // Dot products return double values before this sum.
                let speed_fast = {
                    let a0 = f64::from(core.angular[0]) * f64::from(crosses[k][0]);
                    let a1 = f64::from(core.angular[1]) * f64::from(crosses[k][1]);
                    let a2 = f64::from(core.angular[2]) * f64::from(crosses[k][2]);
                    let v0 = f64::from(core.velocity[0]) * f64::from(axes[k][0]);
                    let v1 = f64::from(core.velocity[1]) * f64::from(axes[k][1]);
                    let v2 = f64::from(core.velocity[2]) * f64::from(axes[k][2]);
                    let s = ((a2 + a1) + a0) + ((v2 + v1) + v0);
                    let signed = if index == 0 { s } else { -s };
                    let total = f64::from(out.speed[k]) + signed;
                    let mag = a0.abs()
                        + a1.abs()
                        + a2.abs()
                        + v0.abs()
                        + v1.abs()
                        + v2.abs()
                        + total.abs();
                    if mag == 0. && total.is_finite() {
                        Some(total as f32)
                    } else {
                        certify_single(total, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
                    }
                };
                out.speed[k] = speed_fast.unwrap_or_else(|| {
                    let speed = add(dot(core.angular, crosses[k]), dot(core.velocity, axes[k]));
                    store_single(add(
                        f(out.speed[k]),
                        mul(speed, load(if index == 0 { 1. } else { -1. })),
                    ))
                });
            }
        }
        out
    }
    #[inline]
    fn apply(&self, cores: &mut [Core; 2], impulses: [f32; 2]) {
        for (index, core) in cores.iter_mut().enumerate() {
            if core.fixed {
                continue;
            }
            for k in 0..2 {
                let impulse = if index == 0 {
                    impulses[k]
                } else {
                    -impulses[k]
                };
                let scale = f64::from(impulse) * f64::from(core.inverse_mass);
                let scale = if scale.is_finite() {
                    scale
                } else {
                    store_double(mul_single(impulse, core.inverse_mass))
                };
                for i in 0..3 {
                    core.velocity[i] =
                        certified_add_scaled_single(core.velocity[i], self.axes[k][i], scale)
                            .unwrap_or_else(|| {
                                add_scaled_vel_slow(
                                    core.velocity[i],
                                    self.axes[k][i],
                                    scale,
                                    i == 2,
                                )
                            });
                }
            }
            for k in 0..2 {
                let impulse = if index == 0 {
                    impulses[k]
                } else {
                    -impulses[k]
                };
                let impulse_f64 = f64::from(impulse);
                for i in 0..3 {
                    core.angular[i] = certified_add_scaled_single(
                        core.angular[i],
                        self.angular[index][k][i],
                        impulse_f64,
                    )
                    .unwrap_or_else(|| {
                        add_scaled_ang_slow(
                            core.angular[i],
                            self.angular[index][k][i],
                            impulse,
                            i != 0,
                        )
                    });
                }
            }
        }
    }
}
pub(super) fn initialize(a: &Body, b: &Body, contact: &mut Contact) {
    let Some(state) = contact.friction.as_mut() else {
        return;
    };
    if state.inverse_worst_mass != 0. {
        return;
    }
    let (sphere, mesh) = if state.sphere == a.id { (a, b) } else { (b, a) };
    let (_, point) = state.surface_contact(sphere);
    let cores = [
        Core::for_contact(sphere, point, false),
        Core::for_contact(mesh, point, true),
    ];
    state.inverse_worst_mass = inverse_worst_pair(&cores);
}
#[derive(Clone, Copy)]
pub(super) struct ContactGeometry {
    normal: F,
    point: V,
    anchors: [F; 2],
}

impl ContactGeometry {
    #[inline]
    pub(super) fn find(rows: &[(ContactKey, Self)], key: ContactKey) -> Option<Self> {
        let mut len = rows.len();
        if len == 0 {
            return None;
        }
        let mut base = 0usize;
        while len > 1 {
            let half = len >> 1;
            let mid = base + half;
            base = if rows[mid].0 <= key { mid } else { base };
            len -= half;
        }
        if rows[base].0 == key {
            Some(rows[base].1)
        } else {
            None
        }
    }
}

#[cold]
#[inline(never)]
fn init_inverse_worst_mass(state: &mut Friction, cores: &[Core; 2]) {
    state.inverse_worst_mass = inverse_worst_pair(cores);
}

pub(super) fn prepare(
    a: &Body,
    b: &Body,
    contact: &mut Contact,
    time: f64,
) -> (E, Option<ContactGeometry>) {
    let Some(state) = contact.friction.as_mut() else {
        return (load(0.), None);
    };
    let previous_gap = state.separation;
    let (sphere, mesh) = if state.sphere == a.id { (a, b) } else { (b, a) };
    state.update(sphere, mesh, time, true);
    let (normal, point) = state.surface_contact(sphere);
    let axes = state.tangent.axes(normal);
    let (velocity, anchors) = if mesh.fixed && !sphere.fixed {
        let first = Core::for_contact(sphere, point, false);
        let speed = first.surface_speed();
        if state.inverse_worst_mass == 0. {
            let cores = [first, Core::controller(mesh, true)];
            init_inverse_worst_mass(state, &cores);
            (speed, [cores[0].point, [0.; 3]])
        } else {
            (speed, [first.point, [0.; 3]])
        }
    } else {
        let cores = [
            Core::for_contact(sphere, point, false),
            Core::for_contact(mesh, point, true),
        ];
        let [first_speed, second_speed] = cores.each_ref().map(Core::surface_speed);
        if state.inverse_worst_mass == 0. {
            init_inverse_worst_mass(state, &cores);
        }
        (
            std::array::from_fn(|i| first_speed[i] - second_speed[i]),
            cores.each_ref().map(|core| core.point),
        )
    };
    // recalc_friction_s_vals uses FSUB m64 followed by FSTP m64
    // (0x1001ff69–0x1001ff82) before advancing both spring spans.
    let elapsed_f64 = sub_to_double(time, state.last_time);
    state.last_time = time;
    let mut elapsed_wide = None;
    for i in 0..2 {
        let fast_span = if elapsed_f64.is_finite() && state.spans[i].is_finite() {
            let ax = axes[i];
            let d0 = f64::from(velocity[0]) * f64::from(ax[0]);
            let d1 = f64::from(velocity[1]) * f64::from(ax[1]);
            let d2 = f64::from(velocity[2]) * f64::from(ax[2]);
            let dot_v = (d2 + d1) + d0;
            let dot_abs = d0.abs() + d1.abs() + d2.abs();
            if (dot_abs == 0. && dot_v.is_finite()) || (elapsed_f64 == 0. && dot_v.is_finite()) {
                Some((f64::from(state.spans[i]) - dot_v * elapsed_f64) as f32)
            } else {
                let term = dot_v * elapsed_f64;
                let val = f64::from(state.spans[i]) - term;
                let err = (dot_abs * elapsed_f64.abs() + val.abs()) * (16. * f64::EPSILON)
                    + f64::MIN_POSITIVE;
                certify_single(val, err)
            }
        } else {
            None
        };
        state.spans[i] = fast_span.unwrap_or_else(|| {
            let elapsed = *elapsed_wide.get_or_insert_with(|| load(elapsed_f64));
            store_single(sub(f(state.spans[i]), mul(dot(velocity, axes[i]), elapsed)))
        });
    }
    let energy = {
        let p = f64::from(state.pressure);
        let prev = f64::from(previous_gap);
        let sep = f64::from(state.separation);
        let (diff, diff_err) = two_sum(prev, -sep);
        let prod = p * diff;
        if diff_err == 0.
            && prod.is_finite()
            && ((p == 0. || diff == 0.)
                || (exact_mul_ok(p, diff, prod) && crate::numerics::two_prod_err(p, diff, prod) == 0.))
        {
            load(prod)
        } else {
            mul(f(state.pressure), sub(f(previous_gap), f(state.separation)))
        }
    };
    (
        energy,
        Some(ContactGeometry {
            normal,
            point,
            anchors,
        }),
    )
}
pub(super) fn refresh_contact(a: &Body, b: &Body, contact: &mut Contact, time: f64) {
    if let Some(state) = &mut contact.friction {
        let (primary, other) = if state.body_id() == a.id {
            (a, b)
        } else {
            (b, a)
        };
        state.update(primary, other, time, true);
        let primary = if state.body_id() == a.id { a } else { b };
        let (normal, point) = state.surface_contact(primary);
        contact.point = point;
        contact.normal = normal.map(|v| f64::from(if primary.id == a.id { -v } else { v }));
    }
}
pub(super) fn expire_after_tangent(contact: &mut Contact) {
    // 0x10036b80 removes over-separated CPs after the tangent controller.
    // Impact geometry refreshes do not apply this PSI-only distance test.
    if let Some(state) = &mut contact.friction {
        state.broken |= state.separation >= 0.045_f32;
    }
}
fn closing_speed(velocity: F, angular: F, normal: F, normal_cross: F, second: bool) -> E {
    let rotation = dot(angular, normal_cross);
    add(
        dot(velocity, normal),
        if second {
            spill_double(rotation)
        } else {
            rotation
        },
    )
}

#[derive(Clone, Copy)]
pub(super) struct ImpactGeometry {
    pub anchors: [F; 2],
    normal: F,
    normal_cross: [F; 2],
}

pub(super) fn impact_geometry(a: &Body, b: &Body, contact: &Contact) -> Option<ImpactGeometry> {
    let state = contact.friction.as_ref()?;
    let primary_is_a = state.body_id() == a.id;
    let (first, second) = if primary_is_a { (a, b) } else { (b, a) };
    let (normal, point) = state.surface_contact(first);
    // The impact queue also compares the local anchors of fixed hulls.
    let matrices = [first.motion.core_matrix(), second.motion.core_matrix()];
    let anchors = [
        Core::local_point(first, matrices[0], point, false),
        Core::local_point(second, matrices[1], point, true),
    ];
    Some(ImpactGeometry {
        anchors: if primary_is_a {
            anchors
        } else {
            [anchors[1], anchors[0]]
        },
        normal,
        normal_cross: [
            Core::normal_lever(matrices[0], anchors[0], normal, false),
            Core::normal_lever(matrices[1], anchors[1], normal, true),
        ],
    })
}

pub(super) fn impact_prediction(
    a: &Body,
    b: &Body,
    contact: &Contact,
    geometry: ImpactGeometry,
    psi: f64,
) -> Option<(f32, f32)> {
    let state = contact.friction.as_ref()?;
    if state.separation > 0.22_f32 || state.broken {
        return None;
    }
    let (first, second) = if state.body_id() == a.id {
        (a, b)
    } else {
        (b, a)
    };
    let close = |body: &Body, index: usize| {
        if body.fixed {
            return load(0.);
        }
        closing_speed(
            body.velocity,
            body.motion.core_angular(),
            geometry.normal,
            geometry.normal_cross[index],
            index == 1,
        )
    };
    let first_closing = close(first, 0);
    let closing = if second.fixed {
        first_closing
    } else {
        sub(spill_double(first_closing), close(second, 1))
    };
    let addon = super::impact::rescue_addon(a, b, contact, psi);
    // The impact system stores this prediction in a float before comparing
    // contacts. Retaining a double changes which equal-pressure row is chosen.
    let distance = store_single(sub(
        f(state.separation),
        mul(add(closing, mul(f(addon), load(0.5))), load(psi)),
    ));
    Some((distance, addon))
}
fn tangent_impulse_limit(pressure: f32, friction: f32, dt: f64) -> Option<f64> {
    let pf = f64::from(pressure) * f64::from(friction);
    let approx = pf * dt;
    if approx.is_finite() {
        const THRESH: f64 = 1e-6_f32 as f64;
        if approx < THRESH * (1. - 1e-12) {
            return None;
        }
        if approx > THRESH * (1. + 1e-12) {
            return Some(multiply_to_double(pf, dt));
        }
    }
    let maximum = mul(mul_single(pressure, friction), load(dt));
    // FST m64 saves the limit for clipping, but the early check reads
    // the unspilled register (0x1001b09d–0x1001b0ae).
    (maximum >= f(1e-6)).then(|| store_double(maximum))
}

#[derive(Clone, Copy)]
pub(super) struct SpringLimit {
    length: f32,
    squared_cutoff: E,
    cutoff_f64: f64,
}

impl SpringLimit {
    fn new(length: f32, shared: bool) -> Self {
        let l2 = f64::from(length) * f64::from(length);
        let cutoff_raw = l2 + f64::from(1e-6_f32);
        let cutoff = if shared {
            let err = (l2.abs() + f64::from(1e-6_f32)) * (8. * f64::EPSILON) + f64::MIN_POSITIVE;
            if let Some(c32) = certify_single(cutoff_raw, err) {
                f(c32)
            } else {
                spill_single(add(mul_single(length, length), f(1e-6)))
            }
        } else {
            let (s, e) = two_sum(l2, f64::from(1e-6_f32));
            if e == 0. && s.is_finite() {
                load(s)
            } else {
                add(mul_single(length, length), f(1e-6))
            }
        };
        Self {
            length,
            squared_cutoff: cutoff,
            cutoff_f64: if shared {
                f64::from(cutoff_raw as f32)
            } else {
                cutoff_raw
            },
        }
    }
}

#[inline]
fn solve_tangent_2x2_fast(
    matrix: [[f64; 2]; 2],
    matrix_err: [f64; 3],
    speed: [f32; 2],
    spans: [f32; 2],
    old_energy: f32,
    inverse_psi: E,
    maximum: f64,
    dt: f64,
) -> Option<Option<([f32; 2], f32, f32)>> {
    let m00 = matrix[0][0];
    let m01 = matrix[0][1];
    let m11 = matrix[1][1];
    let [e00, e01, e11] = matrix_err;
    let inv_psi = store_double(inverse_psi);
    if !m00.is_finite()
        || !m01.is_finite()
        || !m11.is_finite()
        || !inv_psi.is_finite()
        || !maximum.is_finite()
        || !dt.is_finite()
        || !old_energy.is_finite()
    {
        return None;
    }
    let p_diag = m00 * m11;
    let p_off = m01 * m01;
    let det = p_diag - p_off;
    let det_mag = p_diag.abs() + p_off.abs();
    let det_err = (m00.abs() * e11 + m11.abs() * e00 + 2. * m01.abs() * e01 + e00 * e11 + e01 * e01)
        + det_mag * 2.0_f64.powi(-48);
    if !det.is_finite() || !det_mag.is_finite() || !det_err.is_finite() {
        return None;
    }
    let det_sq = det * det;
    if det_sq < 0.99e-38 && det_err < 1e-21 {
        // Clearly below threshold 1e-38.
        if (det.abs() + det_err).powi(2) < 1e-38 {
            return Some(None);
        }
    }
    if det_sq < 1.01e-38 || det.abs() <= det_mag * 1e-4 || det_err >= det.abs() * 2.0_f64.powi(-35)
    {
        return None;
    }
    // Well-conditioned 2x2: relative error in det is <= 2^-35.
    let inv = 1. / det;
    let i00 = m11 * inv;
    let i01 = -m01 * inv;
    let i11 = inv * m00;
    if !i00.is_finite() || !i01.is_finite() || !i11.is_finite() {
        return None;
    }
    let rel_det = det_err / det.abs() + 2.0_f64.powi(-47);
    let ei00 = e11 * inv.abs() + i00.abs() * rel_det * 2.;
    let ei01 = e01 * inv.abs() + i01.abs() * rel_det * 2.;
    let ei11 = e00 * inv.abs() + i11.abs() * rel_det * 2.;
    let s0 = f64::from(spans[0]);
    let s1 = f64::from(spans[1]);
    let v0 = f64::from(speed[0]);
    let v1 = f64::from(speed[1]);
    let aa = s0 * inv_psi - v0;
    let bb = s1 * inv_psi - v1;
    let aa_err = ((s0 * inv_psi).abs() + v0.abs()) * 2.0_f64.powi(-47) + f64::MIN_POSITIVE;
    let bb_err = ((s1 * inv_psi).abs() + v1.abs()) * 2.0_f64.powi(-47) + f64::MIN_POSITIVE;
    let imp0 = i01 * bb + i00 * aa;
    let imp1 = i11 * bb + i01 * aa;
    let imp0_err = ((i01 * bb).abs() + (i00 * aa).abs()) * 2.0_f64.powi(-46)
        + (i01.abs() * bb_err + i00.abs() * aa_err + ei01 * bb.abs() + ei00 * aa.abs()) * 2.
        + f64::MIN_POSITIVE;
    let imp1_err = ((i11 * bb).abs() + (i01 * aa).abs()) * 2.0_f64.powi(-46)
        + (i11.abs() * bb_err + i01.abs() * aa_err + ei11 * bb.abs() + ei01 * aa.abs()) * 2.
        + f64::MIN_POSITIVE;
    let m01_exact_zero = m01 == 0. && e01 == 0.;
    let m01_sign_known = m01_exact_zero || m01.abs() > e01;
    let aa_exact_zero = s0 == 0. && v0 == 0.;
    let bb_exact_zero = s1 == 0. && v1 == 0.;
    let pos_diag = inv_psi > 0. && i00 > 0. && i11 > 0.;
    let imp0_exact_zero = pos_diag
        && ((aa_exact_zero && bb_exact_zero && m01_sign_known)
            || (m01_exact_zero && aa_exact_zero && (bb_exact_zero || bb.abs() > bb_err)));
    let imp1_exact_zero = pos_diag
        && ((aa_exact_zero && bb_exact_zero && m01_sign_known)
            || (m01_exact_zero && bb_exact_zero && (aa_exact_zero || aa.abs() > aa_err)));
    let impulses = [
        if imp0_exact_zero {
            imp0 as f32
        } else {
            certify_single(imp0, imp0_err)?
        },
        if imp1_exact_zero {
            imp1 as f32
        } else {
            certify_single(imp1, imp1_err)?
        },
    ];
    let square = f64::from(impulses[1]) * f64::from(impulses[1])
        + f64::from(impulses[0]) * f64::from(impulses[0]);
    let max_sq = maximum * maximum;
    if !square.is_finite() || !max_sq.is_finite() {
        return None;
    }
    let sq_margin = (square + max_sq) * 2.0_f64.powi(-45) + f64::MIN_POSITIVE;
    if (square - max_sq).abs() <= sq_margin {
        return None;
    }
    let unclipped_impulses = impulses;
    let impulses = if square > max_sq {
        let sq_f32 = certify_single(square, square * 2.0_f64.powi(-48) + f64::MIN_POSITIVE)?;
        let sq32_f64 = f64::from(sq_f32);
        let factor_f64 = if sq32_f64 > 0. && sq32_f64.is_finite() {
            maximum / sq32_f64.sqrt()
        } else {
            f64::NAN
        };
        let fast_clipped = if factor_f64.is_finite() {
            (|| -> Option<[f32; 2]> {
                let mut clipped = [0.0_f32; 2];
                for k in 0..2 {
                    let v = impulses[k];
                    let p = f64::from(v) * factor_f64;
                    clipped[k] = if v == 0. || factor_f64 == 0. {
                        p as f32
                    } else {
                        certify_single(p, p.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE)?
                    };
                }
                Some(clipped)
            })()
        } else {
            None
        };
        fast_clipped.unwrap_or_else(|| clip_impulses_slow(impulses, maximum, sq_f32))
    } else {
        impulses
    };
    let spring_sq = s0 * s0 + s1 * s1;
    let radicand = spring_sq * ((dt * dt) * square);
    let (energy_change, new_old_energy) = if radicand >= 0. && radicand.is_finite() {
        let energy = 0.5 * radicand.sqrt();
        let e_err = energy * 2.0_f64.powi(-49) + f64::MIN_POSITIVE;
        let fast_e = (|| -> Option<(f32, f32)> {
            let new_old = if radicand == 0. {
                0.0_f32
            } else {
                certify_single(energy, e_err)?
            };
            let diff = energy - f64::from(old_energy);
            let diff_err =
                (energy + f64::from(old_energy).abs()) * 2.0_f64.powi(-49) + f64::MIN_POSITIVE;
            let change = if radicand == 0. && old_energy == 0. {
                0.0_f32
            } else {
                certify_single(diff, diff_err)?
            };
            Some((change, new_old))
        })();
        fast_e.unwrap_or_else(|| tangent_energy_slow(spans, unclipped_impulses, dt, old_energy))
    } else {
        tangent_energy_slow(spans, unclipped_impulses, dt, old_energy)
    };
    Some(Some((impulses, energy_change, new_old_energy)))
}

#[cold]
#[inline(never)]
fn tangent_energy_slow(spans: [f32; 2], impulses: [f32; 2], dt: f64, old_energy: f32) -> (f32, f32) {
    let square = add(
        mul_single(impulses[1], impulses[1]),
        mul_single(impulses[0], impulses[0]),
    );
    let spring_square = add(
        mul(f(spans[0]), f(spans[0])),
        mul(f(spans[1]), f(spans[1])),
    );
    let energy = mul(
        load(0.5),
        square_root(mul(
            spring_square,
            mul(mul(load(dt), load(dt)), spill_double(square)),
        )),
    );
    (
        store_single(sub(energy, f(old_energy))),
        store_single(energy),
    )
}

#[cold]
#[inline(never)]
fn tangent_speed_slow(ang: F, cross_k: F, vel: F, axis: F) -> f32 {
    store_single(add(dot(ang, cross_k), dot(vel, axis)))
}

#[cold]
#[inline(never)]
fn clip_impulses_slow(impulses: [f32; 2], maximum: f64, sq_f32: f32) -> [f32; 2] {
    let factor = mul(load(maximum), inverse_sqrt(sq_f32));
    impulses.map(|v| store_single(mul(f(v), factor)))
}

#[cold]
#[inline(never)]
fn clip_spans_slow(spans: [f32; 2], spring_length: f32) -> [f32; 2] {
    let sq_f32 = store_single(add(
        mul_single(spans[0], spans[0]),
        mul_single(spans[1], spans[1]),
    ));
    let factor = mul(f(spring_length), inverse_sqrt(sq_f32));
    spans.map(|v| store_single(mul(f(v), factor)))
}

#[inline]
fn solve_tangent_single_core_fast(
    sphere: &mut Body,
    point: V,
    axes: [F; 2],
    state: &mut Friction,
    inverse_psi: E,
    maximum: f64,
    dt: f64,
) -> bool {
    let pos = sphere.motion.core_position;
    let mut offset = [0.0_f32; 3];
    for i in 0..3 {
        let Some(v) = sub_exact_to_single(point[i], pos[i]) else {
            return false;
        };
        offset[i] = v;
    }
    let m = sphere.motion.core_matrix();
    let inv_m = 1.0_f32 / sphere.mass;
    let inv_i = sphere.inverse_inertia.map(|v| v as f32);
    let mut vel = sphere.velocity;
    let mut ang = sphere.motion.core_angular();
    let o = offset.map(f64::from);
    let mut crosses = [[0.0_f32; 3]; 2];
    let mut ang_resp = [[0.0_f32; 3]; 2];
    let mut matrix = [[0.0_f64; 2]; 2];
    let mut errs = [0.0_f64; 3];
    let mut speed = [0.0_f32; 2];
    let mut proj2_k0 = 0.0_f64;
    let mut proj2_k0_err = 0.0_f64;
    let mut proj2_k0_exact_zero = false;
    for k in 0..2 {
        let ax = axes[k].map(f64::from);
        let p0a = o[1] * ax[2];
        let p0b = o[2] * ax[1];
        let r0 = p0a - p0b;
        if !r0.is_finite() {
            return false;
        }
        let r0_exact = r0 == 0.;
        let r0_err = r0.abs() * f64::EPSILON;

        let p1a = o[2] * ax[0];
        let p1b = o[0] * ax[2];
        let r1 = p1a - p1b;
        if !r1.is_finite() {
            return false;
        }
        let r1_exact = r1 == 0.;
        let r1_err = r1.abs() * f64::EPSILON;

        let p2a = o[0] * ax[1];
        let p2b = o[1] * ax[0];
        let Some(r2_f32) = sub_exact_to_single(p2a, p2b) else {
            return false;
        };
        let r2 = f64::from(r2_f32);

        for i in 0..3 {
            let m2 = m[2][i];
            let m1 = m[1][i];
            let m0 = m[0][i];
            let t2 = r2 * m2;
            let t1 = r1 * m1;
            let t0 = r0 * m0;
            let val = (t2 + t1) + t0;
            let exact_zero = t2 == 0.
                && t1 == 0.
                && t0 == 0.
                && m2.is_finite()
                && m1.is_finite()
                && m0.is_finite()
                && (r1_exact || m1 == 0.)
                && (r0_exact || m0 == 0.);
            let err = if exact_zero {
                0.0
            } else {
                (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                    + r1_err * m1.abs()
                    + r0_err * m0.abs()
                    + f64::MIN_POSITIVE
            };
            crosses[k][i] = if exact_zero {
                val as f32
            } else {
                let Some(v) = certify_single(val, err) else {
                    return false;
                };
                v
            };
            if k == 0 && i == 2 {
                proj2_k0 = val;
                proj2_k0_err = err;
                proj2_k0_exact_zero = exact_zero;
            }
        }
        ang_resp[k] = [
            crosses[k][0] * inv_i[0],
            crosses[k][1] * inv_i[1],
            crosses[k][2] * inv_i[2],
        ];
        if k == 0 {
            let inv_iz = f64::from(inv_i[2]);
            if !inv_iz.is_finite() {
                return false;
            }
            let iz_raw = proj2_k0 * inv_iz;
            let iz_err = if proj2_k0_exact_zero || inv_iz == 0. {
                0.0
            } else {
                proj2_k0_err * inv_iz.abs()
                    + iz_raw.abs() * (16. * f64::EPSILON)
                    + f64::MIN_POSITIVE
            };
            ang_resp[0][2] = if proj2_k0_exact_zero || inv_iz == 0. {
                iz_raw as f32
            } else {
                let Some(v) = certify_single(iz_raw, iz_err) else {
                    return false;
                };
                v
            };
            let c00 = f64::from(crosses[0][0]);
            let c01 = f64::from(crosses[0][1]);
            let c02 = f64::from(crosses[0][2]);
            let t1 = (c01 * f64::from(inv_i[1])) * c01;
            let im = f64::from(inv_m);
            let t2 = iz_raw * c02;
            let t0 = c00 * f64::from(ang_resp[0][0]);
            let diag = ((t1 + im) + t2) + t0;
            matrix[0][0] = diag;
            errs[0] = (t1.abs() + im.abs() + t2.abs() + t0.abs() + diag.abs())
                * (32. * f64::EPSILON)
                + iz_err * c02.abs();
        } else {
            let im = f64::from(inv_m);
            let p2 = f64::from(ang_resp[1][2]) * f64::from(crosses[1][2]);
            let p1 = f64::from(ang_resp[1][1]) * f64::from(crosses[1][1]);
            let p0 = f64::from(ang_resp[1][0]) * f64::from(crosses[1][0]);
            let diag = ((im + p2) + p1) + p0;
            matrix[1][1] = diag;
            errs[2] =
                (im.abs() + p2.abs() + p1.abs() + p0.abs() + diag.abs()) * (32. * f64::EPSILON);

            let q2 = f64::from(ang_resp[1][2]) * f64::from(crosses[0][2]);
            let q1 = f64::from(ang_resp[1][1]) * f64::from(crosses[0][1]);
            let q0 = f64::from(ang_resp[1][0]) * f64::from(crosses[0][0]);
            let off = (q2 + q1) + q0;
            matrix[0][1] = off;
            errs[1] = (q2.abs() + q1.abs() + q0.abs() + off.abs()) * (32. * f64::EPSILON);
        }

        let a0 = f64::from(ang[0]) * f64::from(crosses[k][0]);
        let a1 = f64::from(ang[1]) * f64::from(crosses[k][1]);
        let a2 = f64::from(ang[2]) * f64::from(crosses[k][2]);
        let v0 = f64::from(vel[0]) * ax[0];
        let v1 = f64::from(vel[1]) * ax[1];
        let v2 = f64::from(vel[2]) * ax[2];
        let total = ((a2 + a1) + a0) + ((v2 + v1) + v0);
        let mag = a0.abs()
            + a1.abs()
            + a2.abs()
            + v0.abs()
            + v1.abs()
            + v2.abs()
            + total.abs();
        speed[k] = if mag == 0. && total.is_finite() {
            total as f32
        } else {
            certify_single(total, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
                .unwrap_or_else(|| tangent_speed_slow(ang, crosses[k], vel, axes[k]))
        };
    }

    let Some(outcome) = solve_tangent_2x2_fast(
        matrix,
        errs,
        speed,
        state.spans,
        state.old_energy,
        inverse_psi,
        maximum,
        dt,
    ) else {
        return false;
    };
    if let Some((impulses, energy_change, old_energy)) = outcome {
        for k in 0..2 {
            let impulse = impulses[k];
            let scale = f64::from(impulse) * f64::from(inv_m);
            let scale = if scale.is_finite() {
                scale
            } else {
                store_double(mul_single(impulse, inv_m))
            };
            for i in 0..3 {
                vel[i] = certified_add_scaled_single(vel[i], axes[k][i], scale)
                    .unwrap_or_else(|| add_scaled_vel_slow(vel[i], axes[k][i], scale, i == 2));
            }
        }
        for k in 0..2 {
            let impulse = impulses[k];
            let impulse_f64 = f64::from(impulse);
            for i in 0..3 {
                ang[i] = certified_add_scaled_single(ang[i], ang_resp[k][i], impulse_f64)
                    .unwrap_or_else(|| {
                        add_scaled_ang_slow(ang[i], ang_resp[k][i], impulse, i != 0)
                    });
            }
        }
        state.energy_change = energy_change;
        state.old_energy = old_energy;
    }
    sphere.velocity = vel;
    sphere.set_core_angular(ang);
    sphere.sleeping = false;
    true
}

#[derive(Clone, Copy)]
struct TangentStep {
    contact_feature: u64,
    point: V,
    positions: [V; 2],
    axes: [F; 2],
    inverse_psi: E,
    maximum: f64,
    dt: f64,
    trace: bool,
}

#[derive(Clone, Copy)]
struct TwoBodyTangentInput {
    contact_feature: u64,
    point: V,
    axes: [F; 2],
    inverse_psi: E,
    limit: Option<f64>,
    dt: f64,
}

#[cold]
#[inline(never)]
fn solve_tangent_slow(
    [sphere, mesh]: [&Body; 2],
    cores: &mut [Core; 2],
    state: &mut Friction,
    step: TangentStep,
) {
    let TangentStep {
        contact_feature,
        point,
        positions,
        axes,
        inverse_psi,
        maximum,
        dt,
        trace,
    } = step;
    let reaction = Reaction::new(cores, point, positions, axes);
    let m00 = load(reaction.matrix[0][0]);
    let m01 = load(reaction.matrix[0][1]);
    let m11 = load(reaction.matrix[1][1]);
    let det = sub(mul(m00, m11), mul(m01, m01));
    if mul(det, det) >= load(1e-38) {
        let inv = div(load(1.), det);
        // The tangential controller reads the event's f64 inverse
        // duration directly (0x1001b73b, 0x1001b748).
        let aa = sub(mul(f(state.spans[0]), inverse_psi), f(reaction.speed[0]));
        let bb = sub(mul(f(state.spans[1]), inverse_psi), f(reaction.speed[1]));
        let i00 = spill_double(mul(m11, inv));
        let i01 = spill_double(-mul(m01, inv));
        let mut impulses = [
            store_single(add(mul(i01, bb), mul(i00, aa))),
            store_single(add(mul(mul(inv, m00), bb), mul(i01, aa))),
        ];
        let square = add(
            mul_single(impulses[1], impulses[1]),
            mul_single(impulses[0], impulses[0]),
        );
        if square > mul(load(maximum), load(maximum)) {
            let factor = mul(load(maximum), inverse_sqrt(store_single(square)));
            impulses = impulses.map(|v| store_single(mul(f(v), factor)));
        }
        if trace {
            eprintln!(
                "TANGENT_INPUT primary={} feature={} point={point:?} positions={:?} axes={axes:?} spans={:?} pressure={} cores={cores:?} impulses={impulses:?}",
                sphere.id,
                contact_feature,
                [sphere.position, mesh.position],
                state.spans,
                state.pressure
            );
        }
        reaction.apply(cores, impulses);
        if trace {
            eprintln!("TANGENT_RESULT cores={cores:?}");
        }
        let spring_square = add(
            mul(f(state.spans[0]), f(state.spans[0])),
            mul(f(state.spans[1]), f(state.spans[1])),
        );
        let energy = mul(
            load(0.5),
            square_root(mul(
                spring_square,
                mul(mul(load(dt), load(dt)), spill_double(square)),
            )),
        );
        state.energy_change = store_single(sub(energy, f(state.old_energy)));
        state.old_energy = store_single(energy);
    }
}

pub(super) fn solve_tangent(
    a: &mut Body,
    b: &mut Body,
    contact: &mut Contact,
    dt: f64,
    inverse_psi: E,
    pair_spring: Option<SpringLimit>,
    geometry: Option<ContactGeometry>,
) {
    let state = contact.friction.as_mut().unwrap();
    state.energy_change = 0.;
    let (sphere, mesh) = if state.sphere == a.id {
        (&mut *a, &mut *b)
    } else {
        (&mut *b, &mut *a)
    };
    let (normal, point) =
        geometry.map_or_else(|| state.surface_contact(sphere), |g| (g.normal, g.point));
    let axes = state.tangent.axes(normal);
    let friction = sphere.material.friction * mesh.material.friction;
    let spring = pair_spring.unwrap_or_else(|| {
        let fast_len = {
            let v = (((f64::from(state.inverse_worst_mass) * f64::from(state.pressure))
                * f64::from(friction))
                * dt)
                * dt;
            if v == 0.
                && (state.inverse_worst_mass == 0.
                    || state.pressure == 0.
                    || friction == 0.
                    || dt == 0.)
                && v.is_finite()
            {
                Some(v as f32)
            } else {
                certify_single(v, v.abs() * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
            }
        };
        let length = fast_len.unwrap_or_else(|| {
            store_single(mul(
                mul(
                    mul(
                        mul_single(state.inverse_worst_mass, state.pressure),
                        f(friction),
                    ),
                    load(dt),
                ),
                load(dt),
            ))
        });
        SpringLimit::new(length, false)
    });
    let sq_f64 = f64::from(state.spans[0]) * f64::from(state.spans[0])
        + f64::from(state.spans[1]) * f64::from(state.spans[1]);
    let sq_margin = (sq_f64 + spring.cutoff_f64.abs()) * (16. * f64::EPSILON) + 1e-30;
    let exceeds_cutoff = if sq_f64.is_finite()
        && spring.cutoff_f64.is_finite()
        && (sq_f64 - spring.cutoff_f64).abs() > sq_margin
    {
        sq_f64 > spring.cutoff_f64
    } else {
        let square = add(
            mul_single(state.spans[0], state.spans[0]),
            mul_single(state.spans[1], state.spans[1]),
        );
        square > spring.squared_cutoff
    };
    if exceeds_cutoff {
        state.check_geometry = true;
        let fast_spans = if sq_f64.is_finite() && sq_f64 > 1e-35 && spring.length.is_finite() {
            certify_single(sq_f64, sq_f64 * (8. * f64::EPSILON) + f64::MIN_POSITIVE).and_then(
                |sq32| {
                    let sq32_f64 = f64::from(sq32);
                    if !(sq32_f64 > 0.) || !sq32_f64.is_finite() {
                        return None;
                    }
                    let factor = f64::from(spring.length) / sq32_f64.sqrt();
                    if !factor.is_finite() {
                        return None;
                    }
                    let mut out = [0.0_f32; 2];
                    for k in 0..2 {
                        let v = state.spans[k];
                        let p = f64::from(v) * factor;
                        out[k] = if v == 0. || factor == 0. {
                            p as f32
                        } else {
                            certify_single(p, p.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE)?
                        };
                    }
                    Some(out)
                },
            )
        } else {
            None
        };
        state.spans = fast_spans.unwrap_or_else(|| clip_spans_slow(state.spans, spring.length));
    }
    let limit = tangent_impulse_limit(state.pressure, friction, dt);
    if mesh.fixed && !sphere.fixed {
        if let Some(maximum) = limit {
            let trace = super::trace::settings()
                .normal
                .is_some_and(|time| state.last_time >= time && state.last_time < time + 0.001);
            if !trace
                && solve_tangent_single_core_fast(
                    sphere,
                    point,
                    axes,
                    state,
                    inverse_psi,
                    maximum,
                    dt,
                )
            {
                return;
            }
            let mut cores = [Core::controller(sphere, false), Core::controller(mesh, true)];
            let positions = [sphere.motion.core_position, mesh.motion.core_position];
            solve_tangent_slow(
                [sphere, mesh],
                &mut cores,
                state,
                TangentStep {
                    contact_feature: contact.key.feature,
                    point,
                    positions,
                    axes,
                    inverse_psi,
                    maximum,
                    dt,
                    trace,
                },
            );
            sphere.velocity = cores[0].velocity;
            sphere.set_core_angular(cores[0].angular);
            sphere.sleeping = false;
            return;
        }
        let ang = sphere.motion.core_angular();
        sphere.set_core_angular(ang);
        sphere.sleeping = false;
        return;
    }
    solve_tangent_two_body(
        [sphere, mesh],
        state,
        TwoBodyTangentInput {
            contact_feature: contact.key.feature,
            point,
            axes,
            inverse_psi,
            limit,
            dt,
        },
    );
}

#[inline(never)]
fn solve_tangent_two_body(
    [sphere, mesh]: [&mut Body; 2],
    state: &mut Friction,
    input: TwoBodyTangentInput,
) {
    let TwoBodyTangentInput {
        contact_feature,
        point,
        axes,
        inverse_psi,
        limit,
        dt,
    } = input;
    let mut cores = [
        Core::controller(sphere, false),
        Core::controller(mesh, true),
    ];
    if let Some(maximum) = limit {
        let positions = [sphere.motion.core_position, mesh.motion.core_position];
        let trace = super::trace::settings()
            .normal
            .is_some_and(|time| state.last_time >= time && state.last_time < time + 0.001);
        let fast_done = if !trace {
            if let Some((reaction, matrix_err)) = Reaction::new_fast(&cores, point, positions, axes)
            {
                if let Some(outcome) = solve_tangent_2x2_fast(
                    reaction.matrix,
                    matrix_err,
                    reaction.speed,
                    state.spans,
                    state.old_energy,
                    inverse_psi,
                    maximum,
                    dt,
                ) {
                    if let Some((impulses, energy_change, old_energy)) = outcome {
                        reaction.apply(&mut cores, impulses);
                        state.energy_change = energy_change;
                        state.old_energy = old_energy;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if !fast_done {
            solve_tangent_slow(
                [sphere, mesh],
                &mut cores,
                state,
                TangentStep {
                    contact_feature,
                    point,
                    positions,
                    axes,
                    inverse_psi,
                    maximum,
                    dt,
                    trace,
                },
            );
        }
    }
    for (body, core) in [(sphere, &cores[0]), (mesh, &cores[1])] {
        if core.fixed {
            continue;
        }
        body.velocity = core.velocity;
        body.set_core_angular(core.angular);
        body.sleeping = false;
    }
}
#[derive(Debug, Clone, Copy)]
struct NormalCore {
    normal_cross: F,
    inverse_mass: f32,
    inverse_inertia: F,
    velocity: F,
    angular: F,
    fixed: bool,
    second: bool,
}

fn pressure_geometry_normal(
    state: &Friction,
    first: &Body,
    second: &Body,
    cached: Option<ContactGeometry>,
) -> (F, [NormalCore; 2]) {
    let (normal, point) =
        cached.map_or_else(|| state.surface_contact(first), |g| (g.normal, g.point));
    let bodies = [first, second];
    let cores = std::array::from_fn(|side| {
        let body = bodies[side];
        let is_second = side == 1;
        if body.fixed {
            return NormalCore {
                normal_cross: [0.; 3],
                inverse_mass: 0.,
                inverse_inertia: [0.; 3],
                velocity: [0.; 3],
                angular: [0.; 3],
                fixed: true,
                second: is_second,
            };
        }
        let matrix = body.motion.core_matrix();
        let anchor = cached.map_or_else(
            || Core::local_point(body, matrix, point, is_second),
            |g| g.anchors[side],
        );
        NormalCore {
            normal_cross: Core::normal_lever(matrix, anchor, normal, is_second),
            inverse_mass: 1.0_f32 / body.mass,
            inverse_inertia: body.inverse_inertia.map(|v| v as f32),
            velocity: body.velocity,
            angular: body.motion.core_angular(),
            fixed: false,
            second: is_second,
        }
    });
    (normal, cores)
}

#[cold]
#[inline(never)]
fn normal_push_ang_slow(angular: f32, hp: f32, impulse: f64, spill: bool) -> f32 {
    let val = add(f(angular), mul(f(hp), load(impulse)));
    store_single(if spill { spill_double(val) } else { val })
}

#[cold]
#[inline(never)]
fn normal_push_vel_slow(
    velocity: f32,
    normal: f32,
    inverse_mass: f32,
    impulse: f64,
    second: bool,
    spill: bool,
) -> f32 {
    let t = mul(load(impulse), f(inverse_mass));
    let translation = if second { t } else { spill_double(t) };
    let val = add(f(velocity), mul(f(normal), translation));
    store_single(if spill { spill_double(val) } else { val })
}

#[inline]
fn normal_push_fields(
    second: bool,
    inverse_mass: f32,
    normal_cross: F,
    inverse_inertia: F,
    velocity: &mut F,
    angular: &mut F,
    normal: F,
    impulse: f64,
) {
    let hp = [
        normal_cross[0] * inverse_inertia[0],
        normal_cross[1] * inverse_inertia[1],
        normal_cross[2] * inverse_inertia[2],
    ];
    let trans_f64 = impulse * f64::from(inverse_mass);
    let trans_ok = exact_mul_ok(impulse, f64::from(inverse_mass), trans_f64);
    for i in 0..3 {
        angular[i] = certified_add_scaled_single(angular[i], hp[i], impulse)
            .unwrap_or_else(|| normal_push_ang_slow(angular[i], hp[i], impulse, i == 2));
        velocity[i] = if trans_ok {
            certified_add_scaled_single(velocity[i], normal[i], trans_f64)
        } else {
            None
        }
        .unwrap_or_else(|| {
            normal_push_vel_slow(
                velocity[i],
                normal[i],
                inverse_mass,
                impulse,
                second,
                i == 2 || (second && i == 1),
            )
        });
    }
}

#[cold]
#[inline(never)]
fn solve_normal_impulse_slow(cores: &[NormalCore; 2], normal: F, gap: f32, mass: f32) -> f64 {
    let closing_core = |core: &NormalCore| -> E {
        if core.fixed {
            load(0.)
        } else {
            add(dot(core.angular, core.normal_cross), dot(core.velocity, normal))
        }
    };
    let closing = if cores[1].fixed {
        closing_core(&cores[0])
    } else {
        sub(spill_double(closing_core(&cores[0])), closing_core(&cores[1]))
    };
    let desired = sub(f(0.02), f(gap));
    let desired = if desired < load(0.) {
        mul(desired, f(20.))
    } else {
        desired
    };
    let speed = add(desired, closing);
    store_double(mul(speed, f(mass)))
}

pub(super) fn solve_normal(
    a: &mut Body,
    b: &mut Body,
    contact: &mut Contact,
    inverse_psi: E,
    geometry: Option<ContactGeometry>,
) {
    let state = contact.friction.as_mut().unwrap();
    let (sphere, mesh) = if state.sphere == a.id {
        (&mut *a, &mut *b)
    } else {
        (&mut *b, &mut *a)
    };
    let (normal, mut cores) = pressure_geometry_normal(state, sphere, mesh, geometry);
    let gap = state.gap(sphere);
    let inverse = inverse_virtual_mass_normal(&cores);
    let mass = if inverse > 1e-12 {
        1.0_f32 / inverse
    } else {
        0.
    };
    // Retail static_friction_single stores core 0's closing speed without
    // popping x87 ST(0). A fixed second side keeps that extended value alive;
    // a dynamic second side reloads the double before subtracting its speed.
    let impulse = (|| -> Option<f64> {
        let dot_core = |core: &NormalCore| -> Option<(f64, f64, f64)> {
            if core.fixed {
                return Some((0., 0., 0.));
            }
            let a0 = f64::from(core.angular[0]) * f64::from(core.normal_cross[0]);
            let a1 = f64::from(core.angular[1]) * f64::from(core.normal_cross[1]);
            let a2 = f64::from(core.angular[2]) * f64::from(core.normal_cross[2]);
            let v0 = f64::from(core.velocity[0]) * f64::from(normal[0]);
            let v1 = f64::from(core.velocity[1]) * f64::from(normal[1]);
            let v2 = f64::from(core.velocity[2]) * f64::from(normal[2]);
            let (a21, ea1) = two_sum(a2, a1);
            let (asum, ea2) = two_sum(a21, a0);
            let (v21, ev1) = two_sum(v2, v1);
            let (vsum, ev2) = two_sum(v21, v0);
            let (s, es) = two_sum(asum, vsum);
            let e = es + ((ea1 + ea2) + (ev1 + ev2));
            let mag = a0.abs() + a1.abs() + a2.abs() + v0.abs() + v1.abs() + v2.abs() + s.abs();
            if !s.is_finite() || !e.is_finite() || !mag.is_finite() {
                return None;
            }
            Some((s, e, mag))
        };
        let (c0_s, c0_e, c0_m) = dot_core(&cores[0])?;
        let (cl_s, cl_e, cl_m) = if cores[1].fixed {
            (c0_s, c0_e, c0_m)
        } else {
            let c0_spilled = if c0_s == 0. && c0_e == 0. && c0_m == 0. {
                0.0
            } else {
                certify_double_sum_allow_zero(c0_s, c0_e, c0_m * 2.0_f64.powi(-60))?
            };
            let (c1_s, c1_e, c1_m) = dot_core(&cores[1])?;
            let (s, es) = two_sum(c0_spilled, -c1_s);
            (s, es - c1_e, c0_spilled.abs() + c1_m + s.abs())
        };
        let off_val = f64::from(0.02_f32) - f64::from(gap);
        if !off_val.is_finite() {
            return None;
        }
        let (des_s, des_e, des_m) = if off_val == 0. {
            (0.0, 0.0, 0.0)
        } else if off_val < -1e-12 {
            let (os, oe) = two_sum(f64::from(0.02_f32), -f64::from(gap));
            let p = os * f64::from(20.0_f32);
            if !exact_mul_ok(os, f64::from(20.0_f32), p) {
                return None;
            }
            let ep = crate::numerics::two_prod_err(os, f64::from(20.0_f32), p)
                + oe * f64::from(20.0_f32);
            (p, ep, p.abs())
        } else if off_val > 1e-12 {
            let (os, oe) = two_sum(f64::from(0.02_f32), -f64::from(gap));
            (os, oe, os.abs())
        } else {
            return None;
        };
        let (spd_s, e_sd) = two_sum(des_s, cl_s);
        let spd_e = e_sd + (des_e + cl_e);
        let spd_m = des_m + cl_m + spd_s.abs();
        let m64 = f64::from(mass);
        let imp_s = spd_s * m64;
        if !exact_mul_ok(spd_s, m64, imp_s) {
            return None;
        }
        if imp_s == 0. && spd_e == 0. && spd_m == 0. {
            return (imp_s.to_bits() == 0).then_some(0.0);
        }
        let imp_e = crate::numerics::two_prod_err(spd_s, m64, imp_s) + spd_e * m64;
        let imp_unc = (spd_m * m64.abs() + imp_s.abs()) * 2.0_f64.powi(-59);
        certify_double_sum_allow_zero(imp_s, imp_e, imp_unc)
    })()
    .unwrap_or_else(|| solve_normal_impulse_slow(&cores, normal, gap, mass));
    // 0x1001af28 skips both pushes for nonpositive and unordered impulses.
    if !matches!(impulse.partial_cmp(&0.), Some(std::cmp::Ordering::Greater)) {
        state.pressure = 0.;
        contact.normal_impulse = 0.;
        return;
    }
    let inv_psi_f64 = store_double(inverse_psi);
    state.pressure = if inv_psi_f64.is_finite() {
        let p = impulse * inv_psi_f64;
        certify_single(p, p.abs() * (8. * f64::EPSILON) + f64::MIN_POSITIVE)
            .unwrap_or_else(|| store_single(mul(load(impulse), inverse_psi)))
    } else {
        store_single(mul(load(impulse), inverse_psi))
    };
    if !cores[0].fixed {
        normal_push_fields(
            false,
            cores[0].inverse_mass,
            cores[0].normal_cross,
            cores[0].inverse_inertia,
            &mut cores[0].velocity,
            &mut cores[0].angular,
            normal,
            -impulse,
        );
        sphere.velocity = cores[0].velocity;
        sphere.set_core_angular(cores[0].angular);
        sphere.sleeping = false;
    }
    if !cores[1].fixed {
        normal_push_fields(
            true,
            cores[1].inverse_mass,
            cores[1].normal_cross,
            cores[1].inverse_inertia,
            &mut cores[1].velocity,
            &mut cores[1].angular,
            normal,
            impulse,
        );
        mesh.velocity = cores[1].velocity;
        mesh.set_core_angular(cores[1].angular);
        mesh.sleeping = false;
    }
    contact.normal_impulse = impulse;
}
pub(super) fn persistent(contact: &Contact) -> bool {
    contact
        .friction
        .as_ref()
        .is_some_and(|s| !s.broken && s.separation < 0.045_f32)
}
pub(super) fn broken(contact: &Contact) -> bool {
    contact.friction.as_ref().is_some_and(|s| s.broken)
}
pub(super) fn importance(contact: &Contact) -> i32 {
    contact
        .friction
        .as_ref()
        .map_or(0, |state| state.pull_since)
}
pub(super) fn energy_change(contact: &Contact) -> f32 {
    contact
        .friction
        .as_ref()
        .map_or(0., |state| state.energy_change)
}

#[derive(Clone, Debug)]
pub(super) struct PairEnergy {
    pub first: u32,
    pub integrated: f32,
}
impl PairEnergy {
    pub fn new(first: u32) -> Self {
        Self {
            first,
            integrated: 0.,
        }
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct EnergyPush {
    pub linear: F,
    pub angular: F,
}
pub(super) fn reduce_energy(
    a: &Body,
    b: &Body,
    state: &mut PairEnergy,
    damping: f32,
    fast: bool,
    pending: &mut super::FastMap<u32, EnergyPush>,
) {
    if fast {
        return;
    }
    // Retail reads env+0x148, stores the damped f32 accumulator and passes
    // the positive ordered amount as f64 (0x1001ccd9–0x1001ccfa). The
    // environment widens its f32 coefficient, so the product is exact in f64.
    let amount_f64 = f64::from(state.integrated) * f64::from(damping);
    state.integrated = amount_f64 as f32;
    if !(amount_f64 > 0.) {
        return;
    }
    let amount = load(amount_f64);
    let bodies = if b.fixed { [b, a] } else { [a, b] };
    let normalize_len = |mut v: F| {
        let square = add(
            add(mul(f(v[0]), f(v[0])), mul(f(v[1]), f(v[1]))),
            mul(f(v[2]), f(v[2])),
        );
        if square < load(1e-19) {
            return (v, 0.);
        }
        let inverse = inverse_sqrt_wide(square, 4);
        v = v.map(|x| store_single(mul(f(x), inverse)));
        (v, store_double(mul(inverse, square)))
    };
    let (linear_axis, linear_speed) = normalize_len(std::array::from_fn(|i| {
        store_single(sub(f(bodies[1].velocity[i]), f(bodies[0].velocity[i])))
    }));
    let matrices = bodies.map(|body| body.motion.core_matrix());
    let rotation_world = std::array::from_fn::<_, 2, _>(|i| {
        super::impact::project(matrices[i], bodies[i].motion.core_angular(), false)
    });
    let (rotation_axis, rotation_speed) = normalize_len(std::array::from_fn(|i| {
        store_single(sub(f(rotation_world[1][i]), f(rotation_world[0][i])))
    }));
    let rotation_local = [
        super::impact::project(matrices[0], rotation_axis, true),
        super::impact::project(matrices[1], rotation_axis.map(|v| -v), true),
    ];
    let mut mass = bodies.map(|body| f64::from(body.mass));
    let mut inv_mass = bodies.map(|body| {
        if body.fixed {
            0.
        } else {
            f64::from(1.0_f32 / body.mass)
        }
    });
    let lengths = std::array::from_fn::<_, 2, _>(|i| {
        if bodies[i].fixed {
            return load(1.);
        }
        let moments = bodies[i].motion.inertia();
        let scaled = std::array::from_fn::<_, 3, _>(|j| {
            store_single(mul(f(rotation_local[i][j]), f(moments[j])))
        });
        let square = add(
            add(
                mul(f(scaled[0]), f(scaled[0])),
                mul(f(scaled[1]), f(scaled[1])),
            ),
            mul(f(scaled[2]), f(scaled[2])),
        );
        let length = square_root(square);
        if length < load(1e-19) {
            load(1.)
        } else {
            length
        }
    });
    let mut inertia = lengths.map(store_double);
    let mut inv_inertia = lengths.map(|v| store_double(div(load(1.), v)));
    if bodies[0].fixed {
        mass[0] = 10000. * mass[1];
        inv_mass[0] = inv_mass[1] * 0.0001;
        inertia[0] = 10000. * inertia[1];
        inv_inertia[0] = inv_inertia[1] * 0.0001;
    }
    let potential = |speed: f64, mass: [f64; 2], inverse: [f64; 2]| {
        let speed = load(speed);
        let impulse = div(speed, add(load(inverse[0]), load(inverse[1])));
        let s1 = sub(speed, mul(impulse, load(inverse[1])));
        let e1 = spill_double(mul(mul(s1, s1), load(mass[1])));
        let s0 = mul(impulse, load(inverse[0]));
        let e0 = mul(mul(s0, s0), load(mass[0]));
        mul(
            sub(sub(mul(mul(speed, speed), load(mass[1])), e0), e1),
            load(0.5),
        )
    };
    let linear_energy = potential(linear_speed, mass, inv_mass);
    let rotation_energy = spill_double(potential(rotation_speed, inertia, inv_inertia));
    let total = spill_double(add(linear_energy, rotation_energy));
    if total < load(1e-19) {
        return;
    }
    let maximum = mul(f(0.1), total);
    let amount = spill_double(if amount > maximum { maximum } else { amount });
    let fraction = spill_double(div(amount, total));
    let impulse = |speed: f64, inverse: [f64; 2], energy: E| {
        let sum = add(load(inverse[0]), load(inverse[1]));
        let speed = load(speed);
        let de = spill_double(mul(fraction, energy));
        let raw = sub(mul(speed, speed), mul(add(de, de), sum));
        let root = square_root(if raw < load(0.) { -raw } else { raw });
        mul(sub(speed, root), div(load(1.), sum))
    };
    let linear_impulse = impulse(linear_speed, inv_mass, spill_double(linear_energy));
    let angular_impulse = spill_double(impulse(rotation_speed, inv_inertia, rotation_energy));
    for i in 0..2 {
        if !bodies[i].fixed {
            let sign = if i == 0 { 1. } else { -1. };
            let trans_factor = mul(load(inv_mass[i]), linear_impulse);
            let rot_factor = mul(load(inv_inertia[i]), angular_impulse);
            let push = pending.entry(bodies[i].id).or_default();
            let accumulate = |axis, previous, delta| {
                let sum = add(f(previous), delta);
                store_single(if axis == 0 { sum } else { spill_double(sum) })
            };
            for axis in 0..3 {
                push.linear[axis] = accumulate(
                    axis,
                    push.linear[axis],
                    mul(load(sign * f64::from(linear_axis[axis])), trans_factor),
                );
                push.angular[axis] = accumulate(
                    axis,
                    push.angular[axis],
                    mul(f(rotation_local[i][axis]), rot_factor),
                );
            }
        }
    }
    state.integrated = store_single(sub(f(state.integrated), amount));
}
pub(super) fn shared_spring<'a>(
    contacts: impl Iterator<Item = &'a Contact>,
    a: &Body,
    b: &Body,
    dt: f64,
) -> SpringLimit {
    let friction = a.material.friction * b.material.friction;
    let mut sum = load(0.);
    for c in contacts {
        if let Some(s) = &c.friction {
            sum = add(
                sum,
                mul(mul_single(s.pressure, friction), f(s.inverse_worst_mass)),
            );
        }
    }
    SpringLimit::new(store_single(mul(mul(sum, load(dt)), load(dt))), true)
}
const SMALL_UF_CAP: usize = 64;
const SMALL_OWNER_CAP: usize = 32;

struct SmallUnionFind {
    ids: [u32; SMALL_UF_CAP],
    parent: [u8; SMALL_UF_CAP],
    len: usize,
    any_union: bool,
}

impl SmallUnionFind {
    #[inline]
    fn new() -> Self {
        Self {
            ids: [0; SMALL_UF_CAP],
            parent: [0; SMALL_UF_CAP],
            len: 0,
            any_union: false,
        }
    }

    #[inline]
    fn find_or_insert(&mut self, id: u32) -> Option<usize> {
        let len = self.len;
        let ids = &self.ids[..len];
        for i in 0..len {
            if ids[i] == id {
                return Some(i);
            }
        }
        if len == SMALL_UF_CAP {
            return None;
        }
        self.ids[len] = id;
        self.parent[len] = len as u8;
        self.len = len + 1;
        Some(len)
    }

    #[inline]
    fn root_idx(&mut self, mut idx: usize) -> usize {
        while self.parent[idx] as usize != idx {
            let p = self.parent[idx] as usize;
            let gp = self.parent[p];
            self.parent[idx] = gp;
            idx = gp as usize;
        }
        idx
    }

    #[inline]
    fn union(&mut self, a: usize, b: usize) {
        let ra = self.root_idx(a);
        let rb = self.root_idx(b);
        if ra != rb {
            self.any_union = true;
            if self.ids[ra] < self.ids[rb] {
                self.parent[rb] = ra as u8;
            } else {
                self.parent[ra] = rb as u8;
            }
        }
    }
}

#[cold]
#[inline(never)]
fn system_roots_large(
    bodies: &super::BodyMap,
    uf: &SmallUnionFind,
    rest: impl Iterator<Item = (u32, u32)>,
) -> super::FastMap<u32, u32> {
    fn root(parent: &super::FastMap<u32, u32>, mut id: u32) -> u32 {
        while parent[&id] != id {
            id = parent[&id];
        }
        id
    }
    let mut parent = super::FastMap::with_capacity_and_hasher(uf.len + 16, Default::default());
    for i in 0..uf.len {
        parent.insert(uf.ids[i], uf.ids[uf.parent[i] as usize]);
    }
    let mut previous = None;
    for (a, b) in rest {
        if previous.replace((a, b)) == Some((a, b)) {
            continue;
        }
        let moving_a = !bodies[&a].fixed;
        let moving_b = !bodies[&b].fixed;
        if moving_a {
            parent.entry(a).or_insert(a);
        }
        if moving_b {
            parent.entry(b).or_insert(b);
        }
        if moving_a && moving_b {
            let ra = root(&parent, a);
            let rb = root(&parent, b);
            parent.insert(ra.max(rb), ra.min(rb));
        }
    }
    let keys: Vec<u32> = parent.keys().copied().collect();
    for id in keys {
        let r = root(&parent, id);
        parent.insert(id, r);
    }
    parent
}

/// Identify the controller that owns each movable core until the static
/// controller has solved pressure and processed its pending splits.
pub(super) fn system_roots(
    bodies: &super::BodyMap,
    links: impl IntoIterator<Item = (u32, u32)>,
) -> super::FastMap<u32, u32> {
    let mut uf = SmallUnionFind::new();
    let mut previous = None;
    let mut last_a = (u32::MAX, false);
    let mut last_b = (u32::MAX, false);
    let mut iter = links.into_iter();
    while let Some((a, b)) = iter.next() {
        if previous.replace((a, b)) == Some((a, b)) {
            continue;
        }
        let moving_a = if a == last_a.0 {
            last_a.1
        } else {
            let m = !bodies[&a].fixed;
            last_a = (a, m);
            m
        };
        let moving_b = if b == last_b.0 {
            last_b.1
        } else {
            let m = !bodies[&b].fixed;
            last_b = (b, m);
            m
        };
        let ia = if moving_a {
            match uf.find_or_insert(a) {
                Some(idx) => Some(idx),
                None => return system_roots_large(bodies, &uf, std::iter::once((a, b)).chain(iter)),
            }
        } else {
            None
        };
        let ib = if moving_b {
            match uf.find_or_insert(b) {
                Some(idx) => Some(idx),
                None => return system_roots_large(bodies, &uf, std::iter::once((a, b)).chain(iter)),
            }
        } else {
            None
        };
        if let (Some(ia), Some(ib)) = (ia, ib) {
            uf.union(ia, ib);
        }
    }
    let mut owners = super::FastMap::with_capacity_and_hasher(uf.len, Default::default());
    if !uf.any_union {
        for i in 0..uf.len {
            let id = uf.ids[i];
            owners.insert(id, id);
        }
    } else {
        for i in 0..uf.len {
            let r = uf.root_idx(i);
            owners.insert(uf.ids[i], uf.ids[r]);
        }
    }
    owners
}

#[derive(Clone)]
enum OwnerCounts {
    Small {
        entries: [(u32, u32); SMALL_OWNER_CAP],
        len: u8,
    },
    Large(super::FastMap<u32, usize>),
}

impl OwnerCounts {
    #[inline]
    fn get(&self, owner: u32) -> usize {
        match self {
            Self::Small { entries, len } => {
                for &(id, count) in &entries[..*len as usize] {
                    if id == owner {
                        return count as usize;
                    }
                }
                0
            }
            Self::Large(map) => map.get(&owner).copied().unwrap_or(0),
        }
    }
}

#[derive(Clone)]
pub(super) struct FrictionSystems {
    pub owners: super::FastMap<u32, u32>,
    rows_by_owner: OwnerCounts,
    pub total_rows: usize,
}

impl FrictionSystems {
    #[inline]
    pub fn row_count(&self, core: u32) -> usize {
        self.owners
            .get(&core)
            .map_or(0, |&owner| self.rows_by_owner.get(owner))
    }
}

#[cold]
#[inline(never)]
fn systems_large(
    bodies: &super::BodyMap,
    uf: &SmallUnionFind,
    row_counts: &[u32; SMALL_UF_CAP],
    overflow_pair: (u32, u32),
    rest_contacts: impl Iterator<Item = (u32, u32)>,
    pending_splits: &std::collections::BTreeSet<(u32, u32)>,
    mut total_rows: usize,
) -> FrictionSystems {
    let mut tail_pairs = Vec::new();
    tail_pairs.push(overflow_pair);
    tail_pairs.extend(rest_contacts);
    total_rows += tail_pairs.len();
    let owners = system_roots_large(
        bodies,
        uf,
        tail_pairs.iter().chain(pending_splits).copied(),
    );
    let mut rows_by_owner = super::FastMap::<u32, usize>::default();
    for i in 0..uf.len {
        let count = row_counts[i] as usize;
        if count != 0 {
            if let Some(&owner) = owners.get(&uf.ids[i]) {
                *rows_by_owner.entry(owner).or_default() += count;
            }
        }
    }
    for (a, b) in tail_pairs {
        if let Some(&owner) = owners.get(&a).or_else(|| owners.get(&b)) {
            *rows_by_owner.entry(owner).or_default() += 1;
        }
    }
    FrictionSystems {
        owners,
        rows_by_owner: OwnerCounts::Large(rows_by_owner),
        total_rows,
    }
}

/// Count the actual contact rows. A deleted row can still link its cores
/// until the static controller reaches the union-find step (0x1001d71e).
pub(super) fn systems<'a>(
    bodies: &super::BodyMap,
    contacts: impl Iterator<Item = &'a Contact>,
    pending_splits: &std::collections::BTreeSet<(u32, u32)>,
) -> FrictionSystems {
    let mut uf = SmallUnionFind::new();
    let mut row_counts = [0u32; SMALL_UF_CAP];
    let mut total_rows = 0usize;
    let mut prev_pair = (u32::MAX, u32::MAX);
    let mut prev_node = u8::MAX;
    let mut last_a = (u32::MAX, false);
    let mut last_b = (u32::MAX, false);
    let mut iter = contacts.map(|c| (c.key.a, c.key.b));
    while let Some((a, b)) = iter.next() {
        if (a, b) == prev_pair {
            total_rows += 1;
            if prev_node != u8::MAX {
                row_counts[prev_node as usize] += 1;
            }
            continue;
        }
        let moving_a = if a == last_a.0 {
            last_a.1
        } else {
            let m = !bodies[&a].fixed;
            last_a = (a, m);
            m
        };
        let moving_b = if b == last_b.0 {
            last_b.1
        } else {
            let m = !bodies[&b].fixed;
            last_b = (b, m);
            m
        };
        let ia = if moving_a {
            match uf.find_or_insert(a) {
                Some(idx) => Some(idx),
                None => {
                    return systems_large(
                        bodies,
                        &uf,
                        &row_counts,
                        (a, b),
                        iter,
                        pending_splits,
                        total_rows,
                    );
                }
            }
        } else {
            None
        };
        let ib = if moving_b {
            match uf.find_or_insert(b) {
                Some(idx) => Some(idx),
                None => {
                    return systems_large(
                        bodies,
                        &uf,
                        &row_counts,
                        (a, b),
                        iter,
                        pending_splits,
                        total_rows,
                    );
                }
            }
        } else {
            None
        };
        total_rows += 1;
        prev_pair = (a, b);
        match (ia, ib) {
            (Some(ia), Some(ib)) => {
                uf.union(ia, ib);
                row_counts[ia] += 1;
                prev_node = ia as u8;
            }
            (Some(ia), None) => {
                row_counts[ia] += 1;
                prev_node = ia as u8;
            }
            (None, Some(ib)) => {
                row_counts[ib] += 1;
                prev_node = ib as u8;
            }
            (None, None) => {
                prev_node = u8::MAX;
            }
        }
    }
    if !pending_splits.is_empty() {
        let mut prev_split = None;
        let mut split_iter = pending_splits.iter().copied();
        while let Some((a, b)) = split_iter.next() {
            if prev_split.replace((a, b)) == Some((a, b)) {
                continue;
            }
            let moving_a = if a == last_a.0 {
                last_a.1
            } else {
                let m = !bodies[&a].fixed;
                last_a = (a, m);
                m
            };
            let moving_b = if b == last_b.0 {
                last_b.1
            } else {
                let m = !bodies[&b].fixed;
                last_b = (b, m);
                m
            };
            let ia = if moving_a {
                match uf.find_or_insert(a) {
                    Some(idx) => Some(idx),
                    None => {
                        let owners = system_roots_large(
                            bodies,
                            &uf,
                            std::iter::once((a, b)).chain(split_iter),
                        );
                        let mut rows_by_owner = super::FastMap::<u32, usize>::default();
                        for i in 0..uf.len {
                            let count = row_counts[i] as usize;
                            if count != 0 {
                                if let Some(&owner) = owners.get(&uf.ids[i]) {
                                    *rows_by_owner.entry(owner).or_default() += count;
                                }
                            }
                        }
                        return FrictionSystems {
                            owners,
                            rows_by_owner: OwnerCounts::Large(rows_by_owner),
                            total_rows,
                        };
                    }
                }
            } else {
                None
            };
            let ib = if moving_b {
                match uf.find_or_insert(b) {
                    Some(idx) => Some(idx),
                    None => {
                        let owners = system_roots_large(
                            bodies,
                            &uf,
                            std::iter::once((a, b)).chain(split_iter),
                        );
                        let mut rows_by_owner = super::FastMap::<u32, usize>::default();
                        for i in 0..uf.len {
                            let count = row_counts[i] as usize;
                            if count != 0 {
                                if let Some(&owner) = owners.get(&uf.ids[i]) {
                                    *rows_by_owner.entry(owner).or_default() += count;
                                }
                            }
                        }
                        return FrictionSystems {
                            owners,
                            rows_by_owner: OwnerCounts::Large(rows_by_owner),
                            total_rows,
                        };
                    }
                }
            } else {
                None
            };
            if let (Some(ia), Some(ib)) = (ia, ib) {
                uf.union(ia, ib);
            }
        }
    }
    let mut owners = super::FastMap::with_capacity_and_hasher(uf.len, Default::default());
    let rows_by_owner = if !uf.any_union {
        if uf.len <= SMALL_OWNER_CAP {
            let mut entries = [(0u32, 0u32); SMALL_OWNER_CAP];
            let mut count_len = 0usize;
            for i in 0..uf.len {
                let id = uf.ids[i];
                owners.insert(id, id);
                if row_counts[i] != 0 {
                    entries[count_len] = (id, row_counts[i]);
                    count_len += 1;
                }
            }
            OwnerCounts::Small {
                entries,
                len: count_len as u8,
            }
        } else {
            let mut map = super::FastMap::with_capacity_and_hasher(uf.len, Default::default());
            for i in 0..uf.len {
                let id = uf.ids[i];
                owners.insert(id, id);
                if row_counts[i] != 0 {
                    map.insert(id, row_counts[i] as usize);
                }
            }
            OwnerCounts::Large(map)
        }
    } else {
        let mut root_totals = [0u32; SMALL_UF_CAP];
        for i in 0..uf.len {
            let r = uf.root_idx(i);
            owners.insert(uf.ids[i], uf.ids[r]);
            root_totals[r] += row_counts[i];
        }
        let mut entries = [(0u32, 0u32); SMALL_OWNER_CAP];
        let mut count_len = 0usize;
        let mut overflow = None::<super::FastMap<u32, usize>>;
        for r in 0..uf.len {
            let c = root_totals[r];
            if c == 0 {
                continue;
            }
            if let Some(map) = overflow.as_mut() {
                map.insert(uf.ids[r], c as usize);
            } else if count_len < SMALL_OWNER_CAP {
                entries[count_len] = (uf.ids[r], c);
                count_len += 1;
            } else {
                let mut map =
                    super::FastMap::with_capacity_and_hasher(uf.len, Default::default());
                for &(id, cnt) in &entries {
                    map.insert(id, cnt as usize);
                }
                map.insert(uf.ids[r], c as usize);
                overflow = Some(map);
            }
        }
        match overflow {
            Some(map) => OwnerCounts::Large(map),
            None => OwnerCounts::Small {
                entries,
                len: count_len as u8,
            },
        }
    };
    FrictionSystems {
        owners,
        rows_by_owner,
        total_rows,
    }
}
/// Exchange the component of neighboring springs along their connection.
/// The accumulated changes are committed only after all pairs are visited.
pub(super) fn ease_pair(
    contacts: &mut [Contact],
    indices: &[usize],
    a: &Body,
    b: &Body,
    transferred: bool,
) {
    let mut indices = indices.to_vec();
    if transferred {
        indices.reverse();
    } else {
        indices.sort_by(|i, j| {
            contacts[*i]
                .first_seen
                .total_cmp(&contacts[*j].first_seen)
                .then(i.cmp(j))
        });
    }
    let rows = indices
        .iter()
        .map(|i| {
            let state = contacts[*i].friction.as_mut().unwrap();
            let primary = if state.body_id() == a.id { a } else { b };
            let (normal, point) = state.surface_contact(primary);
            let axes = state.tangent.axes(normal);
            let vector = std::array::from_fn::<_, 3, _>(|j| {
                store_single(add(
                    spill_single(mul(f(axes[0][j]), f(state.spans[0]))),
                    mul(f(axes[1][j]), f(state.spans[1])),
                ))
            });
            (axes, normal, point, vector, state.body_id())
        })
        .collect::<Vec<_>>();
    // The pair controller stores this reciprocal as a double before each
    // two-contact easing call.
    let factor = spill_double(div(load(1.), add(load(rows.len() as f64), load(1e-19))));
    let time = contacts[indices[0]].friction.as_ref().unwrap().last_time;
    let trace = super::trace::settings()
        .easing
        .is_some_and(|start| time >= start && time < start + 0.1);
    if trace {
        eprintln!(
            "EASE_INPUT time={time} rows={rows:?} spans={:?}",
            indices
                .iter()
                .map(|i| contacts[*i].friction.as_ref().unwrap().spans)
                .collect::<Vec<_>>()
        );
    }
    let mut changes = vec![[0.; 3]; rows.len()];
    for i in 0..rows.len() {
        for j in i + 1..rows.len() {
            // Native visits (newer, older) for each stored pair.
            let (r0, r1) = (&rows[j], &rows[i]);
            if (store_double(dot(r0.1, r1.1)).abs() - 1.).abs() >= f64::from(1e-3_f32) {
                continue;
            }
            let connection = normalize(std::array::from_fn(|axis| {
                store_single(sub(load(r0.2[axis]), load(r1.2[axis])))
            }));
            let reverse = if r0.4 == r1.4 { 1. } else { -1. };
            let p0 = dot(connection, r0.3);
            let p1 = mul(dot(connection, r1.3), load(reverse));
            for axis in 0..3 {
                let part0 = mul(f(connection[axis]), p0);
                let part0 = if axis != 2 {
                    spill_single(part0)
                } else {
                    part0
                };
                let part1 = spill_single(mul(f(connection[axis]), p1));
                let average = add(part1, part0);
                let average = if axis != 1 {
                    spill_single(average)
                } else {
                    average
                };
                let average = mul(average, load(0.5));
                let average = spill_single(if axis == 2 {
                    spill_double(average)
                } else {
                    average
                });
                let d0 = store_single(mul(sub(average, part0), factor));
                let d1 = store_single(mul(sub(average, part1), mul(load(reverse), factor)));
                changes[j][axis] = store_single(add(f(changes[j][axis]), f(d0)));
                changes[i][axis] = store_single(add(f(changes[i][axis]), f(d1)));
            }
        }
    }
    for (row, &index) in indices.iter().enumerate() {
        let state = contacts[index].friction.as_mut().unwrap();
        for axis in 0..2 {
            state.spans[axis] = store_single(add(
                f(state.spans[axis]),
                dot(changes[row], rows[row].0[axis]),
            ));
        }
    }
    if trace {
        eprintln!(
            "EASE_RESULT changes={changes:?} spans={:?}",
            indices
                .iter()
                .map(|i| contacts[*i].friction.as_ref().unwrap().spans)
                .collect::<Vec<_>>()
        );
    }
}
fn dot_double(a: V, b: V) -> E {
    dot_wide(a.map(load), b.map(load))
}
fn dot_wide(a: [E; 3], b: [E; 3]) -> E {
    add(add(mul(a[2], b[2]), mul(a[1], b[1])), mul(a[0], b[0]))
}

#[inline]
fn accumulate_normal_impulse_fields(
    second: bool,
    inverse_mass: f32,
    normal_cross: F,
    inverse_inertia: F,
    normal: F,
    impulse: f64,
    change: &mut EnergyPush,
) {
    let trans_f64 = impulse * f64::from(inverse_mass);
    let trans_ok = exact_mul_ok(impulse, f64::from(inverse_mass), trans_f64);
    let mut wide_cache = None;
    for axis in 0..3 {
        let lin_fast = if trans_ok && change.linear[axis].is_finite() && normal[axis].is_finite() {
            let p = f64::from(normal[axis]) * trans_f64;
            if p == 0. && (normal[axis] == 0. || trans_f64 == 0.) {
                Some((f64::from(change.linear[axis]) + p) as f32)
            } else {
                let sum = f64::from(change.linear[axis]) + p;
                let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-48) + f64::MIN_POSITIVE;
                certify_single(sum, err)
            }
        } else {
            None
        };
        if let Some(v) = lin_fast {
            change.linear[axis] = v;
        } else {
            let (_, translation) = *wide_cache.get_or_insert_with(|| {
                let imp = load(impulse);
                let t = mul(imp, f(inverse_mass));
                (imp, if second { t } else { spill_double(t) })
            });
            let linear = add(f(change.linear[axis]), mul(f(normal[axis]), translation));
            let linear = if axis == 2 || (second && axis == 1) {
                spill_double(linear)
            } else {
                linear
            };
            change.linear[axis] = store_single(linear);
        }

        let lever_f64 = if second && axis == 0 {
            f64::from(normal_cross[axis]) * f64::from(inverse_inertia[axis])
        } else {
            f64::from(normal_cross[axis] * inverse_inertia[axis])
        };
        let ang_fast =
            if lever_f64.is_finite() && impulse.is_finite() && change.angular[axis].is_finite() {
                let p = lever_f64 * impulse;
                if p == 0. && (lever_f64 == 0. || impulse == 0.) {
                    Some((f64::from(change.angular[axis]) + p) as f32)
                } else if exact_mul_ok(lever_f64, impulse, p) {
                    let sum = f64::from(change.angular[axis]) + p;
                    let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-48) + f64::MIN_POSITIVE;
                    certify_single(sum, err)
                } else {
                    None
                }
            } else {
                None
            };
        if let Some(v) = ang_fast {
            change.angular[axis] = v;
        } else {
            let (imp, _) = *wide_cache.get_or_insert_with(|| {
                let imp = load(impulse);
                let t = mul(imp, f(inverse_mass));
                (imp, if second { t } else { spill_double(t) })
            });
            let lever = mul_single(normal_cross[axis], inverse_inertia[axis]);
            let lever = if second && axis == 0 {
                lever
            } else {
                spill_single(lever)
            };
            let angular = add(f(change.angular[axis]), mul(lever, imp));
            change.angular[axis] = store_single(if !second && axis == 2 {
                spill_double(angular)
            } else {
                angular
            });
        }
    }
}

#[cfg(test)]
fn accumulate_normal_impulse(core: &Core, normal: F, impulse: f64, change: &mut EnergyPush) {
    accumulate_normal_impulse_fields(
        core.second,
        core.inverse_mass,
        core.normal_cross,
        core.inverse_inertia,
        normal,
        impulse,
        change,
    );
}

fn pressure_kinetic_energy<T>(
    mass: T,
    inertia: [T; 3],
    linear: [T; 3],
    angular: [T; 3],
    half: T,
) -> T
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T>,
{
    // get_energy_on_test (0x1000c480) keeps the angular squares in x87.
    let [x, y, z] = linear.map(|v| v * v);
    let [a, b, c] = std::array::from_fn(|i| (angular[i] * angular[i]) * inertia[i]);
    ((((x + y) + z) * mass) + ((b + c) + a)) * half
}

impl EnergyPush {
    fn pending(body: &Body) -> Self {
        Self {
            linear: body.motion.impact_velocity_change,
            angular: body.motion.impact_angular_change,
        }
    }

    fn added_to(self, body: &Body) -> Self {
        let angular = body.motion.core_angular();
        Self {
            linear: std::array::from_fn(|i| add_single(body.velocity[i], self.linear[i])),
            angular: std::array::from_fn(|i| add_single(angular[i], self.angular[i])),
        }
    }
}

struct PressureCore {
    id: u32,
    movable: bool,
    change: EnergyPush,
}

fn pressure_energy_accepted(
    bodies: &super::BodyMap,
    cores: &[PressureCore],
    order: &super::friction_cores::CoreVectors,
) -> bool {
    // get_max_energy_gain uses these constants regardless of scene gravity.
    const GAIN_PER_MASS: f64 = (9.81_f32 as f64) * (0.1_f32 as f64);
    let mut totals = [0.; 2];
    let mut gain = 0.;
    for core in cores {
        let body = &bodies[&core.id];
        let mass = f64::from(body.mass);
        let inertia = body.motion.inertia().map(f64::from);
        let energy = |motion: EnergyPush| {
            pressure_kinetic_energy(
                mass,
                inertia,
                motion.linear.map(f64::from),
                motion.angular.map(f64::from),
                0.5,
            )
        };
        let pending = EnergyPush::pending(body);
        let before = energy(pending.added_to(body));
        let after = if core.movable {
            energy(core.change.added_to(body))
        } else {
            before
        };
        totals[0] += before;
        totals[1] += after;
        if core.movable {
            gain += mass * GAIN_PER_MASS;
        }
    }
    let ceiling = totals[0] + gain;
    let after = totals[1];
    if !ceiling.is_finite() || !after.is_finite() {
        // The retail C0 branch also rejects unordered operands.
        return ceiling >= after;
    }

    // All kinetic and allowance terms are nonnegative. Each term has at
    // most four inexact operations before accumulation. Even charging a
    // binary64 rounding for each x87 operation and each FST m64 gives at
    // most 2*n+6 per side. The margin bounds both evaluation errors, for
    // any core order, including the rounding of the margin itself.
    let margin = (ceiling + after) * (8. * f64::EPSILON * (cores.len() as f64 + 4.));
    let gap = ceiling - after;
    if gap.abs() > margin {
        return gap >= 0.;
    }
    let movable = cores.iter().find(|core| core.movable).unwrap();
    pressure_energy_near_threshold(bodies, cores, order.order(movable.id))
}

#[cold]
fn pressure_energy_near_threshold(
    bodies: &super::BodyMap,
    cores: &[PressureCore],
    order: &[u32],
) -> bool {
    let mut totals = [0.; 2];
    let mut gain = load(0.);
    for id in order.iter().rev() {
        // Rows removed before the pressure phase no longer contribute.
        let Ok(slot) = cores.binary_search_by_key(id, |core| core.id) else {
            continue;
        };
        let core = &cores[slot];
        let body = &bodies[&core.id];
        let energy = |change: EnergyPush| {
            let motion = change.added_to(body);
            pressure_kinetic_energy(
                f(body.mass),
                body.motion.inertia().map(f),
                motion.linear.map(f),
                motion.angular.map(f),
                load(0.5),
            )
        };
        let before = energy(EnergyPush::pending(body));
        let after = if core.movable {
            energy(core.change)
        } else {
            before
        };
        // FST m64 after every addition (0x10036f67) and FSTP m64
        // at both callers (0x10036467, 0x1003647a).
        for (total, term) in totals.iter_mut().zip([before, after]) {
            *total = store_double(add(load(*total), term));
        }
        if core.movable {
            gain = add(gain, mul(mul_single(body.mass, 9.81), f(0.1)));
        }
    }
    add(load(totals[0]), gain) >= load(totals[1])
}

type PressureRow = (F, [NormalCore; 2], f32, [u32; 2]);

#[derive(Clone, Copy)]
struct CoreRowVec {
    row: u32,
    side: u32,
    normal_f64: V,
    normal_cross_f64: V,
}

#[derive(Default)]
pub(super) struct PressureScratch {
    pub(super) row_order: Vec<(i32, usize, usize)>,
    pub(super) row_slots: Vec<usize>,
    indices: Vec<usize>,
    rows: Vec<PressureRow>,
    matrix: super::lcp::FlatMatrix,
    desired: Vec<f64>,
    rows_by_core: Vec<u64>,
    core_row_vecs: Vec<CoreRowVec>,
    core_row_ranges: Vec<[std::ops::Range<usize>; 2]>,
    core_slots: Vec<[u32; 2]>,
    cores: Vec<PressureCore>,
    active: Vec<usize>,
    warm: super::lcp::WarmPressureScratch,
    incremental: super::lcp::IncrementalPressureScratch,
}

#[derive(Clone, Copy)]
struct NormalColumnInput {
    column: usize,
    column_side: u32,
    translation: F,
    t_f64: V,
    rotation: F,
    r_f64: V,
}

#[inline(never)]
fn assemble_normal_matrix(
    infos: &[PressureRow],
    core_row_vecs: &[CoreRowVec],
    core_row_ranges: &[[std::ops::Range<usize>; 2]],
    matrix: &mut super::lcp::FlatMatrix,
) {
    for (column, (normal, cores, _, _)) in infos.iter().enumerate() {
        let core0 = &cores[0];
        if !core0.fixed {
            let rotation =
                std::array::from_fn(|axis| core0.normal_cross[axis] * core0.inverse_inertia[axis]);
            let translation = normal.map(|v| v * core0.inverse_mass);
            let col = NormalColumnInput {
                column,
                column_side: 0,
                translation,
                t_f64: translation.map(f64::from),
                rotation,
                r_f64: rotation.map(f64::from),
            };
            let entries = &core_row_vecs[core_row_ranges[column][0].clone()];
            assemble_normal_column::<true, true>(entries, col, infos, matrix);
        }
        let core1 = &cores[1];
        if !core1.fixed {
            let rotation =
                std::array::from_fn(|axis| core1.normal_cross[axis] * core1.inverse_inertia[axis]);
            let translation = normal.map(|v| v * core1.inverse_mass);
            let col = NormalColumnInput {
                column,
                column_side: 1,
                translation,
                t_f64: translation.map(f64::from),
                rotation,
                r_f64: rotation.map(f64::from),
            };
            let entries = &core_row_vecs[core_row_ranges[column][1].clone()];
            assemble_normal_column::<false, false>(entries, col, infos, matrix);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn assemble_normal_column_avx2<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    entries: &[CoreRowVec],
    col: NormalColumnInput,
    infos: &[PressureRow],
    matrix: &mut super::lcp::FlatMatrix,
) -> usize {
    use std::arch::x86_64::*;
    let NormalColumnInput {
        column,
        column_side,
        translation,
        t_f64,
        rotation,
        r_f64,
    } = col;
    let len = entries.len();
    let mut i = 0;
    unsafe {
        if i + 4 <= len {
            let t_v = [
                _mm256_set1_pd(t_f64[0]),
                _mm256_set1_pd(t_f64[1]),
                _mm256_set1_pd(t_f64[2]),
            ];
            let r_v = [
                _mm256_set1_pd(r_f64[0]),
                _mm256_set1_pd(r_f64[1]),
                _mm256_set1_pd(r_f64[2]),
            ];
            while i + 4 <= len {
                let e0 = &entries[i];
                let e1 = &entries[i + 1];
                let e2 = &entries[i + 2];
                let e3 = &entries[i + 3];
                let rows = [
                    e0.row as usize,
                    e1.row as usize,
                    e2.row as usize,
                    e3.row as usize,
                ];
                let negs = [
                    e0.side != column_side,
                    e1.side != column_side,
                    e2.side != column_side,
                    e3.side != column_side,
                ];
                let cur_arr = if FIRST_SIDE {
                    [0.0; 4]
                } else {
                    [
                        matrix[rows[0]][column],
                        matrix[rows[1]][column],
                        matrix[rows[2]][column],
                        matrix[rows[3]][column],
                    ]
                };
                let cur = if FIRST_SIDE {
                    _mm256_setzero_pd()
                } else {
                    _mm256_set_pd(cur_arr[3], cur_arr[2], cur_arr[1], cur_arr[0])
                };
                let rn = [
                    _mm256_set_pd(e3.normal_f64[0], e2.normal_f64[0], e1.normal_f64[0], e0.normal_f64[0]),
                    _mm256_set_pd(e3.normal_f64[1], e2.normal_f64[1], e1.normal_f64[1], e0.normal_f64[1]),
                    _mm256_set_pd(e3.normal_f64[2], e2.normal_f64[2], e1.normal_f64[2], e0.normal_f64[2]),
                ];
                let rc = [
                    _mm256_set_pd(
                        e3.normal_cross_f64[0],
                        e2.normal_cross_f64[0],
                        e1.normal_cross_f64[0],
                        e0.normal_cross_f64[0],
                    ),
                    _mm256_set_pd(
                        e3.normal_cross_f64[1],
                        e2.normal_cross_f64[1],
                        e1.normal_cross_f64[1],
                        e0.normal_cross_f64[1],
                    ),
                    _mm256_set_pd(
                        e3.normal_cross_f64[2],
                        e2.normal_cross_f64[2],
                        e1.normal_cross_f64[2],
                        e0.normal_cross_f64[2],
                    ),
                ];
                let neg_sign = _mm256_set_pd(
                    if negs[3] { -0.0_f64 } else { 0.0_f64 },
                    if negs[2] { -0.0_f64 } else { 0.0_f64 },
                    if negs[1] { -0.0_f64 } else { 0.0_f64 },
                    if negs[0] { -0.0_f64 } else { 0.0_f64 },
                );
                let (out, ok) =
                    accumulate_normal_quad_avx2::<SPILL_ROT, FIRST_SIDE>(cur, t_v, r_v, rn, rc, neg_sign);
                let mut out_arr = [0.0_f64; 4];
                _mm256_storeu_pd(out_arr.as_mut_ptr(), out);
                let mask = _mm256_movemask_pd(_mm256_castsi256_pd(ok));
                if mask == 0b1111 {
                    matrix[rows[0]][column] = out_arr[0];
                    matrix[rows[1]][column] = out_arr[1];
                    matrix[rows[2]][column] = out_arr[2];
                    matrix[rows[3]][column] = out_arr[3];
                } else {
                    let e = [e0, e1, e2, e3];
                    for lane in 0..4 {
                        if (mask & (1 << lane)) != 0 {
                            matrix[rows[lane]][column] = out_arr[lane];
                        } else {
                            let row = rows[lane];
                            let (row_normal, row_cores, _, _) = &infos[row];
                            matrix[row][column] =
                                accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                                    cur_arr[lane],
                                    NormalEntryTerms {
                                        translation,
                                        t_f64,
                                        row_normal: *row_normal,
                                        rn_f64: e[lane].normal_f64,
                                        rotation,
                                        r_f64,
                                        row_normal_cross: row_cores[e[lane].side as usize]
                                            .normal_cross,
                                        rc_f64: e[lane].normal_cross_f64,
                                    },
                                    negs[lane],
                                );
                        }
                    }
                }
                i += 4;
            }
        }
        if i + 2 <= len {
            let t_v = [
                _mm_set1_pd(t_f64[0]),
                _mm_set1_pd(t_f64[1]),
                _mm_set1_pd(t_f64[2]),
            ];
            let r_v = [
                _mm_set1_pd(r_f64[0]),
                _mm_set1_pd(r_f64[1]),
                _mm_set1_pd(r_f64[2]),
            ];
            let e0 = &entries[i];
            let e1 = &entries[i + 1];
            let row0 = e0.row as usize;
            let row1 = e1.row as usize;
            let neg0 = e0.side != column_side;
            let neg1 = e1.side != column_side;
            let cur0 = if FIRST_SIDE { 0.0 } else { matrix[row0][column] };
            let cur1 = if FIRST_SIDE { 0.0 } else { matrix[row1][column] };
            let cur = if FIRST_SIDE {
                _mm_setzero_pd()
            } else {
                _mm_set_pd(cur1, cur0)
            };
            let rn = [
                _mm_set_pd(e1.normal_f64[0], e0.normal_f64[0]),
                _mm_set_pd(e1.normal_f64[1], e0.normal_f64[1]),
                _mm_set_pd(e1.normal_f64[2], e0.normal_f64[2]),
            ];
            let rc = [
                _mm_set_pd(e1.normal_cross_f64[0], e0.normal_cross_f64[0]),
                _mm_set_pd(e1.normal_cross_f64[1], e0.normal_cross_f64[1]),
                _mm_set_pd(e1.normal_cross_f64[2], e0.normal_cross_f64[2]),
            ];
            let neg_sign = _mm_set_pd(
                if neg1 { -0.0_f64 } else { 0.0_f64 },
                if neg0 { -0.0_f64 } else { 0.0_f64 },
            );
            let (out, ok) =
                accumulate_normal_pair_avx2::<SPILL_ROT, FIRST_SIDE>(cur, t_v, r_v, rn, rc, neg_sign);
            let out0 = _mm_cvtsd_f64(out);
            let out1 = _mm_cvtsd_f64(_mm_unpackhi_pd(out, out));
            let mask = _mm_movemask_pd(_mm_castsi128_pd(ok));
            if mask == 0b11 {
                matrix[row0][column] = out0;
                matrix[row1][column] = out1;
            } else {
                if (mask & 0b01) != 0 {
                    matrix[row0][column] = out0;
                } else {
                    let (row_normal, row_cores, _, _) = &infos[row0];
                    matrix[row0][column] =
                        accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                            cur0,
                            NormalEntryTerms {
                                translation,
                                t_f64,
                                row_normal: *row_normal,
                                rn_f64: e0.normal_f64,
                                rotation,
                                r_f64,
                                row_normal_cross: row_cores[e0.side as usize].normal_cross,
                                rc_f64: e0.normal_cross_f64,
                            },
                            neg0,
                        );
                }
                if (mask & 0b10) != 0 {
                    matrix[row1][column] = out1;
                } else {
                    let (row_normal, row_cores, _, _) = &infos[row1];
                    matrix[row1][column] =
                        accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                            cur1,
                            NormalEntryTerms {
                                translation,
                                t_f64,
                                row_normal: *row_normal,
                                rn_f64: e1.normal_f64,
                                rotation,
                                r_f64,
                                row_normal_cross: row_cores[e1.side as usize].normal_cross,
                                rc_f64: e1.normal_cross_f64,
                            },
                            neg1,
                        );
                }
            }
            i += 2;
        }
    }
    i
}

#[inline(always)]
fn assemble_normal_column<const SPILL_ROT: bool, const FIRST_SIDE: bool>(
    entries: &[CoreRowVec],
    col: NormalColumnInput,
    infos: &[PressureRow],
    matrix: &mut super::lcp::FlatMatrix,
) {
    let NormalColumnInput {
        column,
        column_side,
        translation,
        t_f64,
        rotation,
        r_f64,
    } = col;
    #[cfg(target_arch = "aarch64")]
    let start = {
        use std::arch::aarch64::*;
        let len = entries.len();
        let mut i = 0;
        unsafe {
            let t_v = [
                vdupq_n_f64(t_f64[0]),
                vdupq_n_f64(t_f64[1]),
                vdupq_n_f64(t_f64[2]),
            ];
            let r_v = [
                vdupq_n_f64(r_f64[0]),
                vdupq_n_f64(r_f64[1]),
                vdupq_n_f64(r_f64[2]),
            ];
            while i + 2 <= len {
                let e0 = &entries[i];
                let e1 = &entries[i + 1];
                let row0 = e0.row as usize;
                let row1 = e1.row as usize;
                let neg0 = e0.side != column_side;
                let neg1 = e1.side != column_side;
                let cur_arr = if FIRST_SIDE {
                    [0.0, 0.0]
                } else {
                    [matrix[row0][column], matrix[row1][column]]
                };
                let cur = vld1q_f64(cur_arr.as_ptr());
                let rn = [
                    vld1q_f64([e0.normal_f64[0], e1.normal_f64[0]].as_ptr()),
                    vld1q_f64([e0.normal_f64[1], e1.normal_f64[1]].as_ptr()),
                    vld1q_f64([e0.normal_f64[2], e1.normal_f64[2]].as_ptr()),
                ];
                let rc = [
                    vld1q_f64([e0.normal_cross_f64[0], e1.normal_cross_f64[0]].as_ptr()),
                    vld1q_f64([e0.normal_cross_f64[1], e1.normal_cross_f64[1]].as_ptr()),
                    vld1q_f64([e0.normal_cross_f64[2], e1.normal_cross_f64[2]].as_ptr()),
                ];
                let neg_arr = [
                    if neg0 { 1u64 << 63 } else { 0 },
                    if neg1 { 1u64 << 63 } else { 0 },
                ];
                let neg_sign = vld1q_u64(neg_arr.as_ptr());
                let (out, ok) =
                    accumulate_normal_pair_neon::<SPILL_ROT, FIRST_SIDE>(cur, t_v, r_v, rn, rc, neg_sign);
                if vminvq_u32(vreinterpretq_u32_u64(ok)) == u32::MAX {
                    matrix[row0][column] = vgetq_lane_f64::<0>(out);
                    matrix[row1][column] = vgetq_lane_f64::<1>(out);
                } else {
                    if vgetq_lane_u64::<0>(ok) != 0 {
                        matrix[row0][column] = vgetq_lane_f64::<0>(out);
                    } else {
                        let (row_normal, row_cores, _, _) = &infos[row0];
                        matrix[row0][column] =
                            accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                                cur_arr[0],
                                NormalEntryTerms {
                                    translation,
                                    t_f64,
                                    row_normal: *row_normal,
                                    rn_f64: e0.normal_f64,
                                    rotation,
                                    r_f64,
                                    row_normal_cross: row_cores[e0.side as usize].normal_cross,
                                    rc_f64: e0.normal_cross_f64,
                                },
                                neg0,
                            );
                    }
                    if vgetq_lane_u64::<1>(ok) != 0 {
                        matrix[row1][column] = vgetq_lane_f64::<1>(out);
                    } else {
                        let (row_normal, row_cores, _, _) = &infos[row1];
                        matrix[row1][column] =
                            accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                                cur_arr[1],
                                NormalEntryTerms {
                                    translation,
                                    t_f64,
                                    row_normal: *row_normal,
                                    rn_f64: e1.normal_f64,
                                    rotation,
                                    r_f64,
                                    row_normal_cross: row_cores[e1.side as usize].normal_cross,
                                    rc_f64: e1.normal_cross_f64,
                                },
                                neg1,
                            );
                    }
                }
                i += 2;
            }
        }
        i
    };
    #[cfg(target_arch = "x86_64")]
    let start = if entries.len() >= 2 && crate::numerics::has_x86_avx2_fma() {
        // SAFETY: Confirmed AVX2 + FMA availability (compile-time or runtime).
        unsafe {
            assemble_normal_column_avx2::<SPILL_ROT, FIRST_SIDE>(entries, col, infos, matrix)
        }
    } else {
        0
    };
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let start = 0;
    for entry in &entries[start..] {
        let row = entry.row as usize;
        let negate = entry.side != column_side;
        let current = if FIRST_SIDE { 0.0 } else { matrix[row][column] };
        matrix[row][column] = if let Some(val) =
            accumulate_normal_matrix_entry_tier1::<SPILL_ROT, FIRST_SIDE>(
                current,
                t_f64,
                entry.normal_f64,
                r_f64,
                entry.normal_cross_f64,
                negate,
            ) {
            val
        } else {
            let (row_normal, row_cores, _, _) = &infos[row];
            accumulate_normal_matrix_entry_tight::<SPILL_ROT, FIRST_SIDE>(
                current,
                NormalEntryTerms {
                    translation,
                    t_f64,
                    row_normal: *row_normal,
                    rn_f64: entry.normal_f64,
                    rotation,
                    r_f64,
                    row_normal_cross: row_cores[entry.side as usize].normal_cross,
                    rc_f64: entry.normal_cross_f64,
                },
                negate,
            )
        };
    }
}

/// Multi-contact normal pressure is solved together and committed as delayed
/// f32 velocity changes. A system that loses a contact still uses this path for
/// its remaining row during that PSI.
pub(super) fn solve_normal_system(
    bodies: &mut super::BodyMap,
    contacts: &mut [Contact],
    indices: &[usize],
    inverse_psi: E,
    gravity: f32,
    geometry: &[(ContactKey, ContactGeometry)],
    order: &super::friction_cores::CoreVectors,
    scratch: &mut PressureScratch,
) {
    scratch.indices.clear();
    scratch
        .indices
        .extend(indices.iter().copied().filter(|i| !broken(&contacts[*i])));
    let indices = &scratch.indices;
    if indices.is_empty() {
        return;
    }
    scratch.rows.clear();
    let mut last_sphere: Option<(u32, &Body)> = None;
    let mut last_mesh: Option<(u32, &Body)> = None;
    for &i in indices {
        let state = contacts[i].friction.as_ref().unwrap();
        let sphere_id = state.body_id();
        let sphere = match last_sphere {
            Some((id, body)) if id == sphere_id => body,
            _ => {
                let body = &bodies[&sphere_id];
                last_sphere = Some((sphere_id, body));
                body
            }
        };
        let other = if contacts[i].key.a == sphere_id {
            contacts[i].key.b
        } else {
            contacts[i].key.a
        };
        let mesh = match last_mesh {
            Some((id, body)) if id == other => body,
            _ => {
                let body = &bodies[&other];
                last_mesh = Some((other, body));
                body
            }
        };
        let cached = ContactGeometry::find(geometry, contacts[i].key);
        let (normal, cores) = pressure_geometry_normal(state, sphere, mesh, cached);
        scratch
            .rows
            .push((normal, cores, state.gap(sphere), [sphere_id, other]));
    }
    let infos = &scratch.rows;
    let n = infos.len();
    let trace = super::trace::settings().normal.is_some_and(|time| {
        contacts[indices[0]]
            .friction
            .as_ref()
            .is_some_and(|state| state.last_time >= time && state.last_time < time + 0.001)
    });
    // IVP_Friction_Solver takes its matrix and desired vector from the
    // environment's scratch arena (0x10036316–0x10036399 in the PSI solver).
    // Retain row capacity across systems and clear only the active square.
    scratch.matrix.resize_zero(n);
    let matrix = &mut scratch.matrix;
    scratch.desired.resize(n, 0.);
    let desired = &mut scratch.desired[..];
    for (row, (normal, cores, gap, _)) in infos.iter().enumerate() {
        let fast_closing = (|| -> Option<f64> {
            let mut closing = 0.0_f64;
            for (side, core) in cores.iter().enumerate() {
                if core.fixed {
                    continue;
                }
                let a0 = f64::from(core.angular[0]) * f64::from(core.normal_cross[0]);
                let a1 = f64::from(core.angular[1]) * f64::from(core.normal_cross[1]);
                let a2 = f64::from(core.angular[2]) * f64::from(core.normal_cross[2]);
                let (a21, ea1) = two_sum(a2, a1);
                let (ang_s, ea2) = two_sum(a21, a0);
                let ang_e = ea1 + ea2;
                let ang = if ang_s == 0. && ea1 == 0. && ea2 == 0. {
                    0.0
                } else {
                    if !a21.is_finite() || !ang_s.is_finite() || !ang_e.is_finite() {
                        return None;
                    }
                    let ad1 = if f32_prod_sum_exact_pc64(a2, a1, ea1) {
                        0.0
                    } else {
                        a21.abs()
                    };
                    let a_err_round = if ea1 == 0. || ea2 == 0. {
                        0.0
                    } else {
                        (ea1.abs() + ea2.abs()) * 2.0_f64.powi(-51)
                    };
                    let a_unc = if ad1 == 0. && ea1 == 0. && ea2 == 0. {
                        0.0
                    } else {
                        (ad1 + ang_s.abs() + ang_e.abs()) * 2.0_f64.powi(-62) + a_err_round
                    };
                    certify_double_sum_allow_zero(ang_s, ang_e, a_unc)?
                };
                let v0 = f64::from(core.velocity[0]) * f64::from(normal[0]);
                let v1 = f64::from(core.velocity[1]) * f64::from(normal[1]);
                let v2 = f64::from(core.velocity[2]) * f64::from(normal[2]);
                let (v21, ev1) = two_sum(v2, v1);
                let (vel_s, ev2) = two_sum(v21, v0);
                let vel_e = ev1 + ev2;
                if !v21.is_finite() || !vel_s.is_finite() || !vel_e.is_finite() {
                    return None;
                }
                let vd1 = if f32_prod_sum_exact_pc64(v2, v1, ev1) {
                    0.0
                } else {
                    v21.abs()
                };
                let v_err_round = if ev1 == 0. || ev2 == 0. {
                    0.0
                } else {
                    (ev1.abs() + ev2.abs()) * 2.0_f64.powi(-51)
                };
                let v_unc = if vd1 == 0. && ev1 == 0. && ev2 == 0. {
                    0.0
                } else {
                    (vd1 + vel_s.abs() + vel_e.abs()) * 2.0_f64.powi(-62) + v_err_round
                };
                let (spd_s, e_va) = two_sum(vel_s, ang);
                let spd_e = vel_e + e_va;
                let (sum, tail, extra_round) = if side == 0 {
                    let r = if vel_e == 0. || e_va == 0. {
                        0.0
                    } else {
                        (vel_e.abs() + e_va.abs()) * 2.0_f64.powi(-51)
                    };
                    (spd_s, spd_e, r)
                } else {
                    let (s, e_c) = two_sum(closing, -spd_s);
                    let r = (vel_e.abs() + e_va.abs() + e_c.abs()) * 2.0_f64.powi(-50);
                    (s, e_c - spd_e, r)
                };
                let unc = if v_unc == 0. && extra_round == 0. && tail == 0. {
                    0.0
                } else {
                    v_unc + (spd_s.abs() + sum.abs() + tail.abs()) * 2.0_f64.powi(-61) + extra_round
                };
                closing = if sum == 0. && tail == 0. && unc == 0. {
                    0.0
                } else {
                    certify_double_sum_allow_zero(sum, tail, unc)?
                };
            }
            let off_val = f64::from(0.02_f32) - f64::from(*gap);
            if !off_val.is_finite() {
                return None;
            }
            if off_val == 0. {
                return (closing != 0. || closing.to_bits() == 0).then_some(closing);
            }
            let (off_s, off_e) = two_sum(f64::from(0.02_f32), -f64::from(*gap));
            let (term_s, term_e, term_abs) = if off_val < -1e-12 {
                let p = off_s * f64::from(20.0_f32);
                if !exact_mul_ok(off_s, f64::from(20.0_f32), p) {
                    return None;
                }
                let ep = crate::numerics::two_prod_err(off_s, f64::from(20.0_f32), p)
                    + off_e * f64::from(20.0_f32);
                (p, ep, p.abs())
            } else if off_val > 1e-12 {
                (off_s, off_e, off_s.abs())
            } else {
                return None;
            };
            let (sum, e_s) = two_sum(closing, term_s);
            let tail = e_s + term_e;
            let unc = (closing.abs() + term_abs + sum.abs()) * 2.0_f64.powi(-60);
            certify_double_sum_allow_zero(sum, tail, unc)
        })();
        if let Some(val) = fast_closing {
            desired[row] = val;
            continue;
        }
        let mut closing = 0.;
        for (side, core) in cores.iter().enumerate() {
            if core.fixed {
                continue;
            }
            let angular = spill_double(dot(core.angular, core.normal_cross));
            let speed = add(dot(core.velocity, *normal), angular);
            closing = store_double(if side == 0 {
                speed
            } else {
                sub(load(closing), speed)
            });
        }
        let off = sub(f(0.02), f(*gap));
        desired[row] = store_double(add(
            load(closing),
            if off < load(0.) {
                mul(off, f(20.))
            } else {
                off
            },
        ));
    }
    // calc_solver_PSI walks the contact rows attached to each applying
    // core (0x100368bb–0x10036983 and 0x100369be–0x10036a5e). Each row
    // receives the same two contributions in column-side order.
    scratch.core_row_ranges.resize_with(n, || [0..0, 0..0]);
    scratch.core_slots.resize(n, [0, 0]);
    let core_row_vecs = &mut scratch.core_row_vecs;
    core_row_vecs.clear();
    let pressure_cores = &mut scratch.cores;
    pressure_cores.clear();
    let first_id = infos[0].3[0];
    let single_movable_core = !infos[0].1[0].fixed
        && infos
            .iter()
            .all(|(_, cores, _, ids)| !cores[0].fixed && cores[1].fixed && ids[0] == first_id);
    if single_movable_core {
        let body = &bodies[&first_id];
        pressure_cores.push(PressureCore {
            id: first_id,
            movable: !body.fixed,
            change: EnergyPush::pending(body),
        });
        core_row_vecs.reserve(n);
        for (row, (row_normal, row_cores, _, _)) in infos.iter().enumerate() {
            scratch.core_row_ranges[row] = [0..n, 0..0];
            scratch.core_slots[row] = [0, 0];
            core_row_vecs.push(CoreRowVec {
                row: row as u32,
                side: 0,
                normal_f64: row_normal.map(f64::from),
                normal_cross_f64: row_cores[0].normal_cross.map(f64::from),
            });
        }
    } else {
        let rows_by_core = &mut scratch.rows_by_core;
        rows_by_core.clear();
        for (row, (_, cores, _, ids)) in infos.iter().enumerate() {
            for (side, &id) in ids.iter().enumerate() {
                if !cores[side].fixed {
                    rows_by_core.push(((id as u64) << 32) | ((row as u64) << 1) | (side as u64));
                }
            }
        }
        rows_by_core.sort_unstable();
        core_row_vecs.reserve(rows_by_core.len());
        let mut start = 0;
        for (slot, group) in rows_by_core
            .chunk_by(|a, b| (a >> 32) == (b >> 32))
            .enumerate()
        {
            let id = (group[0] >> 32) as u32;
            let body = &bodies[&id];
            pressure_cores.push(PressureCore {
                id,
                movable: !body.fixed,
                change: EnergyPush::pending(body),
            });
            let end = start + group.len();
            for &packed in group {
                let row = ((packed as u32) >> 1) as usize;
                let side = (packed & 1) as usize;
                scratch.core_row_ranges[row][side] = start..end;
                scratch.core_slots[row][side] = slot as u32;
                let (row_normal, row_cores, _, _) = &infos[row];
                core_row_vecs.push(CoreRowVec {
                    row: row as u32,
                    side: side as u32,
                    normal_f64: row_normal.map(f64::from),
                    normal_cross_f64: row_cores[side].normal_cross.map(f64::from),
                });
            }
            start = end;
        }
    }
    assemble_normal_matrix(infos, core_row_vecs, &scratch.core_row_ranges, matrix);
    // IVP_Friction_Solver::normize_constraint_equ uses P_DOUBLE_EPS for
    // both scales (0x100361df and 0x1003622d read the constant at 0x10063480).
    let max_diagonal = (0..n).map(|i| matrix[i][i]).fold(0., f64::max);
    let scale = if max_diagonal > 1e-19 {
        div(load(1.), load(max_diagonal))
    } else {
        load(1.)
    };
    let max_desired = desired.iter().map(|v| v.abs()).fold(0., f64::max);
    let max_desired = if max_desired <= 1e-19 {
        1.
    } else {
        max_desired
    };
    let desired_scale = div_to_double(1., max_desired);
    let result_scale = scale.mul_to_double(max_desired);
    // Both normalization multipliers are positive or +0. The retail
    // FMUL/FSTP loops (0x10036285 and 0x100362aa) keep either sign of zero.
    matrix.normalize_and_index(scale);
    for v in desired.iter_mut() {
        if *v != 0. {
            *v = multiply_to_double(*v, desired_scale);
        }
    }
    if trace {
        eprintln!(
            "NORMAL_SYSTEM indices={indices:?} matrix={matrix:?} desired={desired:?} result_scale={result_scale} infos={infos:?}"
        );
    }
    // Try the preceding pressure solution before adding inactive rows. Solving
    // every closing row at once can turn a supported box into a singular system.
    let active = &mut scratch.active;
    active.clear();
    active.extend(
        (0..n).filter(|i| contacts[indices[*i]].friction.as_ref().unwrap().pull_since != 0),
    );
    // The Gaussian attempt includes nonzero counters. If it fails, the
    // unilateral solver only takes the leading negative counters (0x100362c0).
    let supported = indices
        .iter()
        .take_while(|&&i| importance(&contacts[i]) < 0)
        .count();
    let result = if let Some(result) = super::lcp::warm_pressures(
        matrix,
        desired,
        active,
        // 0x100360f8 reads contact+0x74, which was computed before the
        // matrix and has different rounding from its diagonal.
        |index| inverse_virtual_mass_normal(&infos[index].1),
        result_scale,
        gravity,
        &mut scratch.warm,
    ) {
        result
    } else {
        let Some(result) = super::lcp::incremental_pressures(
            matrix,
            desired,
            &active[..supported],
            &mut scratch.incremental,
        ) else {
            // On IVP_FAULT the retail skips factor_result_vec,
            // do_resulting_pushes and core commit (0x10036454–0x100364ad).
            return;
        };
        result
    };
    // delete_friction_distance removes a core as soon as its last row is
    // deleted. A pending system split can still link the remaining rows.
    // The buffers at core+0x74 and +0x84 receive each impulse in row order.
    if trace {
        eprintln!("NORMAL_RESULT result={result:?}");
    }
    let inv_psi_f64 = store_double(inverse_psi);
    let inv_psi_finite = inv_psi_f64.is_finite();
    for (index, (normal, cores, _, _)) in infos.iter().enumerate() {
        let impulse = multiply_to_double(result[index], result_scale);
        let c = &mut contacts[indices[index]];
        let state = c.friction.as_mut().unwrap();
        state.pull_since = if impulse > 0. {
            if state.pull_since >= 0 {
                -1
            } else {
                state.pull_since - 1
            }
        } else if impulse == 0. {
            0
        } else {
            let value = state.pull_since.max(0) + 1;
            if value > 9 { 0 } else { value }
        };
        let clamped = impulse.max(0.);
        state.pressure = if clamped == 0. && inv_psi_finite {
            (clamped * inv_psi_f64) as f32
        } else if inv_psi_finite && clamped.is_finite() {
            let p = clamped * inv_psi_f64;
            certify_single(p, p.abs() * (8. * f64::EPSILON) + f64::MIN_POSITIVE)
                .unwrap_or_else(|| store_single(mul(load(clamped), inverse_psi)))
        } else {
            store_single(mul(load(clamped), inverse_psi))
        };
        c.normal_impulse = impulse;
        // Inactive rows bypass the impulse application at 0x10036536.
        if impulse == 0. {
            continue;
        }
        for (side, core) in cores.iter().enumerate() {
            if core.fixed {
                continue;
            }
            let signed = if side == 0 { -impulse } else { impulse };
            let slot = scratch.core_slots[index][side] as usize;
            accumulate_normal_impulse_fields(
                core.second,
                core.inverse_mass,
                core.normal_cross,
                core.inverse_inertia,
                *normal,
                signed,
                &mut pressure_cores[slot].change,
            );
        }
    }
    // do_resulting_pushes has already updated the contact rows. The reject
    // path clears only the pending core changes (0x1003648b–0x100364ad).
    let accepted = pressure_energy_accepted(bodies, pressure_cores, order);
    // Both native branches clear every movable core's pending buffers
    // (0x10036f80, 0x10036fa0), even when its rows had zero pressure.
    for core in pressure_cores.iter().filter(|core| core.movable) {
        let body = bodies.get_mut(&core.id).unwrap();
        if accepted {
            let committed = core.change.added_to(body);
            body.velocity = committed.linear;
            if body.motion.core_angular().map(f32::to_bits) != committed.angular.map(f32::to_bits) {
                body.set_core_angular(committed.angular);
            }
        }
        body.motion.impact_velocity_change = [0.; 3];
        body.motion.impact_angular_change = [0.; 3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BodyParameters,
        world::{
            BodyDefinition, ContactKey, ContactRegion, Material, PhysicsWorld, Shape, WorldConfig,
        },
    };

    #[test]
    fn shared_spring_stores_the_cutoff_before_comparing() {
        let length = f32::from_bits(0x3a8c_db9a);
        let span = f32::from_bits(0x3ac0_686b);
        let square = mul_single(span, span);
        assert!(square <= SpringLimit::new(length, false).squared_cutoff);
        assert!(square > SpringLimit::new(length, true).squared_cutoff);
    }

    #[test]
    fn tangent_cutoff_compares_the_unspilled_impulse_limit() {
        let pressure = f32::from_bits(0x3839_e793);
        let friction = f32::from_bits(0x3f47_a69f);
        let duration = 0x3f9d_9fa7_5803_36d6;
        let limit = |bits| tangent_impulse_limit(pressure, friction, f64::from_bits(bits));
        assert_eq!(limit(duration - 1), None);
        assert_eq!(limit(duration), None);
        assert_eq!(
            limit(duration + 1).unwrap().to_bits(),
            f64::from(1e-6_f32).to_bits() + 1,
        );
    }

    #[test]
    fn point_pair_friction_matches_native_displacement_and_tangent_rounding() {
        let first = [-f64::from_bits(0x3c80_0010_0000_0000), 0., 0.];
        let second = [0.25 + 2.0_f64.powi(-26), 0., 0.];
        let (normal, gap, tangent) = point_pair_geometry(first, second);
        assert_eq!(normal, [1., 0., 0.]);
        assert_eq!(gap.to_bits(), 0.25_f32.to_bits());
        assert_eq!(
            ((second[0] - first[0]) as f32).to_bits(),
            0.25_f32.to_bits() + 1
        );
        assert_eq!(tangent.map(f32::to_bits), [0, (-1.0_f32).to_bits(), 0]);
    }

    #[test]
    fn face_friction_keeps_both_endpoints_of_a_directed_edge() {
        use super::super::collision::CollisionMesh;
        use std::sync::Arc;

        let vertices = [[0., 0., 0.], [1., 0., 0.], [0., 0., 1.]];
        let triangle = Triangle {
            vertices,
            feature: 0,
        };
        let mesh = Arc::new(CollisionMesh::new(&vertices, &[[0, 1, 2]]).unwrap());
        let center = [0.25, 0.25, 0.25];
        let origin = [0.; 3];
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, position, shape, fixed) in [
            (1, center, Shape::Sphere(0.25), false),
            (2, origin, Shape::TriangleMesh(mesh), true),
        ] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        position,
                        ..Default::default()
                    },
                    shape,
                    material: Material {
                        friction: 0.8,
                        elasticity: 0.2,
                    },
                    fixed,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let (sphere, mesh) = (world.body(1).unwrap(), world.body(2).unwrap());
        for (code, axis) in [(0, [1., 0., 0.]), (3, [0., 0., 1.])] {
            let entry = super::super::proximity::Feature::Face(code);
            let state = Friction::triangle(&triangle, mesh, sphere, [0., 1., 0.], 0., Some(entry));
            assert!(matches!(state.kind, SurfaceKind::Face));
            assert_eq!(state.tangent.raw, axis);
        }
    }

    #[test]
    fn sphere_vertex_friction_uses_the_native_point_pair_geometry() {
        use super::super::collision::CollisionMesh;
        use std::sync::Arc;

        let vertices = [[0., 0., 0.], [1., 0., 0.], [0., 0., 1.]];
        let triangle = Triangle {
            vertices,
            feature: 0,
        };
        let mesh = Arc::new(CollisionMesh::new(&vertices, &[[0, 1, 2]]).unwrap());
        let center = [-f64::from_bits(0x3c80_0010_0000_0000), 0., 0.];
        let origin = [0.25 + 2.0_f64.powi(-26), 0., 0.];
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, position, shape, fixed) in [
            (1, center, Shape::Sphere(0.25), false),
            (2, origin, Shape::TriangleMesh(mesh), true),
        ] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        position,
                        ..Default::default()
                    },
                    shape,
                    material: Material {
                        friction: 0.8,
                        elasticity: 0.2,
                    },
                    fixed,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let (sphere, mesh) = (world.body(1).unwrap(), world.body(2).unwrap());
        let state = Friction::triangle(&triangle, mesh, sphere, [-1., 0., 0.], 0., None);
        assert!(matches!(state.kind, SurfaceKind::Vertex));
        assert_eq!(state.separation.to_bits(), 0);
        let (normal, point) = state.surface_contact(sphere);
        assert_eq!(normal, [1., 0., 0.]);
        assert_eq!(point.map(f64::to_bits), [0.25_f64.to_bits() - 1, 0, 0]);
        assert_eq!(
            state.tangent.raw.map(f32::to_bits),
            [0, (-1.0_f32).to_bits(), 0]
        );
    }

    #[test]
    fn edge_contact_thresholds_match_the_native_geometry() {
        let identity = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let poses = [([0.; 3], identity); 2];
        let k = [[0.; 3], [2., 0., 0.]];
        let l = [[1., -1., 1e-21], [1., 1., 1e-21]];
        let (point, normal, tangent, gap, broken) = edge_contact(poses, [k, l], 0, true);
        assert_eq!(point, [1., 0., 0.]);
        assert_eq!(normal, [0., 0., -1.]);
        assert_eq!(tangent, [1., 0., 0.]);
        assert_eq!(gap.to_bits(), 0);
        assert!(!broken);

        let k = [[0.; 3], [1e-10, 0., 0.]];
        let l = [[5e-11, -1., 0.001], [5e-11, 1., 0.001]];
        let (point, normal, tangent, gap, broken) = edge_contact(poses, [k, l], 0, true);
        assert_eq!(point, [5e-11, 0., 0.]);
        assert_eq!(normal, [0., 0., -1.]);
        assert_eq!(tangent, [1e-10, 0., 0.]);
        assert_eq!(gap.to_bits(), 0.001_f32.to_bits());
        assert!(!broken);

        let k = [[0.; 3], [2., 0., 0.]];
        let l = [[0., 0., 1e-5], [2., 0., 1e-5]];
        let (point, normal, tangent, gap, broken) = edge_contact(poses, [k, l], 0, false);
        assert_eq!(point, [0.; 3]);
        assert_eq!(normal, [1., 0., 0.]);
        assert_eq!(tangent, [0., 1., 0.]);
        assert_eq!(gap.to_bits(), 0x3cbc_6a7f);
        assert!(broken);
    }

    #[test]
    fn point_edge_recheck_compares_the_unspilled_fraction() {
        let start = [0.; 3];
        let end = [5., 0., 0.];
        let point = [5., 1., 0.];
        // On this endpoint the native result is 1 + 2^-53, which
        // rounds back to one if stored before the comparison.
        let (normal, tangent, gap, broken) = point_edge_contact(point, start, end, true);
        assert_eq!((normal, tangent, gap), ([0., -1., 0.], [0., 0., 1.], 1.));
        assert!(broken);
        assert!(!point_edge_contact(point, start, end, false).3);

        let (normal, tangent, gap, broken) =
            point_edge_contact([1., -1., 1.], start, [3., 4., 5.], true);
        assert_eq!(
            normal.map(f32::to_bits),
            [0xbeed_b161, 0x3f4e_6ae1, 0xbebb_a6fb]
        );
        assert_eq!(
            tangent.map(f32::to_bits),
            [0x3f47_0908, 0x3e30_eb96, 0xbf1a_ce23]
        );
        assert_eq!(gap.to_bits(), 0x3fd1_8b87);
        assert!(!broken);
    }

    fn opposed_contacts(right: V, velocity: F) -> (PhysicsWorld, [Contact; 2]) {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, position) in [(1, [-2., 0., 0.]), (2, right), (3, [0.; 3])] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        position,
                        velocity: if id == 3 { velocity } else { [0.; 3] },
                        ..BodyParameters::default()
                    },
                    shape: Shape::Sphere(1.),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: id != 3,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        // Opposed contacts ask the same core to separate in both directions.
        let contacts = [1, 2].map(|id| Contact {
            key: ContactKey {
                a: id,
                b: 3,
                feature: 0,
                region: ContactRegion::Face,
            },
            point: [0.; 3],
            normal: [0.; 3],
            penetration: 0.,
            normal_impulse: 0.,
            friction_impulse: [0.; 3],
            first_seen: 0.,
            last_seen: 0.,
            target_velocity: 0.,
            friction: Some(Friction::spheres(&world.bodies[&3], &world.bodies[&id], 0.)),
            exact_convex_order: None,
        });
        world.core_vectors.connect(3, 1, &world.bodies);
        world.core_vectors.connect(3, 2, &world.bodies);
        (world, contacts)
    }

    #[test]
    fn failed_unilateral_pressure_leaves_contacts_and_core_unchanged() {
        let (mut world, mut contacts) = opposed_contacts([2., 0., 0.], [-0., 0.25, -0.]);
        for contact in &mut contacts {
            let friction = contact.friction.as_mut().unwrap();
            friction.pull_since = -2;
            friction.pressure = 1.25;
            contact.normal_impulse = 0.75;
        }
        world
            .bodies
            .get_mut(&3)
            .unwrap()
            .motion
            .impact_velocity_change = [0., 0., 0.125];
        let body = &world.bodies[&3];
        let velocity = body.velocity.map(f32::to_bits);
        let angular = body.motion.core_angular().map(f32::to_bits);
        let mut scratch = PressureScratch::default();
        solve_normal_system(
            &mut world.bodies,
            &mut contacts,
            &[0, 1],
            load(66.),
            9.81,
            &[],
            &world.core_vectors,
            &mut scratch,
        );
        assert!(
            super::super::lcp::incremental_pressures(
                &scratch.matrix,
                &scratch.desired,
                &[0, 1],
                &mut scratch.incremental,
            )
            .is_none()
        );
        for contact in &contacts {
            let state = contact.friction.as_ref().unwrap();
            assert_eq!(state.pull_since, -2);
            assert_eq!(state.pressure, 1.25);
            assert_eq!(contact.normal_impulse, 0.75);
        }
        let body = &world.bodies[&3];
        assert_eq!(body.velocity.map(f32::to_bits), velocity);
        assert_eq!(body.motion.core_angular().map(f32::to_bits), angular);
        assert_eq!(body.motion.impact_velocity_change, [0., 0., 0.125]);
    }

    #[test]
    fn spring_span_uses_the_native_spill_of_elapsed_time() {
        let (world, [mut contact, _]) = opposed_contacts([2., 0., 0.], [0., 1., 0.]);
        let state = contact.friction.as_mut().unwrap();
        state.last_time = 2.0_f64.powi(-54) + 2.0_f64.powi(-66);
        state.spans[0] = -3. * 2.0_f32.powi(-24);
        prepare(&world.bodies[&1], &world.bodies[&3], &mut contact, 1.);
        let state = contact.friction.unwrap();
        assert_eq!(state.last_time, 1.);
        // The DLL spills the elapsed time to 1.0 before subtracting it
        // from the tangent span, which rounds to the upper even magnitude.
        assert_eq!(state.spans[0].to_bits(), 0xbf80_0002);
    }

    #[test]
    fn excess_pressure_energy_discards_velocity_but_preserves_the_solved_contacts() {
        // Slightly rotate the opposing normal. The native solve accepts
        // the pressures, but their joint push exceeds the energy allowance.
        let cosine = 0.9998_f64;
        let sine = (1. - cosine * cosine).sqrt();
        let (mut world, mut contacts) = opposed_contacts([2. * cosine, -2. * sine, 0.], [0.; 3]);
        world
            .bodies
            .get_mut(&3)
            .unwrap()
            .motion
            .impact_angular_change = [0., 0., 0.125];
        solve_normal_system(
            &mut world.bodies,
            &mut contacts,
            &[0, 1],
            load(66.),
            9.81,
            &[],
            &world.core_vectors,
            &mut PressureScratch::default(),
        );
        for contact in contacts {
            let friction = contact.friction.unwrap();
            assert_eq!(friction.pull_since, -1);
            assert!(friction.pressure > 1.);
            assert!(contact.normal_impulse > 1.);
        }
        let body = &world.bodies[&3];
        assert_eq!(body.velocity.map(f32::to_bits), [0; 3]);
        assert_eq!(body.motion.core_angular().map(f32::to_bits), [0; 3]);
        assert_eq!(body.motion.impact_angular_change.map(f32::to_bits), [0; 3]);
    }

    #[test]
    fn pressure_energy_includes_and_commits_preexisting_core_changes() {
        let cosine = 0.9998_f64;
        let sine = (1. - cosine * cosine).sqrt();
        let (mut world, mut contacts) = opposed_contacts([2. * cosine, -2. * sine, 0.], [0.; 3]);
        let body = world.bodies.get_mut(&3).unwrap();
        // The positive Y pressure impulse reduces the speed of this core
        // when measured from its already queued negative Y velocity.
        body.motion.impact_velocity_change = [0., -4., 0.];
        body.motion.impact_angular_change = [0., 0., 0.125];
        solve_normal_system(
            &mut world.bodies,
            &mut contacts,
            &[0, 1],
            load(66.),
            9.81,
            &[],
            &world.core_vectors,
            &mut PressureScratch::default(),
        );
        let body = &world.bodies[&3];
        assert!((-4. < body.velocity[1]) && (body.velocity[1] < 0.));
        assert_eq!(body.motion.core_angular(), [0., 0., 0.125]);
        assert_eq!(body.motion.impact_velocity_change.map(f32::to_bits), [0; 3]);
        assert_eq!(body.motion.impact_angular_change.map(f32::to_bits), [0; 3]);
    }

    #[test]
    fn pressure_energy_at_the_threshold_checks_both_core_orders() {
        let (mut world, _) = opposed_contacts([2., 0., 0.], [0.; 3]);
        world.bodies.get_mut(&1).unwrap().mass = 2.;
        for (fixed_y, velocity, change, expected) in [
            (0., 15., 2., Some(false)),
            (8., 0., 12., None),
            (0., 17., -2., Some(true)),
        ] {
            // The fixed core contributes 2^60 or 2^60 + 64. The latter
            // case yields a different threshold branch when the DLL's
            // binary64 store rounds the fixed core before the second term.
            world.bodies.get_mut(&1).unwrap().velocity = [2.0_f32.powi(30), fixed_y, 0.];
            world.bodies.get_mut(&3).unwrap().velocity = [0., velocity, 0.];
            let cores = [
                PressureCore {
                    id: 1,
                    movable: false,
                    change: EnergyPush::default(),
                },
                PressureCore {
                    id: 3,
                    movable: true,
                    change: EnergyPush {
                        linear: [0., change, 0.],
                        angular: [0.; 3],
                    },
                },
            ];
            for ([a, b], accepted) in [
                ([3, 1], expected.unwrap_or(true)),
                ([1, 3], expected.unwrap_or(false)),
            ] {
                let mut order = super::super::friction_cores::CoreVectors::default();
                order.connect(a, b, &world.bodies);
                assert_eq!(
                    pressure_energy_accepted(&world.bodies, &cores, &order),
                    accepted
                );
            }
        }
    }

    #[test]
    fn singleton_second_side_matches_native_extended_speed_and_push() {
        let mut core = Core {
            matrix: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            point: [0.; 3],
            normal_cross: [1., 1., 0.],
            inverse_mass: 1.,
            inverse_inertia: [1.; 3],
            velocity: [0., -1., 0.],
            angular: [1., -2.0_f32.powi(-54), 0.],
            fixed: false,
            second: true,
        };
        let normal = [0., 1., 0.];
        let impulse = store_double(-core.closing(normal));
        assert_eq!(impulse, 2.0_f64.powi(-54));
        core.normal_push(normal, impulse);
        assert_eq!(core.angular[1].to_bits(), 0);

        // The native second side rounds the same value differently on X
        // and Y/Z because only Y and Z are stored to an intermediate f64.
        core.normal_cross = [0.; 3];
        core.velocity = [0.; 3];
        core.inverse_mass = 1.1;
        core.normal_push([1.; 3], f64::from_bits(0x3fed_1745_e3f7_897f));
        assert_eq!(
            core.velocity.map(f32::to_bits),
            [0x3f80_0001, 0x3f80_0000, 0x3f80_0000]
        );
    }

    #[test]
    fn separating_singleton_clears_pressure_without_pushing_the_cores() {
        let (mut world, [mut contact, _]) = opposed_contacts([2., 0., 0.], [1., -0., -0.]);
        let state = contact.friction.as_mut().unwrap();
        state.pressure = 1.;
        contact.normal_impulse = 1.;
        world.bodies.get_mut(&3).unwrap().sleeping = true;
        let (a, b) = super::super::body_pair_mut(&mut world.bodies, 1, 3);
        solve_normal(a, b, &mut contact, load(66.), None);
        assert_eq!(contact.normal_impulse.to_bits(), 0);
        assert_eq!(contact.friction.unwrap().pressure.to_bits(), 0);
        assert!(b.sleeping);
        assert_eq!(
            b.velocity.map(f32::to_bits),
            [1.0_f32.to_bits(), 0x8000_0000, 0x8000_0000]
        );
    }

    #[test]
    fn contact_lever_retains_the_extended_difference_until_projection() {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        world
            .insert(BodyDefinition {
                id: 1,
                body: BodyParameters {
                    position: [2.0_f64.powi(-55), 0., 0.],
                    ..BodyParameters::default()
                },
                shape: Shape::Sphere(1.),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let matrix = [[0.5, -h, 0.5], [0.5, h, 0.5], [-h, 0., h]];
        for second in [false, true] {
            let projected =
                Core::local_point(world.body(1).unwrap(), matrix, [1., -1., 0.], second);
            assert_eq!(projected[0].to_bits(), (-2.0_f32.powi(-56)).to_bits());
        }

        // Executing the two recalc_friction_s_vals branches gives a
        // nonzero Y anchor on the first side and zero on the second.
        world.bodies.get_mut(&1).unwrap().motion.core_position = [0.; 3];
        let matrix = [[1., 1., 0.], [1., 1., 1.], [1., 1., 0.]];
        let normal = [1., 2.0_f32.powi(-64), -1.];
        let first = Core::local_point(world.body(1).unwrap(), matrix, normal.map(f64::from), false);
        let second = Core::local_point(world.body(1).unwrap(), matrix, normal.map(f64::from), true);
        assert_eq!(first, [normal[1]; 3]);
        assert_eq!(
            second.map(f32::to_bits),
            [normal[1].to_bits(), 0, normal[1].to_bits()]
        );
        assert_eq!(
            Core::normal_lever(matrix, first, normal, false).map(f32::to_bits),
            [0x0020_0000, 0, 0x8020_0000],
        );
        assert_eq!(
            Core::normal_lever(matrix, second, normal, true).map(f32::to_bits),
            [0, 0x8020_0000, 0],
        );
    }

    #[test]
    fn normal_impulse_accumulation_matches_original_on_both_sides() {
        let normal = [0.57735026; 3];
        let core = Core {
            matrix: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            point: [0.; 3],
            normal_cross: [0.731, 0.842, -0.134],
            inverse_mass: 1.0 / 3.0,
            inverse_inertia: [0.31, 0.17, 0.28],
            velocity: [0.; 3],
            angular: [0.; 3],
            fixed: false,
            second: false,
        };
        let impulse = 0.6495190451388715;
        let mut first = EnergyPush {
            linear: [0.125; 3],
            angular: [0.1, -0.12, 0.01],
        };
        let mut second = EnergyPush {
            linear: [-0.125; 3],
            angular: [0.1, -0.12, 0.01],
        };
        accumulate_normal_impulse(&core, normal, -impulse, &mut first);
        accumulate_normal_impulse(
            &Core {
                second: true,
                ..core
            },
            normal,
            impulse,
            &mut second,
        );
        assert_eq!(first.linear.map(f32::to_bits), [0x22f6_4000; 3]);
        assert_eq!(
            first.angular.map(f32::to_bits),
            [0xbd41_47b1, 0xbe5a_155f, 0x3d0c_c783]
        );
        assert_eq!(second.linear.map(f32::to_bits), [0xa345_2000; 3]);
        assert_eq!(
            second.angular.map(f32::to_bits),
            [0x3e7d_1eb9, 0xbcdd_697d, 0xbc6b_6ff7]
        );
    }

    #[test]
    fn friction_basis_normalization_matches_original_length_limit() {
        let below = [1e-10_f32, -2e-10, 0.];
        assert_eq!(normalize(below).map(f32::to_bits), below.map(f32::to_bits));
        let above = [3e-10_f32, -2e-10, 0.];
        assert_eq!(
            normalize(above).map(f32::to_bits),
            [0x3f55013f, 0xbf0e00d5, 0]
        );
    }

    #[test]
    fn ball_ball_geometry_matches_original_pp_contact() {
        // Persistent inputs and recomputed PP geometry from the original
        // HS01 sphere collision. Temporary frame-end solver memory is not
        // used as the expected geometry.
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, position) in [
            (
                1,
                [-65.53092158694267, 21.86557068888452, -366.02839533145567],
            ),
            (
                2,
                [-62.306929233397405, 20.929847131042088, -363.83513412633266],
            ),
        ] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        position,
                        ..Default::default()
                    },
                    shape: Shape::Sphere(2.),
                    material: Material {
                        friction: 0.8,
                        elasticity: 0.2,
                    },
                    fixed: false,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let state = Friction::spheres(world.body(1).unwrap(), world.body(2).unwrap(), 0.);
        let (normal, point) = state.surface_contact(world.body(2).unwrap());
        assert_eq!(
            normal.map(f32::to_bits),
            [
                -0.8039880990982056_f32,
                0.23334752023220062,
                -0.5469479560852051
            ]
            .map(f32::to_bits)
        );
        assert_eq!(
            point.map(f64::to_bits),
            [
                -63.914905431593816_f64,
                21.39654217150649,
                -364.9290300385031
            ]
            .map(f64::to_bits)
        );
        assert_eq!(
            state.separation.to_bits(),
            0.010000228881835938_f32.to_bits()
        );
        assert_eq!(
            state.tangent.raw.map(f32::to_bits),
            [0.0_f32, -0.9197884798049927, -0.39241456985473633].map(f32::to_bits)
        );
    }

    #[test]
    fn point_face_friction_keeps_its_normal_when_the_point_crosses() {
        use super::super::polyhedron::{Closest, Feature};

        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let face = [[0., 0., 0.], [0., 0., 1.], [1., 0., 0.]];
        let mesh = std::sync::Arc::new(
            super::super::collision::CollisionMesh::new(&face, &[[0, 1, 2]]).unwrap(),
        );
        for (id, position) in [(1, [0.25, 0.02, 0.25]), (2, [0.; 3])] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        position,
                        ..Default::default()
                    },
                    shape: Shape::TriangleMesh(mesh.clone()),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: true,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let (point_body, face_body) = (world.body(1).unwrap(), world.body(2).unwrap());
        let query = Closest {
            a: Feature::Point([0.; 3]),
            b: Feature::Face(face),
            points: [point_body.origin(), [0.25, 0., 0.25]],
            distance: 0.02,
            first: 0,
            plane: Some([0., 1., 0.]),
        };
        let mut friction = Friction::polyhedron(point_body, face_body, query, 0.);
        let normal = friction.surface_contact(point_body).0;
        assert_eq!(normal, [0., -1., 0.]);
        assert_eq!(friction.separation, 0.02_f32);

        let mut crossed = point_body.clone();
        crossed.position[1] = -0.02;
        friction.update(&crossed, face_body, 0.01, false);
        assert_eq!(friction.surface_contact(&crossed).0, normal);
        assert_eq!(friction.separation, 0.);
        assert!(!friction.broken);
    }

    #[test]
    fn warm_pressure_uses_the_contacts_inverse_virtual_mass() {
        let cores = [(0.2, 0.4), (0.4, 1.1)].map(|(lever, inverse_mass)| Core {
            matrix: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            point: [0.; 3],
            normal_cross: [lever, 0., 0.],
            inverse_mass,
            inverse_inertia: [0.2, 0., 0.],
            velocity: [0.; 3],
            angular: [0.; 3],
            fixed: false,
            second: false,
        });
        let inverse = inverse_virtual_mass(&cores);
        assert_eq!(inverse.to_bits(), 0x3fc5_1eb8);
        let matrix = super::super::lcp::FlatMatrix::from_rows(&[vec![1.]]);
        let desired = [f64::from_bits(0x3fb0_9f95_9223_d663)];
        let mut scratch = super::super::lcp::WarmPressureScratch::default();
        let mut solve = |inverse| {
            super::super::lcp::warm_pressures(
                &matrix,
                &desired,
                &[0],
                |_| inverse,
                1.,
                10.,
                &mut scratch,
            )
            .is_some()
        };
        // The normalized Gaussian proposal fails with the value from
        // contact+0x74. The rounded pressure diagonal would accept it.
        assert!(!solve(inverse));
        assert!(solve(f32::from_bits(0x3fc5_1eb9)));
    }

    #[test]
    fn certified_friction_fast_paths_match_pc64_bit_for_bit() {
        let mut seed = 0x41c6_4e6d_1234_5679_u64;
        fn next_u64(seed: &mut u64) -> u64 {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        }
        fn next_f32(seed: &mut u64) -> f32 {
            let bits = next_u64(seed) as u32;
            let exp = 127 + ((bits >> 24) as i32 % 16) - 8;
            f32::from_bits((bits & 0x807f_ffff) | ((exp as u32) << 23))
        }
        fn next_f64(seed: &mut u64) -> f64 {
            let bits = next_u64(seed);
            let exp = 1023 + ((bits >> 55) as i32 % 32) - 16;
            f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | ((exp as u64) << 52))
        }
        for trial in 0..10_000 {
            let current = if trial % 2 == 0 {
                0.0
            } else {
                next_f64(&mut seed)
            };
            let translation = [
                next_f32(&mut seed),
                next_f32(&mut seed),
                next_f32(&mut seed),
            ];
            let row_normal = [
                next_f32(&mut seed),
                next_f32(&mut seed),
                next_f32(&mut seed),
            ];
            let rotation = [
                next_f32(&mut seed),
                next_f32(&mut seed),
                next_f32(&mut seed),
            ];
            let row_cross = [
                next_f32(&mut seed),
                next_f32(&mut seed),
                next_f32(&mut seed),
            ];
            let spill = trial % 2 == 0;
            let negate = trial % 3 == 0;
            let got = accumulate_normal_matrix_entry(
                current,
                translation,
                row_normal,
                rotation,
                row_cross,
                spill,
                negate,
            );
            let sign = if negate { load(-1.) } else { load(1.) };
            let rot = dot(rotation, row_cross);
            let rot = if spill { spill_double(rot) } else { rot };
            let expected = store_double(add(
                load(current),
                mul(add(dot(translation, row_normal), rot), sign),
            ));
            assert_eq!(got.to_bits(), expected.to_bits());

            // Verify surface_speed_fast against exact PC64 reference.
            let core = Core {
                matrix: std::array::from_fn(|_| {
                    [
                        next_f64(&mut seed),
                        next_f64(&mut seed),
                        next_f64(&mut seed),
                    ]
                }),
                point: [
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                ],
                normal_cross: [0.; 3],
                inverse_mass: 1.,
                inverse_inertia: [1.; 3],
                velocity: [
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                ],
                angular: [
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                    next_f32(&mut seed),
                ],
                fixed: false,
                second: false,
            };
            if let Some(fast_speed) = core.surface_speed_fast() {
                let c = cross(core.angular, core.point);
                let exact_speed: F = std::array::from_fn(|axis| {
                    let mut v = add(
                        add(
                            mul(c[2], load(core.matrix[axis][2])),
                            mul(c[1], load(core.matrix[axis][1])),
                        ),
                        mul(c[0], load(core.matrix[axis][0])),
                    );
                    if axis != 2 {
                        v = spill_single(v);
                    }
                    let v = add(v, f(core.velocity[axis]));
                    store_single(if axis == 2 { spill_double(v) } else { v })
                });
                assert_eq!(fast_speed.map(f32::to_bits), exact_speed.map(f32::to_bits));
            }
        }
    }

    #[test]
    fn certified_matrix_entry_and_edge_geometry_match_pc64_under_cancellation() {
        let mut seed = 0xfeed_face_cafe_babe_u64;
        fn next_u64(seed: &mut u64) -> u64 {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        }
        fn next_f32(seed: &mut u64) -> f32 {
            let bits = next_u64(seed) as u32;
            let exp = 127 + ((bits >> 24) as i32 % 16) - 8;
            f32::from_bits((bits & 0x807f_ffff) | ((exp as u32) << 23))
        }
        fn next_f64(seed: &mut u64) -> f64 {
            let bits = next_u64(seed);
            let exp = 1023 + ((bits >> 55) as i32 % 20) - 10;
            f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | ((exp as u64) << 52))
        }
        // Adversarial cancellation cases for accumulate_normal_matrix_entry_fast
        for trial in 0..5_000 {
            let t = [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)];
            let rn = if trial % 3 == 0 {
                // Near-orthogonal normal causing cancellation in t . rn
                [-t[1], t[0], 1e-6_f32 * next_f32(&mut seed)]
            } else {
                [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)]
            };
            let r = [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)];
            let rc = if trial % 4 == 0 {
                [-r[1], r[0], 0.0_f32]
            } else if trial % 4 == 1 {
                [0.0_f32; 3]
            } else {
                [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)]
            };
            let current = if trial % 2 == 0 { 0.0 } else { next_f64(&mut seed) };
            for spill in [false, true] {
                for negate in [false, true] {
                    let got = accumulate_normal_matrix_entry(current, t, rn, r, rc, spill, negate);
                    let sign = if negate { load(-1.) } else { load(1.) };
                    let rot = dot(r, rc);
                    let rot = if spill { spill_double(rot) } else { rot };
                    let expected = store_double(add(
                        load(current),
                        mul(add(dot(t, rn), rot), sign),
                    ));
                    assert_eq!(got.to_bits(), expected.to_bits());
                }
            }
        }
        // Edge fraction and interpolation fast paths vs PC64
        for _ in 0..2_000 {
            let area = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let e0 = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let e1 = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let pt = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            if let Some(got) = edge_fraction_fast(area, [e0, e1], pt) {
                let area_w = area.map(load);
                let start = dot_wide(area_w, e0.map(load));
                let end = dot_wide(area_w, e1.map(load));
                let expected = store_double(mul(
                    sub(start, dot_wide(area_w, pt.map(load))),
                    div(load(1.), sub(start, end)),
                ));
                assert_eq!(got.to_bits(), expected.to_bits());
            }
            let s = next_f64(&mut seed);
            if let Some(got) = edge_interpolate_fast([e0, e1], s) {
                let sw = load(s);
                let comp = sub(load(1.), sw);
                let expected: V = std::array::from_fn(|i| {
                    let a = mul(comp, load(e0[i]));
                    let b = mul(sw, load(e1[i]));
                    store_double(if i == 2 {
                        add(spill_double(a), spill_double(b))
                    } else {
                        add(a, b)
                    })
                });
                assert_eq!(got.map(f64::to_bits), expected.map(f64::to_bits));
            }
            // Point-face local point & separation
            let matrix = std::array::from_fn(|_| {
                [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)]
            });
            let got_lp = point_face_local_point(matrix, pt, e0);
            let off_w = std::array::from_fn::<_, 3, _>(|i| sub(load(pt[i]), load(e0[i])));
            let exp_lp: V = std::array::from_fn(|axis| {
                let [x, y, z] =
                    std::array::from_fn(|row| mul(load(matrix[row][axis]), off_w[row]));
                store_double(add(add(z, y), x))
            });
            assert_eq!(got_lp.map(f64::to_bits), exp_lp.map(f64::to_bits));

            let got_sep = point_face_separation(area, got_lp, e1);
            let [x, y, z] = std::array::from_fn(|i| mul(load(area[i]), load(e1[i])));
            let face_off = add(add(y, x), z);
            let exp_sep = store_single(sub(dot_double(area, got_lp), face_off)).max(0.);
            assert_eq!(got_sep.to_bits(), exp_sep.to_bits());
        }
        // Verify Reaction::new_fast + solve_tangent_2x2_fast matches exact Reaction::new + PC64
        for trial in 0..2_000 {
            let make_core = |seed: &mut u64, fixed: bool, second: bool| Core {
                matrix: std::array::from_fn(|_| {
                    [next_f64(seed), next_f64(seed), next_f64(seed)]
                }),
                point: [next_f32(seed), next_f32(seed), next_f32(seed)],
                normal_cross: [0.; 3],
                inverse_mass: if fixed { 0. } else { next_f32(seed).abs() + 0.1 },
                inverse_inertia: if fixed {
                    [0.; 3]
                } else {
                    [
                        next_f32(seed).abs() + 0.1,
                        next_f32(seed).abs() + 0.1,
                        next_f32(seed).abs() + 0.1,
                    ]
                },
                velocity: [next_f32(seed), next_f32(seed), next_f32(seed)],
                angular: [next_f32(seed), next_f32(seed), next_f32(seed)],
                fixed,
                second,
            };
            let cores = [
                make_core(&mut seed, false, false),
                make_core(&mut seed, trial % 2 == 0, true),
            ];
            let point = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let positions = [
                [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)],
                [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)],
            ];
            let axes = [
                [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)],
                [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)],
            ];
            if let Some((fast_r, m_err)) = Reaction::new_fast(&cores, point, positions, axes) {
                let exact_r = Reaction::new(&cores, point, positions, axes);
                assert_eq!(
                    fast_r.speed.map(f32::to_bits),
                    exact_r.speed.map(f32::to_bits)
                );
                assert_eq!(
                    fast_r.angular.map(|a| a.map(|b| b.map(f32::to_bits))),
                    exact_r.angular.map(|a| a.map(|b| b.map(f32::to_bits)))
                );
                assert!((fast_r.matrix[0][0] - exact_r.matrix[0][0]).abs() <= m_err[0]);
                assert!((fast_r.matrix[0][1] - exact_r.matrix[0][1]).abs() <= m_err[1]);
                assert!((fast_r.matrix[1][1] - exact_r.matrix[1][1]).abs() <= m_err[2]);
            }
        }
        // Verify NEON assemble_normal_column against exact PC64 reference
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::*;
            for trial in 0..1_000 {
                let t = [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)];
                let r = [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)];
                let rn = [
                    [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)],
                    if trial % 4 == 0 {
                        [-t[1], t[0], 0.0]
                    } else {
                        [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)]
                    },
                ];
                let rc = [
                    if trial % 3 == 0 {
                        [0.0; 3]
                    } else {
                        [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)]
                    },
                    [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)],
                ];
                let cur = [next_f64(&mut seed), next_f64(&mut seed)];
                let neg = [trial % 2 == 0, trial % 3 == 0];
                let t_f64 = t.map(f64::from);
                let r_f64 = r.map(f64::from);
                unsafe {
                    let cur_v = vld1q_f64(cur.as_ptr());
                    let t_v = [
                        vdupq_n_f64(t_f64[0]),
                        vdupq_n_f64(t_f64[1]),
                        vdupq_n_f64(t_f64[2]),
                    ];
                    let r_v = [
                        vdupq_n_f64(r_f64[0]),
                        vdupq_n_f64(r_f64[1]),
                        vdupq_n_f64(r_f64[2]),
                    ];
                    let rn_v = [
                        vld1q_f64([f64::from(rn[0][0]), f64::from(rn[1][0])].as_ptr()),
                        vld1q_f64([f64::from(rn[0][1]), f64::from(rn[1][1])].as_ptr()),
                        vld1q_f64([f64::from(rn[0][2]), f64::from(rn[1][2])].as_ptr()),
                    ];
                    let rc_v = [
                        vld1q_f64([f64::from(rc[0][0]), f64::from(rc[1][0])].as_ptr()),
                        vld1q_f64([f64::from(rc[0][1]), f64::from(rc[1][1])].as_ptr()),
                        vld1q_f64([f64::from(rc[0][2]), f64::from(rc[1][2])].as_ptr()),
                    ];
                    let neg_arr = [
                        if neg[0] { 1u64 << 63 } else { 0 },
                        if neg[1] { 1u64 << 63 } else { 0 },
                    ];
                    let neg_v = vld1q_u64(neg_arr.as_ptr());

                    let (out0, ok0) = accumulate_normal_pair_neon::<true, true>(
                        vdupq_n_f64(0.0),
                        t_v,
                        r_v,
                        rn_v,
                        rc_v,
                        neg_v,
                    );
                    let o0 = [vgetq_lane_f64::<0>(out0), vgetq_lane_f64::<1>(out0)];
                    let m0 = [vgetq_lane_u64::<0>(ok0), vgetq_lane_u64::<1>(ok0)];
                    for k in 0..2 {
                        if m0[k] != 0 {
                            let exp = accumulate_normal_matrix_entry_slow(
                                0.0, t, rn[k], r, rc[k], true, neg[k],
                            );
                            assert_eq!(o0[k].to_bits(), exp.to_bits());
                        }
                    }

                    let (out1, ok1) = accumulate_normal_pair_neon::<false, false>(
                        cur_v, t_v, r_v, rn_v, rc_v, neg_v,
                    );
                    let o1 = [vgetq_lane_f64::<0>(out1), vgetq_lane_f64::<1>(out1)];
                    let m1 = [vgetq_lane_u64::<0>(ok1), vgetq_lane_u64::<1>(ok1)];
                    for k in 0..2 {
                        if m1[k] != 0 {
                            let exp = accumulate_normal_matrix_entry_slow(
                                cur[k], t, rn[k], r, rc[k], false, neg[k],
                            );
                            assert_eq!(o1[k].to_bits(), exp.to_bits());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn certified_geometry_sqrt_and_systems_fast_paths_match_reference() {
        let mut seed = 0x51a7_c0de_1234_9876_u64;
        let next_u64 = |s: &mut u64| {
            *s ^= *s << 13;
            *s ^= *s >> 7;
            *s ^= *s << 17;
            *s
        };
        let next_f32 = |s: &mut u64| -> f32 {
            let bits = next_u64(s);
            let scale = 2.0_f32.powi(((bits >> 58) as i32) - 32);
            let frac = ((bits & 0x00ff_ffff) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
            frac * scale
        };
        let next_f64 = |s: &mut u64| -> f64 {
            let bits = next_u64(s);
            let scale = 2.0_f64.powi(((bits >> 58) as i32) - 32);
            let frac = ((bits & 0x00ff_ffff_ffff) as f64 / (1u64 << 48) as f64) * 2.0 - 1.0;
            frac * scale
        };

        // 1. normalize + impact::norm parity including edge cases around 1e-19 and signed zeros.
        let special_vecs: &[F] = &[
            [0.0, 0.0, 0.0],
            [-0.0, 0.0, -0.0],
            [1e-10, 0.0, 0.0],
            [3.1622776e-10, 0.0, 0.0],
            [3.1622778e-10, 0.0, 0.0],
            [-0.0, 1.0, -0.0],
            [0.0, 0.0, -4.0],
            [1e-20, 1e-20, 1e-20],
            [1e15, -1e15, 0.0],
        ];
        for &v in special_vecs {
            assert_eq!(normalize(v).map(f32::to_bits), normalize_slow(v).map(f32::to_bits));
            assert_eq!(
                super::super::impact::norm(v).map(f32::to_bits),
                normalize_slow(v).map(f32::to_bits)
            );
        }
        for _ in 0..1_500 {
            let v = [next_f32(&mut seed), next_f32(&mut seed), next_f32(&mut seed)];
            assert_eq!(normalize(v).map(f32::to_bits), normalize_slow(v).map(f32::to_bits));
            assert_eq!(
                super::super::impact::norm(v).map(f32::to_bits),
                normalize_slow(v).map(f32::to_bits)
            );
        }

        // 2. point_pair_geometry parity.
        for trial in 0..1_000 {
            let a = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let b = if trial % 10 == 0 {
                a
            } else if trial % 10 == 1 {
                [a[0] + 3.1622777e-10, a[1], a[2]]
            } else {
                [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)]
            };
            let fast = point_pair_geometry(a, b);
            let slow = point_pair_geometry_slow(a, b);
            assert_eq!(fast.0.map(f32::to_bits), slow.0.map(f32::to_bits));
            assert_eq!(fast.1.to_bits(), slow.1.to_bits());
            assert_eq!(fast.2.map(f32::to_bits), slow.2.map(f32::to_bits));
        }

        // 3. point_edge_contact parity.
        for trial in 0..1_000 {
            let a = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let b = [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)];
            let p = if trial % 8 == 0 {
                a
            } else if trial % 8 == 1 {
                b
            } else {
                [next_f64(&mut seed), next_f64(&mut seed), next_f64(&mut seed)]
            };
            let recheck = trial % 2 == 0;
            let fast = point_edge_contact(p, a, b, recheck);
            let edge = std::array::from_fn(|i| store_single(sub(load(b[i]), load(a[i]))));
            let offset = std::array::from_fn(|i| store_single(sub(load(p[i]), load(a[i]))));
            let perp = cross_store_single(edge, offset);
            let slow = point_edge_contact_slow(edge, offset, perp, recheck);
            assert_eq!(fast.0.map(f32::to_bits), slow.0.map(f32::to_bits));
            assert_eq!(fast.1.map(f32::to_bits), slow.1.map(f32::to_bits));
            assert_eq!(fast.2.to_bits(), slow.2.to_bits());
            assert_eq!(fast.3, slow.3);
        }

        // 4. systems & system_roots parity (small, unioned, pending splits, and >64 overflow).
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let fixed_id = 1u32;
        world
            .insert(BodyDefinition {
                id: fixed_id,
                body: BodyParameters::default(),
                shape: Shape::Sphere(1.0),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.,
                },
                fixed: true,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        let mut dyn_ids = Vec::new();
        for k in 2..=75u32 {
            world
                .insert(BodyDefinition {
                    id: k,
                    body: BodyParameters::default(),
                    shape: Shape::Sphere(0.5),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: false,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
            dyn_ids.push(k);
        }
        let make_contact = |a: u32, b: u32, feature: u64| Contact {
            key: ContactKey {
                a: a.min(b),
                b: a.max(b),
                region: ContactRegion::Face,
                feature,
            },
            point: [0.; 3],
            normal: [0., 1., 0.],
            penetration: 0.,
            normal_impulse: 0.,
            friction_impulse: [0.; 3],
            first_seen: 0.,
            last_seen: 0.,
            target_velocity: 0.,
            friction: None,
            exact_convex_order: None,
        };
        // Small unioned + duplicate pairs + pending split bridging disconnected body.
        let small_contacts = vec![
            make_contact(fixed_id, dyn_ids[0], 0),
            make_contact(fixed_id, dyn_ids[0], 1),
            make_contact(dyn_ids[1], dyn_ids[2], 0),
            make_contact(fixed_id, dyn_ids[2], 1),
            make_contact(fixed_id, dyn_ids[4], 0),
        ];
        let mut pending = std::collections::BTreeSet::new();
        pending.insert((dyn_ids[0], dyn_ids[3]));
        pending.insert((dyn_ids[2], dyn_ids[4]));
        let sys = systems(&world.bodies, small_contacts.iter(), &pending);
        assert_eq!(sys.total_rows, 5);
        assert_eq!(sys.owners[&dyn_ids[0]], dyn_ids[0]);
        assert_eq!(sys.owners[&dyn_ids[3]], dyn_ids[0]);
        assert_eq!(sys.row_count(dyn_ids[0]), 2);
        assert_eq!(sys.row_count(dyn_ids[3]), 2);
        assert_eq!(sys.owners[&dyn_ids[1]], dyn_ids[1]);
        assert_eq!(sys.owners[&dyn_ids[2]], dyn_ids[1]);
        assert_eq!(sys.owners[&dyn_ids[4]], dyn_ids[1]);
        assert_eq!(sys.row_count(dyn_ids[1]), 3);
        assert_eq!(sys.row_count(dyn_ids[4]), 3);
        assert_eq!(sys.row_count(fixed_id), 0);

        // Overflow (>64 dynamic bodies).
        let large_contacts: Vec<_> = dyn_ids
            .iter()
            .enumerate()
            .map(|(i, &id)| make_contact(fixed_id, id, i as u64))
            .collect();
        let empty = std::collections::BTreeSet::new();
        let large_sys = systems(&world.bodies, large_contacts.iter(), &empty);
        assert_eq!(large_sys.total_rows, dyn_ids.len());
        for &id in &dyn_ids {
            assert_eq!(large_sys.owners[&id], id);
            assert_eq!(large_sys.row_count(id), 1);
        }
    }
}
