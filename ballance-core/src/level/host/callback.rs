//! A deferred physics callback retains parameter channels, never sampled data.
use crate::{Error, Result};
use ballance_host::{
    action::BlockContext, assets::parameter::Value, host::RuntimeContext,
    scene::parameters::ParameterGraph,
};
#[derive(Debug, Clone)]
pub(super) struct CallbackBinding {
    pub id: u32,
    pub target: Option<u32>,
    pub owner: u32,
    pub inputs: Vec<u32>,
    pub outputs: Vec<u32>,
    pub output_count: usize,
    pub locals: Vec<u32>,
}
impl CallbackBinding {
    pub fn bind(c: &BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<Self> {
        let map = |ids: &[u32]| {
            ids.iter()
                .map(|&id| r.global(id))
                .collect::<Result<Vec<_>>>()
        };
        Ok(Self {
            id: r.global(c.node)?,
            target: c.behavior.target.map(|id| r.global(id)).transpose()?,
            owner: r.owner(c.node)?,
            inputs: map(&c.behavior.input_parameters)?,
            outputs: map(&c.behavior.output_parameters)?,
            output_count: c.behavior.output_ports.len(),
            locals: map(&c.behavior.local_parameters)?,
        })
    }
    pub fn target(&self, p: &ParameterGraph) -> Result<Option<u32>> {
        self.target
            .map_or(Ok(Some(self.owner)), |id| p.read_with(id, Value::object_id))
    }
    pub fn input(&self, p: &ParameterGraph, slot: usize) -> Result<Value> {
        p.read(
            *self
                .inputs
                .get(slot)
                .ok_or_else(|| Error("physics callback input slot outside block".into()))?,
        )
    }
    pub fn local(&self, p: &ParameterGraph, slot: usize) -> Result<Value> {
        p.read(
            *self
                .locals
                .get(slot)
                .ok_or_else(|| Error("physics callback local slot outside block".into()))?,
        )
    }
    pub fn local_with<T>(
        &self,
        p: &ParameterGraph,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        p.read_with(
            *self
                .locals
                .get(slot)
                .ok_or_else(|| Error("physics callback local slot outside block".into()))?,
            convert,
        )
    }
}
