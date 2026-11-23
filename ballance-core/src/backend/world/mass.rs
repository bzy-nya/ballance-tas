//! Construction-time surface moments and the original inertia convention.
use super::{Shape, math::*};
use crate::backend::numerics::{load, square_root, store_double, store_single};
use crate::backend::numerics::Extended as E;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};
fn add(a: E, b: E) -> E {
    a + b
}
fn sub(a: E, b: E) -> E {
    a - b
}
fn mul(a: E, b: E) -> E {
    a * b
}
fn div(a: E, b: E) -> E {
    a / b
}
fn integration_leaves(shape: &Shape) -> Vec<&Shape> {
    let mut leaves = Vec::new();
    shape.leaves(&mut leaves);
    if leaves.len() > 1 && leaves.iter().all(|leaf| matches!(leaf, Shape::Convex(_))) {
        // get_all_ledges (0x10020430) gathers the terminal ledges left to right.
        // The centroid and projection integrators (0x1003baf0, 0x1003bb20)
        // read the resulting vector from its last entry to its first.
        return super::ledge_order::compact_ledge_order(
            leaves.iter().map(|leaf| leaf.local_bounds()),
        )
        .into_iter()
        .rev()
        .map(|index| leaves[index])
        .collect();
    }
    leaves.reverse();
    leaves
}
/// Construction-time moments reconstructed from retail Physics_RT
/// 0x1003b8e0 (centroid) and 0x1003b550/0x1003bb20 (axis projections).
/// The surface manager integrates float-transformed vertices. Tetrahedral
/// volume moments give the same real-number answer, but different float bits.
fn triangles(shape: &Shape) -> Vec<super::collision::Triangle> {
    let mut faces = Vec::new();
    for leaf in integration_leaves(shape) {
        let (Shape::Convex(mesh) | Shape::TriangleMesh(mesh)) = leaf else {
            continue;
        };
        let mut ordered = mesh.triangles().to_vec();
        ordered.sort_by_key(|t| t.feature);
        faces.extend(ordered);
    }
    faces
}
fn double(v: E) -> E {
    load(store_double(v))
}
fn single(v: E) -> E {
    load(f64::from(store_single(v)))
}
fn centroid(faces: &[super::collision::Triangle]) -> Option<V> {
    let mut moment = [0_f32; 3];
    let mut volume = 0.;
    for face in faces {
        let [a, b, c] = face.vertices.map(|p| p.map(load));
        let u = std::array::from_fn::<_, 3, _>(|i| double(sub(c[i], a[i])));
        let v = std::array::from_fn::<_, 3, _>(|i| double(sub(b[i], a[i])));
        let mut n = std::array::from_fn::<_, 3, _>(|i| {
            sub(
                mul(v[(i + 1) % 3], u[(i + 2) % 3]),
                mul(v[(i + 2) % 3], u[(i + 1) % 3]),
            )
        });
        n[0] = single(n[0]);
        n[1] = single(n[1]);
        let det = add(add(mul(n[0], a[0]), mul(n[2], a[2])), mul(n[1], a[1]));
        volume = store_double(add(load(volume), det));
        let weight = mul(det, load(0.25));
        for i in 0..3 {
            let first = add(mul(a[i], weight), load(f64::from(moment[i])));
            // The first Y sum is stored as a double and stays on the FPU
            // stack across the float write; the next vertex reuses it.
            let first = if i == 1 { double(first) } else { single(first) };
            let second = single(add(mul(b[i], weight), first));
            moment[i] = store_single(add(mul(c[i], weight), second));
        }
    }
    (volume.abs() > 1e-12)
        .then(|| moment.map(|v| store_double(div(load(f64::from(v)), load(volume)))))
}
fn projected_variances(faces: &[super::collision::Triangle], center: V) -> V {
    // Each axis accumulates faces in the original order and uses the same
    // stores. The normal and centered edge lengths are axis-independent.
    let mut projections = [[0.; 3]; 3];
    for face in faces {
        let n = super::collision::physics_plane(face);
        let points = face.vertices.map(|p| {
            std::array::from_fn::<_, 3, _>(|axis| single(sub(load(p[axis]), load(center[axis]))))
        });
        let edges: [_; 3] = std::array::from_fn(|edge| {
            let p = points[edge];
            let q = points[(edge + 1) % 3];
            let d = std::array::from_fn::<_, 3, _>(|axis| double(sub(q[axis], p[axis])));
            let norm = square_root(add(add(mul(d[0], d[0]), mul(d[1], d[1])), mul(d[2], d[2])));
            (p, q, d, mul(norm, load(1e-12)))
        });
        for (i, totals) in projections.iter_mut().enumerate() {
            let j = (i + 1) % 3;
            let k = (i + 2) % 3;
            let mode = n[k].abs() >= n[j].abs();
            let (coefficient0, coefficient1) = if mode {
                (
                    if n[k].abs() > 1e-12 {
                        double(div(mul(load(n[j]), load(-0.5)), load(n[k])))
                    } else {
                        load(0.)
                    },
                    load(0.),
                )
            } else {
                (
                    load(0.),
                    double(div(mul(load(n[k]), load(0.5)), load(n[j]))),
                )
            };
            let mut sums = [0.; 3];
            for (p, q, d, threshold) in edges {
                if d[i].abs() < threshold {
                    continue;
                }
                let slope = double(div(d[j], d[i]));
                let intercept = sub(p[j], mul(p[i], slope));
                let c = double(intercept);
                let polynomial = if mode {
                    [
                        mul(mul(intercept, intercept), coefficient0),
                        mul(mul(mul(c, slope), coefficient0), load(2.)),
                        mul(mul(slope, slope), coefficient0),
                    ]
                } else {
                    let slope2 = double(div(d[k], d[i]));
                    let intercept2 = sub(p[k], mul(p[i], slope2));
                    let c2 = double(intercept2);
                    [
                        mul(add(intercept, mul(intercept2, coefficient1)), intercept2),
                        add(
                            add(
                                mul(mul(mul(c2, slope2), coefficient1), load(2.)),
                                mul(slope2, c),
                            ),
                            mul(c2, slope),
                        ),
                        mul(add(mul(slope2, coefficient1), slope), slope2),
                    ]
                };
                let x = p[i];
                let y = q[i];
                let x2 = double(mul(x, x));
                let y2 = mul(y, y);
                let integral2 = double(mul(sub(y2, x2), load(0.5)));
                let y3 = double(mul(y2, y));
                let x3 = double(mul(x2, x));
                let integral3 = mul(sub(y3, x3), load(1. / 3.));
                let y4 = double(mul(load(store_double(y3)), y));
                let x4 = double(mul(load(store_double(x3)), x));
                let integral4 = double(mul(sub(y4, x4), load(0.25)));
                let area = add(
                    add(mul(sub(y, x), polynomial[0]), mul(integral3, polynomial[2])),
                    mul(integral2, polynomial[1]),
                );
                sums[0] = store_double(add(area, load(sums[0])));
                let first = add(
                    add(mul(integral4, polynomial[2]), mul(integral3, polynomial[1])),
                    mul(integral2, polynomial[0]),
                );
                sums[1] = store_double(add(first, load(sums[1])));
                let integral5 = mul(sub(mul(y4, y), mul(x4, x)), load(f64::from(0.2_f32)));
                let second = add(
                    add(mul(integral5, polynomial[2]), mul(integral4, polynomial[1])),
                    mul(integral3, polynomial[0]),
                );
                sums[2] = store_double(add(second, load(sums[2])));
            }
            for axis in 0..3 {
                totals[axis] = store_double(add(load(totals[axis]), load(sums[axis])));
            }
        }
    }
    projections.map(|totals| {
        if totals[0] < 1e-19 {
            1.
        } else {
            store_double(div(load(totals[2]), load(totals[0])))
        }
    })
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum InertiaFactors {
    Bounds(u32),
    Integrated([u32; 3]),
}

impl InertiaFactors {
    fn prepare(shape: &Shape) -> Self {
        let faces = triangles(shape);
        let Some(center) = centroid(&faces) else {
            let bounds = shape.local_bounds();
            let radius = length(super::math::sub(bounds.max, bounds.min)) * 0.5;
            return Self::Bounds(((radius * radius * 0.5) as f32).to_bits());
        };
        let variance = projected_variances(&faces, center).map(load);
        Self::Integrated(std::array::from_fn(|i| {
            let a = variance[(i + 1) % 3];
            let b = variance[(i + 2) % 3];
            store_single(square_root(add(mul(a, a), mul(b, b)))).to_bits()
        }))
    }

    fn with_mass(self, mass: f32) -> [f32; 3] {
        let inertia = match self {
            Self::Bounds(bits) => return [f32::from_bits(bits) * mass; 3],
            Self::Integrated(bits) => bits.map(|factor| f32::from_bits(factor) * mass),
        };
        // The original floor is applied to the rounded, mass-scaled vector.
        let [x, y, z] = inertia.map(|v| load(f64::from(v)));
        let length = square_root(add(add(mul(x, x), mul(y, y)), mul(z, z)));
        let minimum = mul(length, load(f64::from(0.03_f32)));
        inertia.map(|v| store_single(load(f64::from(v)).max(minimum)))
    }

    fn valid(self) -> bool {
        let factors = match self {
            Self::Bounds(bits) => [bits; 3],
            Self::Integrated(bits) => bits,
        };
        factors
            .map(f32::from_bits)
            .into_iter()
            .all(|factor| factor.is_finite() && factor >= 0.0)
    }
}

/// Mass-independent inertia factors keyed by the live collision shape digest.
/// The factors are serialized as float bits to preserve their rounding.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct InertiaImage(Vec<([u8; 32], InertiaFactors)>);

impl InertiaImage {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Debug, Default)]
pub(crate) struct InertiaCache {
    factors: Mutex<BTreeMap<[u8; 32], Arc<OnceLock<InertiaFactors>>>>,
}

impl InertiaCache {
    const MAX_ENTRIES: usize = 1024;

    pub(crate) fn image(&self) -> InertiaImage {
        let factors = self.factors.lock().unwrap();
        InertiaImage(
            factors
                .iter()
                .filter_map(|(&key, entry)| {
                    entry.get().copied().filter(|v| v.valid()).map(|v| (key, v))
                })
                .collect(),
        )
    }

    pub(crate) fn from_image(image: InertiaImage) -> crate::Result<Self> {
        if image.len() > Self::MAX_ENTRIES {
            return Err(crate::Error(
                "native inertia table exceeds its entry limit".into(),
            ));
        }
        let mut factors = BTreeMap::new();
        for (key, value) in image.0 {
            if !value.valid()
                || factors
                    .insert(key, Arc::new(OnceLock::from(value)))
                    .is_some()
            {
                return Err(crate::Error("invalid native inertia table entry".into()));
            }
        }
        Ok(Self {
            factors: Mutex::new(factors),
        })
    }

    pub(super) fn inertia(&self, shape: &Shape, mass: f32) -> [f32; 3] {
        let mut digest = Sha256::new();
        hash_shape(shape, &mut digest);
        let key = digest.finalize().into();
        let factors = {
            let mut cache = self.factors.lock().unwrap();
            if let Some(factors) = cache.get(&key) {
                Some(Arc::clone(factors))
            } else if cache.len() < Self::MAX_ENTRIES {
                // Bound the footprint when a caller repeatedly generates new meshes.
                Some(Arc::clone(cache.entry(key).or_default()))
            } else {
                None
            }
        };
        factors.map_or_else(
            || InertiaFactors::prepare(shape).with_mass(mass),
            |factors| {
                factors
                    .get_or_init(|| InertiaFactors::prepare(shape))
                    .with_mass(mass)
            },
        )
    }
}

fn hash_shape(shape: &Shape, digest: &mut Sha256) {
    match shape {
        Shape::Sphere(radius) => {
            digest.update([0]);
            digest.update(radius.to_bits().to_le_bytes());
        }
        Shape::TriangleMesh(mesh) | Shape::Convex(mesh) => {
            digest.update([if matches!(shape, Shape::Convex(_)) {
                1
            } else {
                2
            }]);
            for value in mesh.bounds.min.into_iter().chain(mesh.bounds.max) {
                digest.update(value.to_bits().to_le_bytes());
            }
            let triangles = mesh.triangles();
            digest.update((triangles.len() as u64).to_le_bytes());
            for face in triangles {
                digest.update(face.feature.to_le_bytes());
                for value in face.vertices.into_iter().flatten() {
                    digest.update(value.to_bits().to_le_bytes());
                }
            }
        }
        Shape::Compound(parts) => {
            digest.update([3]);
            digest.update((parts.len() as u64).to_le_bytes());
            for part in parts {
                hash_shape(part, digest);
            }
        }
    }
}
/// Bounds about the requested core center come from the compact surface's
/// centroid, stored radius and quantized deviation.
pub(super) fn extent(shape: &Shape, core_center: V) -> (f32, f32) {
    if let Shape::Sphere(radius) = shape {
        return (*radius as f32, 0.);
    }
    let leaves = integration_leaves(shape);
    let mut convex = Vec::new();
    for leaf in &leaves {
        if let Shape::Convex(mesh) = leaf {
            let mut faces = mesh.triangles().to_vec();
            faces.sort_by_key(|face| face.feature);
            convex.extend(faces);
        }
    }
    // Concave mesh ledges contain both windings of every triangle, so they
    // make no contribution to the volume of the compact surface.
    let bounds = shape.local_bounds();
    let center = centroid(&convex)
        .unwrap_or_else(|| std::array::from_fn(|i| (bounds.min[i] + bounds.max[i]) * 0.5));
    let center_wide = center.map(load);
    let mut radius_squared = load(0.);
    let mut deviation = 0_f64;
    for leaf in leaves {
        let mesh = match leaf {
            Shape::Convex(mesh) | Shape::TriangleMesh(mesh) => mesh,
            Shape::Sphere(radius) => {
                let extent = load(*radius + length(center));
                radius_squared = radius_squared.max(mul(extent, extent));
                continue;
            }
            Shape::Compound(_) => unreachable!("leaves are not compounds"),
        };
        for point in &mesh.vertices {
            let [x, y, z] = std::array::from_fn(|i| sub(load(point[i]), center_wide[i]));
            let squared = add(add(mul(x, x), mul(y, y)), mul(z, z));
            if squared > radius_squared {
                radius_squared = squared;
            }
        }
        for face in mesh.triangles() {
            let normal = face.normal();
            for point in face.vertices {
                deviation = deviation.max(length(cross(normal, super::math::sub(point, center))));
            }
        }
    }
    let radius = square_root(radius_squared);
    let stored_radius = store_single(radius);
    let step = load(f64::from(0.004_f32));
    let factor = if radius > load(0.) {
        (1. + deviation / store_double(mul(radius, step))) as u8
    } else {
        0
    };
    let offset = std::array::from_fn::<_, 3, _>(|i| {
        sub(
            load(f64::from(center[i] as f32)),
            load(f64::from(core_center[i] as f32)),
        )
    });
    let [x, y, z] = offset;
    let shift = square_root(add(add(mul(x, x), mul(y, y)), mul(z, z)));
    let radius = load(f64::from(stored_radius));
    let deviation = mul(mul(load(f64::from(factor)), step), radius);
    (
        store_single(add(radius, shift)),
        store_single(add(deviation, shift)),
    )
}
