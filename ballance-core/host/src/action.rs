//! Input and output operands for a host callback.
use crate::FrameInput;
use crate::assets::parameter::Value;
use crate::{Error, Result};

/// Native CKBR errors stop the current block, rather than invalidating a context.
/// Unsupported implementations and corrupt resources still return Rust errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum BehaviorError {
    Generic = 0xa000,
    Behavior = 0xa002,
    Owner = 0xa004,
    Parameter = 0xa008,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockResult {
    Done,
    ActivateNextFrame,
    WaitMessage,
    Fault { error: BehaviorError, retry: bool },
}

use crate::binding::Effect;
pub use crate::binding::FlowPoint;

pub use crate::scene::parameters::ParameterStore;

/// Host callbacks read and write the executing engine's input and output signals.
pub trait Signals {
    fn active(&self, id: u32) -> bool;
    fn set(&mut self, id: u32, active: bool);
}

pub struct BlockContext<'a> {
    pub node: u32,
    pub behavior: &'a crate::binding::Operands,
    pub input: &'a dyn FrameInput,
    pub parameters: &'a mut ParameterStore,
    pub pins: &'a mut dyn Signals,
    pub effect: Option<Effect>,

    pub calculation: Option<crate::scene::operation::Calculation>,
}

impl<'a> BlockContext<'a> {
    pub fn new(
        node: u32,
        behavior: &'a crate::binding::Operands,
        effect: Option<crate::binding::Effect>,
        input: &'a dyn FrameInput,
        parameters: &'a mut ParameterStore,
        pins: &'a mut dyn Signals,
    ) -> Self {
        Self {
            node,
            behavior,
            input,
            parameters,
            pins,
            effect,

            calculation: None,
        }
    }
    pub fn effect(&self) -> Option<crate::binding::Effect> {
        self.effect
    }

    fn bound_input(&self, slot: usize) -> Result<Option<u32>> {
        let Some(&index) = self.behavior.input_parameters.get(slot) else {
            return Ok(None);
        };
        Ok((!self.parameters.unbound_input(index)?).then_some(index))
    }

    pub fn optional_input_value(&self, slot: usize) -> Result<Option<Value>> {
        self.bound_input(slot)?
            .map(|index| self.parameters.read(index))
            .transpose()
    }

    pub fn optional_input_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<Option<T>> {
        self.bound_input(slot)?
            .map(|index| self.parameters.read_with(index, convert))
            .transpose()
    }

    pub fn target_parameter(&self, parameter: u32) -> Result<Option<u32>> {
        self.parameters.read_with(parameter, Value::object_id)
    }

    fn local_parameter(&self, slot: usize) -> Result<u32> {
        self.behavior
            .local_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("local parameter slot outside block".into()))
    }

    pub fn local_value(&self, slot: usize) -> Result<Value> {
        self.parameters.read(self.local_parameter(slot)?)
    }

    pub fn local_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        self.parameters
            .read_with(self.local_parameter(slot)?, convert)
    }
    pub fn optional_local_value(&self, slot: usize) -> Result<Option<Value>> {
        self.behavior
            .local_parameters
            .get(slot)
            .map(|&index| self.parameters.read(index))
            .transpose()
    }
    pub fn set_local(&mut self, slot: usize, value: Value) -> Result<()> {
        self.parameters.write(
            *self
                .behavior
                .local_parameters
                .get(slot)
                .ok_or_else(|| Error("local parameter slot outside block".into()))?,
            value,
        )
    }
    pub fn input_active(&self, slot: usize) -> Result<bool> {
        let port = self
            .behavior
            .input_ports
            .get(slot)
            .ok_or_else(|| Error("input port slot outside block".into()))?;
        Ok(self.pins.active(*port))
    }
    pub fn consume_input(&mut self, slot: usize) -> Result<()> {
        let port = self
            .behavior
            .input_ports
            .get(slot)
            .ok_or_else(|| Error("input port slot outside block".into()))?;
        self.pins.set(*port, false);
        Ok(())
    }
    pub fn activate_output(&mut self, slot: usize) -> Result<()> {
        let port = self
            .behavior
            .output_ports
            .get(slot)
            .ok_or_else(|| Error("output port slot outside block".into()))?;
        self.pins.set(*port, true);
        Ok(())
    }
    fn input_parameter(&self, slot: usize) -> Result<u32> {
        self.behavior
            .input_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("input parameter slot outside block".into()))
    }

    pub fn input_value(&self, slot: usize) -> Result<Value> {
        self.parameters.read(self.input_parameter(slot)?)
    }

    pub fn input_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        self.parameters
            .read_with(self.input_parameter(slot)?, convert)
    }
    pub fn output_value(&self, slot: usize) -> Result<Value> {
        self.parameters.read(
            *self
                .behavior
                .output_parameters
                .get(slot)
                .ok_or_else(|| Error("output parameter slot outside block".into()))?,
        )
    }
    pub fn set_output(&mut self, slot: usize, value: Value) -> Result<()> {
        self.parameters.write(
            *self
                .behavior
                .output_parameters
                .get(slot)
                .ok_or_else(|| Error("output parameter slot outside block".into()))?,
            value,
        )
    }
}

use crate::host::RuntimeContext;
/// Execute the PlayMinion primitive. Muting retains parameter reads and the
/// continuation port while avoiding the transient audio transport.
pub fn play_sound_instance(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    emit_instance: bool,
) -> Result<BlockResult> {
    // PlayMinion creates an overlapping transport; it does not restart
    // the source sound or wait for the instance to finish.
    c.consume_input(0)?;
    c.activate_output(0)?;
    let Some(target) = r.target(c)? else {
        return Ok(BlockResult::Done);
    };
    let background = c.input_value(0)?.boolean()?;
    let attached = c.input_value(1)?.object_id()?;
    let position = c.input_value(2)?.vector()?;
    let direction = c.input_value(3)?.vector()?;
    let delay = c.input_value(4)?.float()?;
    let gain = c.input_value(5)?.float()?;
    if !emit_instance {
        return Ok(BlockResult::Done);
    }
    r.scene.borrow_mut().play_sound_instance(
        target, background, attached, position, direction, delay, gain,
    );
    Ok(BlockResult::Done)
}
