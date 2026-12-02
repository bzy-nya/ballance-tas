//! Asynchronous velocity corrections for invalid collision mindists.
use super::math::{M, V, compact_vector, cross_double, sub};
use crate::numerics::Extended;
use crate::numerics::{load, square_root, store_double, store_single};

/// solve_inter_penetration_simple (0x1002f780) uses one application point for
/// both objects and gives each simulated core a separate core-space spin.
pub(super) fn movable_pair_impulses(
    centers: [V; 2],
    masses: [f32; 2],
    gravity: V,
    psi: f64,
) -> [[f32; 3]; 2] {
    let direction = std::array::from_fn(|axis| {
        let difference = load(centers[1][axis]) - load(centers[0][axis]);
        store_single(if axis == 2 {
            load(store_double(difference))
        } else {
            difference
        })
    });
    let direction = super::impact::norm(direction).map(|axis| load(f64::from(axis)));
    let speed = load(store_double(penetration_speed(gravity, psi)));
    [-masses[0], masses[1]].map(|mass| {
        let factor = load(f64::from(mass)) * speed;
        direction.map(|axis| store_single(axis * factor))
    })
}

/// async_push_object_ws (0x1000a3e0) transforms the point and impulse with the
/// core matrix sampled at the current event, then queues the two deltas.
pub(super) fn impulse_changes(
    point: V,
    impulse: [f32; 3],
    core_pose: (V, M),
    inverse_mass: f32,
    inverse_inertia: [f32; 3],
) -> ([f32; 3], [f32; 3]) {
    let (center, basis) = core_pose;
    let offset = std::array::from_fn(|axis| load(point[axis]) - load(center[axis]));
    let local_point = std::array::from_fn::<_, 3, _>(|axis| {
        store_single(sum_products(
            offset,
            basis.map(|row| load(row[axis])),
            [2, 1, 0],
        ))
    });
    let local_impulse = super::impact::project(basis, impulse, true);
    let point = local_point.map(|axis| load(f64::from(axis)));
    let local = local_impulse.map(|axis| load(f64::from(axis)));
    let angular = std::array::from_fn(|axis| {
        let j = (axis + 1) % 3;
        let k = (axis + 2) % 3;
        let cross = (point[j] * local[k]) - (point[k] * local[j]);
        // test_push_core (0x1000ca80) spills the cross-product z to
        // f32 and then its scaled z to f64.
        let inertia = load(f64::from(inverse_inertia[axis]));
        if axis == 2 {
            store_single(load(store_double(
                load(f64::from(store_single(cross))) * inertia,
            )))
        } else {
            store_single(cross * inertia)
        }
    });
    let linear = std::array::from_fn(|axis| {
        let component = load(f64::from(impulse[axis])) * load(f64::from(inverse_mass));
        store_single(if axis == 0 {
            component
        } else {
            load(store_double(component))
        })
    });
    (linear, angular)
}

fn sum_products(a: [Extended; 3], b: [Extended; 3], order: [usize; 3]) -> Extended {
    let [first, second, third] = order.map(|i| a[i] * b[i]);
    (first + second) + third
}

fn penetration_speed(gravity: V, psi: f64) -> Extended {
    let gravity = gravity.map(load);
    let magnitude = square_root(sum_products(gravity, gravity, [0, 1, 2]));
    (magnitude + magnitude) * load(psi)
}

pub(super) fn against_terminal_triangle(
    core_position: V,
    (origin, matrix): (V, M),
    [a, b, c]: [V; 3],
    gravity: [f32; 3],
    psi: f64,
) -> [f32; 3] {
    // inter_penetration reads the PSI center, then calls the inverse
    // position transform at 0x1002fa1e with the immovable object's cache.
    let offset = std::array::from_fn(|i| load(core_position[i]) - load(origin[i]));
    let local = std::array::from_fn(|axis| {
        let column = matrix.map(|row| load(row[axis]));
        load(store_double(sum_products(offset, column, [2, 1, 0])))
    });

    // The terminal ledge has two opposite faces. calc_hesse and normize
    // (0x1002fb5a, 0x1002fb63) store each face, then the largest signed
    // distance selects the direction away from the ledge.
    let mut best = load(f64::NEG_INFINITY);
    let mut normal = [1., 0., 0.];
    for [first, next, previous] in [[a, b, c], [b, a, c]] {
        let raw = cross_double(sub(next, first), sub(previous, first)).map(load);
        let squared = sum_products(raw, raw, [0, 1, 2]);
        if squared == load(0.) {
            continue;
        }
        let inverse = load(1.) / square_root(squared);
        let baseline = load(store_double(-sum_products(raw, first.map(load), [2, 1, 0])));
        let unit = raw.map(|axis| store_double(axis * inverse));
        let baseline = load(store_double(baseline * inverse));
        let distance = sum_products(unit.map(load), local, [2, 1, 0]) + baseline;
        if distance > best {
            best = load(store_double(distance));
            normal = unit;
        }
    }

    // get_push_speed_penetration (0x1002fc80) keeps twice the gravity
    // magnitude times delta PSI in x87 through the velocity multiplication.
    let speed = penetration_speed(gravity.map(f64::from), psi);
    let normal = compact_vector(matrix, normal, false).map(|axis| load(f64::from(axis as f32)));
    let mut result = normal.map(|axis| axis * speed);
    result[2] = load(store_double(result[2]));
    result.map(store_single)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movable_rescue_matches_retail_async_push() {
        // HS08 at the first invalid recheck. The first core has not run
        // this PSI yet, while the second core has already updated its center.
        let centers = [
            [838.1347045898438, 18.259424209594727, -455.1588439941406],
            [838.2552490234375, 13.257172143301894, -455.3367614746094],
        ];
        let psi = 1.0 / 66.0;
        let impulses = movable_pair_impulses(centers, [1., 1.], [0., -9.81, 0.], psi);
        let expected = [0x3bea85fc, 0xbe981039, 0xbc2d1283];
        assert_eq!(impulses[1].map(f32::to_bits), expected);
        assert_eq!(impulses[0].map(|axis| (-axis).to_bits()), expected);

        let basis = [
            [0.9925461511340566, -0.0, -0.1218693475364922],
            [0.0, 1.0, -0.0],
            [0.1218693475364922, 0.0, 0.9925461511340566],
        ];
        let (linear, mut angular) = impulse_changes(
            centers[0],
            impulses[1],
            (centers[1], basis),
            1.0,
            [0.33941126; 3],
        );
        angular[0] = crate::numerics::add_single(angular[0], psi as f32);
        assert_eq!(linear.map(f32::to_bits), expected);
        assert_eq!(
            angular.map(f32::to_bits),
            [0x3c783e13, 0x2cde0b28, 0x309f18d5]
        );
    }

    #[test]
    fn penetration_push_uses_the_retail_triangle_plane_and_gravity_speed() {
        let vertices = [
            [-47.197235_f32, 6.4724007, 0.75654984],
            [-49.697235, 6.4723988, 3.256546],
            [-44.697235, 6.4723988, 3.2565575],
        ]
        .map(|vertex| vertex.map(f64::from));
        let delta = against_terminal_triangle(
            [564.9964599609375, -18.249895476167413, -53.13727569580078],
            (
                [612.193603515625, -26.71770477294922, -53.893836975097656],
                [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            ),
            vertices,
            [0., -20., 0.],
            1. / 66.,
        );
        // Captured at the first call to async_add_speed_object_ws from the
        // original inter_penetration routine with these compact vertices.
        let expected = [
            -1.058320315064365e-12_f32,
            0.6060606241226196,
            4.6238722006819444e-7,
        ];
        assert_eq!(delta.map(f32::to_bits), expected.map(f32::to_bits));
    }
}
