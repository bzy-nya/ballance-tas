//! Interfaces and replay infrastructure for a Ballance simulation core.
//!
//! [`backend::NativeBackend`] executes a limited IVP free-flight subset in Rust.
//! Original levels, collisions, and game behavior graphs are not implemented.
//! Implement [`backend::Backend`] to connect other supported execution models.
//! Input durations are preserved in both real-time and unthrottled replay.
//!
//! ```no_run
//! use ballance_core::{Result, backend::*, input::tas::*, replay::*};
//! use std::ops::ControlFlow;
//!
//! fn play<B: Backend>(backend: B, recording: &Recording,
//!                     bindings: KeyBindings, semantics: KeyboardSemantics)
//!     -> Result<ReplayReport>
//! {
//!     let mut session = Session::new(backend);
//!     session.reset(&ResetRequest {
//!         level: "Level_01".into(), mode: ResetMode::FreshRuntime,
//!     })?;
//!     session.replay(recording.inputs(bindings, semantics),
//!                    Pacing::Unlimited, None, |_| ControlFlow::Continue(()))
//! }
//! ```

pub mod backend;
pub mod input;
pub mod observation;
pub mod replay;
pub mod runtime;
pub mod timer;
pub mod utility;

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
