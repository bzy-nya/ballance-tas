//! Pure Rust derivative of the standalone FSIN path in doyaGu/ivp c13d969.
//! The upstream notice for retained polynomial and table code follows.
/*============================================================================
This source file is an extension to the SoftFloat IEC/IEEE Floating-point
Arithmetic Package, Release 2b, written for Bochs (x86 achitecture simulator)
floating point emulation.

THIS SOFTWARE IS DISTRIBUTED AS IS, FOR FREE.  Although reasonable effort has
been made to avoid it, THIS SOFTWARE MAY CONTAIN FAULTS THAT WILL AT TIMES
RESULT IN INCORRECT BEHAVIOR.  USE OF THIS SOFTWARE IS RESTRICTED TO PERSONS
AND ORGANIZATIONS WHO CAN AND WILL TAKE FULL RESPONSIBILITY FOR ALL LOSSES,
COSTS, OR OTHER PROBLEMS THEY INCUR DUE TO THE SOFTWARE, AND WHO FURTHERMORE
EFFECTIVELY INDEMNIFY JOHN HAUSER AND THE INTERNATIONAL COMPUTER SCIENCE
INSTITUTE (possibly via similar legal warning) AGAINST ALL LOSSES, COSTS, OR
OTHER PROBLEMS INCURRED BY THEIR CUSTOMERS AND CLIENTS DUE TO THE SOFTWARE.

Derivative works are acceptable, even for commercial purposes, so long as
(1) the source code for the derivative work includes prominent notice that
the work is derivative, and (2) the source code includes prominent notice with
these four paragraphs for those parts of this code that are retained.
=============================================================================*/

use super::exponential::{add64, mul64, mul67, narrow, truncate_to_64, wide};
use rustc_apfloat::ieee::{Quad, X87DoubleExtended as Extended};
use rustc_apfloat::{Float, Round};

fn chop(value: Quad) -> Quad {
    Quad::from_bits(value.to_bits() & !((1_u128 << 46) - 1))
}
fn add67(a: Quad, b: Quad) -> Quad {
    chop(a.add_r(b, Round::TowardZero).value)
}
fn mule67(a: Quad, b: Quad) -> Quad {
    mul67(a, truncate_to_64(b))
}
fn sign(value: Quad, negative: bool) -> Quad {
    Quad::from_bits((value.to_bits() & !(1_u128 << 127)) | (u128::from(negative) << 127))
}

fn reduce(value: Extended) -> (Quad, bool, u8) {
    let exponent = ((value.to_bits() >> 64) & 0x7fff) as i32 - 16383;
    if exponent < -1 {
        return (wide(value.abs()), false, 0);
    }
    let significand = value.to_bits() as u64;
    let pi2 = 0xc90fdaa22168c234c000000000000000_u128;
    let mut quotient = 0_u8;
    let mut remainder;
    if exponent <= 0 {
        remainder = (u128::from(significand) << 64) >> (-exponent);
        if remainder >= pi2 {
            remainder -= pi2;
            quotient = 1;
        }
    } else {
        let y = u128::from(significand) << exponent;
        if y >= pi2 {
            remainder = y - pi2;
            quotient = 1;
        } else {
            remainder = y;
        }
        for _ in 0..64 {
            let carry = remainder >> 127;
            remainder <<= 1;
            quotient = (quotient << 1) & 3;
            if carry != 0 || remainder >= pi2 {
                remainder = remainder.wrapping_sub(pi2);
                quotient |= 1;
            }
        }
    }
    let negative = remainder > (pi2 >> 1);
    if negative {
        remainder = pi2 - remainder;
        quotient = (quotient + 1) & 3;
    }
    (
        Quad::from_u128(remainder).value.scalbn(-127),
        negative,
        quotient,
    )
}

const fn unpack_quad67(q: u128) -> (i32, u128) {
    let exp = ((q >> 112) & 0x7fff) as i32;
    let sig = (1_u128 << 127) | ((q & ((1_u128 << 112) - 1)) << 15);
    (exp, sig)
}

const fn pack_quad67(neg: bool, exp: i32, sig: u128) -> u128 {
    (if neg { 1_u128 << 127 } else { 0 })
        | ((exp as u128) << 112)
        | ((sig & ((1_u128 << 127) - 1)) >> 15)
}

const fn round_quad67_to_64(q: u128) -> (i32, u64) {
    let (exp, sig) = unpack_quad67(q);
    let kept = (sig >> 64) as u64;
    let tail = sig as u64;
    let round_up = (tail | (kept & 1)) > (1_u64 << 63);
    let (rounded, carry) = kept.overflowing_add(round_up as u64);
    (exp + carry as i32, rounded | (1_u64 << 63))
}

const A_U: [(i32, u128); 6] = [
    unpack_quad67(A[0]),
    unpack_quad67(A[1]),
    unpack_quad67(A[2]),
    unpack_quad67(A[3]),
    unpack_quad67(A[4]),
    unpack_quad67(A[5]),
];
const A0_R64: (i32, u64) = round_quad67_to_64(A[0]);
const A1_R64: (i32, u64) = round_quad67_to_64(A[1]);

const B_U: [(i32, u128); 6] = [
    unpack_quad67(B[0]),
    unpack_quad67(B[1]),
    unpack_quad67(B[2]),
    unpack_quad67(B[3]),
    unpack_quad67(B[4]),
    unpack_quad67(B[5]),
];
const B0_R64: (i32, u64) = round_quad67_to_64(B[0]);
const B1_R64: (i32, u64) = round_quad67_to_64(B[1]);

#[inline(always)]
fn mul64_64_to_67(ae: i32, a: u64, be: i32, b: u64) -> (i32, u128) {
    let prod = u128::from(a) * u128::from(b);
    let carry = (prod >> 127) as u32;
    let exp = ae + be - 16383 + carry as i32;
    let sig = (prod << (1 - carry)) & !((1_u128 << 61) - 1);
    (exp, sig)
}

#[inline(always)]
fn mul67_64(ae: i32, a: u128, be: i32, b: u64) -> (i32, u128) {
    let a_hi = (a >> 64) as u64;
    let a_lo3 = ((a >> 61) as u64) & 7;
    let b_wide = u128::from(b);
    let prod = u128::from(a_hi) * b_wide + ((b_wide * u128::from(a_lo3)) >> 3);
    let carry = (prod >> 127) as u32;
    let exp = ae + be - 16383 + carry as i32;
    let sig = (prod << (1 - carry)) & !((1_u128 << 61) - 1);
    (exp, sig)
}

#[inline(always)]
fn mul67_67(ae: i32, a: u128, be: i32, b: u128) -> (i32, u128) {
    let a_hi = (a >> 64) as u64;
    let a_lo3 = ((a >> 61) as u64) & 7;
    let b_hi = (b >> 64) as u64;
    let b_lo3 = ((b >> 61) as u64) & 7;
    let prod = u128::from(a_hi) * u128::from(b_hi)
        + (((u128::from(a_hi) * u128::from(b_lo3) + u128::from(b_hi) * u128::from(a_lo3)) * 8
            + u128::from(a_lo3 * b_lo3))
            >> 6);
    let carry = (prod >> 127) as u32;
    let exp = ae + be - 16383 + carry as i32;
    let sig = (prod << (1 - carry)) & !((1_u128 << 61) - 1);
    (exp, sig)
}

#[cold]
#[inline(never)]
fn add64_ordered_fallback(
    big_e: i32,
    big_s: u128,
    small_e: i32,
    small_s: u128,
    same_sign: bool,
) -> (i32, u64) {
    let q = add64(
        Quad::from_bits(pack_quad67(false, big_e, big_s)),
        Quad::from_bits(pack_quad67(!same_sign, small_e, small_s)),
    )
    .to_bits();
    let exp = ((q >> 112) & 0x7fff) as i32;
    let sig = ((q >> 49) as u64) | (1_u64 << 63);
    (exp, sig)
}

#[inline(always)]
fn add64_ordered_same(big_e: i32, big_s: u128, small_e: i32, small_s: u128) -> (i32, u64) {
    const HALF: u64 = 1 << 63;
    let gap = (big_e - small_e) as u32;
    if gap <= 45 {
        let (sum, carry) = big_s.overflowing_add(small_s >> gap);
        let (kept, tail, exp_inc) = if carry {
            (
                ((sum >> 65) as u64) | HALF,
                (((sum >> 64) as u64 & 1) << 63) | u64::from(sum as u64 != 0),
                1,
            )
        } else {
            ((sum >> 64) as u64, sum as u64, 0)
        };
        let round_up = (tail | (kept & 1)) > HALF;
        let (rounded, rcarry) = kept.overflowing_add(u64::from(round_up));
        return (big_e + exp_inc + i32::from(rcarry), rounded | HALF);
    }
    if gap <= 67 {
        let (sum, carry) = big_s.overflowing_add(small_s >> gap);
        if !carry {
            let tail = sum as u64;
            if tail.abs_diff(HALF) > (1 << 16) {
                let kept = (sum >> 64) as u64;
                let (rounded, rcarry) = kept.overflowing_add(u64::from(tail > HALF));
                return (big_e + i32::from(rcarry), rounded | HALF);
            }
        }
    } else if (big_s as u64) != HALF {
        let kept = (big_s >> 64) as u64;
        let (rounded, rcarry) = kept.overflowing_add(u64::from((big_s as u64) > HALF));
        return (big_e + i32::from(rcarry), rounded | HALF);
    }
    add64_ordered_fallback(big_e, big_s, small_e, small_s, true)
}

#[inline(always)]
fn add64_ordered_diff(big_e: i32, big_s: u128, small_e: i32, small_s: u128) -> (i32, u64) {
    const HALF: u64 = 1 << 63;
    let gap = (big_e - small_e) as u32;
    if gap <= 45 {
        let diff = big_s - (small_s >> gap);
        let lz = diff.leading_zeros();
        let aligned = diff << lz;
        let kept = (aligned >> 64) as u64;
        let tail = aligned as u64;
        let round_up = (tail | (kept & 1)) > HALF;
        let (rounded, rcarry) = kept.overflowing_add(u64::from(round_up));
        return (big_e - lz as i32 + i32::from(rcarry), rounded | HALF);
    }
    if gap <= 67 {
        let diff = big_s - (small_s >> gap);
        let lz = diff.leading_zeros();
        let aligned = diff << lz;
        let tail = aligned as u64;
        if tail.abs_diff(HALF) > (1 << 16) {
            let kept = (aligned >> 64) as u64;
            let (rounded, rcarry) = kept.overflowing_add(u64::from(tail > HALF));
            return (big_e - lz as i32 + i32::from(rcarry), rounded | HALF);
        }
    } else if (big_s as u64) != HALF {
        let kept = (big_s >> 64) as u64;
        let (rounded, rcarry) = kept.overflowing_add(u64::from((big_s as u64) > HALF));
        return (big_e + i32::from(rcarry), rounded | HALF);
    }
    add64_ordered_fallback(big_e, big_s, small_e, small_s, false)
}

// Normal arguments below a quarter radian use the direct FSIN polynomial.
// Keep unpacked 67-bit magnitudes in registers with statically known signs and ordering.
pub(super) fn small_sine(bits: u128) -> u128 {
    let sign = bits & (1_u128 << 79);
    let r_exp = ((bits >> 64) & 0x7fff) as i32;
    let r_sig = bits as u64;
    let (sq_e, sq_s) = mul64_64_to_67(r_exp, r_sig, r_exp, r_sig);
    let (f_e, f_s) = mul67_64(sq_e, sq_s, sq_e, (sq_s >> 64) as u64);
    let (p0_e, p0_s, p1_e, p1_s) = if r_exp <= 16383 - 17 {
        // |r| < 2^-16 => fourth < 2^-64, so fourth*high has gap >= 78 against A[0]/A[1].
        (A0_R64.0, A0_R64.1, A1_R64.0, A1_R64.1)
    } else {
        let (t4_e, t4_s) = mul67_67(f_e, f_s, A_U[4].0, A_U[4].1);
        let (h0_e, h0_s) = add64_ordered_same(A_U[2].0, A_U[2].1, t4_e, t4_s);
        let (t2_e, t2_s) = mul67_64(f_e, f_s, h0_e, h0_s);
        let (p0_e, p0_s) = add64_ordered_same(A_U[0].0, A_U[0].1, t2_e, t2_s);

        let (t5_e, t5_s) = mul67_67(f_e, f_s, A_U[5].0, A_U[5].1);
        let (h1_e, h1_s) = add64_ordered_same(A_U[3].0, A_U[3].1, t5_e, t5_s);
        let (t3_e, t3_s) = mul67_64(f_e, f_s, h1_e, h1_s);
        let (p1_e, p1_s) = add64_ordered_same(A_U[1].0, A_U[1].1, t3_e, t3_s);
        (p0_e, p0_s, p1_e, p1_s)
    };
    let (p_e, p_s) = mul67_64(sq_e, sq_s, p0_e, p0_s);
    let (q_e, q_s) = mul67_64(f_e, f_s, p1_e, p1_s);
    let (pq_e, pq_s) = add64_ordered_diff(p_e, p_s, q_e, q_s);
    let (rpq_e, rpq_s) = mul64_64_to_67(r_exp, r_sig, pq_e, pq_s);
    let (res_e, res_s) = add64_ordered_diff(r_exp, u128::from(r_sig) << 64, rpq_e, rpq_s);
    sign | ((res_e as u128) << 64) | u128::from(res_s)
}

// Normal arguments in [2^-32, 0.25) use the direct FCOS polynomial without
// constructing Quad apfloats.
pub(super) fn small_cosine(bits: u128) -> u128 {
    let r_exp = ((bits >> 64) & 0x7fff) as i32;
    let r_sig = bits as u64;
    let (sq_e, sq_s) = mul64_64_to_67(r_exp, r_sig, r_exp, r_sig);
    let (f_e, f_s) = mul67_64(sq_e, sq_s, sq_e, (sq_s >> 64) as u64);
    let (p0_e, p0_s, p1_e, p1_s) = if r_exp <= 16383 - 17 {
        (B0_R64.0, B0_R64.1, B1_R64.0, B1_R64.1)
    } else {
        let (t4_e, t4_s) = mul67_67(f_e, f_s, B_U[4].0, B_U[4].1);
        let (h0_e, h0_s) = add64_ordered_same(B_U[2].0, B_U[2].1, t4_e, t4_s);
        let (t2_e, t2_s) = mul67_64(f_e, f_s, h0_e, h0_s);
        let (p0_e, p0_s) = add64_ordered_same(B_U[0].0, B_U[0].1, t2_e, t2_s);

        let (t5_e, t5_s) = mul67_67(f_e, f_s, B_U[5].0, B_U[5].1);
        let (h1_e, h1_s) = add64_ordered_same(B_U[3].0, B_U[3].1, t5_e, t5_s);
        let (t3_e, t3_s) = mul67_64(f_e, f_s, h1_e, h1_s);
        let (p1_e, p1_s) = add64_ordered_same(B_U[1].0, B_U[1].1, t3_e, t3_s);
        (p0_e, p0_s, p1_e, p1_s)
    };
    let (p_e, p_s) = mul67_64(sq_e, sq_s, p0_e, p0_s);
    let (q_e, q_s) = mul67_64(f_e, f_s, p1_e, p1_s);
    // sum67(p, q) where p < 0, q > 0, |p| > |q|.
    let pq_gap = (p_e - q_e) as u32;
    let (pq_e, pq_s) = if pq_gap <= 60 {
        let diff = p_s - (q_s >> pq_gap);
        let lz = diff.leading_zeros();
        (p_e - lz as i32, (diff << lz) & !((1_u128 << 61) - 1))
    } else {
        let pq_bits = add67(
            Quad::from_bits(pack_quad67(true, p_e, p_s)),
            Quad::from_bits(pack_quad67(false, q_e, q_s)),
        )
        .to_bits();
        unpack_quad67(pq_bits)
    };
    let gap = 16383 - pq_e;
    if (5..=61).contains(&gap) {
        let diff = (1_u128 << 127) - (pq_s >> gap as u32);
        let tail = diff & ((1_u128 << 63) - 1);
        let half = 1_u128 << 62;
        if tail.abs_diff(half) > (1 << 16) {
            let kept = (diff >> 63) as u64;
            let round_up = tail > half || (tail == half && kept & 1 != 0);
            let (sig, carry) = kept.overflowing_add(u64::from(round_up));
            let exp = 16382 + i32::from(carry);
            return ((exp as u128) << 64) | u128::from(sig | (1 << 63));
        }
    }
    let one = Quad::from_u128(1).value;
    narrow((one + Quad::from_bits(pack_quad67(true, pq_e, pq_s))).value).to_bits()
}

pub(super) fn sine(value: Extended) -> Extended {
    sin_cos(value, false)
}
pub(super) fn cosine(value: Extended) -> Extended {
    sin_cos(value, true)
}
fn sin_cos(value: Extended, cosine_argument: bool) -> Extended {
    // Below 2^-32 the sine correction is smaller than half an x87 ULP,
    // and 1 - cos(x) is below the midpoint immediately under one.
    if value.is_zero() || value.ilogb() < -32 {
        return if cosine_argument {
            Extended::from_u128(1).value
        } else {
            value
        };
    }
    if !value.is_finite() {
        return Extended::NAN;
    }
    // FSIN leaves finite arguments outside its reduction range unchanged.
    if value.ilogb() >= 63 {
        return value;
    }
    let (r, negative, n) = reduce(value);
    let n = (n + u8::from(cosine_argument)) & 3;
    let cosine = n & 1 != 0;
    let output_sign = (!cosine_argument && value.is_negative()) ^ (n & 2 != 0);
    let exponent = (r.to_bits() >> 112) & 0x7fff;
    if exponent >= 16381 {
        let index = (((exponent & 1) << 2) | ((r.to_bits() >> 110) & 3)) as usize;
        let c = Quad::from_bits((r.to_bits() & !((1_u128 << 109) - 1)) | (1_u128 << 109));
        let d = add67(r, -c);
        let e = mul67(d, d);
        let mut p = Quad::from_bits(U[3]);
        let mut q = Quad::from_bits(V[3]);
        for i in (0..3).rev() {
            p = add64(mul67(e, p), Quad::from_bits(U[i]));
            q = add64(mul67(e, q), Quad::from_bits(V[i]));
        }
        p = add64(d, mul67(mul67(e, p), d));
        q = mul64(e, q);
        let sigma = sign(
            Quad::from_bits(SIN[index]),
            output_sign ^ (!cosine && negative),
        );
        let gamma = sign(
            Quad::from_bits(COS[index]),
            output_sign ^ (!cosine && negative),
        );
        let (head, f, g) = if cosine {
            (gamma, mul67(sigma, -p), mul67(gamma, q))
        } else {
            (sigma, mul67(sigma, q), mul67(gamma, p))
        };
        return narrow((head + add67(f, g)).value);
    }
    let s = mule67(r, r);
    let t = mule67(s, s);
    let coeff = if cosine { B } else { A };
    let mut p = mul67(t, Quad::from_bits(coeff[4]));
    p = add64(p, Quad::from_bits(coeff[2]));
    p = mul67(t, p);
    p = add64(p, Quad::from_bits(coeff[0]));
    p = mul67(s, p);
    let mut q = mul67(t, Quad::from_bits(coeff[5]));
    q = add64(q, Quad::from_bits(coeff[3]));
    q = mul67(t, q);
    q = add64(q, Quad::from_bits(coeff[1]));
    q = mul67(t, q);
    if cosine {
        let one = Quad::from_u128(1).value;
        let result = (one + add67(p, q)).value;
        narrow(sign(result, output_sign))
    } else {
        let rr = sign(r, output_sign ^ negative);
        narrow((rr + mul67(rr, add64(p, q))).value)
    }
}

const A: [u128; 6] = [
    0xBFFC5555555555555555400000000000,
    0x3FF81111111111110F8D400000000000,
    0xBFF2A01A01A019DCF1DD000000000000,
    0x3FEC71DE3A53D4255B5C000000000000,
    0xBFE5AE64448BBE814CBC000000000000,
    0x3FDE60C0FC0985357936000000000000,
];
const B: [u128; 6] = [
    0xBFFDFFFFFFFFFFFFFFFF800000000000,
    0x3FFA555555555555509DC00000000000,
    0xBFF56C16C16C1686286E800000000000,
    0x3FEFA01A019D6D567CB3C00000000000,
    0xBFE927E4EBD87D4D24C0000000000000,
    0x3FE21E93C920D45306BE000000000000,
];
const U: [u128; 4] = [
    0xBFFC5555555555555511400000000000,
    0x3FF81111111110E8FF6D800000000000,
    0xBFF2A01A0182C8113A6B800000000000,
    0x3FEC71D5C5B983CC8490000000000000,
];
const V: [u128; 4] = [
    0xBFFDFFFFFFFFFFFFFE8A000000000000,
    0x3FFA5555555554E73EB9800000000000,
    0xBFF56C16C143CC6CB9C4C00000000000,
    0x3FEFA00E62355B8EFFC4000000000000,
];
const SIN: [u128; 8] = [
    0x3FFE110D0C4B69C3B764800000000000,
    0x3FFE44EB381CF386AB04C00000000000,
    0x3FFE73B7680DEA577DBB800000000000,
    0x3FFE9CB6A9BBCE64AD61800000000000,
    0x3FFD1C37D64C6B876518000000000000,
    0x3FFD591BC9FA2F5972F9000000000000,
    0x3FFD94A6BE9F546C4A58C00000000000,
    0x3FFDCE9D2E3D4A51EDA0800000000000,
];
const COS: [u128; 8] = [
    0x3FFEB11D04162A4C623BC00000000000,
    0x3FFE8BB105A5DC900619000000000000,
    0x3FFE6018526F563DF51B400000000000,
    0x3FFE2F011326420E431C800000000000,
    0x3FFEEBE214F76EFA7BF4000000000000,
    0x3FFEE20BF49ACD6C0F4D000000000000,
    0x3FFED653F073E403FA27800000000000,
    0x3FFEC8C5BF8CE1A84356800000000000,
];
