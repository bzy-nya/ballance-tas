//! Virtools hosts can inspect the prototype and version of original building blocks.
use crate::{
    Result,
    behavior::{BlockContext, BlockResult},
};
pub use ballance_host::host::{
    Command, GameplayRuntimeStats, Lifecycle, Movement, RejectHost, RuntimeContext, Services,
};
pub trait Host: Services {
    fn execute(
        &mut self,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<BlockResult>;
    /// Optionally handle a primitive delegated to application overrides.
    /// Returning None resumes the normal dispatch.
    fn override_block(
        &mut self,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        Ok(None)
    }
    fn lifecycle(
        &mut self,
        _event: Lifecycle,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<()> {
        Ok(())
    }
}

impl<H: ballance_host::host::Host> Host for H {
    fn execute(
        &mut self,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<BlockResult> {
        ballance_host::host::Host::execute(self, context, runtime)
    }
    fn override_block(
        &mut self,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        ballance_host::host::Host::override_block(self, context, runtime)
    }
    fn lifecycle(
        &mut self,
        event: Lifecycle,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<()> {
        ballance_host::host::Host::lifecycle(self, event, context, runtime)
    }
}
