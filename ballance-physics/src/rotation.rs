//! IVP quaternion integration and angular dynamics. Operation order and f32/f64
//! stores follow the pinned IVP reference, including its approximate integrator.

use super::numerics::{
    CertifiedDot, Extended, add, add_single, certify_double_sum, div_rem_exact_opt, finite,
    fma_or_mul_add_opt, load, load_single, mul, mul_single, sine, square_root, store_double,
    store_single, sub, two_prod_err, two_prod_err_opt, two_sum,
};
use crate::{Error, Result};

type Quaternion = [f64; 4];

/// The default IVP anomaly manager checks the squared linear speed and
/// leaves 1% headroom when it rescales the vector (0x1002f5ef, 0x1002f6d0).
#[inline]
pub(super) fn limit_linear_speed(velocity: &mut [f32; 3]) {
    const MAX: f32 = 2000.0;
    // As for angular velocity, avoid x87 work far below the boundary.
    let [x, y, z] = velocity.map(f64::from);
    if (x * x + y * y) + z * z < f64::from(MAX * MAX) * 0.5 {
        return;
    }
    let square = square_angular(*velocity);
    if square > mul_single(MAX, MAX) {
        let factor = mul_single(MAX, 0.99) / square_root(square);
        *velocity = velocity.map(|v| store_single(mul(load_single(v), factor)));
    }
}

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
    pub(super) fn apply(&self, angular: &mut [f32; 3]) {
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
                (
                    Interpolation::Linear {
                        diff_hi: ah,
                        diff_lo: al,
                        sign: sa,
                    },
                    Interpolation::Linear {
                        diff_hi: bh,
                        diff_lo: bl,
                        sign: sb,
                    },
                ) => {
                    ah.map(f64::to_bits) == bh.map(f64::to_bits)
                        && al.map(f64::to_bits) == bl.map(f64::to_bits)
                        && sa.to_bits() == sb.to_bits()
                }
                (
                    Interpolation::Spherical {
                        omega: oa,
                        inverse: ia,
                        sign: sa,
                        ..
                    },
                    Interpolation::Spherical {
                        omega: ob,
                        inverse: ib,
                        sign: sb,
                        ..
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
        self.angular = relative
            .map(|v| store_single(mul(factor, load(super::numerics::retail_asin(v)))));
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

    #[inline]
    pub fn sample_with_f64_elapsed(
        &self,
        dt: f64,
        inverse_duration: f32,
    ) -> Result<Quaternion> {
        let fraction = super::numerics::multiply_to_double(dt, f64::from(inverse_duration));
        let value = self.interpolation.sample(self.last, self.next, fraction);
        finite_quaternion(value)?;
        Ok(value)
    }

    #[inline]
    pub fn basis_for_orientation(
        &self,
        orientation: Quaternion,
        elapsed_zero: bool,
    ) -> ([[f64; 3]; 3], bool) {
        let same_orientation = orientation.map(f64::to_bits) == self.cached.map(f64::to_bits);
        if elapsed_zero || same_orientation {
            (
                self.cached_basis,
                same_orientation && self.cached_basis_is_direct,
            )
        } else {
            (matrix(orientation), true)
        }
    }

    #[cfg(test)]
    pub fn sample_pose(
        &self,
        elapsed: Extended,
        inverse_duration: f32,
    ) -> Result<(Quaternion, [[f64; 3]; 3], bool)> {
        let orientation = self.sample(elapsed, inverse_duration, false)?;
        let (basis, direct) = self.basis_for_orientation(orientation, elapsed.is_zero());
        Ok((orientation, basis, direct))
    }

    #[inline]
    pub fn sample_matrix_with_f64_elapsed(
        &self,
        dt: f64,
        inverse_duration: f32,
    ) -> Result<[[f64; 3]; 3]> {
        let q = if dt == 0.0 {
            self.cached
        } else {
            self.sample_with_f64_elapsed(dt, inverse_duration)?
        };
        finite_quaternion(q)?;
        Ok(self.matrix_for_sample(q))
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

const CERT_SCALE: f64 = 1.0 + (1.0 / 512.0);
// 2^-450: any nonzero product of values with magnitude >= 2^-450 has magnitude >= 2^-900,
// strictly above subnormal range (2^-1022) and safe for pure-FP midpoint certification.
const MATRIX_MIN_NONZERO: f64 = f64::from_bits((1023_u64 - 450) << 52);

#[inline(always)]
fn cert_exact_fp<const HW_FMA: bool>(val: f64, err_abs: f64) -> bool {
    let ap = val.abs();
    fma_or_mul_add_opt::<HW_FMA>(-err_abs, CERT_SCALE, ap) == ap
}

#[inline(always)]
fn cert_signed_fp<const HW_FMA: bool>(val: f64, err: f64) -> bool {
    fma_or_mul_add_opt::<HW_FMA>(err, CERT_SCALE, val) == val
}

#[inline(always)]
fn add_unit_fp<const HW_FMA: bool>(a: f64, b: f64) -> (f64, bool) {
    let s = a + b;
    let aa = a.abs();
    let ab = b.abs();
    // When exponents differ by <= 10, `a + b` spans at most 64 bits and is
    // exact in x87 PC64 (zero double-rounding even at binary64 midpoints).
    if aa == 0.0 || ab == 0.0 || (aa < 1024.0 * ab && ab < 1024.0 * aa) {
        return (s, true);
    }
    let v = s - a;
    let err = (a - (s - v)) + (b - v);
    (s, cert_signed_fp::<HW_FMA>(s, err))
}

#[inline(always)]
fn one_minus_sum_fp<const HW_FMA: bool>(a: f64, b: f64) -> (f64, bool) {
    let (ab_s, ab_e) = two_sum(a, b);
    let (s, s_e) = two_sum(1.0, -ab_s);
    let tail = s_e - ab_e;
    // When a, b in {0} U [2^-9, 2] and |1 - (a + b)| < 4, every input is an
    // exact multiple of 2^-61 and both PC64 steps span <= 63 bits (exact),
    // while `tail = s_e - ab_e` fits in <= 11 bits (exact in binary64), so
    // `s + tail` equals RN_53(1 - (a + b)) bit-for-bit even at midpoints.
    const MIN_EXACT: f64 = 1.0 / 512.0; // 2^-9
    if a >= 0.0
        && b >= 0.0
        && a <= 2.0
        && b <= 2.0
        && (a == 0.0 || a >= MIN_EXACT)
        && (b == 0.0 || b >= MIN_EXACT)
        && s.abs() < 2.0
    {
        return (s + tail, true);
    }
    let (sum, rem) = two_sum(s, tail);
    let unc = (a.abs() + b.abs() + ab_s.abs() + s.abs()) * 2.0_f64.powi(-62);
    let ok = cert_exact_fp::<HW_FMA>(sum, rem.abs() + unc)
        || (s == 0.0 && s_e == 0.0 && ab_e == 0.0);
    (if tail == 0.0 { s } else { sum }, ok)
}

#[inline(always)]
fn add_prod_fp<const HW_FMA: bool>(base: f64, p: f64, pe: f64) -> (f64, bool) {
    let (s, se) = two_sum(base, p);
    let tail = se + pe;
    let (sum, rem) = two_sum(s, tail);
    let unc = (p.abs() + s.abs()) * 2.0_f64.powi(-62);
    let ok = cert_exact_fp::<HW_FMA>(sum, rem.abs() + unc)
        || (s == 0.0 && se == 0.0 && pe == 0.0);
    (if tail == 0.0 { s } else { sum }, ok)
}

#[inline(always)]
fn fast_add_unit_fallback(a: f64, b: f64) -> f64 {
    let (s, ok) = add_unit_fp::<false>(a, b);
    if ok {
        s
    } else {
        super::numerics::add_to_double(a, b)
    }
}

#[inline(always)]
fn fast_one_minus_sum_fallback(a: f64, b: f64) -> f64 {
    let (sum, ok) = one_minus_sum_fp::<false>(a, b);
    if ok {
        return sum;
    }
    super::numerics::one_minus_sum_to_double(a, b)
}

#[inline(always)]
fn fast_add_prod_fallback<const SUB: bool>(base: f64, p: f64, pe: f64, a: f64, b: f64) -> f64 {
    let (sum, ok) = add_prod_fp::<false>(base, p, pe);
    if ok {
        return sum;
    }
    if SUB {
        super::numerics::sub_mul_to_double(base, a, b)
    } else {
        super::numerics::add_mul_to_double(base, a, b)
    }
}

#[inline(always)]
fn matrix_fast_try<const HW_FMA: bool>(q: Quaternion) -> Option<[[f64; 3]; 3]> {
    let [x, y, z, w] = q;
    let ax = x.abs();
    let ay = y.abs();
    let az = z.abs();
    let aw = w.abs();
    let in_range = (ax < 2.0)
        & (ay < 2.0)
        & (az < 2.0)
        & (aw < 2.0)
        & ((ax == 0.0) | (ax >= MATRIX_MIN_NONZERO))
        & ((ay == 0.0) | (ay >= MATRIX_MIN_NONZERO))
        & ((az == 0.0) | (az >= MATRIX_MIN_NONZERO))
        & ((aw == 0.0) | (aw >= MATRIX_MIN_NONZERO));
    if !in_range {
        return None;
    }
    let x2 = x + x;
    let y2 = y + y;
    let z2 = z + z;
    let xx = x2 * x;
    let xy = y2 * x;
    let xz = z2 * x;
    let yy = y2 * y;
    let yz = z2 * y;
    let zz = z2 * z;
    let wx = x2 * w;
    let wy = y2 * w;
    let wz_p = z2 * w;
    let wz_e = if z2 == 0.0 || w == 0.0 {
        0.0
    } else {
        two_prod_err_opt::<HW_FMA>(z2, w, wz_p)
    };
    let (m00, ok00) = one_minus_sum_fp::<HW_FMA>(zz, yy);
    let (m01, ok01) = add_prod_fp::<HW_FMA>(xy, -wz_p, -wz_e);
    let (m02, ok02) = add_unit_fp::<HW_FMA>(wy, xz);
    let (m10, ok10) = add_prod_fp::<HW_FMA>(xy, wz_p, wz_e);
    let (m11, ok11) = one_minus_sum_fp::<HW_FMA>(zz, xx);
    let (m12, ok12) = add_unit_fp::<HW_FMA>(yz, -wx);
    let (m20, ok20) = add_unit_fp::<HW_FMA>(xz, -wy);
    let (m21, ok21) = add_unit_fp::<HW_FMA>(wx, yz);
    let (m22, ok22) = one_minus_sum_fp::<HW_FMA>(yy, xx);
    let all_ok = cert_signed_fp::<HW_FMA>(xx, two_prod_err_opt::<HW_FMA>(x2, x, xx))
        & cert_signed_fp::<HW_FMA>(xy, two_prod_err_opt::<HW_FMA>(y2, x, xy))
        & cert_signed_fp::<HW_FMA>(xz, two_prod_err_opt::<HW_FMA>(z2, x, xz))
        & cert_signed_fp::<HW_FMA>(yy, two_prod_err_opt::<HW_FMA>(y2, y, yy))
        & cert_signed_fp::<HW_FMA>(yz, two_prod_err_opt::<HW_FMA>(z2, y, yz))
        & cert_signed_fp::<HW_FMA>(zz, two_prod_err_opt::<HW_FMA>(z2, z, zz))
        & cert_signed_fp::<HW_FMA>(wx, two_prod_err_opt::<HW_FMA>(x2, w, wx))
        & cert_signed_fp::<HW_FMA>(wy, two_prod_err_opt::<HW_FMA>(y2, w, wy))
        & ok00
        & ok01
        & ok02
        & ok10
        & ok11
        & ok12
        & ok20
        & ok21
        & ok22;
    all_ok.then_some([[m00, m01, m02], [m10, m11, m12], [m20, m21, m22]])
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
unsafe fn matrix_fast_try_v3(q: Quaternion) -> Option<[[f64; 3]; 3]> {
    matrix_fast_try::<true>(q)
}

pub(super) fn matrix(q: Quaternion) -> [[f64; 3]; 3] {
    #[cfg(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    ))]
    let fast = if super::numerics::has_x86_v3() {
        // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
        unsafe { matrix_fast_try_v3(q) }
    } else {
        matrix_fast_try::<false>(q)
    };
    #[cfg(not(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    )))]
    let fast = matrix_fast_try::<false>(q);
    if let Some(m) = fast {
        return m;
    }
    let [x, y, z, w] = q;
    let ax = x.abs();
    let ay = y.abs();
    let az = z.abs();
    let aw = w.abs();
    if (ax < 2.0)
        & (ay < 2.0)
        & (az < 2.0)
        & (aw < 2.0)
        & ((ax == 0.0) | (ax >= MATRIX_MIN_NONZERO))
        & ((ay == 0.0) | (ay >= MATRIX_MIN_NONZERO))
        & ((az == 0.0) | (az >= MATRIX_MIN_NONZERO))
        & ((aw == 0.0) | (aw >= MATRIX_MIN_NONZERO))
    {
        return matrix_fallback(q);
    }
    matrix_slow(q)
}

#[cold]
#[inline(never)]
fn matrix_fallback(q: Quaternion) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    let x2 = x + x;
    let y2 = y + y;
    let z2 = z + z;
    let mul = |a: f64, b: f64| {
        let p = a * b;
        if cert_signed_fp::<false>(p, two_prod_err(a, b, p)) {
            p
        } else {
            super::numerics::multiply_to_double(a, b)
        }
    };
    let xx = mul(x2, x);
    let xy = mul(y2, x);
    let xz = mul(z2, x);
    let yy = mul(y2, y);
    let yz = mul(z2, y);
    let zz = mul(z2, z);
    let wx = mul(x2, w);
    let wy = mul(y2, w);
    let wz_p = z2 * w;
    let wz_e = if z2 == 0.0 || w == 0.0 {
        0.0
    } else {
        two_prod_err(z2, w, wz_p)
    };
    [
        [
            fast_one_minus_sum_fallback(zz, yy),
            fast_add_prod_fallback::<true>(xy, -wz_p, -wz_e, z2, w),
            fast_add_unit_fallback(wy, xz),
        ],
        [
            fast_add_prod_fallback::<false>(xy, wz_p, wz_e, z2, w),
            fast_one_minus_sum_fallback(zz, xx),
            fast_add_unit_fallback(yz, -wx),
        ],
        [
            fast_add_unit_fallback(xz, -wy),
            fast_add_unit_fallback(wx, yz),
            fast_one_minus_sum_fallback(yy, xx),
        ],
    ]
}

#[cold]
#[inline(never)]
fn matrix_slow(q: Quaternion) -> [[f64; 3]; 3] {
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

#[inline(always)]
fn dd_mul<const HW_FMA: bool>(ah: f64, al: f64, bh: f64, bl: f64) -> (f64, f64) {
    let ph = ah * bh;
    let pl = two_prod_err_opt::<HW_FMA>(ah, bh, ph) + (ah * bl + al * bh);
    (ph, pl)
}

/// 70+ bit double-double evaluation of `sin(xh + xl)` for `|xh| <= 0.85`
/// (covering the full `AngularSpeedLimit` half-angle range up to `pi / 4`).
#[inline(always)]
fn fast_sin_dd<const HW_FMA: bool>(xh: f64, xl: f64) -> Option<(f64, f64)> {
    let ax = xh.abs();
    if ax > 0.85 || !xh.is_finite() || !xl.is_finite() {
        return None;
    }
    if ax < 2.0_f64.powi(-32) {
        if xh == 0.0 && xl == 0.0 {
            return Some((xh, 0.0));
        }
        // FSIN returns the argument unchanged for |x| < 2^-32.
        return if ax >= 2.0_f64.powi(-960) {
            Some((xh, xl))
        } else {
            None
        };
    }
    const C3_HI: f64 = -1.0 / 6.0;
    const C3_LO: f64 = -(1.0 / 3.0) * 2.775_557_561_562_891_4e-17; // -(1/3) * 2^-55
    const C5_HI: f64 = 1.0 / 120.0;
    const C5_LO: f64 = (1.0 / 15.0) * 1.734_723_475_976_807e-18; // (1/15) * 2^-59
    const C7: f64 = -1.0 / 5040.0;
    const C9: f64 = 1.0 / 362_880.0;
    const C11: f64 = -1.0 / 39_916_800.0;
    const C13: f64 = 1.0 / 6_227_020_800.0;
    const C15: f64 = -1.0 / 1_307_674_368_000.0;
    const C17: f64 = 1.0 / 355_687_428_096_000.0;
    const C19: f64 = -1.0 / 121_645_100_408_832_000.0;
    const C21: f64 = 1.0 / 51_090_942_171_709_440_000.0;
    let x2h = xh * xh;
    let x2l = two_prod_err_opt::<HW_FMA>(xh, xh, x2h) + (2.0 * xh) * xl;
    let x3h = xh * x2h;
    let x3l = two_prod_err_opt::<HW_FMA>(xh, x2h, x3h) + (xh * x2l + xl * x2h);
    let t3h = x3h * C3_HI;
    let t3l = two_prod_err_opt::<HW_FMA>(x3h, C3_HI, t3h) + (x3h * C3_LO + x3l * C3_HI);
    let (x5h, x5l) = dd_mul::<HW_FMA>(x3h, x3l, x2h, x2l);
    let (t5h, t5l) = dd_mul::<HW_FMA>(x5h, x5l, C5_HI, C5_LO);
    // Split Horner into even/odd powers of `x^2` (Estrin) to halve FMA latency.
    let x4 = x2h * x2h;
    let p_even = fma_or_mul_add_opt::<HW_FMA>(
        x4,
        fma_or_mul_add_opt::<HW_FMA>(x4, fma_or_mul_add_opt::<HW_FMA>(x4, C19, C15), C11),
        C7,
    );
    let p_odd = fma_or_mul_add_opt::<HW_FMA>(
        x4,
        fma_or_mul_add_opt::<HW_FMA>(x4, fma_or_mul_add_opt::<HW_FMA>(x4, C21, C17), C13),
        C9,
    );
    let poly = x2h * fma_or_mul_add_opt::<HW_FMA>(x2h, p_odd, p_even);
    let rem = x5h * poly;
    let (s1h, s1e) = two_sum(xh, t3h);
    let (s2h, s2e) = two_sum(s1h, t5h);
    Some(two_sum(s2h, (s1e + s2e) + (xl + t3l + t5l + rem)))
}

#[inline(always)]
fn delta_quaternion_fast_impl<const HW_FMA: bool>(
    angular: [f32; 3],
    delta: f64,
    polynomial: bool,
) -> Option<Quaternion> {
    if !delta.is_finite() || delta.abs() < 2.0_f64.powi(-100) || delta.abs() > 1.0 {
        return None;
    }
    let half = delta * 0.5;
    let mut q = [0.0; 4];
    let mut zh = 0.0;
    let mut zl = 0.0;
    for i in 0..3 {
        let w = f64::from(angular[i]);
        if !w.is_finite() {
            return None;
        }
        if w == 0.0 {
            let z = if polynomial { 0.0 } else { w * half };
            q[i] = z;
            if i == 2 {
                zh = z;
                zl = 0.0;
            }
            continue;
        }
        let ah = w * half;
        let ax = ah.abs();
        if ax > 0.85 || ax < 2.0_f64.powi(-450) {
            return None;
        }
        let al = two_prod_err_opt::<HW_FMA>(w, half, ah);
        let (sh, sl) = if polynomial {
            if ax < 2.0_f64.powi(-33) {
                (ah, al)
            } else {
                let c3 = f64::from(1.0_f32 / 6.0);
                let x2h = ah * ah;
                let x2l = two_prod_err_opt::<HW_FMA>(ah, ah, x2h) + (2.0 * ah) * al;
                let x3h = ah * x2h;
                let x3l = two_prod_err_opt::<HW_FMA>(ah, x2h, x3h) + (ah * x2l + al * x2h);
                let t3h = x3h * c3;
                let t3l = two_prod_err_opt::<HW_FMA>(x3h, c3, t3h) + x3l * c3;
                let (rh, se) = two_sum(ah, -t3h);
                two_sum(rh, se + (al - t3l))
            }
        } else {
            fast_sin_dd::<HW_FMA>(ah, al)?
        };
        if i == 2 {
            zh = sh;
            zl = sl;
        }
        let unc = sh.abs() * 2.0_f64.powi(-61);
        q[i] = if cert_exact_fp::<HW_FMA>(sh, sl.abs() + unc) {
            sh
        } else {
            certify_double_sum(sh, sl, unc)?
        };
    }
    let sq0h = q[0] * q[0];
    let sq0l = if q[0] == 0.0 {
        0.0
    } else {
        two_prod_err_opt::<HW_FMA>(q[0], q[0], sq0h)
    };
    let sq1h = q[1] * q[1];
    let sq1l = if q[1] == 0.0 {
        0.0
    } else {
        two_prod_err_opt::<HW_FMA>(q[1], q[1], sq1h)
    };
    let sqzh = zh * zh;
    let sqzl = if zh == 0.0 {
        0.0
    } else {
        two_prod_err_opt::<HW_FMA>(zh, zh, sqzh) + (2.0 * zh) * zl
    };
    let (s01h, s01e) = two_sum(sq0h, sq1h);
    let (sh, se) = two_sum(s01h, sqzh);
    let sl = (s01e + se) + (sq0l + sq1l + sqzl);
    if sh >= 0.99 {
        return None;
    }
    if sh == 0.0 && sl == 0.0 {
        q[3] = 1.0;
        return Some(q);
    }
    let (dh, de) = two_sum(1.0, -sh);
    let dl = de - sl;
    let r = dh.sqrt();
    let rl = (div_rem_exact_opt::<HW_FMA>(dh, r, r) + dl) / (2.0 * r);
    let r_unc = r.abs() * 2.0_f64.powi(-61);
    q[3] = if cert_exact_fp::<HW_FMA>(r, rl.abs() + r_unc) {
        r
    } else {
        certify_double_sum(r, rl, r_unc)?
    };
    Some(q)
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
unsafe fn delta_quaternion_fast_v3(
    angular: [f32; 3],
    delta: f64,
    polynomial: bool,
) -> Option<Quaternion> {
    delta_quaternion_fast_impl::<true>(angular, delta, polynomial)
}

#[inline]
fn delta_quaternion_fast(angular: [f32; 3], delta: f64, polynomial: bool) -> Option<Quaternion> {
    #[cfg(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    ))]
    if super::numerics::has_x86_v3() {
        // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
        return unsafe { delta_quaternion_fast_v3(angular, delta, polynomial) };
    }
    delta_quaternion_fast_impl::<false>(angular, delta, polynomial)
}

fn delta_quaternion(angular: [f32; 3], delta: f64, polynomial: bool) -> Quaternion {
    if let Some(q) = delta_quaternion_fast(angular, delta, polynomial) {
        return q;
    }
    delta_quaternion_slow(angular, delta, polynomial)
}

#[cold]
#[inline(never)]
fn delta_quaternion_slow(angular: [f32; 3], delta: f64, polynomial: bool) -> Quaternion {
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
    if let Some(q) = multiply_fast(a, b) {
        return q;
    }
    multiply_slow(a, b)
}

#[inline]
fn multiply_component_fast(
    t0: (f64, f64),
    t1: (f64, f64),
    t2: (f64, f64),
    t3: (f64, f64),
    sub1: bool,
    sub2: bool,
    sub3: bool,
) -> Option<f64> {
    let mut dot = CertifiedDot::new();
    dot.push(t0.0, t0.1);
    if sub1 {
        dot.push_sub(t1.0, t1.1);
    } else {
        dot.push(t1.0, t1.1);
    }
    if sub2 {
        dot.push_sub(t2.0, t2.1);
    } else {
        dot.push(t2.0, t2.1);
    }
    if sub3 {
        dot.push_sub(t3.0, t3.1);
    } else {
        dot.push(t3.0, t3.1);
    }
    if !dot.is_nonzero() {
        if !dot.is_ok() {
            return None;
        }
        let p0 = t0.0 * t0.1;
        let p1 = t1.0 * t1.1;
        let p2 = t2.0 * t2.1;
        let p3 = t3.0 * t3.1;
        let s1 = if sub1 { p0 - p1 } else { p0 + p1 };
        let s2 = if sub2 { s1 - p2 } else { s1 + p2 };
        return Some(if sub3 { s2 - p3 } else { s2 + p3 });
    }
    dot.finish_double()
}

#[inline]
fn multiply_fast(a: Quaternion, b: Quaternion) -> Option<Quaternion> {
    Some([
        multiply_component_fast(
            (a[0], b[3]),
            (b[2], a[1]),
            (a[3], b[0]),
            (a[2], b[1]),
            false,
            false,
            true,
        )?,
        multiply_component_fast(
            (a[3], b[1]),
            (b[3], a[1]),
            (a[2], b[0]),
            (b[2], a[0]),
            false,
            false,
            true,
        )?,
        multiply_component_fast(
            (a[3], b[2]),
            (a[0], b[1]),
            (a[2], b[3]),
            (b[0], a[1]),
            false,
            false,
            true,
        )?,
        multiply_component_fast(
            (a[3], b[3]),
            (a[0], b[0]),
            (a[1], b[1]),
            (a[2], b[2]),
            true,
            true,
            true,
        )?,
    ])
}

#[cold]
#[inline(never)]
fn multiply_slow(a: Quaternion, b: Quaternion) -> Quaternion {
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
    let s_approx = ((q[0] * q[0] + q[1] * q[1]) + q[2] * q[2]) + q[3] * q[3];
    if (1.0 - s_approx).abs() < 0.9e-12 {
        return Ok(q);
    }
    fast_normalize_slow(q)
}

#[cold]
#[inline(never)]
fn fast_normalize_slow(q: Quaternion) -> Result<Quaternion> {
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
    Linear {
        diff_hi: [f64; 4],
        diff_lo: [f64; 4],
        sign: f32,
    },
    Spherical {
        omega: f64,
        inverse: Extended,
        inv_hi: f64,
        inv_lo: f64,
        sign: f32,
    },
}

impl Interpolation {
    fn new(from: Quaternion, to: Quaternion) -> Self {
        // Fast hardware certification for the dominant linear-interpolation branch
        // (|dot(from, to)| > 1 - 0.001_f32 + safety margin).
        let p2 = from[2] * to[2];
        let p1 = from[1] * to[1];
        let p3 = to[3] * from[3];
        let p0 = from[0] * to[0];
        let abs_sum = p2.abs() + p1.abs() + p3.abs() + p0.abs();
        if abs_sum.is_finite() && abs_sum <= 16.0 {
            let cosine = ((p2 + p1) + p3) + p0;
            let threshold = 1.0 - f64::from(0.001_f32) + 1e-11;
            if cosine.abs() >= threshold {
                let sign = if cosine > 0. { 1.0_f32 } else { -1.0_f32 };
                let s = f64::from(sign);
                let mut diff_hi = [0.0; 4];
                let mut diff_lo = [0.0; 4];
                let mut ok = true;
                for i in 0..4 {
                    let (hi, lo) = two_sum(s * to[i], -from[i]);
                    if !hi.is_finite() || !lo.is_finite() {
                        ok = false;
                        break;
                    }
                    diff_hi[i] = hi;
                    diff_lo[i] = lo;
                }
                if ok {
                    return Self::Linear {
                        diff_hi,
                        diff_lo,
                        sign,
                    };
                }
            }
        }
        Self::new_slow(from, to)
    }

    #[cold]
    #[inline(never)]
    fn new_slow(from: Quaternion, to: Quaternion) -> Self {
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
            // The CRT computes the angle on the x87 before its binary64 store.
            let cosine = store_double(cosine);
            let omega = super::numerics::retail_acos(cosine);
            let cosine = load(cosine);
            let one = load(1.);
            let inverse = div(one, square_root(sub(one, mul(cosine, cosine))));
            let inv_hi = store_double(inverse);
            let inv_lo = store_double(sub(inverse, load(inv_hi)));
            Self::Spherical {
                omega,
                inverse,
                inv_hi,
                inv_lo,
                sign,
            }
        } else {
            let s = f64::from(sign);
            let mut diff_hi = [0.0; 4];
            let mut diff_lo = [0.0; 4];
            for i in 0..4 {
                let (hi, lo) = two_sum(s * to[i], -from[i]);
                diff_hi[i] = hi;
                diff_lo[i] = lo;
            }
            Self::Linear {
                diff_hi,
                diff_lo,
                sign,
            }
        }
    }

    #[inline(always)]
    fn sample_linear_fast_impl<const HW_FMA: bool>(
        from: Quaternion,
        diff_hi: [f64; 4],
        diff_lo: [f64; 4],
        time: f64,
    ) -> Option<Quaternion> {
        if !time.is_finite() || time.abs() > 2.0 {
            return None;
        }
        let mut q = [0.0; 4];
        let mut w3h = 0.0;
        let mut w3l = 0.0;
        for i in 0..4 {
            if from[i].abs() > 2.0 || diff_hi[i].abs() > 4.0 {
                return None;
            }
            let ph = diff_hi[i] * time;
            let pl = two_prod_err_opt::<HW_FMA>(diff_hi[i], time, ph) + diff_lo[i] * time;
            let (wh, w_se) = two_sum(ph, from[i]);
            let wl = w_se + pl;
            if i == 3 {
                w3h = wh;
                w3l = wl;
            }
            let unc = (ph.abs() + wh.abs()) * 2.0_f64.powi(-62);
            if wh.abs() >= MATRIX_MIN_NONZERO && cert_exact_fp::<HW_FMA>(wh, wl.abs() + unc) {
                q[i] = wh;
            } else if wh == 0.0 {
                if diff_hi[i] == 0.0
                    && diff_lo[i] == 0.0
                    && from[i].to_bits() == 0
                    && !time.is_sign_negative()
                {
                    q[i] = 0.0;
                } else {
                    return None;
                }
            } else {
                q[i] = certify_double_sum(wh, wl, unc)?;
            }
        }
        let sq0h = q[0] * q[0];
        let sq0l = two_prod_err_opt::<HW_FMA>(q[0], q[0], sq0h);
        let sq1h = q[1] * q[1];
        let sq1l = two_prod_err_opt::<HW_FMA>(q[1], q[1], sq1h);
        let sq2h = q[2] * q[2];
        let sq2l = two_prod_err_opt::<HW_FMA>(q[2], q[2], sq2h);
        let sq3h = w3h * w3h;
        let sq3l = two_prod_err_opt::<HW_FMA>(w3h, w3h, sq3h) + (2.0 * w3h) * w3l;
        let (s01h, s01e) = two_sum(sq0h, sq1h);
        let (s012h, s012e) = two_sum(s01h, sq2h);
        let (uh, ue) = two_sum(s012h, sq3h);
        let ul = ((s01e + s012e) + ue) + ((sq0l + sq1l) + (sq2l + sq3l));
        let (sh, sl) = (uh * 0.5, ul * 0.5);
        if !(0.49..=0.51).contains(&sh) {
            return None;
        }
        let (mut fh, se) = two_sum(1.5, -sh);
        let mut fl = se - sl;
        for _ in 0..2 {
            let f2h = fh * fh;
            let f2l = two_prod_err_opt::<HW_FMA>(fh, fh, f2h) + (2.0 * fh) * fl;
            let ph = f2h * sh;
            let pl = two_prod_err_opt::<HW_FMA>(f2h, sh, ph) + (f2h * sl + f2l * sh);
            let (ch, ce) = two_sum(0.5, -ph);
            let cl = ce - pl;
            let (nfh, nfe) = two_sum(fh, ch);
            fh = nfh;
            fl = nfe + (fl + cl);
        }
        if !(0.98..=1.02).contains(&fh) {
            return None;
        }
        let mut out = [0.0; 4];
        for i in 0..4 {
            if q[i] == 0.0 {
                out[i] = q[i];
            } else {
                let oh = q[i] * fh;
                let ol = two_prod_err_opt::<HW_FMA>(q[i], fh, oh) + q[i] * fl;
                let unc = oh.abs() * 2.0_f64.powi(-59);
                out[i] =
                    if oh.abs() >= MATRIX_MIN_NONZERO && cert_exact_fp::<HW_FMA>(oh, ol.abs() + unc) {
                        oh
                    } else {
                        certify_double_sum(oh, ol, unc)?
                    };
            }
        }
        Some(out)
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
    unsafe fn sample_linear_fast_v3(
        from: Quaternion,
        diff_hi: [f64; 4],
        diff_lo: [f64; 4],
        time: f64,
    ) -> Option<Quaternion> {
        Self::sample_linear_fast_impl::<true>(from, diff_hi, diff_lo, time)
    }

    #[inline]
    fn sample_linear_fast(
        from: Quaternion,
        diff_hi: [f64; 4],
        diff_lo: [f64; 4],
        time: f64,
    ) -> Option<Quaternion> {
        #[cfg(all(
            target_arch = "x86_64",
            not(all(
                target_feature = "avx2",
                target_feature = "fma",
                target_feature = "bmi2",
                target_feature = "lzcnt"
            ))
        ))]
        if super::numerics::has_x86_v3() {
            // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
            return unsafe { Self::sample_linear_fast_v3(from, diff_hi, diff_lo, time) };
        }
        Self::sample_linear_fast_impl::<false>(from, diff_hi, diff_lo, time)
    }

    #[cold]
    #[inline(never)]
    fn sample_linear_slow(from: Quaternion, to: Quaternion, sign: f32, time: f64) -> Quaternion {
        let a = from.map(load);
        let b = to.map(load);
        let t = load(time);
        let difference: [Extended; 4] =
            std::array::from_fn(|i| sub(mul(load_single(sign), b[i]), a[i]));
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

    #[inline(always)]
    fn sample_spherical_fast_impl<const HW_FMA: bool>(
        from: Quaternion,
        to: Quaternion,
        omega: f64,
        inv_hi: f64,
        inv_lo: f64,
        sign: f32,
        time: f64,
    ) -> Option<Quaternion> {
        if !time.is_finite()
            || !(-0.5..=1.5).contains(&time)
            || !(2.0_f64.powi(-32)..=0.85).contains(&omega)
            || !inv_hi.is_finite()
            || !inv_lo.is_finite()
        {
            return None;
        }
        let omt_h = omega * time;
        let omt_l = two_prod_err_opt::<HW_FMA>(omega, time, omt_h);
        let (ot_h, ot_l) = two_sum(1.0, -time);
        let (a0h, a0l) = dd_mul::<HW_FMA>(ot_h, ot_l, omega, 0.0);
        let (sn0h, sn0l) = fast_sin_dd::<HW_FMA>(a0h, a0l)?;
        let (s0h, s0l) = dd_mul::<HW_FMA>(inv_hi, inv_lo, sn0h, sn0l);
        let (sn1h, sn1l) = fast_sin_dd::<HW_FMA>(omt_h, omt_l)?;
        let s1_scale = f64::from(sign) * inv_hi;
        let (s1h, s1l) = dd_mul::<HW_FMA>(sn1h, sn1l, s1_scale, 0.0);
        let mut out = [0.0; 4];
        for axis in 0..4 {
            let fa = from[axis];
            let ta = to[axis];
            if fa.abs() > 2.0 || ta.abs() > 2.0 {
                return None;
            }
            let (p0h, p0l) = dd_mul::<HW_FMA>(s0h, s0l, fa, 0.0);
            let (p1h, p1l) = dd_mul::<HW_FMA>(s1h, s1l, ta, 0.0);
            let (qh, qe) = two_sum(p0h, p1h);
            let ql = qe + (p0l + p1l);
            let unc = (p0h.abs() + p1h.abs()) * 2.0_f64.powi(-58);
            if qh.abs() >= MATRIX_MIN_NONZERO && cert_exact_fp::<HW_FMA>(qh, ql.abs() + unc) {
                out[axis] = qh;
            } else if qh == 0.0 {
                if fa.to_bits() == 0
                    && ta.to_bits() == 0
                    && !s0h.is_sign_negative()
                    && !s1h.is_sign_negative()
                {
                    out[axis] = 0.0;
                } else {
                    return None;
                }
            } else {
                out[axis] = certify_double_sum(qh, ql, unc)?;
            }
        }
        Some(out)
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
    unsafe fn sample_spherical_fast_v3(
        from: Quaternion,
        to: Quaternion,
        omega: f64,
        inv_hi: f64,
        inv_lo: f64,
        sign: f32,
        time: f64,
    ) -> Option<Quaternion> {
        Self::sample_spherical_fast_impl::<true>(from, to, omega, inv_hi, inv_lo, sign, time)
    }

    #[inline]
    fn sample_spherical_fast(
        from: Quaternion,
        to: Quaternion,
        omega: f64,
        inv_hi: f64,
        inv_lo: f64,
        sign: f32,
        time: f64,
    ) -> Option<Quaternion> {
        #[cfg(all(
            target_arch = "x86_64",
            not(all(
                target_feature = "avx2",
                target_feature = "fma",
                target_feature = "bmi2",
                target_feature = "lzcnt"
            ))
        ))]
        if super::numerics::has_x86_v3() {
            // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
            return unsafe {
                Self::sample_spherical_fast_v3(from, to, omega, inv_hi, inv_lo, sign, time)
            };
        }
        Self::sample_spherical_fast_impl::<false>(from, to, omega, inv_hi, inv_lo, sign, time)
    }

    #[cold]
    #[inline(never)]
    fn sample_spherical_slow(
        from: Quaternion,
        to: Quaternion,
        omega: f64,
        inverse: Extended,
        sign: f32,
        time: f64,
    ) -> Quaternion {
        let a = from.map(load);
        let t = load(time);
        let b = to.map(load);
        let omega = load(omega);
        let s0 = mul(inverse, sine(mul(sub(load(1.), t), omega)));
        let s1 = mul(
            mul(sine(mul(omega, t)), load_single(sign)),
            load(store_double(inverse)),
        );
        std::array::from_fn(|axis| {
            store_double(if axis == 3 {
                add(mul(s1, b[axis]), mul(s0, a[axis]))
            } else {
                add(mul(s0, a[axis]), mul(s1, b[axis]))
            })
        })
    }

    fn sample(&self, from: Quaternion, to: Quaternion, time: f64) -> Quaternion {
        match *self {
            Self::Spherical {
                omega,
                inverse,
                inv_hi,
                inv_lo,
                sign,
            } => {
                if let Some(q) =
                    Self::sample_spherical_fast(from, to, omega, inv_hi, inv_lo, sign, time)
                {
                    return q;
                }
                Self::sample_spherical_slow(from, to, omega, inverse, sign, time)
            }
            Self::Linear {
                diff_hi,
                diff_lo,
                sign,
            } => {
                if let Some(q) = Self::sample_linear_fast(from, diff_hi, diff_lo, time) {
                    return q;
                }
                Self::sample_linear_slow(from, to, sign, time)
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

    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    #[test]
    fn inverse_angles_use_the_retail_pc64_rounding_path() {
        use crate::numerics::{retail_acos, retail_asin};
        // Two observed wood-ball impacts at opposite rounding boundaries.
        for (cosine, angle) in [
            (0x3fef_e8e1_f4da_2458, 0x3fb3_3c9a_6520_451a),
            (0x3fef_f76e_4a62_ca9b, 0x3fa7_6baa_553b_b8f2),
        ] {
            assert_eq!(retail_acos(f64::from_bits(cosine)).to_bits(), angle);
        }
        let x = f64::from_bits(0x3f68_46e4_a177_c200);
        let expected = f64::from_bits(0x3f68_46e6_f5a3_c94e);
        assert_eq!(retail_asin(x), expected);
        assert_eq!(retail_asin(-x), -expected);
        assert_eq!(retail_asin(-0.).to_bits(), (-0.0_f64).to_bits());
        assert_eq!(retail_acos(1.), 0.);
        assert_eq!(retail_asin(1.), std::f64::consts::FRAC_PI_2);
    }

    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    #[test]
    fn wood_contact_interpolates_the_core_orientation_without_losing_a_bit() {
        let from = [
            -0.14478683568153336,
            -0.44985690675219314,
            0.5713052602195963,
            0.6710259572520996,
        ];
        let to = [
            -0.09613490837065689,
            -0.40119525975504844,
            0.5862776092290051,
            0.697193665963315,
        ];
        let sample = Interpolation::new(from, to).sample(from, to, 0.3779120547696948);
        assert_eq!(
            sample,
            [
                -0.1264820008976997,
                -0.43175099944389356,
                0.5773474748099401,
                0.6813686749907858,
            ]
        );
    }

    #[test]
    fn linear_speed_limit_preserves_the_boundary_and_rescales_once() {
        let mut at_limit = [1200., -1600., 0.];
        limit_linear_speed(&mut at_limit);
        assert_eq!(at_limit, [1200., -1600., 0.]);
        let mut above = [3000., 0., -4000.];
        limit_linear_speed(&mut above);
        assert_eq!(above, [1188., 0., -1584.]);
        limit_linear_speed(&mut above);
        assert_eq!(above, [1188., 0., -1584.]);
    }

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

    #[test]
    fn certified_rotation_fast_paths_match_pc64_bit_for_bit() {
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let next_u64 = |s: &mut u64| {
            *s ^= *s << 13;
            *s ^= *s >> 7;
            *s ^= *s << 17;
            *s
        };
        let next_unit_quat = |s: &mut u64| {
            let mut q = [0.0_f64; 4];
            for v in &mut q {
                *v = (next_u64(s) as f64 / u64::MAX as f64) * 2.0 - 1.0;
            }
            let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
            q.map(|v| v / len)
        };
        for _ in 0..4000 {
            let a = next_unit_quat(&mut seed);
            let b = next_unit_quat(&mut seed);
            assert_eq!(
                multiply(a, b).map(f64::to_bits),
                multiply_slow(a, b).map(f64::to_bits)
            );
            assert_eq!(
                matrix(a).map(|r| r.map(f64::to_bits)),
                matrix_slow(a).map(|r| r.map(f64::to_bits))
            );
            // Small delta quaternion so interpolation uses Linear branch
            let eps = 0.03;
            let raw = [
                a[0] + b[0] * eps,
                a[1] + b[1] * eps,
                a[2] + b[2] * eps,
                a[3] + b[3] * eps,
            ];
            let len =
                (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2] + raw[3] * raw[3]).sqrt();
            let near = raw.map(|v| v / len);
            let interp_fast = Interpolation::new(a, near);
            let interp_slow = Interpolation::new_slow(a, near);
            let t = next_u64(&mut seed) as f64 / u64::MAX as f64;
            let got = interp_fast.sample(a, near, t);
            let expected = match interp_slow {
                Interpolation::Linear { sign, .. } => {
                    Interpolation::sample_linear_slow(a, near, sign, t)
                }
                _ => interp_slow.sample(a, near, t),
            };
            assert_eq!(got.map(f64::to_bits), expected.map(f64::to_bits));
        }
        // Zero and signed-zero edge cases
        let id = [0.0, 0.0, 0.0, 1.0];
        let neg_z = [-0.0, 0.0, -0.0, 1.0];
        assert_eq!(
            multiply(id, neg_z).map(f64::to_bits),
            multiply_slow(id, neg_z).map(f64::to_bits)
        );
        let interp = Interpolation::new(neg_z, id);
        let expected = Interpolation::sample_linear_slow(neg_z, id, 1.0, 0.5);
        assert_eq!(
            interp.sample(neg_z, id, 0.5).map(f64::to_bits),
            expected.map(f64::to_bits)
        );
        // Spherical interpolation fast path vs slow path across varied omega up to 0.85
        for _ in 0..4000 {
            let a = next_unit_quat(&mut seed);
            let b = next_unit_quat(&mut seed);
            let eps = 0.06 + (next_u64(&mut seed) as f64 / u64::MAX as f64) * 1.1;
            let raw = [
                a[0] + b[0] * eps,
                a[1] + b[1] * eps,
                a[2] + b[2] * eps,
                a[3] + b[3] * eps,
            ];
            let len =
                (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2] + raw[3] * raw[3]).sqrt();
            let far = raw.map(|v| v / len);
            let interp = Interpolation::new(a, far);
            let t = next_u64(&mut seed) as f64 / u64::MAX as f64;
            let got = interp.sample(a, far, t);
            let expected = match interp {
                Interpolation::Spherical {
                    omega,
                    inverse,
                    sign,
                    ..
                } => Interpolation::sample_spherical_slow(a, far, omega, inverse, sign, t),
                Interpolation::Linear { sign, .. } => {
                    Interpolation::sample_linear_slow(a, far, sign, t)
                }
            };
            assert_eq!(got.map(f64::to_bits), expected.map(f64::to_bits));
        }
        // delta_quaternion (sine & polynomial) + fast_normalize bit-exactness
        let dt = 1.0 / 66.0;
        let mut dq_hits = 0usize;
        let dq_samples = 4000usize;
        for _ in 0..dq_samples {
            let w = [
                ((next_u64(&mut seed) as f64 / u64::MAX as f64) * 60.0 - 30.0) as f32,
                ((next_u64(&mut seed) as f64 / u64::MAX as f64) * 60.0 - 30.0) as f32,
                ((next_u64(&mut seed) as f64 / u64::MAX as f64) * 60.0 - 30.0) as f32,
            ];
            for poly in [false, true] {
                if delta_quaternion_fast(w, dt, poly).is_some() {
                    dq_hits += 1;
                }
                assert_eq!(
                    delta_quaternion(w, dt, poly).map(f64::to_bits),
                    delta_quaternion_slow(w, dt, poly).map(f64::to_bits),
                    "delta_quaternion mismatch for w={w:?} poly={poly}"
                );
            }
            let q = next_unit_quat(&mut seed);
            assert_eq!(
                fast_normalize(q).unwrap().map(f64::to_bits),
                fast_normalize_slow(q).unwrap().map(f64::to_bits),
            );
        }
        assert!(
            dq_hits * 100 >= dq_samples * 2 * 97,
            "delta_quaternion fast path hit rate too low: {dq_hits}/{}",
            dq_samples * 2
        );
        for w in [
            [0.0_f32, 0.0, 0.0],
            [-0.0_f32, 0.0, -0.0],
            [1e-12_f32, -1e-12, 0.0],
            [0.0, 15.0, -0.0],
            [1e-35_f32, -1e-42_f32, 10.0],
            [f32::MIN_POSITIVE, -f32::from_bits(1), -12.5],
        ] {
            for poly in [false, true] {
                assert_eq!(
                    delta_quaternion(w, dt, poly).map(f64::to_bits),
                    delta_quaternion_slow(w, dt, poly).map(f64::to_bits),
                );
            }
        }
        // Tiny damped angular velocity components down to f32 subnormals stay on fast path.
        assert!(delta_quaternion_fast([f32::MIN_POSITIVE, -f32::from_bits(1), 0.0], dt, false).is_some());
        // Verify matrix() fast path hit rate (> 96%) and bit-exactness across
        // arbitrary, 90°/180° axis-aligned, and signed-zero quaternions.
        let mut fast_hits = 0usize;
        let samples = 20_000usize;
        for _ in 0..samples {
            let q = next_unit_quat(&mut seed);
            if matrix_fast_try::<false>(q).is_some() {
                fast_hits += 1;
            }
            assert_eq!(
                matrix(q).map(|r| r.map(f64::to_bits)),
                matrix_slow(q).map(|r| r.map(f64::to_bits)),
            );
        }
        assert!(
            fast_hits * 100 >= samples * 95,
            "matrix fast path hit rate too low: {fast_hits}/{samples}"
        );
        for q in [
            [0.0, 0.0, 0.0, 1.0],
            [-0.0, 0.0, -0.0, 1.0],
            [-0.0, -0.0, -0.0, -1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [std::f64::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2],
            [0.0, std::f64::consts::FRAC_1_SQRT_2, 0.0, -std::f64::consts::FRAC_1_SQRT_2],
            [0.5, 0.5, 0.5, 0.5],
            [-0.5, 0.5, -0.5, 0.5],
        ] {
            assert_eq!(
                matrix(q).map(|r| r.map(f64::to_bits)),
                matrix_slow(q).map(|r| r.map(f64::to_bits)),
                "matrix mismatch for special quaternion {q:?}"
            );
        }
    }
}
