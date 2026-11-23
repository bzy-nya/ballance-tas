pub use virtools_runtime::{Error, Result};

pub(crate) fn physics_error(error: ballance_physics::Error) -> Error {
    Error(error.0)
}
