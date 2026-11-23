//! PhysicsForce's persistent IVP_CP_ACTUATOR controller. This is an impulse
//! per PSI, before gravity's async commit, rather than a force integrated with
//! the input-frame duration. Adapted from pinned physics_RT / IVP sources.

use serde::{Deserialize, Serialize};

use super::numerics::{finite, load, store_double, store_single};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ForceController {
    /// Stable handle owned by the behavior that created this controller.
    pub id: u32,
    pub position_cs: [f64; 3],
    pub impulse_ws: [f32; 3],
}

impl ForceController {
    /// PhysicsForceCallback after entity-space transforms have been applied.
    /// `position_cs` is the core-space point, `direction_ws` is the transformed
    /// (possibly non-unit) Virtools vector. The callback normalizes it once.
    pub fn from_direction(
        id: u32,
        position_cs: [f64; 3],
        direction_ws: [f32; 3],
        magnitude: f32,
    ) -> Result<Self> {
        if direction_ws.iter().any(|v| !v.is_finite()) || !magnitude.is_finite() {
            return Err(Error("non-finite force direction or magnitude".into()));
        }
        let mut direction = direction_ws.map(f64::from);
        let square = (direction[0] * direction[0] + direction[1] * direction[1])
            + direction[2] * direction[2];
        if square <= 0.0001 {
            direction = [1.0, 0.0, 0.0];
        } else {
            let p = direction.map(load);
            let square =
                ((p[0] * p[0]) + (p[1] * p[1])) + (p[2] * p[2]);
            // IVP_Fast_Math::isqrt_extended(..., 3), including the binary64
            // seed and each PC64 refinement; this is not 1/sqrt(square).
            let high = (store_double(square).to_bits() >> 32) as u32;
            let seed = u64::from(((0x7ff00000_u32 - high) >> 1) + 0x1ff00000) << 32;
            let mut inverse = load(f64::from_bits(seed));
            let half = load(0.5);
            let one = load(1.0);
            let square_half = square * half;
            let correction = half - ((square_half * inverse) * inverse);
            inverse = inverse * (one + correction);
            for _ in 0..4 {
                let correction = half - ((inverse * inverse) * square_half);
                inverse = inverse * (one + correction);
            }
            direction = p.map(|v| store_double(inverse * v));
        }
        let value = Self {
            id,
            position_cs,
            impulse_ws: direction.map(|v| (v * f64::from(magnitude)) as f32),
        };
        value.validate()?;
        Ok(value)
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.position_cs.iter().any(|v| !(*v as f32).is_finite())
            || self.impulse_ws.iter().any(|v| !v.is_finite())
        {
            return Err(Error("non-finite force controller".into()));
        }
        Ok(())
    }

    pub(super) fn delta(
        &self,
        matrix: [[f64; 3]; 3],
        inverse_mass: f32,
        inverse_inertia: [f32; 3],
    ) -> Result<([f32; 3], [f32; 3])> {
        let point = self.position_cs.map(|v| v as f32);
        // PhysicsControllerForce uses the DOUBLE vimult3 overload, then
        // constructs a Float_Point. Keep both stores, including double rounding.
        let impulse_cs: [f32; 3] = std::array::from_fn(|axis| {
            let order = if axis == 0 { [2, 1, 0] } else { [0, 2, 1] };
            let p = order
                .map(|row| load(matrix[row][axis]) * load(f64::from(self.impulse_ws[row])));
            store_double((p[0] + p[1]) + p[2]) as f32
        });
        let angular = std::array::from_fn(|axis| {
            let y = (axis + 1) % 3;
            let z = (axis + 2) % 3;
            let cross = (load(f64::from(point[y])) * load(f64::from(impulse_cs[z])))
                - (load(f64::from(impulse_cs[y])) * load(f64::from(point[z])))
                ;
            let cross = if axis == 2 {
                load(f64::from(store_single(cross)))
            } else {
                cross
            };
            let delta = cross * load(f64::from(inverse_inertia[axis]));
            store_single(if axis == 2 {
                load(store_double(delta))
            } else {
                delta
            })
        });
        // Each operand is binary32, so the PC64 product and optional
        // binary64 store are exact before the final single-precision store.
        let linear = self.impulse_ws.map(|impulse| impulse * inverse_mass);
        finite(linear)?;
        finite(angular)?;
        Ok((linear, angular))
    }
}
