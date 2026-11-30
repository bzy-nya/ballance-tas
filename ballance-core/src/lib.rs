//! Resource-driven Ballance simulation. Each step consumes exactly one input
//! frame, independent of GUI rendering, file formats or playback pacing.
//! The authored runtime and physics are under reconstruction; full original-game
//! trajectory parity has not been established.
//!
//! ```no_run
//! use ballance_core::{Simulation, SimulationConfig, resources::ResourcePack};
//! use ballance_core::input::InputFrame;
//! use std::ops::ControlFlow;
//! # fn example(inputs: &[InputFrame]) -> Result<(), Box<dyn std::error::Error>> {
//! let resources = ResourcePack::load(std::path::Path::new("assets"))?;
//! let mut simulation = Simulation::new(resources, SimulationConfig::default())?;
//! let report = simulation.step_batch(inputs, |_| ControlFlow::Continue(()))?;
//! # Ok(()) }
//! ```
#[cfg(not(any(feature = "virtools", feature = "ballance-runtime")))]
compile_error!("enable the virtools or ballance-runtime feature to build ballance-core");

mod error;
pub mod input;
pub mod level;
pub mod observation;
pub mod resources;
pub mod runtime;
pub mod simulation;
pub mod tas_support;

pub use ballance_physics as physics;
pub use error::{Error, Result};
pub use simulation::{Simulation, SimulationConfig};
