//! Software x87 arithmetic using canonical extended-precision encodings.
#![cfg_attr(all(target_arch = "x86_64", feature = "x87-native"), allow(dead_code))]
use rustc_apfloat::ieee::{Double, Single, X87DoubleExtended};
use rustc_apfloat::{Float, FloatConvert, Round, StatusAnd};
use std::{
    cmp::Ordering,
    fmt,
    ops::{Add, Div, Mul, Neg, Sub},
};

const WIDE_SIGN: u128 = 1 << 79;
const WIDE_BIAS: i32 = 16383;
const DOUBLE_BIAS_OFFSET: i32 = WIDE_BIAS - 1023;
const SINGLE_BIAS_OFFSET: i32 = WIDE_BIAS - 127;

/// Canonical x87 80-bit encoding. Keep significands and exponents in the
/// instruction format between operations so arithmetic does not decode and
/// re-encode the library's generic float representation after each step.
#[derive(Clone, Copy)]
pub(crate) struct Extended(u128);

impl Extended {
    pub(super) const ZERO: Self = Self(0);
    pub(super) const NAN: Self = Self(0x7fff_c000_0000_0000_0000);

    pub(super) const fn from_bits(bits: u128) -> Self {
        Self(bits)
    }

    pub(crate) const fn to_bits(self) -> u128 {
        self.0
    }

    pub(crate) fn from_apfloat(value: X87DoubleExtended) -> Self {
        Self(value.to_bits())
    }

    pub(crate) fn to_apfloat(self) -> X87DoubleExtended {
        X87DoubleExtended::from_bits(self.0)
    }

    #[inline]
    pub(crate) fn is_zero(self) -> bool {
        self.0 & !WIDE_SIGN == 0
    }

    #[inline]
    pub(crate) fn is_negative(self) -> bool {
        self.0 & WIDE_SIGN != 0
    }

    #[inline]
    pub(crate) fn is_infinite(self) -> bool {
        self.0 & !WIDE_SIGN == 0x7fff_8000_0000_0000_0000
    }

    #[inline]
    pub(crate) fn is_finite(self) -> bool {
        (self.0 >> 64) & 0x7fff != 0x7fff
    }

    #[inline]
    pub(crate) fn is_nan(self) -> bool {
        self.0 & !WIDE_SIGN > 0x7fff_8000_0000_0000_0000
    }

    #[inline]
    pub(crate) fn abs(self) -> Self {
        Self(self.0 & !WIDE_SIGN)
    }

    #[inline]
    pub(crate) fn min(self, other: Self) -> Self {
        if self.is_nan() || other < self {
            other
        } else {
            self
        }
    }

    #[inline]
    pub(crate) fn max(self, other: Self) -> Self {
        if self.is_nan() || other > self {
            other
        } else {
            self
        }
    }

    pub(crate) fn to_i128_r(
        self,
        width: usize,
        round: Round,
        loses_info: &mut bool,
    ) -> StatusAnd<i128> {
        self.to_apfloat().to_i128_r(width, round, loses_info)
    }

    #[inline]
    pub(crate) fn trunc_to_i32(self) -> i32 {
        // Chopping a positive PC64 value in the i32 range reads only its
        // integer bits. The signed exponent word also routes negatives,
        // overflow, and nonfinite values through the existing conversion.
        let exponent = (self.0 >> 64) as i32 - WIDE_BIAS;
        match exponent {
            ..=-1 => 0,
            0..=30 => ((self.0 as u64) >> (63 - exponent)) as i32,
            _ => self.to_i128_r(32, Round::TowardZero, &mut false).value as i32,
        }
    }
}

impl fmt::Debug for Extended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_apfloat(), f)
    }
}

impl fmt::Display for Extended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_apfloat(), f)
    }
}

impl PartialEq for Extended {
    #[inline]
    fn eq(&self, rhs: &Self) -> bool {
        !self.is_nan() && (self.0 == rhs.0 || self.is_zero() && rhs.is_zero())
    }
}

impl PartialOrd for Extended {
    #[inline]
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        if self.is_nan() || rhs.is_nan() {
            return None;
        }
        if self.is_zero() && rhs.is_zero() {
            return Some(Ordering::Equal);
        }
        // Negatives compare in reverse order. Flip their bits and put all
        // nonnegative encodings above them in the comparison key.
        let key = |value: Self| {
            if value.is_negative() {
                !value.0 & (WIDE_SIGN - 1)
            } else {
                value.0 | WIDE_SIGN
            }
        };
        Some(key(*self).cmp(&key(*rhs)))
    }
}

impl Neg for Extended {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self {
        Self(self.0 ^ WIDE_SIGN)
    }
}

impl Add for Extended {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self {
        add(self, rhs)
    }
}

impl Sub for Extended {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        sub(self, rhs)
    }
}

impl Mul for Extended {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        mul(self, rhs)
    }
}

impl Div for Extended {
    type Output = Self;

    #[inline]
    fn div(self, rhs: Self) -> Self {
        #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
        {
            return super::x87::div(self, rhs);
        }
        #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
        {
            let lhs_exponent = ((self.0 >> 64) as i32) & 0x7fff;
            let rhs_exponent = ((rhs.0 >> 64) as i32) & 0x7fff;
            let lhs_significand = self.0 as u64;
            let rhs_significand = rhs.0 as u64;
            let shift = u32::from(lhs_significand < rhs_significand);
            let exponent = lhs_exponent - rhs_exponent + WIDE_BIAS - shift as i32;
            if !(1..0x7fff).contains(&lhs_exponent)
                || !(1..0x7fff).contains(&rhs_exponent)
                || !(1..0x7ffe).contains(&exponent)
            {
                return divide_fallback(self, rhs);
            }

            let sign = (self.0 ^ rhs.0) & WIDE_SIGN;
            if rhs_significand == 1 << 63 {
                return pack_wide(sign, exponent, u128::from(lhs_significand));
            }

            // FDIVR (e.g. the LU row reciprocal at 0x100357b7) leaves its
            // correctly rounded PC64 result in the x87 register. Normalize
            // the quotient and use the exact remainder for nearest-even.
            let (quotient, remainder) =
                divide_significands(lhs_significand, shift, rhs_significand);
            let divisor = u128::from(rhs_significand);
            let twice_remainder = u128::from(remainder) << 1;
            let round_up =
                twice_remainder > divisor || twice_remainder == divisor && quotient & 1 != 0;
            pack_wide(sign, exponent, u128::from(quotient) + u128::from(round_up))
        }
    }
}

#[inline]
fn divide_significands(lhs_sig: u64, shift: u32, divisor: u64) -> (u64, u64) {
    #[cfg(all(
        target_arch = "x86_64",
        not(feature = "x87-native"),
        not(all(
            target_feature = "avx2",
            target_feature = "fma",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        ))
    ))]
    if super::has_x86_v3() {
        // SAFETY: Runtime check confirmed AVX2 + FMA + BMI2 + LZCNT availability.
        return unsafe { divide_significands_v3(lhs_sig, shift, divisor) };
    }
    divide_significands_impl(lhs_sig, shift, divisor)
}

#[cfg(all(
    target_arch = "x86_64",
    not(feature = "x87-native"),
    not(all(
        target_feature = "avx2",
        target_feature = "fma",
        target_feature = "bmi2",
        target_feature = "lzcnt"
    ))
))]
#[target_feature(enable = "avx2,fma,bmi2,lzcnt")]
unsafe fn divide_significands_v3(lhs_sig: u64, shift: u32, divisor: u64) -> (u64, u64) {
    divide_significands_impl(lhs_sig, shift, divisor)
}

#[inline(always)]
fn divide_significands_impl(lhs_sig: u64, shift: u32, divisor: u64) -> (u64, u64) {
    // `divisor` has bit 63 set and `numerator / divisor` lies in [2^63, 2^64).
    // Hardware u64->f64 division supplies ~53 accurate top bits without calling
    // software u128->f64 (`__floatuntidf`); one 128-bit multiply-subtract
    // leaves a residual of at most ~2^13 * divisor (< 2^77).
    let numerator = u128::from(lhs_sig) << (63 + shift);
    let d = u128::from(divisor);
    let scale = if shift == 0 {
        9223372036854775808.0_f64 // 2^63
    } else {
        18446744073709551616.0_f64 // 2^64
    };
    let mut q = (((lhs_sig as f64) * scale) / (divisor as f64)).min(18446744073709550592.0) as u64;
    let mut prod = u128::from(q) * d;
    let d_hi_f64 = (divisor >> 16) as f64;
    if prod > numerator {
        let excess = prod - numerator;
        let dec = ((((excess >> 16) as u64) as f64) / d_hi_f64) as u64;
        let dec = dec.saturating_add(1).min(q);
        q -= dec;
        prod -= u128::from(dec) * d;
        while prod > numerator {
            q -= 1;
            prod -= d;
        }
    }
    let mut rem = numerator - prod;
    if rem >= d {
        let mut step = (((((rem >> 16) as u64) as f64) / d_hi_f64) as u64).min(u64::MAX - q);
        if step > 0 {
            let mut sub = u128::from(step) * d;
            if sub > rem {
                step -= 1;
                sub -= d;
            }
            q += step;
            rem -= sub;
        }
        while rem >= d {
            q += 1;
            rem -= d;
        }
    }
    (q, rem as u64)
}

#[cold]
fn divide_fallback(a: Extended, b: Extended) -> Extended {
    Extended::from_apfloat((a.to_apfloat() / b.to_apfloat()).value)
}

/// PC64 FMUL with a single exact product of the two 64-bit significands.
/// Applies the same nearest-even rounding as the x87 register result.
#[inline]
pub(crate) fn mul(a: Extended, b: Extended) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return super::x87::mul(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        let left = a.to_bits();
        let right = b.to_bits();
        let sign = (left ^ right) & WIDE_SIGN;
        let left_exponent = ((left >> 64) as i32) & 0x7fff;
        let right_exponent = ((right >> 64) as i32) & 0x7fff;
        if left_exponent == 0x7fff || right_exponent == 0x7fff {
            return multiply_fallback(a, b);
        }
        if left as u64 == 0 || right as u64 == 0 {
            return Extended::from_bits(sign);
        }

        let mut exponent = left_exponent + right_exponent - WIDE_BIAS;
        // Keep denormal inputs and results near the exponent limits on the
        // library path. The high limb can add at most two exponent steps.
        if left_exponent == 0 || right_exponent == 0 || !(1..0x7ffe).contains(&exponent) {
            return multiply_fallback(a, b);
        }
        let (significand, adjustment) = multiply_significands(left as u64, right as u64);
        exponent += adjustment;
        Extended::from_bits(sign | ((exponent as u128) << 64) | u128::from(significand))
    }
}

/// Normalize a 127- or 128-bit product and round once to PC64.
#[inline]
fn multiply_significands(a: u64, b: u64) -> (u64, i32) {
    let product = u128::from(a) * u128::from(b);
    let high = (product >> 64) as u64;
    let low = product as u64;
    let top = high >> 63;
    let (significand, discarded) = if top == 0 {
        ((high << 1) | (low >> 63), low << 1)
    } else {
        (high, low)
    };
    let half = 1 << 63;
    let round_up = (discarded | (significand & 1)) > half;
    let (rounded, carry) = significand.overflowing_add(u64::from(round_up));
    (rounded | half, top as i32 + i32::from(carry))
}

impl Extended {
    /// FMUL followed by FSTP to binary64. Keep both roundings without
    /// splitting the scale factor or reconstructing an intermediate float.
    #[inline]
    pub(crate) fn mul_to_double(self, value: f64) -> f64 {
        #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
        {
            super::x87::mul_extended_double_to_double(value, self)
        }
        #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
        {
            let bits = value.to_bits();
            let head = (self.0 >> 64) as u64;
            let sign = (bits ^ (head << 48)) & (1 << 63);
            let input_exp = ((bits >> 52) & 0x7ff) as i32;
            let exp = input_exp + (head & 0x7fff) as i32 - WIDE_BIAS;
            // These bounds also imply a normal extended operand. Leave room
            // for normalization and let the general path handle underflow.
            if (1..0x7ff).contains(&input_exp) && (1..0x7fe).contains(&exp) {
                let (sig, adjustment) =
                    multiply_significands(self.0 as u64, (bits << 11) | (1 << 63));
                return pack_normal_double(sign, exp + adjustment, sig);
            }
            if value == 0. && self.is_finite() {
                return f64::from_bits(sign);
            }
            store_double(mul(load(value), self))
        }
    }
}

#[cold]
fn multiply_fallback(a: Extended, b: Extended) -> Extended {
    Extended::from_apfloat((a.to_apfloat() * b.to_apfloat()).value)
}

#[inline]
pub(crate) fn mul_single(a: f32, b: f32) -> Extended {
    // FMUL with two binary32 operands (0x1001f347–0x1001f353) has at
    // most 48 significant bits. Even the smallest nonzero product,
    // 2^-298, is a normal binary64 value.
    let bits = (f64::from(a) * f64::from(b)).to_bits();
    let exponent = (bits >> 52) & 0x7ff;
    if exponent == 0x7ff {
        return mul_single_nonfinite(a, b);
    }
    let normal = u64::from(exponent != 0);
    let significand = (bits << 11) | (normal << 63);
    let sign = (bits >> 63) << 15;
    let exponent = (exponent + DOUBLE_BIAS_OFFSET as u64) * normal;
    Extended::from_bits((u128::from(sign | exponent) << 64) | u128::from(significand))
}

#[cold]
fn mul_single_nonfinite(a: f32, b: f32) -> Extended {
    mul(load_single(a), load_single(b))
}

#[inline]
pub(crate) fn inverse_sqrt_correction(product: Extended) -> Extended {
    // isqrt (0x1000db39, 0x1000dbe0) evaluates 1 + (0.5 - product).
    // For positive products in [0.25, 1) the subtraction is exact by
    // Sterbenz's lemma, so only the final result needs rounding.
    let bits = product.to_bits();
    let significand = bits as u64;
    let exponent = (bits >> 64) as i32;
    const INTEGER_BIT: u64 = 1 << 63;
    if exponent == WIDE_BIAS - 1 {
        // In units of 2^-64, 1.5 - product is 3*2^63 - significand.
        // Exactly 1.0 wraps to zero and requires the next exponent.
        let result = INTEGER_BIT.wrapping_sub(significand);
        let exponent = WIDE_BIAS - i32::from(result != 0);
        return Extended::from_bits((exponent as u128) << 64 | u128::from(result | INTEGER_BIT));
    }
    if exponent == WIDE_BIAS - 2 {
        // In units of 2^-63 the product is significand / 4. The minuend
        // is even, so nearest-even rounding commutes with this subtraction.
        let result = (3_u64 << 62) - round_significand(u128::from(significand), 2) as u64;
        return Extended::from_bits((WIDE_BIAS as u128) << 64 | u128::from(result));
    }
    inverse_sqrt_correction_fallback(product)
}

#[cold]
fn inverse_sqrt_correction_fallback(product: Extended) -> Extended {
    add(load(1.), sub(load(0.5), product))
}

#[inline]
pub(crate) fn add(a: Extended, b: Extended) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return super::x87::add(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        add_wide_bits(a.to_bits(), b.to_bits(), false)
    }
}

#[inline]
pub(crate) fn sub(a: Extended, b: Extended) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return super::x87::sub(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        add_wide_bits(a.to_bits(), b.to_bits() ^ WIDE_SIGN, true)
    }
}

#[inline]
pub(crate) fn sub_double(a: f64, b: f64) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return super::x87::sub_double(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        subtract_doubles(a, b, false)
    }
}

#[inline]
pub(crate) fn sub_double_spilled(a: f64, b: f64) -> Extended {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        return super::x87::sub_double_spilled(a, b);
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        subtract_doubles(a, b, true)
    }
}

#[inline]
fn subtract_doubles(a: f64, b: f64, spill: bool) -> Extended {
    let a_bits = a.to_bits();
    let b_bits = b.to_bits();
    let a_magnitude = a_bits & (u64::MAX >> 1);
    let b_magnitude = b_bits & (u64::MAX >> 1);
    let high = a_magnitude.max(b_magnitude);
    let low = a_magnitude.min(b_magnitude);
    let gap = high - low;
    // Within a factor of two, same-sign finite operands subtract exactly
    // in binary64, including a subnormal result. In the two lowest
    // binades all magnitudes have the same subnormal spacing.
    // For a spilled result, an exponent gap of ten or less gives at
    // most 53 + 10 + 1 bits including a carry. The PC64 operation is
    // exact and the binary64 instruction applies the sole rounding.
    if high < f64::INFINITY.to_bits()
        && (low == 0
            || if spill {
                gap <= 10 << 52
            } else {
                (a_bits ^ b_bits) >> 63 == 0 && gap <= 1 << 52
            })
    {
        return load(a - b);
    }
    if !spill && gap <= 10 << 52 && low >= 1 << 52 && high < f64::INFINITY.to_bits() {
        let sign_a = a_bits >> 63;
        let sign_b = (b_bits >> 63) ^ 1;
        let sign = if a_magnitude >= b_magnitude {
            sign_a
        } else {
            sign_b
        };
        return exact_double_difference(high, low, sign, sign_a == sign_b);
    }
    let difference = sub(load(a), load(b));
    if spill {
        spill_double(difference)
    } else {
        difference
    }
}

#[inline(never)]
fn exact_double_difference(high: u64, low: u64, sign: u64, add_magnitudes: bool) -> Extended {
    const HIDDEN: u64 = 1 << 52;
    let low_exponent = (low >> 52) as i32;
    let shift = (high >> 52) as i32 - low_exponent;
    let upper = ((high & (HIDDEN - 1)) | HIDDEN) << shift;
    let lower = (low & (HIDDEN - 1)) | HIDDEN;
    // 53 bits plus at most ten alignment bits and one carry. The
    // original FSUB has an exact PC64 result in this range.
    let magnitude = if add_magnitudes {
        upper + lower
    } else {
        upper - lower
    };
    let leading = magnitude.leading_zeros();
    let exponent = low_exponent + DOUBLE_BIAS_OFFSET + 11 - leading as i32;
    Extended::from_bits(
        (u128::from(sign) << 79) | ((exponent as u128) << 64) | u128::from(magnitude << leading),
    )
}

#[cold]
fn sum_fallback(left: u128, signed_right: u128, subtract: bool) -> Extended {
    let a = Extended::from_bits(left).to_apfloat();
    // Restore the original NaN sign before the library subtraction.
    let right = if subtract {
        signed_right ^ WIDE_SIGN
    } else {
        signed_right
    };
    let b = Extended::from_bits(right).to_apfloat();
    Extended::from_apfloat(if subtract {
        (a - b).value
    } else {
        (a + b).value
    })
}

#[inline]
pub(crate) fn half(value: Extended) -> Extended {
    let bits = value.to_bits();
    let exponent = ((bits >> 64) as i32) & 0x7fff;
    if (2..0x7fff).contains(&exponent) {
        return Extended::from_bits(bits - (1_u128 << 64));
    }
    mul(value, load(0.5))
}

#[inline]
pub(crate) fn inverse_sqrt_fast(square: Extended, refinements: usize) -> Option<Extended> {
    #[cfg(all(target_arch = "x86_64", feature = "x87-native"))]
    {
        let _ = (square, refinements);
        return None;
    }
    #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
    {
        const HALF_BIT: u64 = 1 << 63;
        let bits = square.to_bits();
        let head = (bits >> 64) as u64;
        // Must be positive normal, well away from exponent limits so every
        // intermediate product stays normal.
        if (head & 0x8000) != 0 {
            return None;
        }
        let s_exp = (head & 0x7fff) as i32;
        if !(WIDE_BIAS - 1020..=WIDE_BIAS + 1020).contains(&s_exp) {
            return None;
        }
        let s_sig = bits as u64;
        if s_sig == HALF_BIT && s_exp & 1 != 0 {
            let rec_exp = WIDE_BIAS - (s_exp - WIDE_BIAS) / 2;
            return Some(Extended::from_bits(((rec_exp as u128) << 64) | u128::from(HALF_BIT)));
        }

        #[inline(always)]
        fn mul_pos_normal(ea: i32, sa: u64, eb: i32, sb: u64) -> (i32, u64) {
            let prod = u128::from(sa) * u128::from(sb);
            let high = (prod >> 64) as u64;
            let low = prod as u64;
            let hi_set = (high >> 63) as i32;
            let mut exp = ea + eb - WIDE_BIAS + hi_set;
            let (sig, disc) = if hi_set == 0 {
                ((high << 1) | (low >> 63), low << 1)
            } else {
                (high, low)
            };
            let round_up = (disc | (sig & 1)) > HALF_BIT;
            let (sig, carry) = sig.overflowing_add(u64::from(round_up));
            exp += i32::from(carry);
            (exp, sig | HALF_BIT)
        }

        #[inline(always)]
        fn corr_pos_normal(ep: i32, sp: u64) -> Option<(i32, u64)> {
            if ((ep - (WIDE_BIAS - 2)) as u32) > 1 {
                return None;
            }
            let res1 = HALF_BIT.wrapping_sub(sp);
            let exp1 = WIDE_BIAS - i32::from(res1 != 0);
            let sig1 = res1 | HALF_BIT;
            let kept = sp >> 2;
            let rem = sp & 3;
            let rounded = kept + u64::from(rem > 2 || (rem == 2 && (kept & 1) != 0));
            let sig2 = (3_u64 << 62) - rounded;
            if ep == WIDE_BIAS - 1 {
                Some((exp1, sig1))
            } else {
                Some((WIDE_BIAS, sig2))
            }
        }

        // `s_exp` is in [WIDE_BIAS - 1020, WIDE_BIAS + 1020], so rounding to f64 is guaranteed normal.
        let kept_d = s_sig >> 11;
        let rem_d = s_sig & 0x7ff;
        let rounded_d = kept_d + u64::from(rem_d > 0x400 || (rem_d == 0x400 && (kept_d & 1) != 0));
        let d_bits = (((s_exp - DOUBLE_BIAS_OFFSET - 1) as u64) << 52) + rounded_d;
        let high = (d_bits >> 32) as u32;
        let seed_bits = u64::from(((0x7ff0_0000_u32.wrapping_sub(high)) >> 1) + 0x1ff0_0000) << 32;
        let seed_exp = ((seed_bits >> 52) & 0x7ff) as i32;
        if seed_exp == 0 || seed_exp == 0x7ff {
            return None;
        }
        let mut xe = seed_exp + DOUBLE_BIAS_OFFSET;
        let mut xs = (seed_bits << 11) | HALF_BIT;
        let he = s_exp - 1;
        let hs = s_sig;

        // First iteration: x = x * (1.5 - (half * x) * x)
        let (p1e, p1s) = mul_pos_normal(he, hs, xe, xs);
        let (p2e, p2s) = mul_pos_normal(p1e, p1s, xe, xs);
        let (ce, cs) = corr_pos_normal(p2e, p2s)?;
        (xe, xs) = mul_pos_normal(xe, xs, ce, cs);

        // Subsequent refinements: x = x * (1.5 - (x * x) * half)
        for _ in 0..refinements {
            let (xxe, xxs) = mul_pos_normal(xe, xs, xe, xs);
            let (pe, ps) = mul_pos_normal(xxe, xxs, he, hs);
            let (ce, cs) = corr_pos_normal(pe, ps)?;
            (xe, xs) = mul_pos_normal(xe, xs, ce, cs);
        }

        Some(Extended::from_bits(((xe as u128) << 64) | u128::from(xs)))
    }
}


#[cold]
#[inline(never)]
fn add_wide_large_gap(
    head: u64,
    high_sig: u64,
    low_sig: u64,
    exponent: i32,
    gap: u32,
    same_sign: bool,
) -> Extended {
    if gap > 65 {
        return Extended::from_bits(((head as u128) << 64) | u128::from(high_sig));
    }
    let sign = ((head as u128) << 64) & WIDE_SIGN;
    let half = 1_u64 << 63;
    if !same_sign && high_sig == half {
        // Just below a power of two, the adjacent values are half an
        // ULP apart. At a tie, choose the one with an even significand.
        let steps = if gap == 64 {
            1 + u128::from(low_sig >= (half | (half >> 1)))
        } else {
            u128::from(low_sig > half)
        };
        return pack_wide(sign, exponent - 1, (1_u128 << 64) - steps);
    }
    let round = gap == 64 && (low_sig > half || (low_sig == half && high_sig & 1 != 0));
    let rounded = if same_sign {
        u128::from(high_sig) + u128::from(round)
    } else {
        u128::from(high_sig) - u128::from(round)
    };
    pack_wide(sign, exponent, rounded)
}

#[inline]
fn add_wide_bits(left: u128, signed_right: u128, subtract: bool) -> Extended {
    // Order by magnitude branchlessly so `high_mag >= low_mag`.
    let left_mag = left & !WIDE_SIGN;
    let right_mag = signed_right & !WIDE_SIGN;
    let swap = left_mag < right_mag;
    let high = if swap { signed_right } else { left };
    let low = if swap { left } else { signed_right };
    let high_head = (high >> 64) as u64;
    let low_head = (low >> 64) as u64;
    let high_sig = high as u64;
    let low_sig = low as u64;
    let high_exp = (high_head & 0x7fff) as i32;
    let low_exp = (low_head & 0x7fff) as i32;

    // Fast inline zero path: adding/subtracting ±0.0 with a finite value is
    // very common in physics vectors and should not hit the cold fallback.
    if low_exp == 0 {
        if low_sig == 0 && high_exp != 0x7fff {
            let bits = if high_exp == 0 && high_sig == 0 {
                left & signed_right
            } else {
                high
            };
            return Extended::from_bits(bits);
        }
        return sum_fallback(left, signed_right, subtract);
    }
    // Neither operand is zero/denormal/inf/NaN and high_exp in [65, 0x7ffe).
    if ((high_exp - 65) as u32) >= (0x7ffe - 65) {
        return sum_fallback(left, signed_right, subtract);
    }
    let gap = (high_exp - low_exp) as u32;
    let same_sign = (high_head ^ low_head) & 0x8000 == 0;
    if gap >= 64 {
        return add_wide_large_gap(high_head, high_sig, low_sig, high_exp, gap, same_sign);
    }

    // Keep 63 fractional bits and one carry bit. With gap < 64 both
    // significands fit exactly, even after alignment. Magnitude ordering
    // guarantees that subtraction cannot go negative.
    let large = u128::from(high_sig) << 63;
    // Split shifts by 64 across two operations so every shift is in range.
    let small = (u128::from((low_sig >> 1) >> gap) << 64) | u128::from(low_sig << (63 - gap));
    let sum = if same_sign {
        large + small
    } else {
        large - small
    };
    let sign = high & WIDE_SIGN;
    let hi = (sum >> 64) as u64;
    let lo = sum as u64;
    if hi == 0 {
        // Cancellation leaves at most 64 significant bits. This case is
        // exact, including subtraction across a power-of-two boundary.
        if lo == 0 {
            return Extended::ZERO;
        }
        let shift = lo.leading_zeros();
        let exp = high_exp - 63 - shift as i32;
        return Extended::from_bits(sign | ((exp as u128) << 64) | u128::from(lo << shift));
    }
    let shift = hi.leading_zeros();
    let kept = (hi << shift) | ((lo >> 1) >> (63 - shift));
    let disc = lo << shift;
    let exp_delta = 1 - shift as i32;
    const HALF: u64 = 1 << 63;
    let round_up = (disc | (kept & 1)) > HALF;
    let (rounded, round_carry) = kept.overflowing_add(u64::from(round_up));
    let out_exp = high_exp + exp_delta + i32::from(round_carry);
    Extended::from_bits(sign | ((out_exp as u128) << 64) | u128::from(rounded | HALF))
}

#[inline]
fn pack_wide(sign: u128, mut exponent: i32, rounded: u128) -> Extended {
    exponent += (rounded >> 64) as i32;
    let significand = (rounded as u64) | (1 << 63);
    Extended::from_bits(sign | ((exponent as u128) << 64) | u128::from(significand))
}

#[inline]
fn round_significand(bits: u128, shift: u32) -> u128 {
    let kept = bits >> shift;
    let half = 1_u128 << (shift - 1);
    let remainder = bits & ((half << 1) - 1);
    kept + u128::from(remainder > half || (remainder == half && kept & 1 != 0))
}

#[inline]
pub(crate) fn load(value: f64) -> Extended {
    let bits = value.to_bits();
    let exponent = (bits >> 52) & 0x7ff;
    let sign = u128::from(bits >> 63) << 79;
    if (1..0x7ff).contains(&exponent) {
        // FLD m64 widens a binary64 significand and rebiases its exponent.
        let significand = (bits << 11) | (1 << 63);
        return Extended::from_bits(
            sign | (u128::from(exponent + DOUBLE_BIAS_OFFSET as u64) << 64)
                | u128::from(significand),
        );
    }
    if bits << 1 == 0 {
        return Extended::from_bits(sign);
    }
    load_double_fallback(bits)
}

#[cold]
fn load_double_fallback(bits: u64) -> Extended {
    Extended::from_apfloat(
        Double::from_bits(u128::from(bits))
            .convert(&mut false)
            .value,
    )
}

#[inline]
pub(crate) fn load_single(value: f32) -> Extended {
    let bits = value.to_bits();
    let exponent = (bits >> 23) & 0xff;
    let sign = u128::from(bits >> 31) << 79;
    if (1..0xff).contains(&exponent) {
        // FLD m32 widens the 24-bit significand directly (0x10009de3).
        let significand = (u64::from(bits) << 40) | (1 << 63);
        return Extended::from_bits(
            sign | (u128::from(exponent + SINGLE_BIAS_OFFSET as u32) << 64)
                | u128::from(significand),
        );
    }
    if bits << 1 == 0 {
        return Extended::from_bits(sign);
    }
    load(f64::from(value))
}

#[inline]
pub(crate) fn store_double(value: Extended) -> f64 {
    let bits = value.to_bits();
    let exponent = ((bits >> 64) as i32 & 0x7fff) - DOUBLE_BIAS_OFFSET;
    let sign = ((bits >> 79) as u64) << 63;
    if (1..0x7ff).contains(&exponent) {
        return pack_normal_double(sign, exponent, bits as u64);
    }
    if bits as u64 == 0 && exponent == -DOUBLE_BIAS_OFFSET {
        return f64::from_bits(sign);
    }
    store_double_fallback(value)
}

#[inline]
fn pack_normal_double(sign: u64, exponent: i32, significand: u64) -> f64 {
    // The integer bit adds the final exponent step. A significand
    // carry adds one more, including rounding to infinity.
    let kept = significand >> 11;
    let round_up = ((significand & 0x7ff) | (kept & 1)) > 0x400;
    let magnitude = (((exponent - 1) as u64) << 52) + kept + u64::from(round_up);
    f64::from_bits(sign | magnitude)
}

#[cold]
fn store_double_fallback(value: Extended) -> f64 {
    let result: Double = value.to_apfloat().convert(&mut false).value;
    f64::from_bits(result.to_bits() as u64)
}

#[inline]
pub(crate) fn spill_double(value: Extended) -> Extended {
    let bits = value.to_bits();
    let exponent = ((bits >> 64) as i32) & 0x7fff;
    if (DOUBLE_BIAS_OFFSET + 1..DOUBLE_BIAS_OFFSET + 0x7fe).contains(&exponent) {
        return spill_normal::<11>(bits);
    }
    if value.is_zero() {
        return value;
    }
    spill_double_fallback(value)
}

#[cold]
fn spill_double_fallback(value: Extended) -> Extended {
    load(store_double(value))
}

#[inline]
fn spill_normal<const DROP: u32>(bits: u128) -> Extended {
    // A normal FST/FLD pair rounds the significand and retains the
    // extended exponent encoding. Add the nearest-even bias before
    // clearing the discarded bits. A carry renormalizes the integer bit.
    let significand = bits as u64;
    let bias = ((1 << (DROP - 1)) - 1) + ((significand >> DROP) & 1);
    let (rounded, carry) = significand.overflowing_add(bias);
    let sign_exponent = (bits >> 64) as u64 + u64::from(carry);
    let significand = (rounded & !((1 << DROP) - 1)) | (1 << 63);
    Extended::from_bits((u128::from(sign_exponent) << 64) | u128::from(significand))
}

#[inline]
pub(crate) fn spill_single(value: Extended) -> Extended {
    let bits = value.to_bits();
    let exponent = ((bits >> 64) as i32) & 0x7fff;
    if (SINGLE_BIAS_OFFSET + 1..SINGLE_BIAS_OFFSET + 0xfe).contains(&exponent) {
        return spill_normal::<40>(bits);
    }
    if value.is_zero() {
        return value;
    }
    spill_single_fallback(value)
}

#[cold]
fn spill_single_fallback(value: Extended) -> Extended {
    load_single(store_single(value))
}

#[inline]
pub(crate) fn store_single(value: Extended) -> f32 {
    let bits = value.to_bits();
    let exponent = ((bits >> 64) as i32 & 0x7fff) - SINGLE_BIAS_OFFSET;
    let sign = ((bits >> 79) as u32) << 31;
    if (1..0xff).contains(&exponent) {
        let significand = round_significand(u128::from(bits as u64), 40) as u32;
        return f32::from_bits(sign | ((((exponent - 1) as u32) << 23) + significand));
    }
    if bits as u64 == 0 && exponent == -SINGLE_BIAS_OFFSET {
        return f32::from_bits(sign);
    }
    store_single_fallback(value)
}

#[cold]
fn store_single_fallback(value: Extended) -> f32 {
    let result: Single = value.to_apfloat().convert(&mut false).value;
    f32::from_bits(result.to_bits() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_sqrt_correction_keeps_native_rounding() {
        let check = |product| {
            assert_eq!(
                inverse_sqrt_correction(product).to_bits(),
                inverse_sqrt_correction_fallback(product).to_bits(),
            );
        };
        for exponent in WIDE_BIAS - 3..=WIDE_BIAS {
            let mut word = 0x63fe_7646_8ccb_0253_u64;
            for fraction in (0..8).chain((u64::MAX >> 1) - 7..=u64::MAX >> 1) {
                check(Extended::from_bits(
                    (exponent as u128) << 64 | u128::from((1 << 63) | fraction),
                ));
            }
            for _ in 0..10_000 {
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                check(Extended::from_bits(
                    (exponent as u128) << 64 | u128::from((1 << 63) | word),
                ));
            }
        }
        for product in [
            -Extended::ZERO,
            Extended::NAN,
            load(-0.5),
            load(f64::INFINITY),
        ] {
            check(product);
        }
    }

    #[test]
    fn single_spill_keeps_the_widened_store_bits() {
        let check = |value: Extended| {
            assert_eq!(
                spill_single(value).to_bits(),
                load_single(store_single(value)).to_bits()
            );
        };
        for value in [
            Extended::ZERO,
            -Extended::ZERO,
            Extended::NAN,
            -Extended::NAN,
        ] {
            check(value);
        }
        for exponent in [
            1, 16255, 16256, 16257, 16383, 16509, 16510, 16511, 0x7ffe, 0x7fff,
        ] {
            for significand in [
                1 << 63,
                (1 << 63) | ((1 << 39) - 1),
                (1 << 63) | (1 << 39),
                (1 << 63) | (3 << 39),
                u64::MAX - ((1 << 39) - 1),
                u64::MAX,
            ] {
                for sign in [0, WIDE_SIGN] {
                    check(Extended::from_bits(
                        sign | (exponent << 64) | u128::from(significand),
                    ));
                }
            }
        }
        let mut word = 0x5fa9_b135_2c40_e683_u64;
        for i in 0..50_000 {
            word ^= word << 13;
            word ^= word >> 7;
            word ^= word << 17;
            let exponent = 16250 + i % 270;
            let sign = if i % 2 == 0 { 0 } else { WIDE_SIGN };
            check(Extended::from_bits(
                sign | (exponent << 64) | u128::from(word | (1 << 63)),
            ));
        }
    }

    #[test]
    fn double_spill_keeps_the_widened_store_bits() {
        let check = |value: Extended| {
            assert_eq!(
                spill_double(value).to_bits(),
                load(store_double(value)).to_bits()
            );
        };
        check(Extended::ZERO);
        check(-Extended::ZERO);
        check(Extended::NAN);
        for exponent in [1, 15360, 15361, 16383, 17405, 17406, 17407, 0x7ffe, 0x7fff] {
            for significand in [
                1 << 63,
                (1 << 63) | 0x400,
                (1 << 63) | 0xc00,
                u64::MAX - 0x3ff,
                u64::MAX,
            ] {
                for sign in [0, WIDE_SIGN] {
                    check(Extended::from_bits(
                        sign | (exponent << 64) | u128::from(significand),
                    ));
                }
            }
        }
        let mut random = 0xe9c4_8843_3d1a_a5ef_u64;
        for index in 0..50_000 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let exponent = 15360 + index % 2049;
            let sign = if index % 2 == 0 { 0 } else { WIDE_SIGN };
            check(Extended::from_bits(
                sign | (exponent << 64) | u128::from(random | (1 << 63)),
            ));
        }
    }

    #[test]
    fn wide_stores_and_load_match_apfloat_bits() {
        let mut state = 0xd898_cc28_572c_e852_u64;
        let mut word = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..100_000 {
            let raw = word();
            let expected: X87DoubleExtended =
                Double::from_bits(u128::from(raw)).convert(&mut false).value;
            assert_eq!(load(f64::from_bits(raw)).to_bits(), expected.to_bits());
            let single = f32::from_bits(raw as u32);
            assert_eq!(
                load_single(single).to_bits(),
                load(f64::from(single)).to_bits()
            );

            let encoding = u128::from(word() as u16) << 64 | u128::from(word() | (1 << 63));
            let value = X87DoubleExtended::from_bits(encoding);
            let double: Double = value.convert(&mut false).value;
            let single: Single = value.convert(&mut false).value;
            assert_eq!(
                store_double(Extended::from_apfloat(value)).to_bits(),
                double.to_bits() as u64
            );
            assert_eq!(
                store_single(Extended::from_apfloat(value)).to_bits(),
                single.to_bits() as u32
            );
        }
        for raw in [
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x007f_ffff,
            0x0080_0000,
            0x7f7f_ffff,
            0xff80_0000,
            0x7f80_0000,
            0x7f80_0001,
            0xffc0_0001,
        ] {
            let single = f32::from_bits(raw);
            assert_eq!(
                load_single(single).to_bits(),
                load(f64::from(single)).to_bits()
            );
        }
        for exponent in [15360, 15361, 16383, 16256, 16257, 16510, 17406] {
            for offset in [(1 << 10) - 1, 1 << 10, 1 << 39, u64::MAX >> 1] {
                let value =
                    X87DoubleExtended::from_bits((exponent << 64) | u128::from((1 << 63) | offset));
                let double: Double = value.convert(&mut false).value;
                let single: Single = value.convert(&mut false).value;
                assert_eq!(
                    store_double(Extended::from_apfloat(value)).to_bits(),
                    double.to_bits() as u64
                );
                assert_eq!(
                    store_single(Extended::from_apfloat(value)).to_bits(),
                    single.to_bits() as u32
                );
            }
        }
    }

    #[test]
    fn exact_double_subtraction_preserves_the_extended_result() {
        let values = [
            0.,
            -0.,
            1.,
            -1.,
            2.0_f64.powi(-54),
            2.,
            2.0_f64.powi(-10),
            -2.0_f64.powi(-10),
            -2.0_f64.powi(-11),
            f64::from_bits(2.0_f64.powi(-10).to_bits() - 1),
            f64::from_bits(1),
            f64::MIN_POSITIVE,
            f64::from_bits(f64::MIN_POSITIVE.to_bits() + 3),
            f64::MAX,
            -f64::MAX,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        for a in values {
            for b in values {
                assert_eq!(sub_double(a, b).to_bits(), sub(load(a), load(b)).to_bits());
                assert_eq!(
                    sub_double_spilled(a, b).to_bits(),
                    spill_double(sub(load(a), load(b))).to_bits(),
                );
            }
        }
        for exponent in [1_u64, 513, 1023, 2034] {
            for gap in 0..=12 {
                for fraction in [0, 1, (1 << 51) - 1, 1 << 51, (1 << 52) - 1] {
                    let a = f64::from_bits(((exponent + gap) << 52) | fraction);
                    let b = f64::from_bits((exponent << 52) | ((1 << 52) - 1 - fraction));
                    for (a, b) in [(a, b), (b, a), (a, -b), (-a, b), (-a, -b)] {
                        assert_eq!(sub_double(a, b).to_bits(), sub(load(a), load(b)).to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn wide_binary_operations_match_apfloat_bits() {
        let bits =
            |exponent: u128, fraction: u64| (exponent << 64) | (1 << 63) | u128::from(fraction);
        let boundaries = [
            0,
            1 << 79,
            1,
            bits(1, 0),
            bits(1, 0x7fff_ffff_ffff_ffff),
            bits(16382, 0x7fff_ffff_ffff_ffff),
            bits(16383, 0),
            bits(16383, 1),
            bits(16383, 3),
            bits(16383, 1 << 62),
            bits(16383, 0x7fff_ffff_ffff_ffff),
            bits(16384, 1),
            bits(0x7ffe, 0x7fff_ffff_ffff_ffff),
            bits(0x7fff, 0),
            bits(0x7fff, 1),
            bits(0x7fff, 1 << 62) | (1 << 79),
        ];
        let assert_wide = |actual: Extended,
                           expected: X87DoubleExtended,
                           a: X87DoubleExtended,
                           b: X87DoubleExtended,
                           op: &str| {
            if expected.is_nan() {
                assert!(
                    actual.is_nan(),
                    "{a:?} {op} {b:?}: expected NaN, got {:#022x}",
                    actual.to_bits()
                );
                // Hardware x87 produces architectural indefinite QNaN (0xffff_c000...)
                // and x87 two-NaN payload rules, which differ from rustc_apfloat's
                // positive canonical QNaN (0x7fff_c000...).
                #[cfg(not(all(target_arch = "x86_64", feature = "x87-native")))]
                assert_eq!(actual.to_bits(), expected.to_bits(), "{a:?} {op} {b:?}");
            } else {
                assert_eq!(actual.to_bits(), expected.to_bits(), "{a:?} {op} {b:?}");
            }
        };
        let check = |a, b| {
            let a = X87DoubleExtended::from_bits(a);
            let b = X87DoubleExtended::from_bits(b);
            let (packed_a, packed_b) = (Extended::from_apfloat(a), Extended::from_apfloat(b));
            assert_wide(mul(packed_a, packed_b), (a * b).value, a, b, "×");
            assert_wide(add(packed_a, packed_b), (a + b).value, a, b, "+");
            assert_wide(sub(packed_a, packed_b), (a - b).value, a, b, "−");
            assert_eq!(packed_a.partial_cmp(&packed_b), a.partial_cmp(&b));
            assert_eq!(packed_a == packed_b, a == b);
            assert_eq!(packed_a.min(packed_b).to_bits(), a.min(b).to_bits());
            assert_eq!(packed_a.max(packed_b).to_bits(), a.max(b).to_bits());
            assert_wide(packed_a / packed_b, (a / b).value, a, b, "/");
        };
        for a in boundaries {
            for b in boundaries {
                check(a, b);
            }
        }
        let mut state = 0x63fe_7646_8ccb_0253_u64;
        let mut word = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let canonical = |head: u16, fraction: u64| {
            let int_bit = if head & 0x7fff == 0 { 0 } else { 1 << 63 };
            (u128::from(head) << 64) | int_bit | u128::from(fraction)
        };
        for _ in 0..100_000 {
            let a = canonical(word() as u16, word() >> 1);
            let b = canonical(word() as u16, word() >> 1);
            check(a, b);
        }
        for gap in 0..=68 {
            for fraction in [0, 1, (1 << 62) - 1, 1 << 62, (1 << 63) - 1] {
                for first in [0, 1, (1 << 63) - 1] {
                    check(bits(16383, first), bits(16383 - gap, fraction));
                }
            }
            for _ in 0..2_000 {
                let a = bits(16383, word() >> 1);
                let b = bits(16383 - gap, word() >> 1);
                check(a, b);
                check(a, b ^ WIDE_SIGN);
            }
        }
    }
}
