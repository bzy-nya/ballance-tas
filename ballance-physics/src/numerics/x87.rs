//! Native hardware x87 PC64 backend for `x86_64` targets.
//!
//! Opt-in on `x86_64` via the `x87-native` feature (no-op on non-`x86_64`
//! targets; default builds use the faster portable software PC64 + certified
//! `f64`/AVX2 path). Uses IEEE-754 correctly rounded 80-bit x87
//! instructions (`FLD`/`FSTP`/`FADD`/`FSUB`/`FMUL`/`FDIV`/`FSQRT`) with the
//! FPU control word set to PC64 nearest-even (`0x037f`). Transcendentals
//! (`sine`, `cosine`, `exp`) remain on the portable integer polynomial paths
//! for cross-CPU replay unless BALLANCE_NATIVE_FSIN=1 requests the local
//! FSIN instruction for rotation. The MSVCRT
//! inverse trig operations below match the local 32-bit x87 math runtime.
#![cfg(all(target_arch = "x86_64", feature = "x87-native"))]

use super::extended::Extended;
use std::arch::asm;
use std::cell::Cell;

/// x87 FPU control word: all exceptions masked (0x3f), 64-bit precision
/// control (PC64 = 0x300), round to nearest-even (RC = 0x000).
const X87_CW_PC64: u16 = 0x037f;

thread_local! {
    static PC64_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Scoped guard that switches the current thread's x87 control word to PC64
/// (`0x037f`) and restores the previous control word on drop (important on
/// Windows x86_64 where the ABI default may be PC53 `0x027f`).
pub(crate) struct Pc64Guard {
    previous: Option<u16>,
}

impl Pc64Guard {
    #[inline]
    pub(crate) fn enter() -> Self {
        let previous = PC64_DEPTH.with(|depth| {
            let d = depth.get();
            depth.set(d + 1);
            if d == 0 {
                let old = read_cw();
                if old != X87_CW_PC64 {
                    write_cw(X87_CW_PC64);
                    return Some(old);
                }
            }
            None
        });
        Self { previous }
    }
}

impl Drop for Pc64Guard {
    #[inline]
    fn drop(&mut self) {
        if let Some(old) = self.previous {
            write_cw(old);
        }
        PC64_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

#[inline(always)]
fn read_cw() -> u16 {
    let mut cw: u16 = 0;
    // SAFETY: `fnstcw` writes the 2-byte x87 control word to `cw` without
    // modifying RSP or integer flags.
    unsafe {
        asm!(
            "fnstcw word ptr [{cw}]",
            cw = in(reg) &mut cw,
            options(nostack, preserves_flags),
        );
    }
    cw
}

#[inline(always)]
fn write_cw(cw: u16) {
    // SAFETY: `fldcw` loads the 2-byte x87 control word from `cw` without
    // modifying RSP or integer flags.
    unsafe {
        asm!(
            "fldcw word ptr [{cw}]",
            cw = in(reg) &cw,
            options(nostack, preserves_flags, readonly),
        );
    }
}

#[cold]
#[inline(never)]
fn ensure_pc64_slow() {
    if read_cw() != X87_CW_PC64 {
        write_cw(X87_CW_PC64);
    }
}

/// Ensure PC64 mode is active when an x87 operation is invoked outside an
/// active `Pc64Guard` (e.g. direct unit tests or standalone helper calls).
#[inline(always)]
fn ensure_pc64() {
    PC64_DEPTH.with(|depth| {
        if depth.get() == 0 {
            ensure_pc64_slow();
        }
    });
}

/// 32-bit MSVCRT _CIacos stores the result at binary64 precision.
/// Form the radicand as (1-x)*(1+x) in PC64. Computing 1-x*x loses
/// significant bits for the small angles used in spherical interpolation.
#[inline]
pub(crate) fn retail_acos(x: f64) -> f64 {
    ensure_pc64();
    let mut angle: f64 = 0.0;
    // SAFETY: All operands are live f64 values. The sequence pushes at
    // most two operands and balances the x87 stack before returning.
    unsafe {
        asm!(
            "fld1",
            "fsub qword ptr [{x}]",
            "fld1",
            "fadd qword ptr [{x}]",
            "fmulp st(1), st(0)",
            "fsqrt",
            "fld qword ptr [{x}]",
            "fpatan",
            "fstp qword ptr [{angle}]",
            x = in(reg) &x,
            angle = in(reg) &mut angle,
            options(nostack, preserves_flags),
        );
    }
    angle
}

/// _CIasin uses the opposite order for FPATAN and rounds to binary64
/// before the caller scales the result to compute angular velocity.
#[inline]
pub(crate) fn retail_asin(x: f64) -> f64 {
    ensure_pc64();
    let mut angle: f64 = 0.0;
    // SAFETY: The live f64 buffers remain valid throughout the sequence.
    // Three pushes are balanced by FMULP, FPATAN, and FSTP.
    unsafe {
        asm!(
            "fld qword ptr [{x}]",
            "fld1",
            "fsub qword ptr [{x}]",
            "fld1",
            "fadd qword ptr [{x}]",
            "fmulp st(1), st(0)",
            "fsqrt",
            "fpatan",
            "fstp qword ptr [{angle}]",
            x = in(reg) &x,
            angle = in(reg) &mut angle,
            options(nostack, preserves_flags),
        );
    }
    angle
}

#[inline]
pub(super) fn add(a: Extended, b: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let b_raw = b.to_bits();
    let mut out: u128 = 0;
    // SAFETY: `u128` in little-endian holds the 10-byte x87 extended float in
    // its low 80 bits with zeroed upper 48 bits; x87 stack depth returns to 0.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fld tbyte ptr [{b}]",
            "faddp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            b = in(reg) &b_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn sub(a: Extended, b: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let b_raw = b.to_bits();
    let mut out: u128 = 0;
    // SAFETY: Intel syntax `fsubp st(1), st(0)` computes `st(1) - st(0) = a - b`.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fld tbyte ptr [{b}]",
            "fsubp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            b = in(reg) &b_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn mul(a: Extended, b: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let b_raw = b.to_bits();
    let mut out: u128 = 0;
    // SAFETY: `fmulp st(1), st(0)` computes `a * b` in PC64 and leaves x87 empty.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fld tbyte ptr [{b}]",
            "fmulp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            b = in(reg) &b_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn div(a: Extended, b: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let b_raw = b.to_bits();
    let mut out: u128 = 0;
    // SAFETY: Intel syntax `fdivp st(1), st(0)` computes `st(1) / st(0) = a / b`.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fld tbyte ptr [{b}]",
            "fdivp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            b = in(reg) &b_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn sqrt(a: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let mut out: u128 = 0;
    // SAFETY: `fsqrt` computes correctly rounded PC64 square root and `fstp` pops.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fsqrt",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn sine(a: Extended) -> Extended {
    ensure_pc64();
    let a_raw = a.to_bits();
    let mut out: u128 = 0;
    // SAFETY: The 80-bit input and output fit their buffers. FSIN keeps
    // the stack depth unchanged, and FSTP pops the single argument.
    unsafe {
        asm!(
            "fld tbyte ptr [{a}]",
            "fsin",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a_raw,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn sub_double(a: f64, b: f64) -> Extended {
    ensure_pc64();
    let mut out: u128 = 0;
    // SAFETY: loads both doubles directly into x87, subtracts in PC64, and pops.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fsub qword ptr [{b}]",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn sub_double_spilled(a: f64, b: f64) -> Extended {
    ensure_pc64();
    let mut tmp: f64 = 0.0;
    let mut out: u128 = 0;
    // SAFETY: subtracts in PC64, rounds through an f64 spill slot, and reloads
    // into canonical 80-bit extended encoding. Stack depth starts/ends at 0.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fsub qword ptr [{b}]",
            "fstp qword ptr [{tmp}]",
            "fld qword ptr [{tmp}]",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            tmp = in(reg) &mut tmp,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn add_double_to_double(a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(a) + load(b))` directly in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fadd qword ptr [{b}]",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn mul_double_to_double(a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(a) * load(b))` directly in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn div_double_to_double(a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(a) / load(b))` directly in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fdiv qword ptr [{b}]",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn mul_extended_double_to_double(a: f64, wide: Extended) -> f64 {
    ensure_pc64();
    let w_raw = wide.to_bits();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(a) * wide)` directly in PC64.
    unsafe {
        asm!(
            "fld tbyte ptr [{w}]",
            "fmul qword ptr [{a}]",
            "fstp qword ptr [{out}]",
            w = in(reg) &w_raw,
            a = in(reg) &a,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn one_minus_sum_to_double(a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: `st(1) = 1.0`, `st(0) = a + b`; `fsubp st(1), st(0)` gives `1.0 - (a + b)`.
    unsafe {
        asm!(
            "fld1",
            "fld qword ptr [{a}]",
            "fadd qword ptr [{b}]",
            "fsubp st(1), st(0)",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn add_mul_to_double(base: f64, a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(base) + load(a) * load(b))` in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fadd qword ptr [{base}]",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            base = in(reg) &base,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn sub_mul_to_double(base: f64, a: f64, b: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: `st(1) = base`, `st(0) = a * b`; `fsubp st(1), st(0)` gives `base - a * b`.
    unsafe {
        asm!(
            "fld qword ptr [{base}]",
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fsubp st(1), st(0)",
            "fstp qword ptr [{out}]",
            base = in(reg) &base,
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn add_mul_add_to_double(base: f64, a: f64, b: f64, c: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double((load(base) + load(a) * load(b)) + load(c))`.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fadd qword ptr [{base}]",
            "fadd qword ptr [{c}]",
            "fstp qword ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            base = in(reg) &base,
            c = in(reg) &c,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn cross2_to_double(a0: f64, b0: f64, a1: f64, b1: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: `st(1) = a0 * b0`, `st(0) = a1 * b1`; `fsubp st(1), st(0)` gives `a0*b0 - a1*b1`.
    unsafe {
        asm!(
            "fld qword ptr [{a0}]",
            "fmul qword ptr [{b0}]",
            "fld qword ptr [{a1}]",
            "fmul qword ptr [{b1}]",
            "fsubp st(1), st(0)",
            "fstp qword ptr [{out}]",
            a0 = in(reg) &a0,
            b0 = in(reg) &b0,
            a1 = in(reg) &a1,
            b1 = in(reg) &b1,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn dot3_to_double(a: [f64; 3], b: [f64; 3]) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: evaluates `((a[0]*b[0] + a[1]*b[1]) + a[2]*b[2])` in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fld qword ptr [{a} + 8]",
            "fmul qword ptr [{b} + 8]",
            "faddp st(1), st(0)",
            "fld qword ptr [{a} + 16]",
            "fmul qword ptr [{b} + 16]",
            "faddp st(1), st(0)",
            "fstp qword ptr [{out}]",
            a = in(reg) a.as_ptr(),
            b = in(reg) b.as_ptr(),
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn dot3_add_to_double(a: [f64; 3], b: [f64; 3], c: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: evaluates `(((a[0]*b[0] + a[1]*b[1]) + a[2]*b[2]) + c)` in PC64.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fmul qword ptr [{b}]",
            "fld qword ptr [{a} + 8]",
            "fmul qword ptr [{b} + 8]",
            "faddp st(1), st(0)",
            "fld qword ptr [{a} + 16]",
            "fmul qword ptr [{b} + 16]",
            "faddp st(1), st(0)",
            "fadd qword ptr [{c}]",
            "fstp qword ptr [{out}]",
            a = in(reg) a.as_ptr(),
            b = in(reg) b.as_ptr(),
            c = in(reg) &c,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn dot_single(a: [f32; 3], b: [f32; 3]) -> Extended {
    ensure_pc64();
    let mut out: u128 = 0;
    // SAFETY: evaluates `((a[2]*b[2] + a[1]*b[1]) + a[0]*b[0])` in PC64.
    unsafe {
        asm!(
            "fld dword ptr [{a} + 8]",
            "fmul dword ptr [{b} + 8]",
            "fld dword ptr [{a} + 4]",
            "fmul dword ptr [{b} + 4]",
            "faddp st(1), st(0)",
            "fld dword ptr [{a}]",
            "fmul dword ptr [{b}]",
            "faddp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) a.as_ptr(),
            b = in(reg) b.as_ptr(),
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn dot_single_xyz(a: [f32; 3], b: [f32; 3]) -> Extended {
    ensure_pc64();
    let mut out: u128 = 0;
    // SAFETY: evaluates `((a[0]*b[0] + a[1]*b[1]) + a[2]*b[2])` in PC64.
    unsafe {
        asm!(
            "fld dword ptr [{a}]",
            "fmul dword ptr [{b}]",
            "fld dword ptr [{a} + 4]",
            "fmul dword ptr [{b} + 4]",
            "faddp st(1), st(0)",
            "fld dword ptr [{a} + 8]",
            "fmul dword ptr [{b} + 8]",
            "faddp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) a.as_ptr(),
            b = in(reg) b.as_ptr(),
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}

#[inline]
pub(super) fn add_scaled_double_f64(value: f64, speed: f32, delta: f64) -> f64 {
    ensure_pc64();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(value) + load_single(speed) * load(delta))`.
    unsafe {
        asm!(
            "fld dword ptr [{s}]",
            "fmul qword ptr [{d}]",
            "fadd qword ptr [{v}]",
            "fstp qword ptr [{out}]",
            s = in(reg) &speed,
            d = in(reg) &delta,
            v = in(reg) &value,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn add_scaled_double(value: f64, speed: f32, delta: Extended) -> f64 {
    ensure_pc64();
    let d_raw = delta.to_bits();
    let mut out: f64 = 0.0;
    // SAFETY: computes `store_double(load(value) + load_single(speed) * delta)`.
    unsafe {
        asm!(
            "fld dword ptr [{s}]",
            "fld tbyte ptr [{d}]",
            "fmulp st(1), st(0)",
            "fadd qword ptr [{v}]",
            "fstp qword ptr [{out}]",
            s = in(reg) &speed,
            d = in(reg) &d_raw,
            v = in(reg) &value,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn add_scaled_single(value: f32, speed: f32, delta: f64) -> f32 {
    ensure_pc64();
    let mut out: f32 = 0.0;
    // SAFETY: computes `store_single(load_single(value) + load_single(speed) * load(delta))`.
    unsafe {
        asm!(
            "fld dword ptr [{s}]",
            "fmul qword ptr [{d}]",
            "fadd dword ptr [{v}]",
            "fstp dword ptr [{out}]",
            s = in(reg) &speed,
            d = in(reg) &delta,
            v = in(reg) &value,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    out
}

#[inline]
pub(super) fn transform_diff_to_double(
    p: [f64; 3],
    origin: [f64; 3],
    matrix: [[f64; 3]; 3],
) -> [f64; 3] {
    ensure_pc64();
    let mut out = [0.0_f64; 3];
    // SAFETY: keeps `d[0], d[1], d[2]` on x87 stack slots `st(2), st(1), st(0)`
    // (max depth 5 <= 8), computes `((d[2]*m[2][i] + d[1]*m[1][i]) + d[0]*m[0][i])`
    // for i = 0, 1, 2 directly in PC64, stores each `f64`, and pops `d[2..=0]`.
    unsafe {
        asm!(
            // Push d0, d1, d2 -> st(2)=d0, st(1)=d1, st(0)=d2
            "fld qword ptr [{p}]",
            "fsub qword ptr [{o}]",
            "fld qword ptr [{p} + 8]",
            "fsub qword ptr [{o} + 8]",
            "fld qword ptr [{p} + 16]",
            "fsub qword ptr [{o} + 16]",
            // out[0] = (d2 * m[2][0] + d1 * m[1][0]) + d0 * m[0][0]
            "fld st(0)",
            "fmul qword ptr [{m} + 48]",
            "fld st(2)",
            "fmul qword ptr [{m} + 24]",
            "faddp st(1), st(0)",
            "fld st(3)",
            "fmul qword ptr [{m}]",
            "faddp st(1), st(0)",
            "fstp qword ptr [{out}]",
            // out[1] = (d2 * m[2][1] + d1 * m[1][1]) + d0 * m[0][1]
            "fld st(0)",
            "fmul qword ptr [{m} + 56]",
            "fld st(2)",
            "fmul qword ptr [{m} + 32]",
            "faddp st(1), st(0)",
            "fld st(3)",
            "fmul qword ptr [{m} + 8]",
            "faddp st(1), st(0)",
            "fstp qword ptr [{out} + 8]",
            // out[2] = (d2 * m[2][2] + d1 * m[1][2]) + d0 * m[0][2]
            "fld st(0)",
            "fmul qword ptr [{m} + 64]",
            "fld st(2)",
            "fmul qword ptr [{m} + 40]",
            "faddp st(1), st(0)",
            "fld st(3)",
            "fmul qword ptr [{m} + 16]",
            "faddp st(1), st(0)",
            "fstp qword ptr [{out} + 16]",
            // Pop d2, d1, d0
            "fstp st(0)",
            "fstp st(0)",
            "fstp st(0)",
            p = in(reg) p.as_ptr(),
            o = in(reg) origin.as_ptr(),
            m = in(reg) matrix.as_ptr(),
            out = in(reg) out.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    out
}
