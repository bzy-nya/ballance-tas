//! Headless, host-independent execution of authored Virtools resources.
//!
//! The host supplies input, physical simulation and unsupported building
//! blocks. This crate contains no Ballance/TAS, renderer or physical solver.
//! The current executor is a supported subset, not a complete Virtools engine.

pub mod assets;
pub mod behavior;
mod builtins;
pub mod context;
pub mod database;
pub mod host;
pub mod media;
pub mod operation;
pub mod parameters;
pub mod particles;
#[cfg(feature = "runtime-profile")]
pub mod profiling;
pub mod query;
pub mod session;
mod slots;
pub mod system;
pub mod table;
pub mod timing;
pub mod value;

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Input sampled once before a graph frame. The host preserves its native
/// frame duration and keyboard semantics; this trait does not synthesize edges.
pub trait FrameInput {
    fn delta_millis(&self) -> f32;
    fn key_held(&self, scan_code: u8) -> bool;
    fn held_keys(&self) -> [u64; 4] {
        let mut held = [0; 4];
        for code in 0..=u8::MAX {
            if self.key_held(code) {
                held[usize::from(code / 64)] |= 1 << (code % 64);
            }
        }
        held
    }
    fn mouse_button(&self, _button: usize) -> bool {
        false
    }
    fn mouse_absolute(&self) -> Option<[f32; 2]> {
        None
    }
    fn mouse_relative(&self) -> [f32; 3] {
        [0.0; 3]
    }

    fn validate(&self) -> Result<()> {
        let dt = self.delta_millis();
        if !dt.is_finite() || dt < 0.0 {
            return Err(Error("invalid graph frame duration".into()));
        }
        Ok(())
    }
}
