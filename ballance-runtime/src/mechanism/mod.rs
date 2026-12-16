//! Sector fixtures, checkpoints and the lights on the start platform.
mod active;
pub(crate) use active::ActiveMechanism;
pub mod bridge;
mod checkpoint;
pub mod ending;
pub mod extra_life;
pub mod fan;
pub mod finish;
pub mod moving_fixture;
pub mod platform;
pub mod point;
pub mod proximity;
mod start_flames;
pub mod swing;
pub mod transformation;

pub use checkpoint::Checkpoint;
pub(crate) use checkpoint::CheckpointState;
pub use start_flames::StartFlames;

use crate::{Result, host::Host, runtime::ActionHost};
use proximity::Trigger;

impl<H: Host> ActionHost<'_, H> {
    fn update_flames<const N: usize>(
        &mut self,
        scripts: [u32; N],
        trigger: Option<Trigger>,
    ) -> Result<()> {
        match trigger {
            Some(Trigger::Enter) => self.flames(scripts, true),
            Some(Trigger::Leave) => self.flames(scripts, false),
            _ => Ok(()),
        }
    }
    fn flames<const N: usize>(&mut self, scripts: [u32; N], enabled: bool) -> Result<()> {
        for local in scripts {
            let id = self.scene.borrow().resolve(self.key, local)?;
            self.request(id, enabled, enabled, enabled)?;
        }
        Ok(())
    }
}
