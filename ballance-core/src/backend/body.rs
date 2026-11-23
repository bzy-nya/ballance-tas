//! Rigid-body data and validation, independent of any scene or environment.
use crate::{Error, Result};
#[derive(Debug, Clone)]
pub struct BodyParameters {
    pub position: [f64; 3],
    pub orientation: [f64; 4],
    pub velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub mass: f32,
    pub inertia: Option<[f32; 3]>,
    pub linear_damping: f32,
    pub angular_damping: [f32; 3],
}
impl Default for BodyParameters {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            orientation: [0.0, 0.0, 0.0, 1.0],
            velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            mass: 1.0,
            inertia: None,
            linear_damping: 0.0,
            angular_damping: [0.0; 3],
        }
    }
}
impl BodyParameters {
    pub fn validate(&self) -> Result<()> {
        if self.position.iter().any(|v| !(*v as f32).is_finite())
            || self
                .velocity
                .iter()
                .chain(&self.angular_velocity)
                .any(|v| !v.is_finite())
        {
            return Err(Error("non-finite rigid-body position or velocity".into()));
        }
        super::rotation::finite_quaternion(self.orientation)?;
        // Physics_RT supplies an unnormalized VxQuaternion, including matrices
        // with scale. IVP normalizes it during object creation.
        let norm = self.orientation.iter().map(|v| v * v).sum::<f64>();
        if !norm.is_finite() || norm <= 1e-19 {
            return Err(Error("expected a nonzero rigid-body orientation".into()));
        }
        if !self.mass.is_finite() || self.mass <= 0.0 {
            return Err(Error("invalid rigid-body mass".into()));
        }
        if self
            .inertia
            .is_some_and(|v| v.iter().any(|v| !v.is_finite() || *v <= 0.0))
        {
            return Err(Error("expected positive finite inertia".into()));
        }
        if self
            .angular_damping
            .iter()
            .chain([&self.linear_damping])
            .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err(Error("invalid rigid-body damping".into()));
        }
        Ok(())
    }
}
