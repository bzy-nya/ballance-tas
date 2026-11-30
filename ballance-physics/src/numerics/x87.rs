//! Optional native hardware x87 PC64 backend for `x86_64` targets.
//!
//! Enabled via `--features x87-native` on `x86_64`. Uses IEEE-754 correctly
//! rounded 80-bit x87 instructions (`FLD`/`FSTP`/`FADD`/`FSUB`/`FMUL`/`FDIV`/
//! `FSQRT`) with the FPU control word set to PC64 nearest-even (`0x037f`).
//! Transcendentals (`sine`, `cosine`, `exp`) remain on the portable integer
//! polynomial paths so results stay identical across Intel and AMD CPUs.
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

/// Ensure PC64 mode is active when an x87 operation is invoked outside an
/// active `Pc64Guard` (e.g. direct unit tests or standalone helper calls).
#[inline(always)]
fn ensure_pc64() {
    PC64_DEPTH.with(|depth| {
        if depth.get() == 0 {
            if read_cw() != X87_CW_PC64 {
                write_cw(X87_CW_PC64);
            }
        }
    });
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
pub(super) fn sub_double(a: f64, b: f64) -> Extended {
    ensure_pc64();
    let mut out: u128 = 0;
    // SAFETY: loads both doubles directly into x87, subtracts in PC64, and pops.
    unsafe {
        asm!(
            "fld qword ptr [{a}]",
            "fld qword ptr [{b}]",
            "fsubp st(1), st(0)",
            "fstp tbyte ptr [{out}]",
            a = in(reg) &a,
            b = in(reg) &b,
            out = in(reg) &mut out,
            options(nostack, preserves_flags),
        );
    }
    Extended::from_bits(out)
}
