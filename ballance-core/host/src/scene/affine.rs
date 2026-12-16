//! VxMath's affine SSE product and x87 PC64 cofactor inverse.
//! Keep the original memory stores and translation summation order.
use super::Matrix;
use crate::{Error, Result};
use rustc_apfloat::{
    Float, FloatConvert,
    ieee::{Double, Single, X87DoubleExtended as E},
};

pub fn multiply(a: Matrix, b: Matrix) -> Matrix {
    let mut out = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let x = a[i][0] * b[0][j];
            let y = a[i][1] * b[1][j];
            let z = a[i][2] * b[2][j];
            if i < 3 {
                (x + y) + z
            } else {
                (z + b[3][j]) + (x + y)
            }
        })
    });
    out[3][3] = 1.;
    out
}
fn load(v: f32) -> E {
    Single::from_bits(u128::from(v.to_bits()))
        .convert(&mut false)
        .value
}
fn store(v: E) -> f32 {
    let v: Single = v.convert(&mut false).value;
    f32::from_bits(v.to_bits() as u32)
}
fn add(a: E, b: E) -> E {
    (a + b).value
}
fn sub(a: E, b: E) -> E {
    (a - b).value
}
fn mul(a: E, b: E) -> E {
    (a * b).value
}
fn div(a: E, b: E) -> E {
    (a / b).value
}
// PC64 FSQRT, retaining its result for the following reciprocal. The caller
// explicitly narrows the squared magnitude at the original stack store.
fn square_root(value: E) -> E {
    if value.is_zero() || value.is_infinite() && !value.is_negative() {
        return value;
    }
    if value.is_nan() || value.is_negative() {
        return E::NAN;
    }
    let bits = value.to_bits();
    let significand = bits as u64;
    let shift = significand.leading_zeros();
    let exponent = (((bits >> 64) & 0x7fff) as i32).max(1) - 16383 - shift as i32;
    let radicand = u128::from(significand << shift) << (63 + exponent.rem_euclid(2));
    let floor = radicand.isqrt();
    let mut rounded = floor + u128::from(radicand - floor * floor > floor);
    let mut biased = exponent.div_euclid(2) + 16383;
    if rounded == 1_u128 << 64 {
        rounded >>= 1;
        biased += 1;
    }
    E::from_bits((biased as u128) << 64 | rounded)
}
fn magnitude(value: [f32; 3]) -> E {
    let [x, y, z] = value.map(load);
    square_root(load(store(add(add(mul(x, x), mul(y, y)), mul(z, z)))))
}
pub fn orientation(old: Matrix, axes: [[f32; 3]; 3], reference: Option<Matrix>) -> Matrix {
    let mut out = old;
    for i in 0..3 {
        let scale = store(magnitude([old[i][0], old[i][1], old[i][2]]));
        let scale = if scale == 0. { 1e-6 } else { scale };
        let axis = reference
            .map_or(axes[i], |m| super::vector(m, axes[i]))
            .map(|v| if v == 0. { 1e-6 } else { v });
        let inverse = store(div(load(1.), magnitude(axis)));
        for j in 0..3 {
            out[i][j] = (axis[j] * inverse) * scale;
        }
    }
    out
}
pub fn rotation(mut axis: [f32; 3], angle: f32) -> Matrix {
    let square = (axis[2] * axis[2] + axis[0] * axis[0]) + axis[1] * axis[1];
    let inverse = (1. / f64::from(square).sqrt()) as f32;
    if square > 0. {
        axis.iter_mut().for_each(|v| *v *= inverse);
    }
    rotation_from_unit_axis(axis, angle)
}

/// VxMath SSE rotation normalizes the axis using one unrefined RSQRTSS.
pub fn sse_rotation(axis: [f32; 3], angle: f32) -> Matrix {
    let [x, y, z] = axis;
    let square = (z * z + x * x) + y * y;
    if square == 0.0 {
        return rotation_from_unit_axis(axis, angle);
    }
    #[cfg(target_arch = "x86_64")]
    let inv = {
        use std::arch::x86_64::{_mm_cvtss_f32, _mm_rsqrt_ss, _mm_set_ss};
        // SAFETY: x86-64 guarantees SSE support.
        unsafe { _mm_cvtss_f32(_mm_rsqrt_ss(_mm_set_ss(square))) }
    };
    #[cfg(not(target_arch = "x86_64"))]
    let inv = 1.0 / square.sqrt();
    rotation_from_unit_axis(axis.map(|v| v * inv), angle)
}

pub fn rotation_from_unit_axis(axis: [f32; 3], angle: f32) -> Matrix {
    let [x, y, z] = axis.map(load);
    let xx = mul(x, x);
    let yy = mul(y, y);
    let zz = load(store(mul(z, z)));
    let xy = mul(y, x);
    let xz = mul(z, x);
    let yz = load(store(mul(z, y)));
    let (s, c) = angle.sin_cos();
    let s = load(s);
    let c = load(c);
    let one = load(1.);
    let omc = sub(one, c);
    let omcf = load(store(omc));
    let t1 = load(store(mul(omc, xy)));
    let sz = mul(s, z);
    let szf = load(store(sz));
    let t2 = load(store(mul(omcf, xz)));
    let syf = load(store(mul(s, y)));
    let sx = mul(s, x);
    [
        [
            store(add(mul(sub(one, xx), c), xx)),
            store(sub(t1, szf)),
            store(add(syf, t2)),
            0.,
        ],
        [
            store(add(sz, t1)),
            store(add(mul(sub(one, yy), c), yy)),
            store(sub(mul(omcf, yz), sx)),
            0.,
        ],
        [
            store(sub(t2, syf)),
            store(add(sx, mul(omcf, yz))),
            store(add(mul(sub(one, zz), c), zz)),
            0.,
        ],
        [0., 0., 0., 1.],
    ]
}
// Updating an existing transform after SetPosition stores each component
// after accumulating each axis. A fresh cofactor inversion only rounds
// after the complete dot product. Camera and carried ball offsets keep this bit.
pub fn update_inverse_origin(inverse: &mut Matrix, position: [f32; 4]) {
    for col in 0..3 {
        let x = position[0] * inverse[0][col];
        let xy = position[1].mul_add(inverse[1][col], x);
        inverse[3][col] = -position[2].mul_add(inverse[2][col], xy);
    }
}

pub fn inverse(m: Matrix) -> Result<Matrix> {
    let v = m.map(|row| row.map(load));
    let a = mul(v[1][1], v[2][2]);
    let b = mul(v[1][2], v[2][1]);
    let first = load(store(mul(a, v[0][0])));
    let mut positive = load(0.);
    let mut negative = load(0.);
    for term in [
        first,
        mul(mul(v[1][2], v[2][0]), v[0][1]),
        mul(mul(v[0][2], v[1][0]), v[2][1]),
        -mul(mul(v[0][2], v[2][0]), v[1][1]),
        -mul(mul(v[1][0], v[2][2]), v[0][1]),
        -mul(b, v[0][0]),
    ] {
        if term < load(0.) {
            negative = add(negative, term);
        } else {
            positive = add(positive, term);
        }
    }
    let determinant = load(store(add(negative, positive)));
    let cutoff: E = Double::from_bits(u128::from(1e-15_f64.to_bits()))
        .convert(&mut false)
        .value;
    if determinant.is_zero()
        || !determinant.is_finite()
        || div(determinant, sub(positive, negative)).abs() < cutoff
    {
        return Err(Error("singular entity transform".into()));
    }
    let inv = div(load(1.), determinant);
    let mut out = [[0.; 4]; 4];
    out[0][0] = store(mul(sub(load(store(a)), load(store(b))), inv));
    for (i, j, p, q, negative) in [
        (1, 0, [(1, 0), (2, 2)], [(1, 2), (2, 0)], true),
        (2, 0, [(1, 0), (2, 1)], [(2, 0), (1, 1)], false),
        (0, 1, [(2, 2), (0, 1)], [(0, 2), (2, 1)], true),
        (1, 1, [(0, 0), (2, 2)], [(0, 2), (2, 0)], false),
        (2, 1, [(0, 0), (2, 1)], [(2, 0), (0, 1)], true),
        (0, 2, [(1, 2), (0, 1)], [(0, 2), (1, 1)], false),
        (1, 2, [(1, 2), (0, 0)], [(0, 2), (1, 0)], true),
        (2, 2, [(1, 1), (0, 0)], [(1, 0), (0, 1)], false),
    ] {
        let value = mul(
            sub(
                mul(v[p[0].0][p[0].1], v[p[1].0][p[1].1]),
                mul(v[q[0].0][q[0].1], v[q[1].0][q[1].1]),
            ),
            inv,
        );
        out[i][j] = store(if negative { -value } else { value });
    }
    let t = v[3];
    out[3][0] = store(-add(
        add(mul(t[1], load(out[1][0])), mul(load(out[0][0]), t[0])),
        mul(load(out[2][0]), t[2]),
    ));
    out[3][1] = store(-add(
        add(mul(load(out[1][1]), t[1]), mul(load(out[0][1]), t[0])),
        mul(t[2], load(out[2][1])),
    ));
    out[3][2] = store(-add(
        add(mul(load(out[2][2]), t[2]), mul(t[1], load(out[1][2]))),
        mul(t[0], load(out[0][2])),
    ));
    out[3][3] = 1.;
    Ok(out)
}
