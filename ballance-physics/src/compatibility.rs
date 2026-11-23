//! Numeric conventions used when preparing authored physics operations.
pub use super::world::math::{V, dot, inverse, length, rotation, sub};

pub fn physical_scale(matrix: &[[f32; 4]; 4]) -> [f64; 3] {
    use crate::numerics::{load, square_root, store_single};
    std::array::from_fn(|axis| {
        let [x, y, z] = std::array::from_fn::<_, 3, _>(|i| load(f64::from(matrix[axis][i])));
        let square = ((x * x) + (y * y)) + (z * z);
        // CK2_3D 0x1000bf17..0x1000bf1f passes a float squared length to
        // the square-root helper. GetScale is at 0x10007b06 in that image.
        f64::from(store_single(square_root(load(f64::from(store_single(
            square,
        ))))))
    })
}

// Physics_RT transposes the saved f32 matrix and calls VxQuaternion::FromMatrix
// with its default "already normalized" flag. It neither divides the basis by
// a freshly computed scale nor normalizes the resulting f32 quaternion itself.
// Retain x87 intermediates until each component's original f32 memory write.
pub fn physics_orientation(matrix: &[[f32; 4]; 4]) -> [f64; 4] {
    use crate::numerics::{load, square_root, store_single};
    let m: [[_; 3]; 3] =
        std::array::from_fn(|i| std::array::from_fn(|j| load(f64::from(matrix[j][i]))));
    let trace = (m[1][1] + m[2][2]) + m[0][0];
    let mut q = [0.; 4];
    if trace >= load(0.) {
        let root = square_root(trace + load(1.));
        q[3] = store_single(root * load(0.5));
        let factor = load(0.5) / root;
        q[0] = store_single((m[2][1] - m[1][2]) * factor);
        q[1] = store_single((m[0][2] - m[2][0]) * factor);
        q[2] = store_single((m[1][0] - m[0][1]) * factor);
    } else {
        let mut i = 0;
        if m[1][1] > m[0][0] {
            i = 1;
        }
        if m[2][2] > m[i][i] {
            i = 2;
        }
        let j = (i + 1) % 3;
        let k = (j + 1) % 3;
        let root = square_root((m[i][i] - (m[k][k] + m[j][j])) + load(1.));
        q[i] = store_single(root * load(0.5));
        let factor = load(0.5) / root;
        q[j] = store_single((m[j][i] + m[i][j]) * factor);
        q[k] = store_single((m[k][i] + m[i][k]) * factor);
        q[3] = store_single((m[k][j] - m[j][k]) * factor);
    }
    q.map(f64::from)
}

pub fn orientation_direction(axis: [f32; 3]) -> V {
    use crate::numerics::{load, square_root, store_single};
    let [x, y, z] = axis.map(|v| load(f64::from(v)));
    // CK3dEntity::GetOrientation passes the squared length and reciprocal
    // through float arguments before multiplying the source components.
    let square = ((x * x) + (y * y)) + (z * z);
    let len = square_root(load(f64::from(store_single(square))));
    let inverse = store_single(load(1.) / len);
    axis.map(|v| f64::from(v * inverse))
}
