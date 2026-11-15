//! Shared utility types, including validated per-tick durations.

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// One engine tick's duration in milliseconds, preserving the source f32 bits.
/// Zero is permitted for a frozen-time tick; negative/non-finite values are not.
/// This is NOT an instruction to the physics solver to use one integration step.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct DeltaTime(f32);

impl DeltaTime {
    pub fn from_millis(value: f32) -> Result<Self> {
        if !value.is_finite() || value < 0.0 {
            return Err(Error("delta time must be finite and nonnegative".into()));
        }
        Ok(Self(value))
    }

    pub fn from_hz(hz: f32) -> Result<Self> {
        if !hz.is_finite() || hz <= 0.0 {
            return Err(Error("input rate must be finite and positive".into()));
        }
        Self::from_millis(1000.0 / hz)
    }

    pub fn millis(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for DeltaTime {
    type Error = Error;
    fn try_from(value: f32) -> Result<Self> {
        Self::from_millis(value)
    }
}

impl From<DeltaTime> for f32 {
    fn from(value: DeltaTime) -> Self {
        value.0
    }
}
