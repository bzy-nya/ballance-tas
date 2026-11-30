//! Sector fixtures, checkpoints and the lights on the start platform.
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

use crate::{Error, Result, host::Host, runtime::ActionHost};
use ballance_host::{assets::parameter::Value, scene::parameters::ParameterView};
use proximity::Trigger;

impl<H: Host> ActionHost<'_, H> {
    fn flames_enabled(&self, params: &ParameterView<'_>, level_table: u32) -> Result<bool> {
        let table = params
            .read_with(level_table, Value::object_id)?
            .ok_or_else(|| Error("missing level state for flames".into()))?;
        let scene = self.scene.borrow();
        let table = scene
            .tables
            .get(&table)
            .ok_or_else(|| Error("missing level table for flames".into()))?;
        table
            .cell_value(0, 4, self.parameters)?
            .ok_or_else(|| Error("missing level activation flag".into()))?
            .boolean()
    }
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
