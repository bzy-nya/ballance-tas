use crate::numerics::mul;
pub type V = [f64; 3];
pub type M = [[f64; 3]; 3];
pub fn add(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] + b[i])
}
pub fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}
pub fn scale(a: V, s: f64) -> V {
    a.map(|v| v * s)
}
pub fn dot(a: V, b: V) -> f64 {
    (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
}
pub fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(super) fn cross_double(a: V, b: V) -> V {
    use crate::numerics::{cross2_to_double, load, store_double};

    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        if let Some(certified) = cross2_to_double(a[j], b[k], a[k], b[j]) {
            return certified;
        }
        let left = mul(load(a[j]), load(b[k]));
        let right = mul(load(a[k]), load(b[j]));
        store_double(left - right)
    })
}
pub fn length(a: V) -> f64 {
    dot(a, a).sqrt()
}
pub fn unit(a: V) -> V {
    let n = length(a);
    if n > 1e-15 {
        scale(a, 1.0 / n)
    } else {
        [0.0, 1.0, 0.0]
    }
}
pub fn transform(m: M, v: V) -> V {
    m.map(|r| dot(r, v))
}

#[inline]
pub(super) fn signed_diagonal(matrix: &M) -> bool {
    matrix[0][0].abs() == 1.0
        && matrix[1][1].abs() == 1.0
        && matrix[2][2].abs() == 1.0
        && matrix[0][1] == 0.0
        && matrix[0][2] == 0.0
        && matrix[1][0] == 0.0
        && matrix[1][2] == 0.0
        && matrix[2][0] == 0.0
        && matrix[2][1] == 0.0
}

pub(super) fn compact_vector(matrix: M, vector: V, transposed: bool) -> V {
    use crate::numerics::{load, store_double};

    // Physics_RT 0x1000f6f0 and 0x1000f760 spill each component after
    // summing three wide products. The first component starts with Z and Y.
    // An exact signed diagonal has only one potentially nonzero product
    // per row. Binary64 evaluates all three products and both sums exactly
    // in that case, including the signs of zero.
    let matrix = if transposed {
        std::array::from_fn(|axis| matrix.map(|row| row[axis]))
    } else {
        matrix
    };
    if signed_diagonal(&matrix) && vector.iter().all(|x| x.is_finite()) {
        let [x, y, z] = vector;
        let [a, b, c] = matrix;
        return [
            (a[2] * z + a[1] * y) + a[0] * x,
            (b[0] * x + b[2] * z) + b[1] * y,
            (c[0] * x + c[2] * z) + c[1] * y,
        ];
    }
    let [a, b, c] = matrix;
    let [vx, vy, vz] = vector;
    let rx = crate::numerics::dot3_to_double([a[2], a[1], a[0]], [vz, vy, vx]).unwrap_or_else(|| {
        store_double(
            (mul(load(a[2]), load(vz)) + mul(load(a[1]), load(vy))) + mul(load(a[0]), load(vx)),
        )
    });
    let ry = crate::numerics::dot3_to_double([b[0], b[2], b[1]], [vx, vz, vy]).unwrap_or_else(|| {
        store_double(
            (mul(load(b[0]), load(vx)) + mul(load(b[2]), load(vz))) + mul(load(b[1]), load(vy)),
        )
    });
    let rz = crate::numerics::dot3_to_double([c[0], c[2], c[1]], [vx, vz, vy]).unwrap_or_else(|| {
        store_double(
            (mul(load(c[0]), load(vx)) + mul(load(c[2]), load(vz))) + mul(load(c[1]), load(vy)),
        )
    });
    [rx, ry, rz]
}

#[cfg(test)]
#[test]
fn compact_rotation_keeps_the_native_accumulation_order() {
    let small = 2.0_f64.powi(-64);
    let matrix = [[-1., small, 1.], [-1., small, 1.], [0., 0., 1.]];
    let transposed = [[-1., -1., 0.], [small, small, 0.], [1., 1., 1.]];
    let expected = [0., small, 1.].map(f64::to_bits);
    assert_eq!(
        compact_vector(matrix, [1.; 3], false).map(f64::to_bits),
        expected
    );
    assert_eq!(
        compact_vector(transposed, [1.; 3], true).map(f64::to_bits),
        expected
    );
}

#[cfg(test)]
#[test]
fn diagonal_rotation_preserves_x87_zero_and_subnormal_bits() {
    use crate::numerics::{load, store_double};

    let matrix = [[1., -0., 0.], [0., -1., -0.], [-0., 0., -1.]];
    let values = [0., -0., f64::from_bits(1), -f64::MAX];
    for transposed in [false, true] {
        for x in values {
            for y in values {
                for z in values {
                    let vector = [x, y, z];
                    let expected: V = std::array::from_fn(|axis| {
                        let order = if axis == 0 { [2, 1, 0] } else { [0, 2, 1] };
                        let [a, b, c] = order.map(|i| {
                            let factor = if transposed {
                                matrix[i][axis]
                            } else {
                                matrix[axis][i]
                            };
                            mul(load(factor), load(vector[i]))
                        });
                        store_double((a + b) + c)
                    });
                    assert_eq!(
                        compact_vector(matrix, vector, transposed).map(f64::to_bits),
                        expected.map(f64::to_bits),
                    );
                }
            }
        }
    }
}

pub(super) fn signed_diagonal_vertex_world(origin: V, matrix: M, point: V) -> V {
    std::array::from_fn(|axis| {
        crate::numerics::add_to_double(dot(matrix[axis], point), origin[axis])
    })
}

pub(super) fn compact_vertex_world(origin: V, matrix: M, point: V) -> V {
    use crate::numerics::{
        add_mul_add_to_double, add_mul_to_double, add_to_double, dot3_add_to_double, load,
        multiply_to_double, store_double,
    };

    // The 0x10018d10 and 0x1000f550 products and intermediate writes
    // are exact for a signed diagonal. Translation still uses x87.
    if signed_diagonal(&matrix) && point.iter().all(|axis| axis.is_finite()) {
        return signed_diagonal_vertex_world(origin, matrix, point);
    }

    // Fast certified binary64 path preserving exact row-0/1 spills and row-2 wide sum.
    let x0 = multiply_to_double(matrix[0][0], point[0]);
    let xy0 = add_mul_to_double(x0, matrix[0][1], point[1]);
    let s0 = add_mul_to_double(xy0, matrix[0][2], point[2]);
    let r0 = add_to_double(s0, origin[0]);

    let x1 = multiply_to_double(matrix[1][0], point[0]);
    let xy1 = add_mul_to_double(x1, matrix[1][1], point[1]);
    let r1 = add_mul_add_to_double(xy1, matrix[1][2], point[2], origin[1]).unwrap_or_else(|| {
        let x = mul(load(matrix[1][0]), load(point[0]));
        let y = mul(load(matrix[1][1]), load(point[1]));
        let z = mul(load(matrix[1][2]), load(point[2]));
        let xy = load(store_double(load(store_double(x)) + y));
        store_double((xy + z) + load(origin[1]))
    });
    let r2 = dot3_add_to_double(matrix[2], point, origin[2]).unwrap_or_else(|| {
        let x = mul(load(matrix[2][0]), load(point[0]));
        let y = mul(load(matrix[2][1]), load(point[1]));
        let z = mul(load(matrix[2][2]), load(point[2]));
        store_double(((x + y) + z) + load(origin[2]))
    });
    [r0, r1, r2]
}
pub fn inverse(m: M, v: V) -> V {
    std::array::from_fn(|i| (m[0][i] * v[0] + m[1][i] * v[1]) + m[2][i] * v[2])
}
pub fn rotation(q: [f64; 4]) -> M {
    let [x, y, z, w] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}
#[cfg(test)]
pub fn rotate(q: &mut [f64; 4], angular: V, dt: f64) {
    let speed = length(angular);
    if speed * dt < 1e-15 {
        return;
    }
    let h = speed * dt * 0.5;
    let v = scale(angular, h.sin() / speed);
    let [x, y, z, w] = *q;
    let a = [x, y, z];
    let n = add(add(scale(a, h.cos()), scale(v, w)), cross(v, a));
    *q = [n[0], n[1], n[2], w * h.cos() - dot(v, a)];
    let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    for v in q {
        *v /= norm;
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Aabb {
    pub min: V,
    pub max: V,
}
impl Aabb {
    pub fn empty() -> Self {
        Self {
            min: [f64::INFINITY; 3],
            max: [f64::NEG_INFINITY; 3],
        }
    }
    pub fn point(p: V) -> Self {
        Self { min: p, max: p }
    }
    pub fn include(&mut self, p: V) {
        for (i, v) in p.into_iter().enumerate() {
            self.min[i] = self.min[i].min(v);
            self.max[i] = self.max[i].max(v);
        }
    }
    pub fn union(mut self, b: Self) -> Self {
        self.include(b.min);
        self.include(b.max);
        self
    }
    pub(super) fn projected(self, basis: M) -> Self {
        let spans: [[f64; 2]; 3] = basis.map(|row| {
            // Each sum is monotone in its three products. Select the
            // extremal corners per row before performing the same adds.
            let [x, y, z] = std::array::from_fn(|i| {
                let low = row[i] * self.min[i];
                let high = row[i] * self.max[i];
                [low.min(high), low.max(high)]
            });
            [(x[0] + y[0]) + z[0], (x[1] + y[1]) + z[1]]
        });
        let min = spans.map(|span| span[0]);
        let max = spans.map(|span| span[1]);
        if min.iter().chain(&max).all(|v| v.is_finite()) {
            return Self { min, max };
        }

        let mut out = Self::empty();
        for mask in 0..8 {
            out.include(transform(
                basis,
                std::array::from_fn(|i| {
                    if mask & (1 << i) == 0 {
                        self.min[i]
                    } else {
                        self.max[i]
                    }
                }),
            ));
        }
        out
    }
    pub(super) fn transformed(self, (origin, basis): (V, M)) -> Self {
        let bounds = self.projected(basis);
        Self {
            min: add(origin, bounds.min),
            max: add(origin, bounds.max),
        }
    }
    pub fn expanded(self, r: f64) -> Self {
        Self {
            min: self.min.map(|v| v - r),
            max: self.max.map(|v| v + r),
        }
    }
    pub fn overlaps(self, b: Self) -> bool {
        (0..3).all(|i| self.max[i] >= b.min[i] && self.min[i] <= b.max[i])
    }
}
