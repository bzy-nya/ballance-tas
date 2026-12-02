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

// Normal arguments below a quarter radian use the direct FSIN polynomial.
// Keep the 67-bit intermediates in their encoded form between operations.
pub(super) fn small_sine(bits: u128) -> u128 {
    let head = bits >> 64;
    let r = (head << 112) | (u128::from(bits as u64 & (u64::MAX >> 1)) << 49);
    let square = product67(r, r);
    let fourth = product67(square, square & !((1 << 49) - 1));
    let polynomial = |i| {
        let high = sum64(product67(fourth, A[i + 4]), A[i + 2]);
        sum64(product67(fourth, high), A[i])
    };
    let p = product67(square, polynomial(0));
    let q = product67(fourth, polynomial(1));
    let result = sum64(r, product67(r, sum64(p, q)));
    ((result >> 112) << 64) | u128::from(((result >> 49) as u64) | (1 << 63))
}

// Normal arguments in [2^-32, 0.25) use the direct FCOS polynomial without
// constructing Quad apfloats.
pub(super) fn small_cosine(bits: u128) -> u128 {
    let head = (bits >> 64) & 0x7fff;
    let r = (head << 112) | (u128::from(bits as u64 & (u64::MAX >> 1)) << 49);
    let square = product67(r, r);
    let fourth = product67(square, square & !((1 << 49) - 1));
    let polynomial = |i| {
        let high = sum64(product67(fourth, B[i + 4]), B[i + 2]);
        sum64(product67(fourth, high), B[i])
    };
    let p = product67(square, polynomial(0));
    let q = product67(fourth, polynomial(1));
    let pq = sum67(p, q);
    let pq_exp = ((pq >> 112) & 0x7fff) as i32;
    let gap = 16383 - pq_exp;
    // pq is negative with |pq| < 2^-4, so 1 + pq lies in (0.5, 1.0).
    // When gap <= 61, 1 - |pq| fits exactly in 128 bits (bit 127 = 1.0).
    if (pq >> 127) != 0 && (5..=61).contains(&gap) {
        let sig_pq = (1_u128 << 66) | ((pq & ((1 << 112) - 1)) >> 46);
        let diff = (1_u128 << 127) - (sig_pq << (61 - gap as u32));
        // Quad has 113 significand bits, so (1 + pq) in Quad rounds at bit
        // 126 - 112 = 14 before narrow() rounds at bit 63. Away from the
        // 64-bit midpoint, exact rounding matches Quad-then-PC64 bit-for-bit.
        let tail = diff & ((1 << 63) - 1);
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
    narrow((one + Quad::from_bits(pq)).value).to_bits()
}

#[inline]
fn sum67(a: u128, b: u128) -> u128 {
    let exp = |bits: u128| ((bits >> 112) & 0x7fff) as i32;
    let (big, small) = if exp(a) >= exp(b) { (a, b) } else { (b, a) };
    let gap = (exp(big) - exp(small)) as u32;
    if gap <= 60 {
        let significand = |bits: u128| (1_u128 << 66) | ((bits & ((1 << 112) - 1)) >> 46);
        let x = significand(big) << 60;
        let y = significand(small) << (60 - gap);
        let same_sign = (big ^ small) >> 127 == 0;
        let (mag, sign) = if same_sign {
            (x + y, big & (1 << 127))
        } else if x >= y {
            (x - y, big & (1 << 127))
        } else {
            (y - x, small & (1 << 127))
        };
        if mag != 0 {
            let shift = mag.leading_zeros();
            let aligned = mag << shift;
            // Toward-zero 67-bit truncation: drop everything below the top 67 bits.
            let kept = aligned >> 61;
            let exponent = exp(big) + 1 - shift as i32;
            return sign | ((exponent as u128) << 112) | ((kept & ((1 << 66) - 1)) << 46);
        }
    }
    add67(Quad::from_bits(a), Quad::from_bits(b)).to_bits()
}

#[inline]
fn product67(a: u128, b: u128) -> u128 {
    let x = u128::from((a >> 49) as u64 | (1 << 63));
    let y = u128::from((b >> 49) as u64 | (1 << 63));
    let u = (a >> 46) & 7;
    let v = (b >> 46) & 7;
    let product = x * y + (((x * v + y * u) * 8 + u * v) >> 6);
    let carry = product >> 127;
    let exponent = ((a >> 112) & 0x7fff) + ((b >> 112) & 0x7fff) - 16383 + carry;
    ((a ^ b) & (1 << 127)) | (exponent << 112) | (((product >> (60 + carry)) ^ (1 << 66)) << 46)
}

#[inline]
fn sum64(a: u128, b: u128) -> u128 {
    let exp = |bits: u128| ((bits >> 112) & 0x7fff) as i32;
    let (big, small) = if exp(a) >= exp(b) { (a, b) } else { (b, a) };
    let gap = (exp(big) - exp(small)) as u32;
    if gap <= 45 {
        // Both operands have at most 67 bits. Their sum is exact at Quad
        // precision, so the only rounding is the final PC64 store.
        let significand = |bits: u128| (1_i128 << 66) | ((bits & ((1 << 112) - 1)) >> 46) as i128;
        let x = significand(big) << gap;
        let y = significand(small);
        let sum = if (big ^ small) >> 127 == 0 {
            x + y
        } else {
            x - y
        };
        if sum != 0 {
            let magnitude = sum.unsigned_abs();
            let shift = magnitude.leading_zeros();
            let aligned = magnitude << shift;
            let kept = aligned >> 64;
            let tail = aligned as u64;
            let rounded = kept + u128::from(tail > 1 << 63 || (tail == 1 << 63 && kept & 1 != 0));
            let exponent = exp(small) + 61 - shift as i32 + (rounded >> 64) as i32;
            let sign = (big & (1 << 127)) ^ (u128::from(sum < 0) << 127);
            return sign | ((exponent as u128) << 112) | ((rounded & ((1 << 63) - 1)) << 49);
        }
    } else if gap <= 67 {
        let significand = |bits: u128| (1_u128 << 66) | ((bits & ((1 << 112) - 1)) >> 46);
        let x = significand(big) << 60;
        let y = if gap <= 60 {
            significand(small) << (60 - gap)
        } else {
            significand(small) >> (gap - 60)
        };
        let same_sign = (big ^ small) >> 127 == 0;
        let magnitude = if same_sign { x + y } else { x - y };
        let shift = magnitude.leading_zeros();
        let aligned = magnitude << shift;
        let tail = aligned as u64;
        // Away from the PC64 midpoint, Quad's 113-bit rounding and any
        // truncated bits (gap > 60) cannot alter the 64-bit nearest-even result.
        if tail.abs_diff(1 << 63) > (1 << 16) {
            let kept = aligned >> 64;
            let rounded = kept + u128::from(tail > 1 << 63);
            let exponent = exp(big) + 1 - shift as i32 + (rounded >> 64) as i32;
            let sign = big & (1 << 127);
            return sign | ((exponent as u128) << 112) | ((rounded & ((1 << 63) - 1)) << 49);
        }
    } else if gap >= 68 && big & ((1 << 49) - 1) != 1 << 48 {
        let kept = (big >> 49) + ((big >> 48) & 1);
        return kept << 49;
    }
    add64(Quad::from_bits(a), Quad::from_bits(b)).to_bits()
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
