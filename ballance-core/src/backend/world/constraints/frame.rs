use super::{M, V, compact_vector, constraint_frame, constraint_product, sub, transpose};
use crate::backend::numerics::{load, store_double, store_single};
use crate::backend::numerics::Extended;

const IDENTITY: M = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub(super) basis: M,
    pub(super) origin: V,
}

impl Frame {
    pub(super) fn from_world_axis(
        objects_in_world: [Self; 2],
        object_offsets: [V; 2],
        anchor: V,
        axis: V,
    ) -> [Self; 2] {
        // set_constraint_ws (0x10012870) converts the input to reference-object space.
        let [reference, attached] = objects_in_world;
        let joint_in_reference = Self {
            basis: transpose(constraint_frame(compact_vector(
                reference.basis,
                axis,
                true,
            ))),
            origin: reference.inverse_point(anchor).map(store_double),
        };
        // IVP_Constraint_Local::init (0x100284d0) constructs both anchor
        // frames through the object-to-core shifts before solving any rows.
        let [reference_in_core, attached_in_core] = object_offsets.map(|origin| Self {
            basis: IDENTITY,
            origin,
        });
        let joint_in_core = reference_in_core.compose(joint_in_reference);
        let reference_frame = joint_in_core.real_inverse().unwrap_or(joint_in_core);
        let attached_in_reference = reference.inverse_left(attached);
        let attached_to_reference_core = reference_in_core
            .compose(attached_in_reference)
            .inverse_right(attached_in_core);
        [
            reference_frame,
            reference_frame.compose(attached_to_reference_core),
        ]
    }

    fn compose(self, other: Self) -> Self {
        // IVP_U_Matrix::mmult4 (0x1000ec90) stores the transformed offset
        // before adding translation. The first basis column starts with X + Z.
        Self {
            basis: product(self.basis, other.basis, [[0, 2, 1], [2, 1, 0], [2, 1, 0]]),
            origin: add(compact_vector(self.basis, other.origin, false), self.origin),
        }
    }

    fn inverse_left(self, other: Self) -> Self {
        // IVP_U_Matrix::mimult4 (0x1000ede0), transpose of self times other.
        Self {
            basis: product(
                transpose(self.basis),
                other.basis,
                [[1, 2, 0], [0, 2, 1], [0, 2, 1]],
            ),
            origin: compact_vector(self.basis, sub(other.origin, self.origin), true),
        }
    }

    fn inverse_right(self, other: Self) -> Self {
        // IVP_U_Matrix::mi2mult4 (0x1000f0e0), self times transpose of other.
        let basis = constraint_product(self.basis, transpose(other.basis));
        Self {
            basis,
            origin: sub(self.origin, compact_vector(basis, other.origin, false)),
        }
    }

    fn real_inverse(self) -> Option<Self> {
        // IVP_U_Matrix::real_invert (0x1000e8f0) keeps the X component
        // of the final cofactor in x87 while storing the other eight.
        let cofactors: [[Extended; 3]; 3] = std::array::from_fn(|i| {
            let [a, b] = [(i + 1) % 3, (i + 2) % 3];
            std::array::from_fn(|j| {
                let [y, z] = [(j + 1) % 3, (j + 2) % 3];
                let left = load(self.basis[a][y]) * load(self.basis[b][z]);
                let right = load(self.basis[b][y]) * load(self.basis[a][z]);
                let cofactor = left - right;
                if (i, j) == (2, 0) {
                    cofactor
                } else {
                    load(store_double(cofactor))
                }
            })
        });
        let [z, y, x] = [2, 1, 0].map(|i| cofactors[0][i] * load(self.basis[0][i]));
        let determinant = (z + y) + x;
        if determinant.abs() < load(1e-19) {
            return None;
        }
        let inverse = load(1.) / determinant;
        let basis = transpose(cofactors.map(|row| row.map(|c| store_double(c * inverse))));
        Some(Self {
            basis,
            origin: compact_vector(basis, self.origin, false).map(|v| -v),
        })
    }

    pub(super) fn local_anchor(self) -> V {
        // The controller inverse-transforms zero with the point-output
        // overload that stores floats (0x10028f44, 0x10028f5d).
        self.inverse_point([0.; 3])
            .map(|v| f64::from(store_single(v)))
    }

    fn inverse_point(self, point: V) -> [Extended; 3] {
        // The two vimult4 overloads (0x1000f370 and 0x1000f3e0) also
        // retain the subtraction in x87 before multiplying by the basis.
        let offset =
            std::array::from_fn::<_, 3, _>(|i| load(point[i]) - load(self.origin[i]));
        std::array::from_fn(|axis| {
            let [z, y, x] = [2, 1, 0].map(|i| offset[i] * load(self.basis[i][axis]));
            (z + y) + x
        })
    }
}

fn product(left: M, right: M, orders: [[usize; 3]; 3]) -> M {
    left.map(|row| {
        std::array::from_fn(|j| {
            let [a, b, c] = orders[j].map(|i| load(row[i]) * load(right[i][j]));
            store_double((a + b) + c)
        })
    })
}

fn add(a: V, b: V) -> V {
    std::array::from_fn(|i| store_double(load(a[i]) + load(b[i])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_frames_and_anchors_match_original_calls() {
        let reference = Frame {
            basis: [
                [0.0871934, -0.9961914, 8.74e-8],
                [-0.9961914, -0.0871934, -1e-14],
                [7.62e-9, -8.71e-8, -0.9999999],
            ],
            origin: [1396.309376242729, -487.432235859, -108.73237625],
        };
        let attached = Frame {
            basis: IDENTITY,
            origin: [1349.022, -490.75, -109.78],
        };
        let frames = Frame::from_world_axis(
            [reference, attached],
            [[7.5, 0., 0.], [0., 1.25, -0.5]],
            [1402.7603759765625, -479.5, -108.7],
            [0.75, 1.05, 1.975],
        );
        assert_eq!(
            frames.map(|frame| frame.basis),
            [
                [
                    [0.7304833169457654, -0.6788649940353407, -0.0744072814804385],
                    [-0.5418684529429284, -0.6424617960707661, 0.5418684529429284],
                    [
                        -0.41565935977570595,
                        -0.3555069063505265,
                        -0.8371631478797475
                    ],
                ],
                [
                    [0.7399727863636402, -0.6685086512139239, 0.0744073387351342],
                    [0.5927676106687199, 0.5958231211225613, -0.5418683469266983],
                    [0.3179100967582737, 0.44507413542625657, 0.83716309196076],
                ],
            ]
        );
        assert_eq!(
            frames.map(|frame| frame.origin),
            [
                [-4.951829860358984, -4.468596163499531, -2.490929969750461],
                [-31.451733922326234, -38.98787410165886, -23.132953592506944],
            ]
        );
        assert_eq!(
            frames.map(Frame::local_anchor),
            [
                [0.1604594588279724, -7.118069171905518, -0.03237568214535713],
                [53.73837661743164, 12.5, 0.5799998641014099],
            ]
        );
    }
}
