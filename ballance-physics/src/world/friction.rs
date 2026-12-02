//! Persistent contact pressure and the two-dimensional friction spring.
//! Arithmetic follows Physics_RT's single-contact controllers; this state lives
//! with the contact, rather than being reset at each input or solver iteration.
use super::ccd::inverse_sqrt as inverse_sqrt_wide;
use super::{Body, Contact, ContactKey, collision::Triangle, math::*};
use crate::numerics::Extended as E;
use crate::numerics::{
    SplitExtended, add, add_single, certify_double_sum, certify_single, div_to_double,
    exact_mul_ok, load, load_single, mul, mul_single, multiply_to_double, spill_double,
    spill_single, square_root, store_double, store_single, sub, sub_double, sub_double_spilled,
    two_sum,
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
fn inverse_sqrt(square: f32) -> E {
    inverse_sqrt_wide(f(square), 3)
}
fn inverse_sqrt_double(square: f64) -> E {
    inverse_sqrt_wide(load(square), 4)
}
fn normalize(v: F) -> F {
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
            [first, cross(normal, first).map(store_single)]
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
    fn update(&mut self, sphere: &Body, mesh: &Body, time: f64, cache_result: bool) {
        if let Some(poly) = &mut self.poly {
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
                    let edge = super::math::sub(v[1], v[0]);
                    let local = poly.face_normal;
                    let (origin, matrix) = poses[face];
                    // p_calc_friction_qr_PF keeps the directed face normal
                    // when the point crosses the plane (0x1001ef73).
                    self.plane_normal = compact_vector(matrix, local, false);
                    self.tangent = ContactTangent::new(super::impact::project(
                        matrix,
                        edge.map(|v| v as f32),
                        false,
                    ));
                    let offset = std::array::from_fn::<_, 3, _>(|axis| {
                        sub(load(point[axis]), load(origin[axis]))
                    });
                    let local_point = std::array::from_fn(|axis| {
                        let [x, y, z] =
                            std::array::from_fn(|row| mul(load(matrix[row][axis]), offset[row]));
                        store_double(add(add(z, y), x))
                    });
                    let [x, y, z] =
                        std::array::from_fn(|axis| mul(load(local[axis]), load(v[0][axis])));
                    let face_offset = add(add(y, x), z);
                    // recalc_friction_s_vals clamps a negative gap to zero
                    // after updating the point and normal (0x1001fb31).
                    self.separation =
                        store_single(sub(dot_double(local, local_point), face_offset)).max(0.);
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
                    self.tangent =
                        ContactTangent::new(normalize(cross(axis, normal).map(store_single)));
                    self.separation = query.distance as f32;
                    query.points[usize::from(matches!(b, Feature::Point(_)))]
                }
            };
            poly.point = point;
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
                let raw = sub(
                    dot_double(self.plane_normal, sphere_origin),
                    dot_double(self.plane_normal, self.plane_point),
                );
                self.separation = (store_single(raw) - sphere.radius() as f32).max(0.);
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
        let radius = f(sphere.radius() as f32);
        let point =
            std::array::from_fn(|i| store_double(add(load(origin[i]), mul(f(normal[i]), radius))));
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
        let (kind, edge_index) = match feature {
            super::proximity::Feature::Vertex(i) => (SurfaceKind::Vertex, i % 3),
            super::proximity::Feature::Edge(i) => (SurfaceKind::Edge, i),
            super::proximity::Feature::Face(_) => (
                SurfaceKind::Face,
                entry
                    .map(|f| f.advance(triangle, center).edge() % 3)
                    .unwrap_or_else(|| {
                        super::proximity::Feature::Vertex(0)
                            .advance(triangle, center)
                            .edge()
                            % 3
                    }),
            ),
        };
        let (start, finish) = entry
            .map(|f| f.advance(triangle, center))
            .filter(|f| matches!(f, super::proximity::Feature::Edge(_)))
            .filter(|_| matches!(kind, SurfaceKind::Edge))
            .map(|f| f.edge_vertices())
            .filter(|&(a, b)| {
                (a == edge_index && b == (edge_index + 1) % 3)
                    || (b == edge_index && a == (edge_index + 1) % 3)
            })
            .unwrap_or((edge_index, (edge_index + 1) % 3));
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

fn point_pair_geometry(first: V, second: V) -> (F, f32, F) {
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
fn point_edge_contact(point: V, a: V, b: V, recheck: bool) -> (F, F, f32, bool) {
    // p_calc_friction_s_PK rounds the difference vectors to f32,
    // sums the edge square Z, Y, X and stores its inverse length as
    // f64 (0x1001f19c–0x1001f213).
    let edge = std::array::from_fn(|i| store_single(sub(load(b[i]), load(a[i]))));
    let offset = std::array::from_fn(|i| store_single(sub(load(point[i]), load(a[i]))));
    let square = |v: F| {
        add(
            add(mul_single(v[0], v[0]), mul_single(v[1], v[1])),
            mul_single(v[2], v[2]),
        )
    };
    let inverse = spill_double(inverse_sqrt_double(store_double(dot(edge, edge))));
    let perpendicular = cross(edge, offset).map(store_single);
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
    let normal = normalize(cross(edge, tangent).map(store_single));
    // There is no f64 store before the segment bounds test
    // (0x1001f347–0x1001f390).
    let broken = recheck && {
        let along = mul(dot(edge, offset), mul(inverse, inverse));
        !(along >= load(0.) && along <= load(1.))
    };
    (normal, tangent, store_single(distance), broken)
}

fn edge_contact(
    poses: [(V, M); 2],
    edges: [[V; 2]; 2],
    first: usize,
    recheck: bool,
) -> (V, V, F, f32, bool) {
    let world = |(origin, matrix): (V, M), edge: [V; 2]| {
        edge.map(|p| compact_vertex_world(origin, matrix, p).map(load))
    };
    let k = world(poses[first], edges[first]);
    let l = world(poses[1 - first], edges[1 - first]);
    let difference = |a: [E; 3], b: [E; 3]| std::array::from_fn(|i| spill_double(sub(a[i], b[i])));
    let squared_length = |v: [E; 3]| add(add(mul(v[0], v[0]), mul(v[1], v[1])), mul(v[2], v[2]));
    let normalize_edge = |[start, end]: [[E; 3]; 2]| {
        let direction = difference(end, start);
        let square = squared_length(direction);
        // fast_normize (0x1000dd50) leaves a short edge unchanged.
        if square < load(1e-19) || square.is_nan() {
            return direction;
        }
        let inverse = inverse_sqrt_wide(square, 3);
        direction.map(|v| spill_double(mul(v, inverse)))
    };
    let kv = normalize_edge(k);
    let lv = normalize_edge(l);
    let normal = cross_wide(kv, lv).map(spill_double);
    let square = dot_wide(normal, normal);
    if square <= load(1e-24) || square.is_nan() {
        // The parallel branch reads keeper_dist (0x1001f809). The
        // retail settings constructor initializes it to 0.023_f32.
        return (
            k[0].map(store_double),
            [1., 0., 0.],
            [0., 1., 0.],
            0.023,
            true,
        );
    }
    let ka = cross_wide(kv, normal).map(spill_double);
    let la = cross_wide(lv, normal).map(spill_double);
    let fraction = |area: [E; 3], edge: [[E; 3]; 2], point: [E; 3]| {
        let start = dot_wide(area, edge[0]);
        let end = dot_wide(area, edge[1]);
        spill_double(mul(
            sub(start, dot_wide(area, point)),
            div(load(1.), sub(start, end)),
        ))
    };
    let sl = fraction(ka, l, k[0]);
    let sk = fraction(la, k, l[0]);
    let interpolate = |edge: [[E; 3]; 2], s: E| {
        let complement = sub(load(1.), s);
        std::array::from_fn(|i| {
            let a = mul(complement, edge[0][i]);
            let b = mul(s, edge[1][i]);
            spill_double(if i == 2 {
                add(spill_double(a), spill_double(b))
            } else {
                add(a, b)
            })
        })
    };
    let pk = interpolate(k, sk);
    let pl = interpolate(l, sl);
    let delta = difference(pl, pk);
    let length = square_root(squared_length(delta));
    let (direction, gap) = if length > load(1e-19) {
        let inverse = div(load(1.), length);
        (
            delta.map(|v| store_single(mul(v, inverse))),
            store_single(length),
        )
    } else {
        // The small-gap branch reads the f64 normal square saved before
        // the parallel test and explicitly clears the gap (0x1001f704).
        let inverse = div(load(1.), square_root(spill_double(square)));
        (normal.map(|v| store_single(mul(v, inverse))), 0.)
    };
    let toward_a = direction.map(|v| f64::from(if first == 0 { -v } else { v }));
    let outside = |fraction: E| !(fraction >= load(0.) && fraction <= load(1.));
    let broken = recheck && (outside(sl) || outside(sk));
    (
        pk.map(store_double),
        toward_a,
        kv.map(store_single),
        gap,
        broken,
    )
}
#[derive(Debug)]
struct Core {
    matrix: M,
    point: F,
    normal_cross: F,
    inverse_mass: f32,
    inverse_inertia: F,
    velocity: F,
    angular: F,
    fixed: bool,
    second: bool,
}
impl Core {
    fn controller(body: &Body, second: bool) -> Self {
        // recalc_friction_s_vals branches around the contact calculations on
        // each fixed side (retail 0x1001fba4 and 0x1001fd7b).
        if body.fixed {
            return Self {
                matrix: [[0.; 3]; 3],
                point: [0.; 3],
                normal_cross: [0.; 3],
                inverse_mass: 0.,
                inverse_inertia: [0.; 3],
                velocity: [0.; 3],
                angular: [0.; 3],
                fixed: true,
                second,
            };
        }
        Self {
            matrix: body.motion.core_matrix(),
            point: [0.; 3],
            normal_cross: [0.; 3],
            inverse_mass: 1.0_f32 / body.mass,
            inverse_inertia: body.inverse_inertia.map(|v| v as f32),
            velocity: body.velocity,
            angular: body.motion.core_angular(),
            fixed: false,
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
        let mut rounded = [0.; 3];
        if (0..3).all(|axis| {
            let [x, y, z] = std::array::from_fn(|row| matrix[row][axis] * delta[row]);
            let sum = (x + y) + z;
            let error = (x.abs() + y.abs() + z.abs()) * (16. * f64::EPSILON) + f64::MIN_POSITIVE;
            rounded[axis] = sum as f32;
            sum.is_finite() && ((sum - error) as f32).to_bits() == ((sum + error) as f32).to_bits()
        }) {
            return rounded;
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
            let [x, y, z] = std::array::from_fn(|i| matrix[i][axis] * f64::from(normal[i]));
            ((x + y) + z, x.abs() + y.abs() + z.abs())
        };
        let round = |v: f64, magnitude: f64| {
            let bound = magnitude * (32. * f64::EPSILON) + 1e-100;
            (v.is_finite() && ((v - bound) as f32).to_bits() == ((v + bound) as f32).to_bits())
                .then_some(v as f32)
        };
        let rounded_projection = |axis| {
            let (v, magnitude) = projection(axis);
            if magnitude == 0. && (0..3).all(|i: usize| matrix[i][axis] == 0. || normal[i] == 0.) {
                return Some(v as f32);
            }
            round(v, magnitude)
        };
        if let (Some(ny), Some(nz)) = (rounded_projection(1), rounded_projection(2)) {
            let (nx, abs_x) = projection(0);
            let [px, py, pz] = point.map(f64::from);
            let (ny, nz) = (f64::from(ny), f64::from(nz));
            if let (Some(x), Some(y), Some(z)) = (
                round(nz * py - ny * pz, (nz * py).abs() + (ny * pz).abs()),
                round(nx * pz - nz * px, abs_x * pz.abs() + (nz * px).abs()),
                round(ny * px - nx * py, (ny * px).abs() + abs_x * py.abs()),
            ) {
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
    fn surface_speed(&self) -> F {
        if self.fixed {
            return [0.; 3];
        }
        if let Some(speed) = self.surface_speed_fast() {
            return speed;
        }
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
    fn surface_speed_fast(&self) -> Option<F> {
        let a = self.angular.map(f64::from);
        let p = self.point.map(f64::from);
        let p0a = a[1] * p[2];
        let p0b = a[2] * p[1];
        let c0 = p0a - p0b;
        let c0_err = (p0a.abs() + p0b.abs()) * (2. * f64::EPSILON);

        let p1a = a[2] * p[0];
        let p1b = a[0] * p[2];
        let c1 = p1a - p1b;
        let c1_err = (p1a.abs() + p1b.abs()) * (2. * f64::EPSILON);

        let p2a = a[0] * p[1];
        let p2b = a[1] * p[0];
        let c2_raw = p2a - p2b;
        let c2_f32 = certify_single(
            c2_raw,
            (p2a.abs() + p2b.abs()) * (8. * f64::EPSILON) + f64::MIN_POSITIVE,
        )?;
        let c2 = f64::from(c2_f32);

        let mut out = [0.0_f32; 3];
        for axis in 0..3 {
            let m = self.matrix[axis];
            let t2 = c2 * m[2];
            let t1 = c1 * m[1];
            let t0 = c0 * m[0];
            let dot_v = (t2 + t1) + t0;
            let dot_err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                + c1_err * m[1].abs()
                + c0_err * m[0].abs()
                + f64::MIN_POSITIVE;
            if axis != 2 {
                let spilled = certify_single(dot_v, dot_err)?;
                let vel = self.velocity[axis];
                if !vel.is_finite() {
                    return None;
                }
                out[axis] = add_single(spilled, vel);
            } else {
                let sum = dot_v + f64::from(self.velocity[2]);
                let total_err = dot_err + sum.abs() * (16. * f64::EPSILON);
                out[2] = certify_single(sum, total_err)?;
            }
        }
        Some(out)
    }
    fn closing(&self, normal: F) -> E {
        if self.fixed {
            load(0.)
        } else {
            // The singleton keeps both angular dot products in x87
            // (0x1001ae64–0x1001aeaa and 0x1001aec6–0x1001aee9).
            add(
                dot(self.angular, self.normal_cross),
                dot(self.velocity, normal),
            )
        }
    }
    fn normal_push(&mut self, normal: F, impulse: f64) {
        if self.fixed {
            return;
        }
        let hp = std::array::from_fn::<_, 3, _>(|i| self.normal_cross[i] * self.inverse_inertia[i]);
        let impulse = load(impulse);
        let translation = mul(impulse, f(self.inverse_mass));
        // The first side passes a double scale to add_multiple, while
        // the second keeps the scale in x87 and stores Y and Z to f64
        // between adding the velocity and writing f32 (0x1001aff2–0x1001b037).
        let translation = if self.second {
            translation
        } else {
            spill_double(translation)
        };
        for i in 0..3 {
            let angular = add(f(self.angular[i]), mul(f(hp[i]), impulse));
            self.angular[i] = store_single(if i == 2 {
                spill_double(angular)
            } else {
                angular
            });
            let velocity = add(f(self.velocity[i]), mul(f(normal[i]), translation));
            self.velocity[i] = store_single(if i == 2 || self.second && i == 1 {
                spill_double(velocity)
            } else {
                velocity
            });
        }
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

fn inverse_virtual_mass(cores: &[Core; 2]) -> f32 {
    // recalc_friction_s_vals writes the first contribution to the contact,
    // then adds the second and writes f32 again (0x1001fd33 and 0x1001ff1e).
    let first = store_single(cores[0].inverse_normal_mass());
    store_single(add(cores[1].inverse_normal_mass(), f(first)))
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
    if !exact_mul_ok(f64::from(factor), scale, p) {
        return None;
    }
    let sum = f64::from(value) + p;
    let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-49) + f64::MIN_POSITIVE;
    certify_single(sum, err)
}

#[inline]
fn certified_cross_projected(offset: F, axis: F, matrix: M) -> Option<(F, f64, f64, f64)> {
    let o = offset.map(f64::from);
    let a = axis.map(f64::from);
    let p0a = o[1] * a[2];
    let p0b = o[2] * a[1];
    let (r0, r0_e) = two_sum(p0a, -p0b);
    let r0_err = (p0a.abs() + p0b.abs()) * (2. * f64::EPSILON);

    let p1a = o[2] * a[0];
    let p1b = o[0] * a[2];
    let (r1, r1_e) = two_sum(p1a, -p1b);
    let r1_err = (p1a.abs() + p1b.abs()) * (2. * f64::EPSILON);

    let p2a = o[0] * a[1];
    let p2b = o[1] * a[0];
    let r2_raw = p2a - p2b;
    let r2_f32 = certify_single(
        r2_raw,
        (p2a.abs() + p2b.abs()) * (8. * f64::EPSILON) + f64::MIN_POSITIVE,
    )?;
    let r2 = f64::from(r2_f32);

    let mut out = [0.0_f32; 3];
    for i in 0..2 {
        let t2 = r2 * matrix[2][i];
        let t1 = r1 * matrix[1][i];
        let t0 = r0 * matrix[0][i];
        let val = (t2 + t1) + t0;
        let err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
            + r1_err * matrix[1][i].abs()
            + r0_err * matrix[0][i].abs()
            + f64::MIN_POSITIVE;
        out[i] = certify_single(val, err)?;
    }
    // Axis 2: compute compensated sum so k==0 can also certify `spill_double(proj2 * inv_inertia[2])`.
    let m22 = matrix[2][2];
    let m12 = matrix[1][2];
    let m02 = matrix[0][2];
    let t2 = r2 * m22;
    let t1 = r1 * m12;
    let t0 = r0 * m02;
    if !exact_mul_ok(r2, m22, t2) || !exact_mul_ok(r1, m12, t1) || !exact_mul_ok(r0, m02, t0) {
        return None;
    }
    let e2 = r2.mul_add(m22, -t2);
    let e1 = r1.mul_add(m12, -t1) + r1_e * m12;
    let e0 = r0.mul_add(m02, -t0) + r0_e * m02;
    let (s21, et21) = two_sum(t2, t1);
    let (proj2_s, et0) = two_sum(s21, t0);
    let proj2_e = (et21 + et0) + ((e2 + e1) + e0);
    let proj2_abs = t2.abs()
        + t1.abs()
        + t0.abs()
        + s21.abs()
        + proj2_s.abs()
        + (r1_e.abs() * m12.abs() + r0_e.abs() * m02.abs()) * 2.0_f64.powi(10);
    let err2 = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
        + r1_err * m12.abs()
        + r0_err * m02.abs()
        + f64::MIN_POSITIVE;
    out[2] = certify_single(proj2_s, err2)?;
    Some((out, proj2_s, proj2_e, proj2_abs))
}

#[inline]
fn certified_dot_f32(a: F, b: F) -> (f64, f64) {
    let p0 = f64::from(a[0]) * f64::from(b[0]);
    let p1 = f64::from(a[1]) * f64::from(b[1]);
    let p2 = f64::from(a[2]) * f64::from(b[2]);
    let (s21, e21) = two_sum(p2, p1);
    let (s, e0) = two_sum(s21, p0);
    (s, e21 + e0)
}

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
    if let Some(val) = accumulate_normal_matrix_entry_fast(
        current,
        translation,
        row_normal,
        rotation,
        row_normal_cross,
        spill_rotation,
        negate,
    ) {
        return val;
    }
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

#[inline]
fn accumulate_normal_matrix_entry_fast(
    current: f64,
    translation: F,
    row_normal: F,
    rotation: F,
    row_normal_cross: F,
    spill_rotation: bool,
    negate: bool,
) -> Option<f64> {
    if !current.is_finite() {
        return None;
    }
    let t0 = f64::from(translation[0]) * f64::from(row_normal[0]);
    let t1 = f64::from(translation[1]) * f64::from(row_normal[1]);
    let t2 = f64::from(translation[2]) * f64::from(row_normal[2]);
    let r0 = f64::from(rotation[0]) * f64::from(row_normal_cross[0]);
    let r1 = f64::from(rotation[1]) * f64::from(row_normal_cross[1]);
    let r2 = f64::from(rotation[2]) * f64::from(row_normal_cross[2]);

    let (t21, et1) = two_sum(t2, t1);
    let (t_s, et2) = two_sum(t21, t0);
    let t_err = et1 + et2;
    let t_abs = t0.abs() + t1.abs() + t2.abs();

    let (r21, er1) = two_sum(r2, r1);
    let (mut r_s, er2) = two_sum(r21, r0);
    let mut r_err = er1 + er2;
    let mut r_abs = r0.abs() + r1.abs() + r2.abs();

    if !t_abs.is_finite() || !r_abs.is_finite() {
        return None;
    }
    if spill_rotation {
        r_s = certify_double_sum(r_s, r_err, r_abs * 2.0_f64.powi(-59))?;
        r_err = 0.;
        r_abs = 0.;
    }
    let (mut term_s, e_tr) = two_sum(t_s, r_s);
    let mut term_err = e_tr + (t_err + r_err);
    if negate {
        term_s = -term_s;
        term_err = -term_err;
    }
    let (sum, tail) = if current == 0. {
        if current.to_bits() != 0 {
            return None;
        }
        (term_s, term_err)
    } else {
        let (s, e_c) = two_sum(current, term_s);
        (s, e_c + term_err)
    };
    let uncertainty = (t_abs + r_abs + term_s.abs() + sum.abs()) * 2.0_f64.powi(-58);
    certify_double_sum(sum, tail, uncertainty)
}

impl Reaction {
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
                let d = point[i] - positions[index][i];
                let err = (point[i].abs() + positions[index][i].abs()) * (8. * f64::EPSILON)
                    + f64::MIN_POSITIVE;
                certify_single(d, err)
                    .unwrap_or_else(|| store_single(sub(load(point[i]), load(positions[index][i]))))
            });
            let mut crosses = [[0.; 3]; 2];
            for k in 0..2 {
                let fast_proj = certified_cross_projected(offset, axes[k], core.matrix);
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
                            let iz_tail = proj2_s.mul_add(inv_iz, -iz_p) + proj2_e * inv_iz;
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
                        let e_t1 = t1_a.mul_add(c01, -t1);
                        let im = f64::from(core.inverse_mass);
                        let (s1, e1) = two_sum(t1, im);
                        let c02 = f64::from(crosses[0][2]);
                        let t2 = iz_f64 * c02;
                        if !exact_mul_ok(iz_f64, c02, t2) {
                            return None;
                        }
                        let e_t2 = iz_f64.mul_add(c02, -t2);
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
                        let (d_s, d_e) = certified_dot_f32(out.angular[index][1], crosses[0]);
                        let (sum, e_s) = two_sum(out.matrix[0][1], d_s);
                        let mag = out.matrix[0][1].abs()
                            + (f64::from(out.angular[index][1][0]) * f64::from(crosses[0][0]))
                                .abs()
                            + (f64::from(out.angular[index][1][1]) * f64::from(crosses[0][1]))
                                .abs()
                            + (f64::from(out.angular[index][1][2]) * f64::from(crosses[0][2]))
                                .abs()
                            + d_s.abs()
                            + sum.abs();
                        certify_double_sum(sum, d_e + e_s, mag * 2.0_f64.powi(-60))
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
                    certify_single(total, mag * (32. * f64::EPSILON) + f64::MIN_POSITIVE)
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
                    if let Some(v) =
                        certified_add_scaled_single(core.velocity[i], self.axes[k][i], scale)
                    {
                        core.velocity[i] = v;
                    } else {
                        let value = add(f(core.velocity[i]), mul(f(self.axes[k][i]), load(scale)));
                        core.velocity[i] =
                            store_single(if i == 2 { spill_double(value) } else { value });
                    }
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
                    if let Some(v) = certified_add_scaled_single(
                        core.angular[i],
                        self.angular[index][k][i],
                        impulse_f64,
                    ) {
                        core.angular[i] = v;
                    } else {
                        let value = add(
                            f(core.angular[i]),
                            mul_single(self.angular[index][k][i], impulse),
                        );
                        core.angular[i] =
                            store_single(if i != 0 { spill_double(value) } else { value });
                    }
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
    pub(super) fn find(rows: &[(ContactKey, Self)], key: ContactKey) -> Option<Self> {
        rows.binary_search_by_key(&key, |row| row.0)
            .ok()
            .map(|index| rows[index].1)
    }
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
    let cores = [
        Core::for_contact(sphere, point, false),
        Core::for_contact(mesh, point, true),
    ];
    let [first_speed, second_speed] = cores.each_ref().map(Core::surface_speed);
    let velocity = std::array::from_fn(|i| first_speed[i] - second_speed[i]);
    // recalc_friction_s_vals uses FSUB m64 followed by FSTP m64
    // (0x1001ff69–0x1001ff82) before advancing both spring spans.
    let elapsed = sub_double_spilled(time, state.last_time);
    state.last_time = time;
    for i in 0..2 {
        state.spans[i] = store_single(sub(f(state.spans[i]), mul(dot(velocity, axes[i]), elapsed)));
    }
    if state.inverse_worst_mass == 0. {
        state.inverse_worst_mass = inverse_worst_pair(&cores);
    }
    let energy = mul(f(state.pressure), sub(f(previous_gap), f(state.separation)));
    (
        energy,
        Some(ContactGeometry {
            normal,
            point,
            anchors: cores.each_ref().map(|core| core.point),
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
    let maximum = mul(mul_single(pressure, friction), load(dt));
    // FST m64 saves the limit for clipping, but the early check reads
    // the unspilled register (0x1001b09d–0x1001b0ae).
    (maximum >= f(1e-6)).then(|| store_double(maximum))
}

#[derive(Clone, Copy)]
pub(super) struct SpringLimit {
    length: f32,
    squared_cutoff: E,
}

impl SpringLimit {
    fn new(length: f32, shared: bool) -> Self {
        let cutoff = add(mul_single(length, length), f(1e-6));
        // The pair controller stores its cutoff once for all rows
        // (0x1001bc9d–0x1001bcab). The singleton keeps it in x87
        // through the comparison at 0x1001d7a0.
        let squared_cutoff = if shared { spill_single(cutoff) } else { cutoff };
        Self {
            length,
            squared_cutoff,
        }
    }
}

#[inline]
fn solve_tangent_2x2_fast(
    matrix: [[f64; 2]; 2],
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
    if !det.is_finite() || !det_mag.is_finite() {
        return None;
    }
    let det_sq = det * det;
    if det_sq < 0.99e-38 && det_mag * 2.0_f64.powi(-48) < 1e-21 {
        // Clearly below threshold 1e-38.
        if (det.abs() + det_mag * 2.0_f64.powi(-48)).powi(2) < 1e-38 {
            return Some(None);
        }
    }
    if det_sq < 1.01e-38 || det.abs() <= det_mag * 1e-4 {
        return None;
    }
    // Well-conditioned 2x2: relative error in det is <= 2^-37.
    let inv = 1. / det;
    let i00 = m11 * inv;
    let i01 = -m01 * inv;
    let i11 = inv * m00;
    if !i00.is_finite() || !i01.is_finite() || !i11.is_finite() {
        return None;
    }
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
    let imp0_err = ((i01 * bb).abs() + (i00 * aa).abs()) * 2.0_f64.powi(-34)
        + (i01.abs() * bb_err + i00.abs() * aa_err) * 2.
        + f64::MIN_POSITIVE;
    let imp1_err = ((i11 * bb).abs() + (i01 * aa).abs()) * 2.0_f64.powi(-34)
        + (i11.abs() * bb_err + i01.abs() * aa_err) * 2.
        + f64::MIN_POSITIVE;
    let impulses = [
        certify_single(imp0, imp0_err)?,
        certify_single(imp1, imp1_err)?,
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
    if square > max_sq {
        // Native uses inverse_sqrt(store_single(square), 3) which has ~2^-23
        // Newton precision starting from the f32 seed; keep the exact path when
        // clipping to avoid any subtle seed-rounding discrepancy.
        return None;
    }
    let spring_sq = s0 * s0 + s1 * s1;
    let radicand = spring_sq * ((dt * dt) * square);
    if !(radicand >= 0. && radicand.is_finite()) {
        return None;
    }
    let energy = 0.5 * radicand.sqrt();
    let e_err = energy * 2.0_f64.powi(-42) + f64::MIN_POSITIVE;
    let new_old_energy = if radicand == 0. {
        0.0_f32
    } else {
        certify_single(energy, e_err)?
    };
    let diff = energy - f64::from(old_energy);
    let diff_err = (energy + f64::from(old_energy).abs()) * 2.0_f64.powi(-42) + f64::MIN_POSITIVE;
    let energy_change = if radicand == 0. && old_energy == 0. {
        0.0_f32
    } else {
        certify_single(diff, diff_err)?
    };
    Some(Some((impulses, energy_change, new_old_energy)))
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
    let mut cores = [
        Core::controller(sphere, false),
        Core::controller(mesh, true),
    ];
    let friction = sphere.material.friction * mesh.material.friction;
    let spring = pair_spring.unwrap_or_else(|| {
        let length = store_single(mul(
            mul(
                mul(
                    mul_single(state.inverse_worst_mass, state.pressure),
                    f(friction),
                ),
                load(dt),
            ),
            load(dt),
        ));
        SpringLimit::new(length, false)
    });
    let square = add(
        mul_single(state.spans[0], state.spans[0]),
        mul_single(state.spans[1], state.spans[1]),
    );
    if square > spring.squared_cutoff {
        state.check_geometry = true;
        let factor = mul(f(spring.length), inverse_sqrt(store_single(square)));
        state.spans = state.spans.map(|v| store_single(mul(f(v), factor)));
    }
    if let Some(maximum) = tangent_impulse_limit(state.pressure, friction, dt) {
        let reaction = Reaction::new(
            &cores,
            point,
            [sphere.motion.core_position, mesh.motion.core_position],
            axes,
        );
        let trace = super::trace::settings()
            .normal
            .is_some_and(|time| state.last_time >= time && state.last_time < time + 0.001);
        let fast_solved = if !trace {
            solve_tangent_2x2_fast(
                reaction.matrix,
                reaction.speed,
                state.spans,
                state.old_energy,
                inverse_psi,
                maximum,
                dt,
            )
        } else {
            None
        };
        if let Some(outcome) = fast_solved {
            if let Some((impulses, energy_change, old_energy)) = outcome {
                reaction.apply(&mut cores, impulses);
                state.energy_change = energy_change;
                state.old_energy = old_energy;
            }
        } else {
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
                        contact.key.feature,
                        [sphere.position, mesh.position],
                        state.spans,
                        state.pressure
                    );
                }
                reaction.apply(&mut cores, impulses);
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
fn pressure_geometry(
    state: &Friction,
    first: &Body,
    second: &Body,
    cached: Option<ContactGeometry>,
) -> (F, [Core; 2]) {
    let (normal, point) =
        cached.map_or_else(|| state.surface_contact(first), |g| (g.normal, g.point));
    let bodies = [first, second];
    let cores = std::array::from_fn(|side| {
        let body = bodies[side];
        let second = side == 1;
        let mut core = Core::controller(body, second);
        if !core.fixed {
            core.point = cached.map_or_else(
                || Core::local_point(body, core.matrix, point, second),
                |g| g.anchors[side],
            );
            core.normal_cross = Core::normal_lever(core.matrix, core.point, normal, second);
        }
        core
    });
    (normal, cores)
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
    let (normal, mut cores) = pressure_geometry(state, sphere, mesh, geometry);
    let gap = state.gap(sphere);
    let inverse = inverse_virtual_mass(&cores);
    let mass = if inverse > 1e-12 {
        1.0_f32 / inverse
    } else {
        0.
    };
    // Retail static_friction_single stores core 0's closing speed without
    // popping x87 ST(0). A fixed second side keeps that extended value alive;
    // a dynamic second side reloads the double before subtracting its speed.
    let closing = if cores[1].fixed {
        cores[0].closing(normal)
    } else {
        sub(
            spill_double(cores[0].closing(normal)),
            cores[1].closing(normal),
        )
    };
    let desired = sub(f(0.02), f(gap));
    let desired = if desired < load(0.) {
        mul(desired, f(20.))
    } else {
        desired
    };
    let speed = add(desired, closing);
    let impulse = store_double(mul(speed, f(mass)));
    // 0x1001af28 skips both pushes for nonpositive and unordered impulses.
    if !matches!(impulse.partial_cmp(&0.), Some(std::cmp::Ordering::Greater)) {
        state.pressure = 0.;
        contact.normal_impulse = 0.;
        return;
    }
    state.pressure = store_single(mul(load(impulse), inverse_psi));
    cores[0].normal_push(normal, -impulse);
    cores[1].normal_push(normal, impulse);
    for (body, core) in [(sphere, &cores[0]), (mesh, &cores[1])] {
        if core.fixed {
            continue;
        }
        body.velocity = core.velocity;
        body.set_core_angular(core.angular);
        body.sleeping = false;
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
    pending: &mut std::collections::BTreeMap<u32, EnergyPush>,
) {
    if fast {
        return;
    }
    // Retail reads env+0x148, stores the damped f32 accumulator and passes
    // the positive ordered amount as f64 (0x1001ccd9–0x1001ccfa). The
    // environment widens its f32 coefficient, so the product is exact in f64.
    let amount = mul_single(state.integrated, damping);
    state.integrated = store_single(amount);
    if amount.partial_cmp(&load(0.)) != Some(std::cmp::Ordering::Greater) {
        return;
    }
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
/// Identify the controller that owns each movable core until the static
/// controller has solved pressure and processed its pending splits.
pub(super) fn system_roots(
    bodies: &super::BodyMap,
    links: impl IntoIterator<Item = (u32, u32)>,
) -> super::FastMap<u32, u32> {
    fn root(parent: &super::FastMap<u32, u32>, mut id: u32) -> u32 {
        while parent[&id] != id {
            id = parent[&id];
        }
        id
    }
    let mut parent = super::FastMap::default();
    let mut previous = None;
    for (a, b) in links {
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
            let a = root(&parent, a);
            let b = root(&parent, b);
            parent.insert(a.max(b), a.min(b));
        }
    }
    parent.keys().map(|&id| (id, root(&parent, id))).collect()
}

#[derive(Clone)]
pub(super) struct FrictionSystems {
    pub owners: super::FastMap<u32, u32>,
    rows_by_owner: super::FastMap<u32, usize>,
    pub total_rows: usize,
}

impl FrictionSystems {
    pub fn row_count(&self, core: u32) -> usize {
        self.owners
            .get(&core)
            .and_then(|owner| self.rows_by_owner.get(owner))
            .copied()
            .unwrap_or(0)
    }
}

/// Count the actual contact rows. A deleted row can still link its cores
/// until the static controller reaches the union-find step (0x1001d71e).
pub(super) fn systems<'a>(
    bodies: &super::BodyMap,
    contacts: impl Iterator<Item = &'a Contact>,
    pending_splits: &std::collections::BTreeSet<(u32, u32)>,
) -> FrictionSystems {
    let pairs = contacts.map(|c| (c.key.a, c.key.b)).collect::<Vec<_>>();
    let owners = system_roots(bodies, pairs.iter().chain(pending_splits).copied());
    let total_rows = pairs.len();
    let mut rows_by_owner = super::FastMap::<u32, usize>::default();
    for (a, b) in pairs {
        if let Some(owner) = owners.get(&a).or_else(|| owners.get(&b)) {
            *rows_by_owner.entry(*owner).or_default() += 1;
        }
    }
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

fn accumulate_normal_impulse(core: &Core, normal: F, impulse: f64, change: &mut EnergyPush) {
    let trans_f64 = impulse * f64::from(core.inverse_mass);
    let trans_ok = exact_mul_ok(impulse, f64::from(core.inverse_mass), trans_f64);
    let mut wide_cache = None;
    for axis in 0..3 {
        let lin_fast = if trans_ok {
            let p = f64::from(normal[axis]) * trans_f64;
            let sum = f64::from(change.linear[axis]) + p;
            let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-48) + f64::MIN_POSITIVE;
            certify_single(sum, err)
        } else {
            None
        };
        if let Some(v) = lin_fast {
            change.linear[axis] = v;
        } else {
            let (_, translation) = *wide_cache.get_or_insert_with(|| {
                let imp = load(impulse);
                let t = mul(imp, f(core.inverse_mass));
                (imp, if core.second { t } else { spill_double(t) })
            });
            let linear = add(f(change.linear[axis]), mul(f(normal[axis]), translation));
            let linear = if axis == 2 || (core.second && axis == 1) {
                spill_double(linear)
            } else {
                linear
            };
            change.linear[axis] = store_single(linear);
        }

        let lever_f64 = if core.second && axis == 0 {
            f64::from(core.normal_cross[axis]) * f64::from(core.inverse_inertia[axis])
        } else {
            f64::from(core.normal_cross[axis] * core.inverse_inertia[axis])
        };
        let ang_fast = if lever_f64.is_finite() && impulse.is_finite() {
            let p = lever_f64 * impulse;
            if exact_mul_ok(lever_f64, impulse, p) {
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
                let t = mul(imp, f(core.inverse_mass));
                (imp, if core.second { t } else { spill_double(t) })
            });
            let lever = mul_single(core.normal_cross[axis], core.inverse_inertia[axis]);
            let lever = if core.second && axis == 0 {
                lever
            } else {
                spill_single(lever)
            };
            let angular = add(f(change.angular[axis]), mul(lever, imp));
            change.angular[axis] = store_single(if !core.second && axis == 2 {
                spill_double(angular)
            } else {
                angular
            });
        }
    }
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

type PressureRow = (F, [Core; 2], f32, [u32; 2]);

#[derive(Default)]
pub(super) struct PressureScratch {
    pub(super) row_order: Vec<(i32, usize, usize)>,
    pub(super) row_slots: Vec<usize>,
    indices: Vec<usize>,
    rows: Vec<PressureRow>,
    matrix: super::lcp::FlatMatrix,
    desired: Vec<f64>,
    rows_by_core: Vec<(u32, usize, usize)>,
    core_row_ranges: Vec<[std::ops::Range<usize>; 2]>,
    cores: Vec<PressureCore>,
    active: Vec<usize>,
    warm: super::lcp::WarmPressureScratch,
    incremental: super::lcp::IncrementalPressureScratch,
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
    scratch.rows.extend(indices.iter().map(|i| {
        let state = contacts[*i].friction.as_ref().unwrap();
        let sphere = &bodies[&state.body_id()];
        let other = if contacts[*i].key.a == sphere.id {
            contacts[*i].key.b
        } else {
            contacts[*i].key.a
        };
        let mesh = &bodies[&other];
        let cached = ContactGeometry::find(geometry, contacts[*i].key);
        let (normal, cores) = pressure_geometry(state, sphere, mesh, cached);
        (normal, cores, state.gap(sphere), [sphere.id, mesh.id])
    }));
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
                let (ang_s, ang_e) = certified_dot_f32(core.angular, core.normal_cross);
                let ang_abs = (f64::from(core.angular[0]) * f64::from(core.normal_cross[0])).abs()
                    + (f64::from(core.angular[1]) * f64::from(core.normal_cross[1])).abs()
                    + (f64::from(core.angular[2]) * f64::from(core.normal_cross[2])).abs();
                let ang = if ang_s == 0. && ang_e == 0. {
                    0.0
                } else {
                    certify_double_sum(ang_s, ang_e, ang_abs * 2.0_f64.powi(-59))?
                };
                let (vel_s, vel_e) = certified_dot_f32(core.velocity, *normal);
                let vel_abs = (f64::from(core.velocity[0]) * f64::from(normal[0])).abs()
                    + (f64::from(core.velocity[1]) * f64::from(normal[1])).abs()
                    + (f64::from(core.velocity[2]) * f64::from(normal[2])).abs();
                let (spd_s, e_va) = two_sum(vel_s, ang);
                let spd_e = vel_e + e_va;
                let (sum, tail) = if side == 0 {
                    (spd_s, spd_e)
                } else {
                    let (s, e_c) = two_sum(closing, -spd_s);
                    (s, e_c - spd_e)
                };
                let unc = (vel_abs + ang.abs() + spd_s.abs() + sum.abs()) * 2.0_f64.powi(-58);
                closing = if sum == 0. && tail == 0. && vel_abs == 0. && ang == 0. {
                    0.0
                } else {
                    certify_double_sum(sum, tail, unc)?
                };
            }
            let off_val = f64::from(0.02_f32) - f64::from(*gap);
            if !off_val.is_finite() {
                return None;
            }
            let (off_s, off_e) = two_sum(f64::from(0.02_f32), -f64::from(*gap));
            let (term_s, term_e, term_abs) = if off_val < -1e-12 {
                let p = off_s * f64::from(20.0_f32);
                if !exact_mul_ok(off_s, f64::from(20.0_f32), p) {
                    return None;
                }
                let ep = off_s.mul_add(f64::from(20.0_f32), -p) + off_e * f64::from(20.0_f32);
                (p, ep, p.abs())
            } else if off_val > 1e-12 {
                (off_s, off_e, off_s.abs())
            } else {
                return None;
            };
            let (sum, e_s) = two_sum(closing, term_s);
            let tail = e_s + term_e;
            let unc = (closing.abs() + term_abs + sum.abs()) * 2.0_f64.powi(-58);
            certify_double_sum(sum, tail, unc)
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
    let rows_by_core = &mut scratch.rows_by_core;
    rows_by_core.clear();
    for (row, (_, cores, _, ids)) in infos.iter().enumerate() {
        for (side, &id) in ids.iter().enumerate() {
            if !cores[side].fixed {
                rows_by_core.push((id, row, side));
            }
        }
    }
    rows_by_core.sort_unstable();
    scratch.core_row_ranges.resize_with(n, || [0..0, 0..0]);
    let mut start = 0;
    for group in rows_by_core.chunk_by(|a, b| a.0 == b.0) {
        let end = start + group.len();
        for &(_, row, side) in group {
            scratch.core_row_ranges[row][side] = start..end;
        }
        start = end;
    }
    for (column, (normal, cores, _, _)) in infos.iter().enumerate() {
        for side in 0..2 {
            let core = &cores[side];
            if core.fixed {
                continue;
            }
            let rotation =
                std::array::from_fn(|axis| core.normal_cross[axis] * core.inverse_inertia[axis]);
            let translation = normal.map(|v| v * core.inverse_mass);
            for &(_, row, row_side) in &rows_by_core[scratch.core_row_ranges[column][side].clone()]
            {
                let (row_normal, row_cores, _, _) = &infos[row];
                let row_core = &row_cores[row_side];
                matrix[row][column] = accumulate_normal_matrix_entry(
                    matrix[row][column],
                    translation,
                    *row_normal,
                    rotation,
                    row_core.normal_cross,
                    side == 0,
                    side != row_side,
                );
            }
        }
    }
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
    let scale_split = SplitExtended::new(scale);
    let result_scale = scale_split.mul_to_double(max_desired);
    // Both normalization multipliers are positive or +0. The retail
    // FMUL/FSTP loops (0x10036285 and 0x100362aa) keep either sign of zero.
    matrix.normalize_and_index(scale_split);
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
        |index| inverse_virtual_mass(&infos[index].1),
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
    let pressure_cores = &mut scratch.cores;
    pressure_cores.clear();
    pressure_cores.extend(rows_by_core.chunk_by(|a, b| a.0 == b.0).map(|rows| {
        let id = rows[0].0;
        let body = &bodies[&id];
        PressureCore {
            id,
            movable: !body.fixed,
            change: EnergyPush::pending(body),
        }
    }));
    if trace {
        eprintln!("NORMAL_RESULT result={result:?}");
    }
    for (index, (normal, cores, _, ids)) in infos.iter().enumerate() {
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
        state.pressure = store_single(mul(load(impulse.max(0.)), inverse_psi));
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
            let slot = pressure_cores
                .binary_search_by_key(&ids[side], |core| core.id)
                .unwrap();
            accumulate_normal_impulse(core, *normal, signed, &mut pressure_cores[slot].change);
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
}
