//! Rigid bodies, collision detection, constraints and the physics clock.
//! Callers supply geometry and timed operations to a world and read its state.
mod body;
pub mod compatibility;
mod controllers;
mod numerics;
mod rotation;
mod time;
pub mod world;

pub use body::BodyParameters;
pub use controllers::ForceController;
pub use rotation::RotationProgress;
pub use time::DeltaTime;
pub use world::{PhysicsDriver, PhysicsProgress, PhysicsWorld, WorldConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
