//! Pure Rust adaptation of the finite, nearest-even F2XM1 path used by
//! doyaGu/ivp c13d969 (third_party/softfloat/cpu/fpu/f2xm1.cc and f128_67.cc).
//! This is derivative work; the retained upstream notice follows.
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

use rustc_apfloat::ieee::{Quad, X87DoubleExtended as Extended};
use rustc_apfloat::{Float, FloatConvert, Round};

const X87_FRACTION_MASK: u64 = (1 << 63) - 1;
const QUAD_TO_X87_SHIFT: u32 = 49;
const QUAD_TO_WIDE_SHIFT: u32 = 46;
const EXPONENT_MASK: u128 = 0x7fff;

#[inline]
pub(super) fn wide(value: Extended) -> Quad {
    let bits = value.to_bits();
    let head = bits >> 64;
    if (1..EXPONENT_MASK).contains(&(head & EXPONENT_MASK)) || value.is_zero() {
        return quad_from_64_bits(head, bits as u64);
    }
    value.convert(&mut false).value
}

#[inline]
pub(super) fn narrow(value: Quad) -> Extended {
    if let Some((head, significand)) = round_normal_quad(value.to_bits()) {
        return Extended::from_bits((head << 64) | u128::from(significand));
    }
    value.convert(&mut false).value
}

#[inline]
fn quad_from_64_bits(head: u128, significand: u64) -> Quad {
    Quad::from_bits(
        (head << 112) | (u128::from(significand & X87_FRACTION_MASK) << QUAD_TO_X87_SHIFT),
    )
}

#[inline]
fn round_normal_quad(bits: u128) -> Option<(u128, u64)> {
    let head = bits >> 112;
    if !(1..EXPONENT_MASK - 1).contains(&(head & EXPONENT_MASK)) {
        return None;
    }
    let significand = ((bits >> QUAD_TO_X87_SHIFT) as u64) | (1 << 63);
    let discarded = bits & ((1 << QUAD_TO_X87_SHIFT) - 1);
    let half = 1 << (QUAD_TO_X87_SHIFT - 1);
    let round_up = (discarded | u128::from(significand & 1)) > half;
    let (significand, carry) = significand.overflowing_add(u64::from(round_up));
    Some((head + u128::from(carry), significand | (1 << 63)))
}

#[inline]
fn round64(value: Quad) -> Quad {
    if let Some((head, significand)) = round_normal_quad(value.to_bits()) {
        return quad_from_64_bits(head, significand);
    }
    let narrowed: Extended = value.convert(&mut false).value;
    wide(narrowed)
}

pub(super) fn add64(a: Quad, b: Quad) -> Quad {
    let a_bits = a.to_bits();
    let b_bits = b.to_bits();
    let a_exponent = (a_bits >> 112) & EXPONENT_MASK;
    let b_exponent = (b_bits >> 112) & EXPONENT_MASK;
    if a_exponent.abs_diff(b_exponent) >= 68 {
        let (large, bits, exponent) = if a_exponent > b_exponent {
            (a, a_bits, a_exponent)
        } else {
            (b, b_bits, b_exponent)
        };
        let tail = bits & ((1 << QUAD_TO_X87_SHIFT) - 1);
        // A 67-bit value is on the 1/8-ULP grid of x87. The smaller
        // operand is below 1/16 ULP, so it cannot change the rounded
        // result unless the larger operand is itself on the midpoint.
        if exponent < EXPONENT_MASK - 1
            && (tail & ((1 << QUAD_TO_WIDE_SHIFT) - 1)) == 0
            && tail != 1 << (QUAD_TO_X87_SHIFT - 1)
        {
            return round64(large);
        }
    }
    round64((a + b).value)
}

// The polynomial's internal product retains 67 significant bits, toward zero.
#[inline]
pub(super) fn mul67(a: Quad, b: Quad) -> Quad {
    let a_bits = a.to_bits();
    let b_bits = b.to_bits();
    let a_exp = ((a_bits >> 112) & EXPONENT_MASK) as i32;
    let b_exp = ((b_bits >> 112) & EXPONENT_MASK) as i32;
    let exponent = a_exp + b_exp - 16383;
    if (a_bits | b_bits) & ((1 << QUAD_TO_WIDE_SHIFT) - 1) == 0
        && (1..0x7fff).contains(&a_exp)
        && (1..0x7fff).contains(&b_exp)
        && (1..0x7ffe).contains(&exponent)
    {
        // The active operands already have at most 67 bits. Take their
        // 64-bit heads and three-bit tails, then compute the exact product
        // shifted right by six. Those six discarded bits cannot contribute
        // to the 67-bit toward-zero result.
        let a_head = u128::from(((a_bits >> QUAD_TO_X87_SHIFT) as u64) | (1 << 63));
        let b_head = u128::from(((b_bits >> QUAD_TO_X87_SHIFT) as u64) | (1 << 63));
        let a_tail = (a_bits >> QUAD_TO_WIDE_SHIFT) & 7;
        let b_tail = (b_bits >> QUAD_TO_WIDE_SHIFT) & 7;
        let cross = a_head * b_tail + b_head * a_tail;
        let product = a_head * b_head + (((cross << 3) + a_tail * b_tail) >> 6);
        let carry = product >> 127;
        let fraction = ((product >> (60 + carry)) ^ (1 << 66)) << QUAD_TO_WIDE_SHIFT;
        let sign = (a_bits ^ b_bits) & (1 << 127);
        return Quad::from_bits(sign | ((exponent as u128 + carry) << 112) | fraction);
    }
    mul67_full(a, b)
}

#[cold]
fn mul67_full(a: Quad, b: Quad) -> Quad {
    let product = a.mul_r(b, Round::TowardZero).value;
    Quad::from_bits(product.to_bits() & !((1_u128 << QUAD_TO_WIDE_SHIFT) - 1))
}

#[inline]
pub(super) fn truncate_to_64(value: Quad) -> Quad {
    let bits = value.to_bits();
    if (1..EXPONENT_MASK).contains(&((bits >> 112) & EXPONENT_MASK)) {
        return Quad::from_bits(bits & !((1 << QUAD_TO_X87_SHIFT) - 1));
    }
    let value: Extended = value.convert_r(Round::TowardZero, &mut false).value;
    wide(value)
}

pub(super) fn mul64(a: Quad, b: Quad) -> Quad {
    round64((a * truncate_to_64(b)).value)
}

fn power2_minus1(x: Extended) -> Extended {
    let exponent = ((x.to_bits() >> 64) & 0x7fff) as i32;
    if x.is_zero() {
        return x;
    }
    let l2 = Quad::from_bits(L2);
    let xq = wide(x);
    if exponent <= 16383 - 69 {
        return narrow((l2 * xq).value);
    }
    if exponent >= 16383 - 2 {
        let significand = x.to_bits() as u64;
        let index = (usize::from(x.is_negative()) << 5)
            | (usize::from(exponent == 16381) << 4)
            | ((significand >> 59) as usize & 15);
        let c = Extended::from_bits((x.to_bits() & (u128::MAX << 59)) | (1 << 58));
        let r = (x - c).value;
        let s = mul64(l2, wide(r));
        let t = mul67(s, s);
        let d = Quad::from_bits(TABLE[index]);
        let d1 = add64(d, wide(Extended::from_u128(1).value));
        let mut p = mul67(t, Quad::from_bits(A_6));
        p = add64(Quad::from_bits(A_4), p);
        p = mul67(t, p);
        p = add64(Quad::from_bits(A_2), p);
        p = mul67(t, p);
        p = mul67(s, p);
        let mut q = mul67(t, Quad::from_bits(A_5));
        q = add64(Quad::from_bits(A_3), q);
        q = mul67(t, q);
        q = add64(Quad::from_bits(A_1), q);
        q = mul67(t, q);
        q = add64(s, q);
        return narrow((d + mul67(d1, add64(p, q))).value);
    }
    let s = mul67(l2, xq);
    let s1 = mul64(l2, xq);
    let t = mul67(s, s1);
    let u = mul67(t, Quad::from_bits(B_1));
    let mut p64 = mul67(t, Quad::from_bits(B_10));
    for coefficient in [B_8, B_6, B_4] {
        p64 = mul67(t, add64(Quad::from_bits(coefficient), p64));
    }
    let p = mul67(s, mul64(t, add64(Quad::from_bits(B_2), p64)));
    let mut q = mul67(t, Quad::from_bits(B_11));
    for coefficient in [B_9, B_7, B_5] {
        q = mul67(t, add64(Quad::from_bits(coefficient), q));
    }
    q = mul64(t, add64(Quad::from_bits(B_3), q));
    q = mul67(t, q);
    narrow((s + add64(u, add64(p, q))).value)
}

pub(super) fn exp(value: Extended) -> Extended {
    // FPU FLDL2E constant at nearest-even; do not substitute an f64 constant.
    let log2e = Extended::from_bits((0x3fff_u128 << 64) | 0xb8aa3b295c17f0bc);
    let exponent = (value * log2e).value;
    let integral = exponent.round_to_integral(Round::NearestTiesToEven).value;
    let scale = integral.to_i128(32).value.clamp(-32768, 32767) as i32;
    let remainder = (exponent - integral).value;
    let one = Extended::from_u128(1).value;
    (power2_minus1(remainder) + one).value.scalbn(scale)
}

#[cfg(test)]
#[test]
fn polynomial_integer_operations_match_quad_bits() {
    let one = Quad::from_bits(16383 << 112);
    let near_halfway = Quad::from_bits(((16383 - 55) << 112) | (1 << 103) | (1 << 52));
    let twice_rounded = Quad::from_bits((16383 << 112) | (1 << 57));
    assert_eq!(add64(one, near_halfway).to_bits(), twice_rounded.to_bits());

    let mut state = 0x419f_4cf8_869b_565f_u64;
    let mut word = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for i in 0..100_000 {
        let raw = (u128::from(word()) << 64) | u128::from(word());
        let any = Quad::from_bits(raw);
        let truncated: Extended = any.convert_r(Round::TowardZero, &mut false).value;
        let rounded: Extended = any.convert(&mut false).value;
        let round_quad: Quad = rounded.convert(&mut false).value;
        let truncate_quad: Quad = truncated.convert(&mut false).value;
        assert_eq!(narrow(any).to_bits(), rounded.to_bits());
        assert_eq!(wide(rounded).to_bits(), round_quad.to_bits());
        assert_eq!(round64(any).to_bits(), round_quad.to_bits());
        assert_eq!(truncate_to_64(any).to_bits(), truncate_quad.to_bits());

        let mask = !((1_u128 << QUAD_TO_WIDE_SHIFT) - 1);
        let b = (u128::from(word()) << 64) | u128::from(word());
        let (a, b) = if i % 3 == 0 {
            (any, Quad::from_bits(b))
        } else if i % 3 == 1 {
            (Quad::from_bits(raw & mask), Quad::from_bits(b & mask))
        } else {
            let polynomial_range = |bits: u128| {
                let exponent = 16383 - ((bits >> 112) & 0xff);
                Quad::from_bits((bits & mask & !(EXPONENT_MASK << 112)) | (exponent << 112))
            };
            (polynomial_range(raw), polynomial_range(b))
        };
        assert_eq!(add64(a, b).to_bits(), round64((a + b).value).to_bits());
        assert_eq!(mul67(a, b).to_bits(), mul67_full(a, b).to_bits());
    }
}

const L2: u128 = 0x3FFE62E42FEFA39EF357800000000000;
const A_1: u128 = 0x3FFE0000000000000000000000000000;
const A_2: u128 = 0x3FFC5555555555555613C00000000000;
const A_3: u128 = 0x3FFA555555554E5FFFF5000000000000;
const A_4: u128 = 0x3FF81111111109433B43000000000000;
const A_5: u128 = 0x3FF56C170F74E4073A94000000000000;
const A_6: u128 = 0x3FF2A01A6224E3D3C8C6000000000000;
const B_1: u128 = 0x3FFE0000000000000000000000000000;
const B_2: u128 = 0x3FFC5555555555555563800000000000;
const B_3: u128 = 0x3FFA5555555555555562C00000000000;
const B_4: u128 = 0x3FF811111111110F6D88400000000000;
const B_5: u128 = 0x3FF56C16C16C16BF50BD000000000000;
const B_6: u128 = 0x3FF2A01A01A058ED1065000000000000;
const B_7: u128 = 0x3FEFA01A01A05746DB62800000000000;
const B_8: u128 = 0x3FEC71DE36380E131CEAC00000000000;
const B_9: u128 = 0x3FE927E4F83BD075821AC00000000000;
const B_10: u128 = 0x3FE5AEA2D96D03E7033A000000000000;
const B_11: u128 = 0x3FE21F16DA574344A26A000000000000;
const TABLE: [u128; 64] = [
    0x3FFDB7EC8F19468BBC88400000000000,
    0x3FFDD7FAD59099F22FDBC00000000000,
    0x3FFDF8BCCDB3D3988417400000000000,
    0x3FFE0D1B3368925D901C800000000000,
    0x3FFE1E35D322AEE6C573000000000000,
    0x3FFE2FB053FBC9C9F173C00000000000,
    0x3FFE418CCF6BBCAC9653400000000000,
    0x3FFE53CD6AAF3FB7E87D800000000000,
    0x3FFE66745709E2BF5ED8000000000000,
    0x3FFE7983D209783A448F800000000000,
    0x3FFE8CFE25CAFA296944400000000000,
    0x3FFEA0E5A940F12F71A2000000000000,
    0x3FFEB53CC07B6650AE11800000000000,
    0x3FFECA05DCF167FEC4E7C00000000000,
    0x3FFEDF437DCC2B44EEE4000000000000,
    0x3FFEF4F83033D21B05D2000000000000,
    0x3FFC90B87E266C189A9D000000000000,
    0x3FFCAB62AFC94FF864A3000000000000,
    0x3FFCC6573682EC32C2D5000000000000,
    0x3FFCE196E189D4724200000000000000,
    0x3FFCFD228256400DD05FC00000000000,
    0x3FFD0C7D76542A25B71C000000000000,
    0x3FFD1A907B474015DC94400000000000,
    0x3FFD28CABC35F4F799CB800000000000,
    0x3FFD372CA67F774358ECC00000000000,
    0x3FFD45B6A8B3D9907044C00000000000,
    0x3FFD546932976483B14BC00000000000,
    0x3FFD6344B525F1FF494B000000000000,
    0x3FFD7249A29651ADC071400000000000,
    0x3FFD81786E5DB7022C1DC00000000000,
    0x3FFD90D18D3330C7F1DC000000000000,
    0x3FFDA05575132A5CC207000000000000,
    0xBFFD33B8EFB55BBB6DDB000000000000,
    0xBFFD43121D4A5BD6F22C800000000000,
    0xBFFD521719295B04B322800000000000,
    0xBFFD60C9B12C5A6B2A59800000000000,
    0xBFFD6F2BA947D865FD87C00000000000,
    0xBFFD7D3EBBC11A3AC0F7800000000000,
    0xBFFD8B0499634C0122BC800000000000,
    0xBFFD987EE9B37D20166C800000000000,
    0xBFFDA5AF4B237F9E97FEC00000000000,
    0xBFFDB2975343B0645B50C00000000000,
    0xBFFDBF388EF3AE65388E400000000000,
    0xBFFDCB94829206915869400000000000,
    0xBFFDD7ACAA2ADA440997C00000000000,
    0xBFFDE38279A585CBBFBF000000000000,
    0xBFFDEF175CF14C86FEE7800000000000,
    0xBFFDFA6CB8310FF3E232000000000000,
    0xBFFC4F25100B03218FC9000000000000,
    0xBFFC61987B33D329E434800000000000,
    0xBFFC73D904ED74B329CFC00000000000,
    0xBFFC85E73987373739F6C00000000000,
    0xBFFC97C3A3CD7E119173C00000000000,
    0xBFFCA96ECD0DEB7C4592C00000000000,
    0xBFFCBAE93D1B800E9DD6800000000000,
    0xBFFCCC337A52AEDD0435400000000000,
    0xBFFCDD4E099D6659A66B400000000000,
    0xBFFCEE396E770E14CC6B400000000000,
    0xBFFCFEF62AF0797B927C800000000000,
    0xBFFD07C25FD9E7D9B076C00000000000,
    0xBFFD0FF2D604345813CCC00000000000,
    0xBFFD180CB6EB4FD18854800000000000,
    0xBFFD201040D5CD6F860F000000000000,
    0xBFFD27FDB15E84A82251400000000000,
];
