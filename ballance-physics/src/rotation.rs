//! IVP quaternion integration and angular dynamics. Operation order and f32/f64
//! stores follow the pinned IVP reference, including its approximate integrator.

use super::numerics::{
    Extended, add, add_single, finite, load, load_single, mul, mul_single, sine, square_root,
    store_double, store_single, sub,
};
use crate::{Error, Result};

type Quaternion = [f64; 4];

#[derive(Debug, Clone, Copy)]
pub(super) struct AngularSpeedLimit {
    square: Extended,
    correction_numerator: Extended,
    below_limit: f64,
}

impl AngularSpeedLimit {
    pub(super) fn new(inverse_psi: Extended) -> Self {
        // The environment's f64 reciprocal is multiplied by the f32 limit
        // in IVP_Anomaly_Limits (0x1001e3b5 and 0x1002f737).
        let maximum = mul(inverse_psi, load_single(std::f32::consts::FRAC_PI_2));
        let square = mul(maximum, maximum);
        Self {
            square,
            correction_numerator: mul(maximum, load_single(0.9)),
            below_limit: store_double(square) * 0.5,
        }
    }

    #[inline]
    fn apply(&self, angular: &mut [f32; 3]) {
        // The binary32 squares fit exactly in binary64. Rounding their
        // sums cannot bridge the gap from half the limit to the limit.
        let [x, y, z] = angular.map(f64::from);
        if (x * x + y * y) + z * z < self.below_limit {
            return;
        }
        self.apply_near_limit(angular);
    }

    #[cold]
    fn apply_near_limit(&self, angular: &mut [f32; 3]) {
        let square = square_angular(*angular);
        if square > self.square {
            // The anomaly manager keeps the factor in x87 through every
            // component's multiplication and stores each result directly
            // to f32 (0x1002f740–0x1002f776).
            let factor = self.correction_numerator / square_root(square);
            *angular = angular.map(|v| store_single(mul(load_single(v), factor)));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotationProgress {
    /// Current core-space radians per second.
    pub angular_velocity: [f32; 3],
    pub pending_angular_velocity: [f32; 3],
    pub inertia: [f32; 3],
    /// IVP's two integration anchors, in x/y/z/w order; not a render sample.
    pub last_psi_orientation: Quaternion,
    pub next_psi_orientation: Quaternion,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Rotation {
    last: Quaternion,
    next: Quaternion,
    interpolation: Interpolation,
    cached: Quaternion,
    cached_basis: [[f64; 3]; 3],
    cached_basis_is_direct: bool,
    cached_basis_revision: u64,
    angular: [f32; 3],
    inertia: [f32; 3],
    equal_inertia: bool,
    delta: Quaternion,
}

impl Rotation {
    pub(super) fn same_bits(&self, other: &Self) -> bool {
        self.last.map(f64::to_bits) == other.last.map(f64::to_bits)
            && self.next.map(f64::to_bits) == other.next.map(f64::to_bits)
            && self.cached.map(f64::to_bits) == other.cached.map(f64::to_bits)
            && self.cached_basis.map(|r| r.map(f64::to_bits))
                == other.cached_basis.map(|r| r.map(f64::to_bits))
            && self.cached_basis_is_direct == other.cached_basis_is_direct
            && self.cached_basis_revision == other.cached_basis_revision
            && self.angular.map(f32::to_bits) == other.angular.map(f32::to_bits)
            && self.inertia.map(f32::to_bits) == other.inertia.map(f32::to_bits)
            && self.equal_inertia == other.equal_inertia
            && self.delta.map(f64::to_bits) == other.delta.map(f64::to_bits)
            && match (&self.interpolation, &other.interpolation) {
                (Interpolation::Linear(a), Interpolation::Linear(b)) => {
                    a.map(Extended::to_bits) == b.map(Extended::to_bits)
                }
                (
                    Interpolation::Spherical {
                        omega: oa,
                        inverse: ia,
                        sign: sa,
                    },
                    Interpolation::Spherical {
                        omega: ob,
                        inverse: ib,
                        sign: sb,
                    },
                ) => {
                    oa.to_bits() == ob.to_bits()
                        && ia.to_bits() == ib.to_bits()
                        && sa.to_bits() == sb.to_bits()
                }
                _ => false,
            }
    }

    pub fn from_parameters(
        mass: f32,
        orientation: Quaternion,
        angular: [f32; 3],
        inertia: Option<[f32; 3]>,
        radius: f32,
    ) -> Self {
        let mass = if f64::from(mass) < 1.0e-8 { 1.0 } else { mass };
        let inertia = inertia
            .unwrap_or_else(|| {
                let factor = (2.0_f32 / 5.0) * radius * radius;
                [factor * mass; 3]
            })
            .map(|v| v.clamp(1.0e-10_f32, 1.0e16_f32));
        let inverse_z = load(1.) / load_single(inertia[2]);
        let inverse = [
            1.0_f32 / inertia[0],
            1.0_f32 / inertia[1],
            store_single(inverse_z),
        ];
        // Object creation changes the mass frame through a matrix even for
        // a centered sphere. Preserve that round trip and both normalizations.
        let initial = normalize(orientation);
        // The centered mass-frame composition still multiplies by identity.
        // Its zero products affect signed-zero entries in the cached matrix.
        let basis = matrix(initial);
        let cached_basis = std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let axis = std::array::from_fn::<_, 3, _>(|k| if j == k { 1. } else { 0. });
                (basis[i][2] * axis[2] + basis[i][1] * axis[1]) + basis[i][0] * axis[0]
            })
        });
        let orientation = from_matrix(cached_basis);
        Self {
            last: orientation,
            next: orientation,
            interpolation: Interpolation::new(orientation, orientation),
            cached: initial,
            cached_basis,
            cached_basis_is_direct: false,
            cached_basis_revision: 0,
            angular,
            inertia,
            equal_inertia: equal_inertia(inertia, inverse, inverse_z),
            delta: [0., 0., 0., 1.],
        }
    }

    pub fn replace_velocity(&mut self, velocity: [f32; 3]) {
        self.angular = velocity;
    }

    pub fn cached_matrix(&self) -> [[f64; 3]; 3] {
        self.cached_basis
    }

    pub(super) fn last_anchor_matrix(&self) -> [[f64; 3]; 3] {
        if self.cached_basis_is_direct
            && self.last.map(f64::to_bits) == self.cached.map(f64::to_bits)
        {
            self.cached_basis
        } else {
            matrix(self.last)
        }
    }

    pub(super) fn cached_basis_revision(&self) -> u64 {
        self.cached_basis_revision
    }

    fn cache_orientation(&mut self, orientation: Quaternion) {
        // Collision/friction impulses reuse this PSI pose many times. Its
        // exact x87 matrix is pure after the first direct conversion. At
        // the first PSI, init_moving_core_for_psi calls set_matrix (0x100122d0)
        // even if initialization's composed matrix used the same quaternion.
        if !self.cached_basis_is_direct
            || self.cached.map(f64::to_bits) != orientation.map(f64::to_bits)
        {
            self.cached_basis = matrix(orientation);
            self.cached = orientation;
            self.cached_basis_is_direct = true;
            self.cached_basis_revision = self.cached_basis_revision.wrapping_add(1);
        }
    }

    /// Synchronize the core with its interpolated pose before an impact.
    /// The original recomputes angular speed from the relative quaternion,
    /// including for equal-inertia balls.
    pub fn synchronize(&mut self, elapsed: Extended, inverse_duration: f32) -> Result<Quaternion> {
        let [x, y, z, w] = self.last.map(load);
        let [a, b, c, d] = self.next.map(load);
        let relative = [
            sub(add(add(mul(-y, c), mul(w, a)), mul(-x, d)), mul(-z, b)),
            sub(add(add(mul(-z, a), mul(-y, d)), mul(w, b)), mul(-x, c)),
            sub(add(add(mul(w, c), mul(-z, d)), mul(-x, b)), mul(-y, a)),
        ]
        .map(store_double);
        let next = self.sample(elapsed, inverse_duration, false)?;
        self.set_anchors(self.last, next);
        self.cache_orientation(self.next);
        let factor = load(2.0 * f64::from(inverse_duration));
        self.angular = relative.map(|v| store_single(mul(factor, load(libm::asin(v)))));
        finite(self.angular)?;
        Ok(self.next)
    }

    pub fn undo_impact_sync(&mut self, next: Quaternion, angular: [f32; 3]) {
        self.angular = angular;
        self.set_anchors(self.last, next);
    }

    pub fn progress(&self) -> RotationProgress {
        RotationProgress {
            // The current and queued core vectors are separate. Physics_RT
            // only adds them during commit_all_async_pushes (0x1000cbd0).
            angular_velocity: self.angular,
            pending_angular_velocity: [0.; 3],
            inertia: self.inertia,
            last_psi_orientation: self.last,
            next_psi_orientation: self.next,
        }
    }

    pub(super) fn next_orientation(&self) -> Quaternion {
        self.next
    }

    pub fn damp(&mut self, scale: [f32; 3]) -> Result<()> {
        // Both operands are binary32. Their exact product fits the native
        // PC64 register and the last component's intermediate FST m64.
        for (v, factor) in self.angular.iter_mut().zip(scale) {
            *v *= factor;
        }
        finite(self.angular)
    }

    pub fn cache_psi(&mut self) {
        self.cache_orientation(self.next);
    }
    pub fn commit_force_delta(&mut self, delta: [f32; 3]) -> Result<()> {
        for (velocity, value) in self.angular.iter_mut().zip(delta) {
            *velocity = add_single(*velocity, value);
        }
        finite(self.angular)
    }

    pub fn freeze(&mut self) {
        self.angular = [0.0; 3];
        self.set_anchors(self.last, self.last);
        self.delta = [0., 0., 0., 1.];
    }

    pub fn sample(
        &self,
        elapsed: Extended,
        inverse_duration: f32,
        sleeping: bool,
    ) -> Result<Quaternion> {
        let value = if sleeping {
            self.cached
        } else {
            // calc_at_matrix and impact synchronization pass a double
            // after scaling the extended elapsed time (0x10009d8a–0x10009d9c,
            // 0x1000d038–0x1000d043). The async core path supplies an elapsed
            // value that was already stored to f64 (0x1000c534).
            let fraction = store_double(mul(elapsed, load_single(inverse_duration)));
            self.interpolation.sample(self.last, self.next, fraction)
        };
        finite_quaternion(value)?;
        Ok(value)
    }

    pub fn sample_pose(
        &self,
        elapsed: Extended,
        inverse_duration: f32,
    ) -> Result<(Quaternion, [[f64; 3]; 3], bool)> {
        let orientation = self.sample(elapsed, inverse_duration, false)?;
        let same_orientation = orientation.map(f64::to_bits) == self.cached.map(f64::to_bits);
        let (basis, direct) = if elapsed.is_zero() || same_orientation {
            (
                self.cached_basis,
                same_orientation && self.cached_basis_is_direct,
            )
        } else {
            (matrix(orientation), true)
        };
        Ok((orientation, basis, direct))
    }

    pub fn sample_matrix(
        &self,
        elapsed: Extended,
        inverse_duration: f32,
        sleeping: bool,
    ) -> Result<[[f64; 3]; 3]> {
        let q = if sleeping || elapsed.is_zero() {
            self.cached
        } else {
            self.sample(elapsed, inverse_duration, false)?
        };
        finite_quaternion(q)?;
        Ok(self.matrix_for_sample(q))
    }

    fn matrix_for_sample(&self, q: Quaternion) -> [[f64; 3]; 3] {
        self.basis_for_sample(q, || matrix(q))
    }

    pub(super) fn basis_for_sample(
        &self,
        q: Quaternion,
        direct: impl FnOnce() -> [[f64; 3]; 3],
    ) -> [[f64; 3]; 3] {
        if q.map(f64::to_bits) == self.cached.map(f64::to_bits) {
            self.cached_basis
        } else {
            direct()
        }
    }

    pub fn integrate(&mut self, delta: f64, limit: &AngularSpeedLimit) -> Result<()> {
        self.integrate_motion(delta, limit, true)
    }

    pub(super) fn integrate_impact(&mut self, delta: f64, limit: &AngularSpeedLimit) -> Result<()> {
        // An impact rebuilds the interpolation to the next PSI from the
        // resolved angular velocity. Only a scheduled PSI applies gyroscopic
        // acceleration, and the clipping limit still uses the full PSI step.
        self.integrate_motion(delta, limit, false)
    }

    fn integrate_motion(
        &mut self,
        delta: f64,
        limit: &AngularSpeedLimit,
        gyroscopic: bool,
    ) -> Result<()> {
        limit.apply(&mut self.angular);
        let change = if self.equal_inertia || !gyroscopic {
            delta_quaternion(self.angular, delta, false)
        } else {
            let (steps, dt) = gyroscopic_substeps(self.angular, delta);
            let mut change = delta_quaternion(self.angular, dt, true);
            // calc_rotation_matrix stores the coefficients to f64
            // (0x1001e4c3–0x1001e4fc) before forming each acceleration.
            let ri = self.inertia;
            let inverse = ri.map(|v| 1.0_f32 / v);
            let diff: [f64; 3] = std::array::from_fn(|axis| {
                let j = (axis + 1) % 3;
                let k = (axis + 2) % 3;
                store_double(mul(
                    sub(load_single(ri[j]), load_single(ri[k])),
                    load_single(inverse[axis]),
                ))
            });
            for i in 1..=steps {
                let w = self.angular;
                let hp: [f32; 3] = std::array::from_fn(|axis| {
                    let j = (axis + 1) % 3;
                    let k = (axis + 2) % 3;
                    store_single(mul(mul_single(w[j], w[k]), load(diff[axis])))
                });
                for axis in 0..3 {
                    let value = add(mul(load_single(hp[axis]), load(dt)), load_single(w[axis]));
                    self.angular[axis] = store_single(if axis == 2 {
                        load(store_double(value))
                    } else {
                        value
                    });
                }
                if i < steps {
                    change = multiply(delta_quaternion(self.angular, dt, true), change);
                }
            }
            change
        };
        self.delta = change;
        let next = fast_normalize(multiply(self.next, change))?;
        self.set_anchors(self.next, next);
        finite(self.angular)?;
        finite_quaternion(self.next)
    }

    fn set_anchors(&mut self, last: Quaternion, next: Quaternion) {
        self.last = last;
        self.next = next;
        self.interpolation = Interpolation::new(last, next);
    }
    pub(super) fn collision_delta(&self) -> Quaternion {
        self.delta
    }
    pub fn collision_axis(&self, inverse_duration: f32) -> (f32, [f32; 3]) {
        let [x, y, z, _] = self.delta;
        let square = (x * x + y * y) + z * z;
        if square < 1e-19 * (1. - 16. * f64::EPSILON) {
            return (0., [1., 0., 0.]);
        }
        if (1e-19 * (1. + 16. * f64::EPSILON)..4.).contains(&square) {
            let angle = square.sqrt();
            let inverse = 1. / angle;
            let cube = square * angle;
            let omega =
                (angle + cube * f64::from(1_f32 / 6.) + (cube * square) * f64::from(0.40414_f32))
                    * (2. * f64::from(inverse_duration));
            let certified = |v: f64, bound: f64| {
                let error = bound * (96. * f64::EPSILON) + f64::MIN_POSITIVE;
                v.is_finite() && ((v - error) as f32).to_bits() == ((v + error) as f32).to_bits()
            };
            let mut axis = [0.; 3];
            if certified(omega, omega.abs())
                && (0..3).all(|i| {
                    let row = self.cached_basis[i];
                    let (a, b, c) = (row[0] * x, row[1] * y, row[2] * z);
                    let projected = if i == 0 { (c + b) + a } else { (a + c) + b };
                    let v = projected * inverse;
                    axis[i] = v as f32;
                    // The four refinements plus the seed correction give the
                    // native reciprocal sqrt to within the binary64 error bound.
                    certified(v, (a.abs() + b.abs() + c.abs()) * inverse)
                        || ((row[0] == 0. || x == 0.)
                            && (row[1] == 0. || y == 0.)
                            && (row[2] == 0. || z == 0.))
                })
            {
                return (omega as f32, axis);
            }
        }
        let c = [self.delta[0], self.delta[1], self.delta[2]].map(load);
        let square = add(add(mul(c[0], c[0]), mul(c[1], c[1])), mul(c[2], c[2]));
        if square <= load(1e-19) {
            return (0., [1., 0., 0.]);
        }
        let saved = store_double(square);
        let high = (saved.to_bits() >> 32) as u32;
        let mut inverse = load(f64::from_bits(
            u64::from(((0x7ff00000 - high) >> 1) + 0x1ff00000) << 32,
        ));
        let half = mul(square, load(0.5));
        inverse = mul(
            inverse,
            add(load(1.), sub(load(0.5), mul(mul(half, inverse), inverse))),
        );
        // calc_psi_rotation_axis uses the full double inverse square root:
        // one seed correction followed by four Newton corrections.
        for _ in 0..4 {
            inverse = mul(
                inverse,
                add(load(1.), sub(load(0.5), mul(mul(inverse, inverse), half))),
            );
        }
        let angle = mul(inverse, load(saved));
        let a2 = mul(angle, angle);
        let a3 = mul(a2, angle);
        let polynomial = add(
            add(
                mul(mul(a3, a2), load_single(0.40414_f32)),
                mul(a3, load_single(1.0_f32 / 6.0)),
            ),
            angle,
        );
        let omega = mul(polynomial, load_single(inverse_duration));
        let axis = std::array::from_fn(|i| {
            let m = self.cached_basis;
            let value = if i == 0 {
                add(
                    add(mul(load(m[i][2]), c[2]), mul(load(m[i][1]), c[1])),
                    mul(load(m[i][0]), c[0]),
                )
            } else {
                load(store_double(add(
                    add(mul(load(m[i][0]), c[0]), mul(load(m[i][2]), c[2])),
                    mul(load(m[i][1]), c[1]),
                )))
            };
            store_single(mul(value, inverse))
        });
        (store_single(add(omega, omega)), axis)
    }
}

/// Angular part of IVP_Core::async_push_core_ws.
pub(super) fn accumulate_offset_impulse(
    matrix: [[f64; 3]; 3],
    inverse_inertia: [f32; 3],
    offset: [f32; 3],
    impulse: [f32; 3],
    pending: &mut [f32; 3],
) {
    let cross: [f32; 3] = std::array::from_fn(|axis| {
        let y = (axis + 1) % 3;
        let z = (axis + 2) % 3;
        store_single(sub(
            mul(load_single(offset[y]), load_single(impulse[z])),
            mul(load_single(impulse[y]), load_single(offset[z])),
        ))
    });
    for axis in 0..3 {
        let p = [2, 1, 0].map(|r| mul(load(matrix[r][axis]), load_single(cross[r])));
        let p = add(add(p[0], p[1]), p[2]);
        let p = if axis == 2 {
            load(store_double(p))
        } else {
            load_single(store_single(p))
        };
        let p = mul(p, load_single(inverse_inertia[axis]));
        let p = if axis == 2 {
            p
        } else {
            load_single(store_single(p))
        };
        pending[axis] = store_single(add(p, load_single(pending[axis])));
    }
}

pub(super) fn matrix(q: Quaternion) -> [[f64; 3]; 3] {
    use super::numerics::{
        add_mul_to_double, add_to_double, multiply_to_double, one_minus_sum_to_double,
        spill_double, sub_mul_to_double, sub_to_double,
    };
    let [x, y, z, w] = q;
    if z.abs() < 1e150 && x.is_finite() && y.is_finite() && w.is_finite() {
        let x2 = x + x;
        let y2 = y + y;
        let z2 = z + z;
        let xx = multiply_to_double(x2, x);
        let xy = multiply_to_double(y2, x);
        let xz = multiply_to_double(z2, x);
        let yy = multiply_to_double(y2, y);
        let yz = multiply_to_double(z2, y);
        let zz = multiply_to_double(z2, z);
        let wx = multiply_to_double(x2, w);
        let wy = multiply_to_double(y2, w);
        return [
            [
                one_minus_sum_to_double(zz, yy),
                sub_mul_to_double(xy, z2, w),
                add_to_double(wy, xz),
            ],
            [
                add_mul_to_double(xy, z2, w),
                one_minus_sum_to_double(zz, xx),
                sub_to_double(yz, wx),
            ],
            [
                sub_to_double(xz, wy),
                add_to_double(wx, yz),
                one_minus_sum_to_double(yy, xx),
            ],
        ];
    }
    let x2 = x + x;
    let y2 = y + y;
    let z2 = add(load(z), load(z));
    let xx = load(multiply_to_double(x2, x));
    let xy = load(multiply_to_double(y2, x));
    let xz = spill_double(mul(z2, load(x)));
    let yy = load(multiply_to_double(y2, y));
    let yz = spill_double(mul(z2, load(y)));
    let zz = spill_double(mul(z2, load(z)));
    let wx = load(multiply_to_double(x2, w));
    let wy = load(multiply_to_double(y2, w));
    let wz = mul(z2, load(w));
    let one = load(1.0);
    [
        [sub(one, add(zz, yy)), sub(xy, wz), add(wy, xz)],
        [add(wz, xy), sub(one, add(zz, xx)), sub(yz, wx)],
        [sub(xz, wy), add(wx, yz), sub(one, add(yy, xx))],
    ]
    .map(|r| r.map(store_double))
}

pub(super) fn initial_orientation(q: Quaternion) -> Quaternion {
    from_matrix(matrix(normalize(q)))
}

fn normalize(q: Quaternion) -> Quaternion {
    let s = square(q.map(load));
    if s <= load(1.0e-19) {
        return q;
    }
    let factor = div(load(1.0), square_root(s));
    q.map(|v| store_double(mul(factor, load(v))))
}

pub(super) fn from_matrix(m: [[f64; 3]; 3]) -> Quaternion {
    let m = m.map(|r| r.map(load));
    let trace = add(add(m[2][2], m[0][0]), m[1][1]);
    let half = load(0.5);
    let one = load(1.0);
    let q = if trace > load(0.0) {
        let root = square_root(add(trace, one));
        let scale = div(half, root);
        [
            mul(sub(m[2][1], m[1][2]), scale),
            mul(sub(m[0][2], m[2][0]), scale),
            mul(sub(m[1][0], m[0][1]), scale),
            mul(root, half),
        ]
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
        let root = square_root(add(sub(m[i][i], add(m[k][k], m[j][j])), one));
        let scale = if root.is_zero() {
            root
        } else {
            div(half, root)
        };
        let mut q = [load(0.0); 4];
        q[i] = mul(root, half);
        q[j] = mul(add(m[j][i], m[i][j]), scale);
        q[k] = mul(add(m[k][i], m[i][k]), scale);
        q[3] = mul(sub(m[k][j], m[j][k]), scale);
        q
    };
    normalize(q.map(store_double))
}
fn div(a: Extended, b: Extended) -> Extended {
    a / b
}
fn square(q: [Extended; 4]) -> Extended {
    add(
        add(add(mul(q[0], q[0]), mul(q[1], q[1])), mul(q[2], q[2])),
        mul(q[3], q[3]),
    )
}

fn square_angular(angular: [f32; 3]) -> Extended {
    let [x, y, z] = angular.map(|v| mul_single(v, v));
    add(add(x, y), z)
}

fn equal_inertia(inertia: [f32; 3], inverse: [f32; 3], inverse_z: Extended) -> bool {
    // calc_calc (0x1000d1a0–0x1000d22a) rounds reciprocal X and Y before
    // subtracting. Reciprocal Z survives its f32 store on the x87 stack.
    let [x, y, _] = inverse;
    let xy = add_single(x, -y);
    let yz = store_single(sub(load_single(y), inverse_z));
    let zx = sub(inverse_z, load_single(x));
    let difference_square = add(add(mul(zx, zx), mul_single(xy, xy)), mul_single(yz, yz));
    let scale = load(f64::from_bits(0x3f84_7ae1_51eb_8520));
    difference_square < mul(square_angular(inertia), scale)
}

fn gyroscopic_substeps(angular: [f32; 3], delta: f64) -> (usize, f64) {
    // calc_rotation_matrix (0x1001e463–0x1001e4ad) keeps the squared
    // speed and both products with dt in x87 registers.
    const LIMIT: f64 = f64::from_bits(0x3f9c71c71c71c71c);
    let [x, y, z] = angular.map(f64::from);
    let estimate = ((x * x + y * y) + z * z) * delta * delta;
    // The f32 squares are exact in f64. The remaining rounded operations
    // on these nonnegative magnitudes cannot cross a factor-of-two margin.
    if estimate < LIMIT * 0.5 {
        return (1, delta);
    }
    let dt = load(delta);
    let angle = mul(mul(square_angular(angular), dt), dt);
    if angle > load(LIMIT) {
        let steps = 1 + square_root(mul(angle, load(144.))).trunc_to_i32() as usize;
        (steps, store_double(dt / load(steps as f64)))
    } else {
        (1, delta)
    }
}

fn delta_quaternion(angular: [f32; 3], delta: f64, polynomial: bool) -> Quaternion {
    let half = mul(load(delta), load(0.5));
    let sin = |a: Extended| {
        if polynomial {
            sub(a, mul(mul(mul(a, a), a), load_single(1.0_f32 / 6.0)))
        } else {
            sine(a)
        }
    };
    let mut q = [
        store_double(sin(mul(load_single(angular[0]), half))),
        store_double(sin(mul(load_single(angular[1]), half))),
        0.0,
        0.0,
    ];
    let mut z = sin(mul(half, load_single(angular[2])));
    q[2] = store_double(z);
    let x = load(q[0]);
    let y = load(q[1]);
    let mut s = if polynomial {
        add(add(mul(z, z), mul(y, y)), mul(x, x))
    } else {
        add(add(mul(x, x), mul(y, y)), mul(z, z))
    };
    if !polynomial && s > load(1.0) {
        let factor = div(load(1.0 - 1.0e-8), square_root(s));
        q[0] = store_double(mul(factor, load(q[0])));
        q[1] = store_double(mul(factor, load(q[1])));
        z = mul(factor, load(q[2]));
        q[2] = store_double(z);
        s = add(
            add(mul(z, z), mul(load(q[1]), load(q[1]))),
            mul(load(q[0]), load(q[0])),
        );
    }
    q[3] = store_double(square_root(sub(load(1.0), s)));
    q
}

fn multiply(a: Quaternion, b: Quaternion) -> Quaternion {
    let a = a.map(load);
    let b = b.map(load);
    [
        sub(
            add(add(mul(a[0], b[3]), mul(b[2], a[1])), mul(a[3], b[0])),
            mul(a[2], b[1]),
        ),
        sub(
            add(add(mul(a[3], b[1]), mul(b[3], a[1])), mul(a[2], b[0])),
            mul(b[2], a[0]),
        ),
        sub(
            add(add(mul(a[3], b[2]), mul(a[0], b[1])), mul(a[2], b[3])),
            mul(b[0], a[1]),
        ),
        sub(
            sub(sub(mul(a[3], b[3]), mul(a[0], b[0])), mul(a[1], b[1])),
            mul(a[2], b[2]),
        ),
    ]
    .map(store_double)
}

fn fast_normalize(q: Quaternion) -> Result<Quaternion> {
    let s = load(store_double(square(q.map(load))));
    let one = load(1.0);
    let half = load(0.5);
    if sub(one, s).abs() <= load(1.0e-12) {
        return Ok(q);
    }
    let mut factor = sub(load(1.5), mul(s, half));
    for _ in 0..32 {
        factor = add(factor, mul(sub(one, mul(mul(factor, factor), s)), half));
        if sub(one, mul(mul(factor, factor), s)).abs() <= load(1.0e-12) {
            return Ok(q.map(|v| store_double(mul(factor, load(v)))));
        }
    }
    Err(Error(
        "IVP quaternion normalization did not converge".into(),
    ))
}

#[derive(Debug, Clone, Copy)]
enum Interpolation {
    Linear([Extended; 4]),
    Spherical {
        omega: f64,
        inverse: Extended,
        sign: f32,
    },
}

impl Interpolation {
    fn new(from: Quaternion, to: Quaternion) -> Self {
        // set_interpolate_smoothly tests the unspilled dot product
        // (0x10019330–0x10019380). The branch and the coefficients up to
        // the first multiply by t depend only on the two PSI anchors.
        let a = from.map(load);
        let b = to.map(load);
        let cosine = add(
            add(add(mul(a[2], b[2]), mul(a[1], b[1])), mul(b[3], a[3])),
            mul(a[0], b[0]),
        );
        let sign = if cosine > load(0.) { 1. } else { -1. };
        let cosine = cosine.abs();
        if cosine < load(1.0 - f64::from(0.001_f32)) {
            // The captured CRT uses fdlibm's binary64 acos path.
            let cosine = store_double(cosine);
            let omega = libm::acos(cosine);
            let cosine = load(cosine);
            let one = load(1.);
            let inverse = div(one, square_root(sub(one, mul(cosine, cosine))));
            Self::Spherical {
                omega,
                inverse,
                sign,
            }
        } else {
            Self::Linear(std::array::from_fn(|i| {
                sub(mul(load_single(sign), b[i]), a[i])
            }))
        }
    }

    fn sample(&self, from: Quaternion, to: Quaternion, time: f64) -> Quaternion {
        let a = from.map(load);
        let t = load(time);
        match self {
            Self::Spherical {
                omega,
                inverse,
                sign,
            } => {
                let b = to.map(load);
                let omega = load(*omega);
                let s0 = mul(*inverse, sine(mul(sub(load(1.), t), omega)));
                let s1 = mul(
                    mul(sine(mul(omega, t)), load_single(*sign)),
                    load(store_double(*inverse)),
                );
                std::array::from_fn(|axis| {
                    store_double(if axis == 3 {
                        add(mul(s1, b[axis]), mul(s0, a[axis]))
                    } else {
                        add(mul(s0, a[axis]), mul(s1, b[axis]))
                    })
                })
            }
            Self::Linear(difference) => {
                // The native instruction sequence keeps W extended for
                // the norm while it reloads the first three components.
                let wide = std::array::from_fn(|i| add(mul(difference[i], t), a[i]));
                let q = wide.map(store_double);
                let s = mul(
                    square([load(q[0]), load(q[1]), load(q[2]), wide[3]]),
                    load(0.5),
                );
                let mut factor = sub(load(1.5), s);
                for _ in 0..2 {
                    factor = add(factor, sub(load(0.5), mul(mul(factor, factor), s)));
                }
                q.map(|v| store_double(mul(factor, load(v))))
            }
        }
    }
}

pub(super) fn finite_quaternion(q: Quaternion) -> Result<()> {
    if q.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(Error("non-finite native quaternion".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angular_speed_limit_matches_native_comparison_and_component_stores() {
        for (inverse_psi, angular, expected) in [
            (
                0x4050_8000_0000_0000,
                [0x423d_f4c8, 0x4285_e25e, 0x427d_58d2],
                [0x423d_f4c8, 0x4285_e25e, 0x427d_58d2],
            ),
            (
                0x4050_7fff_f7c0_0004,
                [0x4234_4b35, 0x428d_e766, 0x4272_b985],
                [0x4222_43af, 0x427f_6d51, 0x425a_73c4],
            ),
        ] {
            let limit = AngularSpeedLimit::new(load(f64::from_bits(inverse_psi)));
            let mut angular = angular.map(f32::from_bits);
            limit.apply(&mut angular);
            assert_eq!(angular.map(f32::to_bits), expected);
        }
    }

    #[test]
    fn inertia_flag_uses_the_native_mixed_precision_reciprocals() {
        for (inertia, equal) in [
            ([0x3fbb_4376, 0x3fbd_6a0f, 0x4008_6db6], true),
            ([0x408c_1879, 0x4030_036e, 0x3fc2_59e0], false),
        ] {
            let rotation = Rotation::from_parameters(
                1.,
                [0., 0., 0., 1.],
                [0.; 3],
                Some(inertia.map(f32::from_bits)),
                1.,
            );
            assert_eq!(rotation.equal_inertia, equal);
        }
    }

    #[test]
    fn gyroscopic_subdivision_matches_the_native_threshold_and_step_store() {
        // The former f32 sum selected three steps for the first vector
        // and one for the second. Both results straddled the x87 compare.
        let delta = f64::from_bits(0x3f91_1111_1111_1111);
        for (angular, steps, dt_bits) in [
            ([0x4003_10de, 0x410e_f529, 0x407f_cbb5], 1, delta.to_bits()),
            (
                [0x409a_d530, 0x40f8_1406, 0x4081_f043],
                3,
                0x3f76_c16c_16c1_6c17,
            ),
        ] {
            let result = gyroscopic_substeps(angular.map(f32::from_bits), delta);
            assert_eq!((result.0, result.1.to_bits()), (steps, dt_bits));
        }
    }

    #[test]
    fn sine_rotation_increment_matches_the_native_stores() {
        let angular = [1., 0.25, -2.0_f32.powi(-15)];
        let delta = 1. / 66.;
        assert_eq!(
            delta_quaternion(angular, delta, false).map(f64::to_bits),
            [
                0x3f7f_07ae_7cc1_f3e5,
                0x3f5f_07c0_b940_4576,
                0xbe8f_07c1_f07c_1eba,
                0x3fef_ffc0_0f17_60b6,
            ]
        );
    }

    fn bits(m: [[f64; 3]; 3]) -> [[u64; 3]; 3] {
        m.map(|row| row.map(f64::to_bits))
    }

    #[test]
    fn first_psi_replaces_the_composed_initial_matrix_for_the_same_quaternion() {
        let orientation = [
            0.,
            f64::from_bits(0xbfeb_48d3_fa90_b0ee),
            0.,
            f64::from_bits(0x3fe0_b84e_fcab_679e),
        ];
        let mut rotation = Rotation::from_parameters(1., orientation, [0.; 3], None, 1.);
        assert_eq!(
            rotation.cached.map(f64::to_bits),
            rotation.next.map(f64::to_bits)
        );
        assert_eq!(rotation.cached_matrix()[1][2].to_bits(), 0.0_f64.to_bits());
        assert!(!rotation.sample_pose(load(0.), 66.).unwrap().2);

        let before = rotation.cached_basis_revision();
        rotation.cache_psi();
        assert_eq!(
            rotation.cached_matrix()[1][2].to_bits(),
            (-0.0_f64).to_bits()
        );
        let direct = rotation.cached_basis_revision();
        assert_ne!(direct, before);
        rotation.cache_psi();
        assert_eq!(rotation.cached_basis_revision(), direct);
    }

    #[test]
    fn offset_impulse_keeps_the_difference_between_nearly_equal_products() {
        let e = f32::EPSILON;
        let mut pending = [0.; 3];
        accumulate_offset_impulse(
            matrix([0., 0., 0., 1.]),
            [1.; 3],
            [1. + e, 1., 0.],
            [1., 1. - e, 0.],
            &mut pending,
        );
        assert_eq!(pending, [0., 0., -(e * e)]);
    }

    #[test]
    fn progress_reads_the_stored_core_velocity_without_committing() {
        let mut rotation = Rotation::from_parameters(3.0, [0., 0., 0., 1.], [0.; 3], None, 1.0);
        let angular = [0x8000_0000, 0x8000_0002, 0x3d46_2615].map(f32::from_bits);
        rotation.replace_velocity(angular);
        assert_eq!(
            rotation.progress().angular_velocity.map(f32::to_bits),
            angular.map(f32::to_bits),
        );
        rotation.commit_force_delta([0.; 3]).unwrap();
        assert_eq!(rotation.progress().angular_velocity[0].to_bits(), 0);
    }

    #[test]
    fn cached_basis_tracks_psi_impacts_and_sleep_bit_for_bit() {
        let mut rotation = Rotation::from_parameters(
            2.5,
            [0.1, -0.3, 0.2, 0.9],
            [0.2, -0.1, 0.7],
            Some([0.4, 0.7, 0.5]),
            2.,
        );
        let dt = 1. / 66.;
        let inverse_duration = super::super::numerics::reciprocal_single(dt);
        for _ in 0..30 {
            assert_eq!(
                bits(rotation.cached_matrix()),
                bits(matrix(rotation.cached))
            );
            rotation.commit_force_delta([0.03, -0.04, 0.02]).unwrap();
            rotation
                .damp(super::super::numerics::angular_damping_scale([0.1; 3], dt))
                .unwrap();
            rotation.cache_psi();
            assert_eq!(
                bits(rotation.cached_matrix()),
                bits(matrix(rotation.cached))
            );
            rotation
                .integrate(dt, &AngularSpeedLimit::new(load(66.)))
                .unwrap();
            let (sample, basis, direct) = rotation
                .sample_pose(load(dt * 0.3), inverse_duration)
                .unwrap();
            assert!(direct);
            assert_eq!(bits(basis), bits(matrix(sample)));
            for sleeping in [false, true] {
                for elapsed in [0., dt * 0.3, dt] {
                    let q = if sleeping || elapsed == 0. {
                        rotation.cached
                    } else {
                        rotation
                            .sample(load(elapsed), inverse_duration, false)
                            .unwrap()
                    };
                    assert_eq!(
                        bits(
                            rotation
                                .sample_matrix(load(elapsed), inverse_duration, sleeping)
                                .unwrap()
                        ),
                        bits(matrix(q)),
                    );
                }
            }
            rotation
                .synchronize(load(dt * 0.4), inverse_duration)
                .unwrap();
            assert_eq!(
                bits(rotation.cached_matrix()),
                bits(matrix(rotation.cached))
            );
        }
        rotation.freeze();
        assert_eq!(
            bits(rotation.cached_matrix()),
            bits(matrix(rotation.cached))
        );
        rotation.cache_psi();
        assert_eq!(
            bits(rotation.cached_matrix()),
            bits(matrix(rotation.cached))
        );
        // Equality of floating-point values alone must not hide a sign change.
        rotation.cache_orientation([0., 0., 0., 1.]);
        rotation.cache_orientation([-0., 0., 0., 1.]);
        assert_eq!(rotation.cached[0].to_bits(), (-0.0_f64).to_bits());
        assert_eq!(
            bits(rotation.cached_matrix()),
            bits(matrix(rotation.cached))
        );
    }

    #[test]
    fn interpolation_scales_the_elapsed_time_before_its_native_writeback() {
        use crate::numerics::sub_double_spilled;

        let from = [0., -0., 0., 1.];
        let to = [0.02, 0., 0., (1.0_f64 - 0.02_f64.powi(2)).sqrt()];
        let mut rotation = Rotation::from_parameters(1., from, [0.; 3], None, 1.);
        rotation.set_anchors(from, to);
        let previous = 2.0_f64.powi(-54) + 2.0_f64.powi(-66);
        let elapsed = sub(load(1.), load(previous));
        let actual = rotation.sample(elapsed, 0.75, false).unwrap();
        assert_eq!(
            actual.map(f64::to_bits),
            [0x3f8e_b89d_6de4_b60e, 0, 0, 0x3fef_ff14_0a17_ee56],
        );

        // IVP_Core::calc_at_matrix spills before scaling. The second
        // timestamp makes this boundary observable in the quaternion.
        let previous = 2.0_f64.powi(-54) + 2.0_f64.powi(-64);
        let elapsed = sub_double_spilled(1., previous);
        let actual = rotation.sample(elapsed, 0.75, false).unwrap();
        assert_eq!(
            actual.map(f64::to_bits),
            [0x3f8e_b89d_6de4_b60d, 0, 0, 0x3fef_ff14_0a17_ee56],
        );

        for (time, x) in [(0.25, 0x3f74_7b13_9e98_795f), (0.5, 0x3f84_7b24_668e_6e43)] {
            assert_eq!(
                rotation.sample(load(time), 1., false).unwrap()[0].to_bits(),
                x
            );
        }
    }
}
