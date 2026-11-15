//! Explicit x87 PC64 / nearest-even operations and memory write boundaries.
//! No host FPU state, fused multiply-add, native long double, or C++ dependency.

use rustc_apfloat::ieee::{Double, Single, X87DoubleExtended};
use rustc_apfloat::{Float, FloatConvert};

fn load(value: f64) -> X87DoubleExtended {
    Double::from_bits(u128::from(value.to_bits()))
        .convert(&mut false)
        .value
}

fn store_double(value: X87DoubleExtended) -> f64 {
    let result: Double = value.convert(&mut false).value;
    f64::from_bits(result.to_bits() as u64)
}

fn store_single(value: X87DoubleExtended) -> f32 {
    let result: Single = value.convert(&mut false).value;
    f32::from_bits(result.to_bits() as u32)
}

pub(super) fn add_scaled_single(value: f32, speed: f32, delta: f64) -> f32 {
    let product = (load(f64::from(speed)) * load(delta)).value;
    store_single((load(f64::from(value)) + product).value)
}

pub(super) fn add_scaled_double(value: f64, speed: f32, delta: f64) -> f64 {
    let product = (load(f64::from(speed)) * load(delta)).value;
    store_double((load(value) + product).value)
}
