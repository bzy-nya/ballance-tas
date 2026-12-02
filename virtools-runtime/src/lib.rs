//! Original Virtools behavior graph runtime.
pub mod assets;
pub mod behavior;
mod builtins;
pub mod host;
pub mod query;
pub mod session;

use ballance_host::binding as effect;
#[cfg(feature = "runtime-profile")]
pub use ballance_host::profiling;
pub use ballance_host::{
    Error, FrameInput, Result,
    scene::{
        self as context, database, media, parameters, particles, system, table, timing, value,
    },
};

/// Original operation IDs can be evaluated against the same live scene as building blocks.
pub mod operation {
    use super::{
        Result,
        assets::parameter::{Guid, Value},
    };
    pub use ballance_host::scene::operation::{
        Calculation, Expression, Operator, evaluate_operator,
    };
    pub trait Environment: ballance_host::scene::operation::Environment {
        fn operation(
            &self,
            guid: Guid,
            a: &Value,
            b: &Value,
            target: Guid,
        ) -> Result<Option<Value>> {
            self.evaluate_operator(crate::assets::operation::operator(guid), a, b, target)
        }
    }
    impl<T: ballance_host::scene::operation::Environment + ?Sized> Environment for T {}
    pub fn evaluate(
        guid: Guid,
        a: &Value,
        b: &Value,
        target: Guid,
        environment: Option<&dyn ballance_host::scene::operation::Environment>,
    ) -> Result<Option<Value>> {
        evaluate_operator(
            crate::assets::operation::operator(guid),
            a,
            b,
            target,
            environment,
        )
    }
}
