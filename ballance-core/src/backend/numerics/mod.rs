//! Explicit x87 PC64 / nearest-even operations and memory write boundaries.
//! No host FPU state, fused multiply-add, native long double, or C++ dependency.

use crate::{Error, Result};

mod exponential;
mod extended;
mod trigonometry;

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
    Extended::from_apfloat(trigonometry::cosine(value.to_apfloat()))
}

pub(super) use extended::{
    Extended, add, inverse_sqrt_correction, load, load_single, mul, mul_single, spill_double,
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
        return Some(Extended::from_bits((reciprocal_exponent as u128) << 64 | (1 << 63)));
    }
    None
}

/// Correctly rounded PC64 square root using a 128-bit integer radicand.
pub(super) fn square_root(value: Extended) -> Extended {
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
    scaled.map(|v| store_single(if square < load(0.5) { load(1.) - v } else { exp(-v) }))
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
    store_double(mul(load(a), load(b)))
}

/// A binary32 product fits exactly in binary64. FastTwoSum checks whether
/// the two ordered additions are also exact before using their hardware result.
#[inline]
pub(super) fn dot_single(a: [f32; 3], b: [f32; 3]) -> Extended {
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
    add(add(mul_single(a[2], b[2]), mul_single(a[1], b[1])), mul_single(a[0], b[0]))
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
    if translation < load(0.25) { load(1.) - translation } else { exp(-translation) }
}

pub(super) fn add_scaled_single(value: f32, speed: f32, delta: f64) -> f32 {
    // Gravity and controller axes are commonly zero. A finite zero
    // product needs only its sign, including when the initial speed is -0.
    if speed == 0. && delta.is_finite() && value.is_finite() {
        return value + (speed * delta.signum() as f32);
    }
    let product = load_single(speed) * load(delta);
    store_single(load_single(value) + product)
}

pub(super) fn add_scaled_double(value: f64, speed: f32, delta: Extended) -> f64 {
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
            return if value.is_sign_negative() && product_sign { -0. } else { 0. };
        }
        return value;
    }
    let product = load_single(speed) * delta;
    store_double(load(value) + product)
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
            let b = if i % 2 == 0 { f64::from_bits(next()) }
                else { f64::from_bits(1_f64.to_bits() + (next() & 0x0fff)) };
            assert_eq!(multiply_to_double(a, b).to_bits(), store_double(mul(load(a), load(b))).to_bits());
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
            assert_eq!(dot_single(a, b).to_bits(), add(add(p[2], p[1]), p[0]).to_bits());
        }
    }

    #[test]
    fn direct_small_sine_matches_the_full_instruction() {
        let mut state = 0x2987_abcd_3201_a5ef_u64;
        for exp in 16383-32..16383-2 {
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
            assert_eq!(reciprocal_sqrt_power_of_four(load(square)), Some(load(expected)));
            assert_eq!(reciprocal_sqrt_power_of_four(load(-square)), None);
            assert_eq!(reciprocal_sqrt_power_of_four(load(f64::from_bits(square.to_bits() | 1))), None);
        }
        assert_eq!(reciprocal_sqrt_power_of_four(load(2.)), None);
        assert_eq!(reciprocal_sqrt_power_of_four(load(f64::from_bits(1))), None);
    }

    #[test]
    fn single_products_keep_the_exact_wide_bits() {
        let check = |a, b| assert_eq!(
            mul_single(a, b).to_bits(), mul(load_single(a), load_single(b)).to_bits()
        );
        let limits = [
            0., -0., f32::from_bits(1), -f32::MIN_POSITIVE, f32::MAX,
            f32::NEG_INFINITY, f32::from_bits(0xffc0_0001),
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
            check(f32::from_bits(state as u32), f32::from_bits((state >> 32) as u32));
        }
    }

    #[test]
    fn normalized_integer_roots_keep_the_exact_rounding_remainder() {
        let check = |radicand: u128| {
            let root = radicand.isqrt();
            assert_eq!(sqrt_floor(radicand), (root, radicand - root * root));
        };
        let mut state = 0xcd8a_9f71_712a_77ed_u64;
        for root in [1 << 63, (1 << 63) + 1, (1 << 63) + (1 << 11), u64::MAX - 1, u64::MAX] {
            let root = u128::from(root);
            let square = root * root;
            for radicand in [square - 1, square, square + root, square + root + 1, square + 2 * root] {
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
        let coordinates = [0., -0., 12., -1.5, f64::from_bits(1), f64::INFINITY, f64::NAN];
        let speeds = [0., -0., 3., -2., f32::INFINITY, f32::NAN];
        let times = [0., -0., 0.015, -0.5, f64::INFINITY, f64::NAN];
        for coordinate in coordinates {
            for speed in speeds {
                for time in times {
                    let expected = store_double(load(coordinate) + load(f64::from(speed)) * load(time));
                    assert_eq!(
                        add_scaled_double(coordinate, speed, load(time)).to_bits(), expected.to_bits(),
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
}
