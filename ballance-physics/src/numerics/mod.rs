//! Explicit x87 PC64 / nearest-even operations and memory write boundaries.
//! No host FPU state, fused multiply-add, native long double, or C++ dependency.

use crate::{Error, Result};

mod exponential;
mod extended;
mod trigonometry;
#[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
mod x87;

#[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
pub(crate) use x87::Pc64Guard;

#[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
pub(crate) struct Pc64Guard;

#[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
impl Pc64Guard {
    #[inline]
    pub(crate) fn enter() -> Self {
        Self
    }
}

pub(super) fn friction_energy_damping(delta: f64) -> f32 {
    // ln(0.9_f32), rounded to the engine's PC64 extended precision.
    let logarithm = Extended::from_bits(0xbffbd7c744968aef43f1);
    // Environment construction runs at the Player's single precision; the
    // resulting coefficient is widened into env+0x148. PSI controllers then
    // use double/extended arithmetic. At 66 Hz the captured coefficient is
    // exactly 0.9984049201011658, not the unrounded exponential.
    store_single(exp(logarithm * load(delta)))
}

pub(super) fn sine(value: Extended) -> Extended {
    let bits = value.to_bits();
    let exponent = (bits >> 64) as u32 & 0x7fff;
    if exponent < 16383 - 32 {
        return value;
    }
    if exponent < 16383 - 2 {
        return Extended::from_bits(trigonometry::small_sine(bits));
    }
    Extended::from_apfloat(trigonometry::sine(value.to_apfloat()))
}
pub(super) fn cosine(value: Extended) -> Extended {
    let bits = value.to_bits();
    let exponent = (bits >> 64) as u32 & 0x7fff;
    if exponent < 16383 - 32 {
        return Extended::from_bits(0x3fff_8000_0000_0000_0000);
    }
    if exponent < 16383 - 2 {
        return Extended::from_bits(trigonometry::small_cosine(bits));
    }
    Extended::from_apfloat(trigonometry::cosine(value.to_apfloat()))
}

pub(super) use extended::{
    Extended, add, half, inverse_sqrt_correction, load, load_single, mul, mul_single, spill_double,
    spill_single, store_double, store_single, sub, sub_double, sub_double_spilled,
};

fn exp(value: Extended) -> Extended {
    Extended::from_apfloat(exponential::exp(value.to_apfloat()))
}

pub(super) fn reciprocal_single(value: f64) -> f32 {
    store_single(load(1.) / load(value))
}

#[inline]
pub(super) fn reciprocal_sqrt_power_of_four(value: Extended) -> Option<Extended> {
    // In IVP_Fast_Math::isqrt the normal binary64 input 2^(2n)
    // produces the seed 2^(-n) (0x1000db80). Each refinement computes
    // half the input times the seed squared as exactly 0.5.
    const BIAS: i32 = 16383;
    let bits = value.to_bits();
    let exponent = (bits >> 64) as i32;
    if bits as u64 == 1 << 63
        && (BIAS - 1022..=BIAS + 1022).contains(&exponent)
        && exponent & 1 != 0
    {
        let reciprocal_exponent = BIAS - (exponent - BIAS) / 2;
        return Some(Extended::from_bits(
            (reciprocal_exponent as u128) << 64 | (1 << 63),
        ));
    }
    None
}

/// Correctly rounded PC64 square root using a 128-bit integer radicand
/// (or native `FSQRT` on `x86_64` with `--features x87-native`).
pub(super) fn square_root(value: Extended) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::sqrt(value);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        if value.is_zero() || value.is_infinite() && !value.is_negative() {
            return value;
        }
        if value.is_nan() || value.is_negative() {
            return Extended::NAN;
        }
        let bits = value.to_bits();
        let significand = bits as u64;
        let biased = ((bits >> 64) & 0x7fff) as i32;
        let shift = significand.leading_zeros();
        let significand = significand << shift;
        let exponent = biased.max(1) - 16383 - shift as i32;
        let radicand = u128::from(significand) << (63 + exponent.rem_euclid(2));
        let (floor, remainder) = sqrt_floor(radicand);
        let mut rounded = floor + u128::from(remainder > floor);
        let mut result_exponent = exponent.div_euclid(2) + 16383;
        if rounded == 1_u128 << 64 {
            rounded >>= 1;
            result_exponent += 1;
        }
        Extended::from_bits((result_exponent as u128) << 64 | rounded)
    }
}

#[cfg_attr(all(target_arch = "x86_64", feature = "x87-native"), allow(dead_code))]
#[inline]
fn sqrt_floor(radicand: u128) -> (u128, u128) {
    // The normalized radicand has 127 or 128 bits. Take the residual in
    // integers before refining the binary64 seed, so its low bits still
    // inform the correction. Check the result with exact integer arithmetic
    // before using the remainder for PC64 rounding.
    let seed = (radicand as f64).sqrt() as u64;
    let square = u128::from(seed) * u128::from(seed);
    let residual = radicand.abs_diff(square) as f64;
    let correction = (residual / (2. * seed as f64)).round_ties_even() as u64;
    let estimate = if radicand >= square {
        seed.saturating_add(correction)
    } else {
        seed.saturating_sub(correction)
    };
    let mut root = u128::from(estimate);
    let mut square = root * root;
    if square > radicand {
        square -= 2 * root - 1;
        root -= 1;
    }
    if square <= radicand && radicand - square <= 2 * root {
        return (root, radicand - square);
    }
    let root = radicand.isqrt();
    (root, radicand - root * root)
}

pub(super) fn angular_damping_scale(factors: [f32; 3], delta: f64) -> [f32; 3] {
    let delta = load(delta);
    let mut scaled = factors.map(|f| load_single(f) * delta);
    let square = ((scaled[2] * scaled[2]) + (scaled[1] * scaled[1])) + (scaled[0] * scaled[0]);
    scaled[1] = spill_single(scaled[1]);
    scaled[2] = spill_single(scaled[2]);
    scaled.map(|v| {
        store_single(if square < load(0.5) {
            load(1.) - v
        } else {
            exp(-v)
        })
    })
}

/// A binary64 result with an even low bit cannot change under an extra
/// PC64 rounding. For an odd result, its exact FMA residual locates the
/// product relative to the halfway interval that can double-round.
#[inline]
pub(super) fn multiply_to_double(a: f64, b: f64) -> f64 {
    let product = a * b;
    let magnitude = product.abs().to_bits();
    let exponent = magnitude & 0x7ff0_0000_0000_0000;
    if (64 << 52..0x7ff0_0000_0000_0000).contains(&exponent) {
        if magnitude & 1 == 0 {
            return product;
        }
        // Half a binary64 ulp less half a PC64 ulp, expressed in the
        // preceding binade. The FMA residual is exact at this scale.
        let threshold = exponent - (53 << 52) - (1 << 42);
        if a.mul_add(b, -product).abs().to_bits() < threshold {
            return product;
        }
    } else if (a == 0. && b.is_finite()) || (b == 0. && a.is_finite()) {
        return product;
    }
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        x87::mul_double_to_double(a, b)
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        store_double(mul(load(a), load(b)))
    }
}

/// Certified hardware binary64 evaluation of `store_double(load(a) / load(b))`.
/// A normal binary64 quotient with an even low bit cannot double-round through
/// PC64. For an odd quotient, its FMA remainder locates `a / b` relative to
/// the halfway interval that could double-round.
#[inline]
pub(super) fn div_to_double(a: f64, b: f64) -> f64 {
    let q = a / b;
    let q_abs_bits = q.abs().to_bits();
    let q_exp = q_abs_bits & 0x7ff0_0000_0000_0000;
    if (1 << 52..0x7ff0_0000_0000_0000).contains(&q_exp) {
        if q_abs_bits & 1 == 0 {
            return q;
        }
        let a_exp = a.abs().to_bits() & 0x7ff0_0000_0000_0000;
        if q_exp >= (64 << 52) && a_exp >= (120 << 52) {
            // Since q is odd, q is not a power of two, so both midpoints lie at
            // distance 2^(e - 53). Leave generous margin for PC64 half-ulp (2^-64)
            // and f64 rounding of the FMA remainder and bound.
            let threshold_factor = f64::from_bits(q_exp - (53 << 52) - (1 << 43));
            let bound = b.abs() * threshold_factor;
            if (-q).mul_add(b, a).abs() < bound {
                return q;
            }
        }
    } else if a == 0. && b.is_finite() && b != 0. {
        return q;
    }
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        x87::div_double_to_double(a, b)
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        store_double(load(a) / load(b))
    }
}

/// Exact two-double split of a PC64 scalar (`wide == hi + lo` with zero bits
/// lost when `fast` is true), enabling hardware-certified multiplication of
/// many `f64` values by a single `Extended` reciprocal or scale factor.
#[derive(Clone, Copy)]
pub(super) struct SplitExtended {
    wide: Extended,
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    hi: f64,
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    lo: f64,
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    fast: bool,
}

impl SplitExtended {
    #[inline]
    pub(super) fn new(wide: Extended) -> Self {
        #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
        {
            Self { wide }
        }
        #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
        {
            if wide.is_finite() && !wide.is_zero() {
                let hi = store_double(wide);
                let hi_exp = hi.abs().to_bits() & 0x7ff0_0000_0000_0000;
                if (64 << 52..1980 << 52).contains(&hi_exp) {
                    let lo = store_double(sub(wide, load(hi)));
                    if lo.is_finite() {
                        return Self {
                            wide,
                            hi,
                            lo,
                            fast: true,
                        };
                    }
                }
            }
            Self {
                wide,
                hi: 0.,
                lo: 0.,
                fast: false,
            }
        }
    }

    #[inline]
    pub(super) fn mul_to_double(self, a: f64) -> f64 {
        #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
        {
            return x87::mul_extended_double_to_double(a, self.wide);
        }
        #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
        {
            if a == 0. && self.wide.is_finite() && !self.wide.is_zero() {
                return if a.is_sign_negative() ^ self.wide.is_negative() {
                    -0.
                } else {
                    0.
                };
            }
            if self.fast {
                let p = a * self.hi;
                if exact_mul_ok(a, self.hi, p) {
                    let e = a.mul_add(self.hi, -p);
                    let p2 = a * self.lo;
                    let tail = e + p2;
                    let uncertainty = p.abs() * 2.0_f64.powi(-62);
                    if let Some(rounded) = certify_double_sum(p, tail, uncertainty) {
                        return rounded;
                    }
                }
            }
            store_double(mul(load(a), self.wide))
        }
    }
}

/// Compensated hardware `Dot2` accumulator that certifies N-term dot products
/// against sequential PC64 `mul` + `add` accumulation.
#[derive(Clone, Copy)]
pub(super) struct CertifiedDot {
    sum: f64,
    err: f64,
    abs_acc: f64,
    p_abs_sum: f64,
    count: u32,
    ok: bool,
    nonzero: bool,
}

impl CertifiedDot {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            sum: 0.,
            err: 0.,
            abs_acc: 0.,
            p_abs_sum: 0.,
            count: 0,
            ok: true,
            nonzero: false,
        }
    }

    #[inline]
    pub(super) fn with_initial(init: f64) -> Self {
        let abs = init.abs();
        Self {
            sum: init,
            err: 0.,
            abs_acc: abs,
            p_abs_sum: abs,
            count: u32::from(init != 0.),
            ok: init.is_finite(),
            nonzero: init != 0.,
        }
    }

    #[inline]
    pub(super) fn push(&mut self, a: f64, b: f64) {
        if a == 0. || b == 0. {
            if !a.is_finite() || !b.is_finite() {
                self.ok = false;
            }
            return;
        }
        let p = a * b;
        let p_abs = p.abs();
        if !(p_abs >= 2.0_f64.powi(-963) && p_abs < f64::INFINITY) {
            self.ok = false;
            return;
        }
        let e = a.mul_add(b, -p);
        let (s, s_err) = two_sum(self.sum, p);
        self.err += s_err + e;
        self.sum = s;
        self.abs_acc += p_abs + s.abs();
        self.p_abs_sum += p_abs;
        self.count += 1;
        self.nonzero = true;
    }

    #[inline]
    pub(super) fn push_sub(&mut self, a: f64, b: f64) {
        self.push(-a, b);
    }

    #[inline]
    pub(super) fn add_scalar(&mut self, c: f64) {
        if c == 0. {
            return;
        }
        if !c.is_finite() {
            self.ok = false;
            return;
        }
        let c_abs = c.abs();
        let (s, s_err) = two_sum(self.sum, c);
        self.err += s_err;
        self.sum = s;
        self.abs_acc += c_abs + s.abs();
        self.p_abs_sum += c_abs;
        self.count += 1;
        self.nonzero = true;
    }

    #[inline]
    pub(super) fn finish_double(self) -> Option<f64> {
        if !self.ok {
            return None;
        }
        if !self.nonzero {
            return (self.sum.to_bits() == 0).then_some(0.);
        }
        certify_double_sum(self.sum, self.err, self.abs_acc * 2.0_f64.powi(-61))
    }

    /// Permutation-invariant certification: certifies `store_double` against
    /// sequential PC64 accumulation in *any* permutation of the pushed terms.
    #[inline]
    pub(super) fn finish_double_unordered(self) -> Option<f64> {
        if !self.ok || self.count > 4096 {
            return None;
        }
        if !self.nonzero {
            return (self.sum.to_bits() == 0).then_some(0.);
        }
        let uncertainty = self.p_abs_sum * f64::from(self.count + 2) * 2.0_f64.powi(-62);
        certify_double_sum(self.sum, self.err, uncertainty)
    }

    /// Certify `store_double(load(lhs) - self)`.
    #[inline]
    pub(super) fn finish_sub_from_double(self, lhs: f64) -> Option<f64> {
        if !self.ok || !lhs.is_finite() {
            return None;
        }
        if !self.nonzero {
            if self.sum.to_bits() == 0 {
                return Some(if lhs == 0. { lhs } else { lhs });
            }
            return None;
        }
        let (s, s_err) = two_sum(lhs, -self.sum);
        if !s.is_finite() {
            return None;
        }
        let tail = s_err - self.err;
        let uncertainty = (self.abs_acc + s.abs()) * 2.0_f64.powi(-61);
        certify_double_sum(s, tail, uncertainty)
    }

    /// Certify `store_double(self / load(divisor))`.
    #[inline]
    pub(super) fn finish_div_double(self, divisor: f64) -> Option<f64> {
        if !self.ok || !divisor.is_normal() {
            return None;
        }
        if !self.nonzero {
            return (self.sum.to_bits() == 0).then(|| 0. / divisor);
        }
        let (s, t) = two_sum(self.sum, self.err);
        let s_exp = s.abs().to_bits() & 0x7ff0_0000_0000_0000;
        if !(120 << 52..0x7ff0_0000_0000_0000).contains(&s_exp) {
            return None;
        }
        let q = s / divisor;
        let q_abs_bits = q.abs().to_bits();
        let q_exp = q_abs_bits & 0x7ff0_0000_0000_0000;
        if !(64 << 52..0x7ff0_0000_0000_0000).contains(&q_exp) {
            return None;
        }
        let rem = (-q).mul_add(divisor, s);
        let uncertainty = self.abs_acc * 2.0_f64.powi(-61);
        let num_err = (rem + t).abs()
            + (rem.abs() + t.abs()) * 2.0_f64.powi(-51)
            + uncertainty
            + 2.0_f64.powi(-1020);
        let half_ulp = f64::from_bits(q_exp)
            * if q_abs_bits == q_exp {
                2.0_f64.powi(-54)
            } else {
                2.0_f64.powi(-53)
            };
        let bound = divisor.abs() * (half_ulp * (1. - 2.0_f64.powi(-9)));
        (num_err < bound).then_some(q)
    }

    /// Certify whether `self < 0` in PC64. Returns `None` if within uncertainty.
    #[inline]
    pub(super) fn finish_is_negative(self) -> Option<bool> {
        if !self.ok {
            return None;
        }
        if !self.nonzero {
            return Some(false);
        }
        let total = self.sum + self.err;
        if !total.is_finite() {
            return None;
        }
        let margin = self.abs_acc * 2.0_f64.powi(-60);
        if total < -margin {
            Some(true)
        } else if total > margin {
            Some(false)
        } else {
            None
        }
    }
}

/// A binary32 product fits exactly in binary64. FastTwoSum checks whether
/// the two ordered additions are also exact before using their hardware result.
#[inline]
pub(super) fn dot_single(a: [f32; 3], b: [f32; 3]) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::dot_single(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let [x, y, z] = std::array::from_fn(|i| f64::from(a[i]) * f64::from(b[i]));
        let exact_sum = |a: f64, b: f64, sum: f64| {
            let (large, small) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
            sum - large == small
        };
        let yz = z + y;
        if exact_sum(z, y, yz) {
            let sum = yz + x;
            if exact_sum(yz, x, sum) && sum.is_finite() {
                return load(sum);
            }
            if yz.is_finite() && x.is_finite() {
                return add(load(yz), load(x));
            }
        }
        add(
            add(mul_single(a[2], b[2]), mul_single(a[1], b[1])),
            mul_single(a[0], b[0]),
        )
    }
}

#[inline]
pub(super) fn dot_single_xyz(a: [f32; 3], b: [f32; 3]) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::dot_single_xyz(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let [x, y, z] = std::array::from_fn(|i| f64::from(a[i]) * f64::from(b[i]));
        let exact_sum = |a: f64, b: f64, sum: f64| {
            let (large, small) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
            sum - large == small
        };
        let xy = x + y;
        if exact_sum(x, y, xy) {
            let sum = xy + z;
            if exact_sum(xy, z, sum) && sum.is_finite() {
                return load(sum);
            }
            if xy.is_finite() && z.is_finite() {
                return add(load(xy), load(z));
            }
        }
        add(
            add(mul_single(a[0], b[0]), mul_single(a[1], b[1])),
            mul_single(a[2], b[2]),
        )
    }
}

#[inline]
pub(super) fn exact_mul_ok(a: f64, b: f64, p: f64) -> bool {
    let exp = p.to_bits() & 0x7ff0_0000_0000_0000;
    (60 << 52..0x7ff0_0000_0000_0000).contains(&exp)
        || (a == 0. && b.is_finite())
        || (b == 0. && a.is_finite())
}

#[inline]
pub(super) fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let v = s - a;
    (s, (a - (s - v)) + (b - v))
}

#[inline]
pub(super) fn certify_single(value: f64, error: f64) -> Option<f32> {
    if !value.is_finite() || !error.is_finite() {
        return None;
    }
    let lo = (value - error) as f32;
    let hi = (value + error) as f32;
    (lo.to_bits() == hi.to_bits()).then_some(lo)
}

#[inline]
pub(super) fn certify_double_sum(sum: f64, tail: f64, uncertainty: f64) -> Option<f64> {
    let rounded = sum + tail;
    if !sum.is_normal() || !rounded.is_normal() {
        return None;
    }
    let residual = if sum.abs() >= tail.abs() {
        ((sum - rounded) + tail).abs()
    } else {
        ((tail - rounded) + sum).abs()
    };
    let abs_bits = rounded.abs().to_bits();
    let binade = abs_bits & 0x7ff0_0000_0000_0000;
    let half_ulp = f64::from_bits(binade)
        * if abs_bits == binade {
            2.0_f64.powi(-54)
        } else {
            2.0_f64.powi(-53)
        };
    (residual + uncertainty < half_ulp).then_some(rounded)
}

/// Certified hardware binary64 evaluation of
/// `store_double(mul(load(a0), load(b0)) - mul(load(a1), load(b1)))`.
#[inline]
pub(super) fn cross2_to_double(a0: f64, b0: f64, a1: f64, b1: f64) -> Option<f64> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return Some(x87::cross2_to_double(a0, b0, a1, b1));
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let b1_neg = -b1;
        let p1 = a0 * b0;
        let p2 = a1 * b1_neg;
        if !exact_mul_ok(a0, b0, p1) || !exact_mul_ok(a1, b1_neg, p2) {
            return None;
        }
        let e1 = a0.mul_add(b0, -p1);
        let e2 = a1.mul_add(b1_neg, -p2);
        let (sum, s_err) = two_sum(p1, p2);
        let tail = s_err + (e1 + e2);
        let uncertainty = (p1.abs() + p2.abs() + sum.abs()) * 2.0_f64.powi(-61);
        certify_double_sum(sum, tail, uncertainty)
    }
}

/// Certified hardware binary64 evaluation of
/// `store_double((mul(load(a[0]), load(b[0])) + mul(load(a[1]), load(b[1]))) + mul(load(a[2]), load(b[2])))`.
#[inline]
pub(super) fn dot3_to_double(a: [f64; 3], b: [f64; 3]) -> Option<f64> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return Some(x87::dot3_to_double(a, b));
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let p0 = a[0] * b[0];
        let p1 = a[1] * b[1];
        let p2 = a[2] * b[2];
        if !exact_mul_ok(a[0], b[0], p0)
            || !exact_mul_ok(a[1], b[1], p1)
            || !exact_mul_ok(a[2], b[2], p2)
        {
            return None;
        }
        let e0 = a[0].mul_add(b[0], -p0);
        let e1 = a[1].mul_add(b[1], -p1);
        let e2 = a[2].mul_add(b[2], -p2);
        let (s01, t01) = two_sum(p0, p1);
        if !s01.is_finite() {
            return None;
        }
        let (sum, t2) = two_sum(s01, p2);
        let tail = (t01 + t2) + ((e0 + e1) + e2);
        let uncertainty =
            (p0.abs() + p1.abs() + p2.abs() + s01.abs() + sum.abs()) * 2.0_f64.powi(-61);
        certify_double_sum(sum, tail, uncertainty)
    }
}

#[inline]
pub(super) fn add_to_double(a: f64, b: f64) -> f64 {
    let sum = a + b;
    let abs_bits = sum.abs().to_bits();
    let exponent = abs_bits & 0x7ff0_0000_0000_0000;
    if (64 << 52..0x7ff0_0000_0000_0000).contains(&exponent) && a.is_finite() && b.is_finite() {
        if abs_bits & 1 == 0 {
            return sum;
        }
        let v = sum - a;
        let err = (a - (sum - v)) + (b - v);
        let threshold = exponent - (53 << 52) - (1 << 42);
        if err.abs().to_bits() < threshold {
            return sum;
        }
    } else if (a == 0. && b.is_finite()) || (b == 0. && a.is_finite()) {
        return sum;
    }
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        x87::add_double_to_double(a, b)
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        store_double(add(load(a), load(b)))
    }
}

#[inline]
pub(super) fn sub_to_double(a: f64, b: f64) -> f64 {
    add_to_double(a, -b)
}

#[inline]
pub(super) fn one_minus_sum_to_double(a: f64, b: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::one_minus_sum_to_double(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        if a.is_finite() && b.is_finite() {
            let (ab, e_ab) = two_sum(a, b);
            if ab.is_finite() {
                let (sum, e_s) = two_sum(1.0, -ab);
                let tail = e_s - e_ab;
                let uncertainty = (ab.abs() + sum.abs()) * 2.0_f64.powi(-61);
                if let Some(rounded) = certify_double_sum(sum, tail, uncertainty) {
                    return rounded;
                }
            }
        }
        store_double(sub(load(1.0), add(load(a), load(b))))
    }
}

#[inline]
pub(super) fn add_mul_to_double(base: f64, a: f64, b: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::add_mul_to_double(base, a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let product = a * b;
        if exact_mul_ok(a, b, product) && base.is_finite() {
            let e = a.mul_add(b, -product);
            let (sum, s_err) = two_sum(base, product);
            let tail = s_err + e;
            let uncertainty = (product.abs() + sum.abs()) * 2.0_f64.powi(-61);
            if let Some(rounded) = certify_double_sum(sum, tail, uncertainty) {
                return rounded;
            }
        }
        store_double(add(load(base), mul(load(a), load(b))))
    }
}

#[inline]
pub(super) fn sub_mul_to_double(base: f64, a: f64, b: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::sub_mul_to_double(base, a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        add_mul_to_double(base, -a, b)
    }
}

/// Certified hardware binary64 evaluation of
/// `store_double((load(base) + mul(load(a), load(b))) + load(c))`.
#[inline]
pub(super) fn add_mul_add_to_double(base: f64, a: f64, b: f64, c: f64) -> Option<f64> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return Some(x87::add_mul_add_to_double(base, a, b, c));
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let p = a * b;
        if !exact_mul_ok(a, b, p) || !base.is_finite() || !c.is_finite() {
            return None;
        }
        let e = a.mul_add(b, -p);
        let (s1, t1) = two_sum(base, p);
        if !s1.is_finite() {
            return None;
        }
        let (sum, t2) = two_sum(s1, c);
        let tail = (t1 + t2) + e;
        let uncertainty = (p.abs() + s1.abs() + sum.abs()) * 2.0_f64.powi(-61);
        certify_double_sum(sum, tail, uncertainty)
    }
}

/// Certified hardware binary64 evaluation of
/// `store_double(((mul(load(a[0]), load(b[0])) + mul(load(a[1]), load(b[1]))) + mul(load(a[2]), load(b[2]))) + load(c))`.
#[inline]
pub(super) fn dot3_add_to_double(a: [f64; 3], b: [f64; 3], c: f64) -> Option<f64> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return Some(x87::dot3_add_to_double(a, b, c));
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        if !c.is_finite() {
            return None;
        }
        let p0 = a[0] * b[0];
        let p1 = a[1] * b[1];
        let p2 = a[2] * b[2];
        if !exact_mul_ok(a[0], b[0], p0)
            || !exact_mul_ok(a[1], b[1], p1)
            || !exact_mul_ok(a[2], b[2], p2)
        {
            return None;
        }
        let e0 = a[0].mul_add(b[0], -p0);
        let e1 = a[1].mul_add(b[1], -p1);
        let e2 = a[2].mul_add(b[2], -p2);
        let (s01, t01) = two_sum(p0, p1);
        if !s01.is_finite() {
            return None;
        }
        let (s012, t2) = two_sum(s01, p2);
        if !s012.is_finite() {
            return None;
        }
        let (sum, t3) = two_sum(s012, c);
        let tail = ((t01 + t2) + t3) + ((e0 + e1) + e2);
        let uncertainty = (p0.abs() + p1.abs() + p2.abs() + s01.abs() + s012.abs() + sum.abs())
            * 2.0_f64.powi(-60);
        certify_double_sum(sum, tail, uncertainty)
    }
}

/// Certified hardware binary64 evaluation of `Frame::native_local`:
/// `store_double(((d[2]*m[2][i] + d[1]*m[1][i]) + d[0]*m[0][i]))` where `d = p - origin` in PC64.
#[inline]
pub(super) fn transform_diff_to_double(
    p: [f64; 3],
    origin: [f64; 3],
    matrix: [[f64; 3]; 3],
) -> Option<[f64; 3]> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return Some(x87::transform_diff_to_double(p, origin, matrix));
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let mut d = [0.0; 3];
        let mut ed = [0.0; 3];
        for k in 0..3 {
            if !p[k].is_finite() || !origin[k].is_finite() {
                return None;
            }
            let (s, e) = two_sum(p[k], -origin[k]);
            if !s.is_finite() {
                return None;
            }
            d[k] = s;
            ed[k] = e;
        }
        let mut out = [0.0; 3];
        for i in 0..3 {
            let r2 = matrix[2][i];
            let r1 = matrix[1][i];
            let r0 = matrix[0][i];
            let p2 = d[2] * r2;
            let p1 = d[1] * r1;
            let p0 = d[0] * r0;
            if !exact_mul_ok(d[2], r2, p2)
                || !exact_mul_ok(d[1], r1, p1)
                || !exact_mul_ok(d[0], r0, p0)
            {
                return None;
            }
            let e2 = d[2].mul_add(r2, -p2) + ed[2] * r2;
            let e1 = d[1].mul_add(r1, -p1) + ed[1] * r1;
            let e0 = d[0].mul_add(r0, -p0) + ed[0] * r0;
            let (s21, t21) = two_sum(p2, p1);
            if !s21.is_finite() {
                return None;
            }
            let (sum, t0) = two_sum(s21, p0);
            let tail = (t21 + t0) + ((e2 + e1) + e0);
            let d_err = (ed[2].abs() * r2.abs() + ed[1].abs() * r1.abs() + ed[0].abs() * r0.abs())
                * 2.0_f64.powi(-51);
            let uncertainty = (p2.abs() + p1.abs() + p0.abs() + s21.abs() + sum.abs())
                * 2.0_f64.powi(-60)
                + d_err;
            out[i] = certify_double_sum(sum, tail, uncertainty)?;
        }
        Some(out)
    }
}

#[inline]
pub(super) fn add_scaled_double_f64(value: f64, speed: f32, delta: f64) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::add_scaled_double_f64(value, speed, delta);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        if (speed == 0. || delta == 0.)
            && speed.is_finite()
            && delta.is_finite()
            && value.is_finite()
        {
            if value == 0. {
                let product_sign = speed.is_sign_negative() ^ delta.is_sign_negative();
                return if value.is_sign_negative() && product_sign {
                    -0.
                } else {
                    0.
                };
            }
            return value;
        }
        let s = f64::from(speed);
        let product = s * delta;
        if exact_mul_ok(s, delta, product) && value.is_finite() {
            let e = s.mul_add(delta, -product);
            let (sum, s_err) = two_sum(value, product);
            let tail = s_err + e;
            let uncertainty = (product.abs() + sum.abs()) * 2.0_f64.powi(-61);
            if let Some(rounded) = certify_double_sum(sum, tail, uncertainty) {
                return rounded;
            }
        }
        store_double(load(value) + load_single(speed) * load(delta))
    }
}

#[inline]
pub(super) fn add_single(a: f32, b: f32) -> f32 {
    // IVP_U_Float_Point::add stores the sum to f32 (0x1000cbee–0x1000cbf4).
    // A sum near an f32 rounding boundary fits exactly in the x87
    // significand. With a wider exponent gap, the smaller operand is well
    // below half an f32 ULP, so rounding the finite sum directly is exact.
    if a.is_finite() && b.is_finite() {
        return a + b;
    }
    store_single(load_single(a) + load_single(b))
}

pub(super) fn linear_damping_scale(factor: f64, delta: f64) -> Extended {
    let translation = load(delta) * load(factor);
    if translation < load(0.25) {
        load(1.) - translation
    } else {
        exp(-translation)
    }
}

#[inline]
pub(super) fn add_scaled_single(value: f32, speed: f32, delta: f64) -> f32 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::add_scaled_single(value, speed, delta);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        // Gravity and controller axes are commonly zero. A finite zero
        // product needs only its sign, including when the initial speed is -0.
        if speed == 0. && delta.is_finite() && value.is_finite() {
            return value + (speed * delta.signum() as f32);
        }
        if value.is_finite() && speed.is_finite() && delta.is_finite() {
            let s = f64::from(speed);
            let p = s * delta;
            if exact_mul_ok(s, delta, p) {
                let sum = f64::from(value) + p;
                if sum.is_finite() {
                    let err = (p.abs() + sum.abs()) * 2.0_f64.powi(-50) + f64::MIN_POSITIVE;
                    let lo = (sum - err) as f32;
                    let hi = (sum + err) as f32;
                    if lo.to_bits() == hi.to_bits() {
                        return lo;
                    }
                }
            }
        }
        let product = load_single(speed) * load(delta);
        store_single(load_single(value) + product)
    }
}

pub(super) fn add_scaled_double(value: f64, speed: f32, delta: Extended) -> f64 {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return x87::add_scaled_double(value, speed, delta);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        // The position sampler (0x10009daa) multiplies a speed by elapsed
        // time and adds it to the saved coordinate before FSTP m64. A finite
        // zero product only affects the sign when the coordinate is also zero.
        if (speed == 0. || delta.is_zero())
            && speed.is_finite()
            && delta.is_finite()
            && value.is_finite()
        {
            if value == 0. {
                let product_sign = speed.is_sign_negative() ^ delta.is_negative();
                return if value.is_sign_negative() && product_sign {
                    -0.
                } else {
                    0.
                };
            }
            return value;
        }
        let product = load_single(speed) * delta;
        store_double(load(value) + product)
    }
}

pub(super) fn finite(vector: [f32; 3]) -> Result<()> {
    if vector.iter().any(|v| !v.is_finite()) {
        Err(Error("non-finite physics vector".into()))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_products_keep_the_pc64_rounding_boundary() {
        let mut word = 0xbb2d_0399_ef13_8c75_u64;
        for i in 0..150_000 {
            let mut next = || {
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                word
            };
            let a = f64::from_bits(next());
            let b = if i % 2 == 0 {
                f64::from_bits(next())
            } else {
                f64::from_bits(1_f64.to_bits() + (next() & 0x0fff))
            };
            assert_eq!(
                multiply_to_double(a, b).to_bits(),
                store_double(mul(load(a), load(b))).to_bits()
            );
        }
    }

    #[test]
    fn hardware_dot_preserves_pc64_sums() {
        let mut seed = 0x957a_fb5b_u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f32::from_bits(seed)
        };
        for _ in 0..100_000 {
            let a = std::array::from_fn(|_| next());
            let b = std::array::from_fn(|_| next());
            let p: [Extended; 3] = std::array::from_fn(|i| mul_single(a[i], b[i]));
            assert_eq!(
                dot_single(a, b).to_bits(),
                add(add(p[2], p[1]), p[0]).to_bits()
            );
        }
    }

    #[test]
    fn direct_small_sine_matches_the_full_instruction() {
        let mut state = 0x2987_abcd_3201_a5ef_u64;
        for exp in 16383 - 32..16383 - 2 {
            for _ in 0..128 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let head = exp as u128 | (u128::from(state & 1) << 15);
                let x = Extended::from_bits((head << 64) | u128::from(state | 1 << 63));
                let reference = Extended::from_apfloat(trigonometry::sine(x.to_apfloat()));
                assert_eq!(sine(x).to_bits(), reference.to_bits());
            }
        }
    }

    #[test]
    fn inverse_square_root_seed_is_exact_for_normal_powers_of_four() {
        for exponent in (-1022..=1022).step_by(2) {
            let square = f64::from_bits(((1023 + exponent) as u64) << 52);
            let expected = f64::from_bits(((1023 - exponent / 2) as u64) << 52);
            assert_eq!(
                reciprocal_sqrt_power_of_four(load(square)),
                Some(load(expected))
            );
            assert_eq!(reciprocal_sqrt_power_of_four(load(-square)), None);
            assert_eq!(
                reciprocal_sqrt_power_of_four(load(f64::from_bits(square.to_bits() | 1))),
                None
            );
        }
        assert_eq!(reciprocal_sqrt_power_of_four(load(2.)), None);
        assert_eq!(reciprocal_sqrt_power_of_four(load(f64::from_bits(1))), None);
    }

    #[test]
    fn single_products_keep_the_exact_wide_bits() {
        let check = |a, b| {
            assert_eq!(
                mul_single(a, b).to_bits(),
                mul(load_single(a), load_single(b)).to_bits()
            )
        };
        let limits = [
            0.,
            -0.,
            f32::from_bits(1),
            -f32::MIN_POSITIVE,
            f32::MAX,
            f32::NEG_INFINITY,
            f32::from_bits(0xffc0_0001),
        ];
        for a in limits {
            for b in limits {
                check(a, b);
            }
        }
        let mut state = 0x348b_77f1_e54c_d801_u64;
        for _ in 0..10_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            check(
                f32::from_bits(state as u32),
                f32::from_bits((state >> 32) as u32),
            );
        }
    }

    #[test]
    fn normalized_integer_roots_keep_the_exact_rounding_remainder() {
        let check = |radicand: u128| {
            let root = radicand.isqrt();
            assert_eq!(sqrt_floor(radicand), (root, radicand - root * root));
        };
        let mut state = 0xcd8a_9f71_712a_77ed_u64;
        for root in [
            1 << 63,
            (1 << 63) + 1,
            (1 << 63) + (1 << 11),
            u64::MAX - 1,
            u64::MAX,
        ] {
            let root = u128::from(root);
            let square = root * root;
            for radicand in [
                square - 1,
                square,
                square + root,
                square + root + 1,
                square + 2 * root,
            ] {
                if radicand >= 1 << 126 {
                    check(radicand);
                }
            }
        }
        for _ in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let significand = u128::from(state | 1 << 63);
            check(significand << 63);
            check(significand << 64);
        }
    }

    #[test]
    fn zero_translation_preserves_x87_store_bits() {
        let coordinates = [
            0.,
            -0.,
            12.,
            -1.5,
            f64::from_bits(1),
            f64::INFINITY,
            f64::NAN,
        ];
        let speeds = [0., -0., 3., -2., f32::INFINITY, f32::NAN];
        let times = [0., -0., 0.015, -0.5, f64::INFINITY, f64::NAN];
        for coordinate in coordinates {
            for speed in speeds {
                for time in times {
                    let expected =
                        store_double(load(coordinate) + load(f64::from(speed)) * load(time));
                    assert_eq!(
                        add_scaled_double(coordinate, speed, load(time)).to_bits(),
                        expected.to_bits(),
                        "{coordinate:?} + {speed:?} * {time:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn single_add_preserves_x87_store_bits() {
        let operands = [
            0.0,
            -0.0,
            f32::from_bits(1),
            f32::from_bits(0x007f_ffff),
            f32::MIN_POSITIVE,
            2.0_f32.powi(-25),
            2.0_f32.powi(-24),
            2.0_f32.powi(-23),
            1.0,
            1.0_f32.next_up(),
            f32::MAX,
            -f32::MAX,
            f32::INFINITY,
            f32::from_bits(0x7fc0_0123),
        ];
        for a in operands {
            for b in operands {
                let expected = store_single(load(f64::from(a)) + load(f64::from(b)));
                assert_eq!(
                    add_single(a, b).to_bits(),
                    expected.to_bits(),
                    "{a:?} + {b:?}"
                );
            }
        }
    }

    #[test]
    fn direct_small_cosine_matches_the_full_instruction() {
        let mut state = 0x51a7_39f1_82c4_09db_u64;
        for exp in 16383 - 32..16383 - 2 {
            for _ in 0..256 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let head = exp as u128 | (u128::from(state & 1) << 15);
                let x = Extended::from_bits((head << 64) | u128::from(state | (1 << 63)));
                let reference = Extended::from_apfloat(trigonometry::cosine(x.to_apfloat()));
                assert_eq!(
                    cosine(x).to_bits(),
                    reference.to_bits(),
                    "exp={exp} x={x:?}"
                );
            }
        }
        // Very small arguments (< 2^-32) must match 1.0 exactly.
        for exp in [0u128, 1, 16383 - 64, 16383 - 33] {
            let x = Extended::from_bits((exp << 64) | (1 << 63));
            let reference = Extended::from_apfloat(trigonometry::cosine(x.to_apfloat()));
            assert_eq!(cosine(x).to_bits(), reference.to_bits());
        }
    }

    #[test]
    fn certified_dot3_cross2_and_scaled_double_match_pc64() {
        let mut seed = 0xa491_7c2e_55f3_1b89_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let exponent = 1023 + (seed >> 55) as i32 - 256;
            f64::from_bits((seed & 0x800f_ffff_ffff_ffff) | ((exponent as u64) << 52))
        };
        for _ in 0..30_000 {
            let a = [next(), next(), next()];
            let b = [next(), next(), next()];
            if let Some(got) = dot3_to_double(a, b) {
                let expected = store_double(
                    (mul(load(a[0]), load(b[0])) + mul(load(a[1]), load(b[1])))
                        + mul(load(a[2]), load(b[2])),
                );
                assert_eq!(got.to_bits(), expected.to_bits());
            }
            if let Some(got) = cross2_to_double(a[0], b[0], a[1], b[1]) {
                let expected =
                    store_double(mul(load(a[0]), load(b[0])) - mul(load(a[1]), load(b[1])));
                assert_eq!(got.to_bits(), expected.to_bits());
            }
            let speed = a[0] as f32;
            let got = add_scaled_double_f64(a[1], speed, b[0]);
            let expected = store_double(load(a[1]) + load_single(speed) * load(b[0]));
            assert_eq!(got.to_bits(), expected.to_bits());

            assert_eq!(
                add_to_double(a[0], b[0]).to_bits(),
                store_double(add(load(a[0]), load(b[0]))).to_bits()
            );
            assert_eq!(
                one_minus_sum_to_double(a[0], b[0]).to_bits(),
                store_double(sub(load(1.0), add(load(a[0]), load(b[0])))).to_bits()
            );
            assert_eq!(
                add_mul_to_double(a[0], a[1], b[1]).to_bits(),
                store_double(add(load(a[0]), mul(load(a[1]), load(b[1])))).to_bits()
            );
            if let Some(got) = add_mul_add_to_double(a[0], a[1], b[1], b[2]) {
                let expected = store_double(add(
                    add(load(a[0]), mul(load(a[1]), load(b[1]))),
                    load(b[2]),
                ));
                assert_eq!(got.to_bits(), expected.to_bits());
            }
            if let Some(got) = dot3_add_to_double(a, b, a[0]) {
                let expected = store_double(add(
                    add(
                        add(mul(load(a[0]), load(b[0])), mul(load(a[1]), load(b[1]))),
                        mul(load(a[2]), load(b[2])),
                    ),
                    load(a[0]),
                ));
                assert_eq!(got.to_bits(), expected.to_bits());
            }
        }
    }

    #[test]
    fn div_to_double_matches_pc64_across_boundaries() {
        let specials = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            2.0,
            3.0,
            7.0,
            f64::from_bits(1),
            -f64::from_bits(1),
            f64::MIN_POSITIVE,
            f64::MAX,
            -f64::MAX,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            f64::from_bits(0x3ff0_0000_0000_0001),
            f64::from_bits(0x3fef_ffff_ffff_ffff),
        ];
        for a in specials {
            for b in specials {
                let got = div_to_double(a, b);
                let expected = store_double(load(a) / load(b));
                if expected.is_nan() {
                    assert!(got.is_nan());
                } else {
                    assert_eq!(got.to_bits(), expected.to_bits(), "{a:?} / {b:?}");
                }
            }
        }
        let mut word = 0x7a12_c590_e3f1_4b29_u64;
        let mut next = || {
            word ^= word << 13;
            word ^= word >> 7;
            word ^= word << 17;
            word
        };
        for i in 0..150_000 {
            let a = f64::from_bits(next());
            let b = if i % 3 == 0 {
                f64::from_bits(next())
            } else if i % 3 == 1 {
                f64::from_bits(1_f64.to_bits() + (next() & 0x0fff))
            } else {
                // Adversarial near-midpoint quotients
                let q = f64::from_bits(0x3ff0_0000_0000_0001 | ((next() & 0xffff) << 1));
                let d = f64::from_bits(0x3ff0_0000_0000_0000 | (next() & 0x000f_ffff_ffff_ffff));
                let num = q.mul_add(d, d * 2.0_f64.powi(-53));
                let got = div_to_double(num, d);
                let expected = store_double(load(num) / load(d));
                assert_eq!(got.to_bits(), expected.to_bits());
                continue;
            };
            let got = div_to_double(a, b);
            let expected = store_double(load(a) / load(b));
            if expected.is_nan() {
                assert!(got.is_nan());
            } else {
                assert_eq!(got.to_bits(), expected.to_bits(), "{a:?} / {b:?}");
            }
        }
    }

    #[test]
    fn split_extended_matches_pc64_mul_store() {
        let mut seed = 0xd1b5_4a32_d192_ed03_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let edge_a = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::INFINITY,
        ];
        for _ in 0..2000 {
            let d = f64::from_bits(next());
            let recip = load(1.0) / load(d);
            let split = SplitExtended::new(recip);
            for a in edge_a {
                let got = split.mul_to_double(a);
                let expected = store_double(mul(load(a), recip));
                if expected.is_nan() {
                    assert!(got.is_nan());
                } else {
                    assert_eq!(got.to_bits(), expected.to_bits());
                }
            }
            for _ in 0..20 {
                let a = f64::from_bits(next());
                let got = split.mul_to_double(a);
                let expected = store_double(mul(load(a), recip));
                if expected.is_nan() {
                    assert!(got.is_nan());
                } else {
                    assert_eq!(got.to_bits(), expected.to_bits());
                }
            }
        }
    }

    #[test]
    fn certified_dot_matches_pc64_including_cancellation_and_div() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next_bits = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut next_f64 = || {
            let b = next_bits();
            let exp = 1023 + ((b >> 55) as i32 - 256);
            f64::from_bits((b & 0x800f_ffff_ffff_ffff) | ((exp as u64) << 52))
        };
        for trial in 0..10_000 {
            let len = (trial % 32) + 1;
            let init = if trial % 4 == 0 { 0.0 } else { next_f64() };
            let mut dot = CertifiedDot::with_initial(init);
            let mut exact = load(init);
            for k in 0..len {
                let a = if k % 3 == 0 { 0.0 } else { next_f64() };
                let b = if k % 5 == 0 { 0.0 } else { next_f64() };
                if trial % 2 == 0 {
                    dot.push(a, b);
                    if !(a == 0.0 && b.is_finite()) && !(b == 0.0 && a.is_finite()) {
                        exact = add(exact, mul(load(a), load(b)));
                    }
                } else {
                    dot.push_sub(a, b);
                    if !(a == 0.0 && b.is_finite()) && !(b == 0.0 && a.is_finite()) {
                        exact = sub(exact, mul(load(a), load(b)));
                    }
                }
            }
            if let Some(got) = dot.finish_double() {
                assert_eq!(got.to_bits(), store_double(exact).to_bits());
            }
            let divisor = next_f64();
            if let Some(got) = dot.finish_div_double(divisor) {
                assert_eq!(got.to_bits(), store_double(exact / load(divisor)).to_bits());
            }
            if let Some(neg) = dot.finish_is_negative() {
                assert_eq!(neg, exact < load(0.0));
            }
        }
    }

    #[test]
    fn add_scaled_single_matches_pc64() {
        let mut seed = 0x5544_3322_1100_aabb_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let specials_f32 = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
        ];
        let specials_f64 = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.015,
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
        ];
        for v in specials_f32 {
            for s in specials_f32 {
                for d in specials_f64 {
                    let got = add_scaled_single(v, s, d);
                    let expected = store_single(load_single(v) + load_single(s) * load(d));
                    if expected.is_nan() {
                        assert!(got.is_nan());
                    } else {
                        assert_eq!(got.to_bits(), expected.to_bits(), "{v:?} + {s:?} * {d:?}");
                    }
                }
            }
        }
        for _ in 0..100_000 {
            let v = f32::from_bits(next() as u32);
            let s = f32::from_bits(next() as u32);
            let d = f64::from_bits(next());
            let got = add_scaled_single(v, s, d);
            let expected = store_single(load_single(v) + load_single(s) * load(d));
            if expected.is_nan() {
                assert!(got.is_nan());
            } else {
                assert_eq!(got.to_bits(), expected.to_bits(), "{v:?} + {s:?} * {d:?}");
            }
        }
    }
}
