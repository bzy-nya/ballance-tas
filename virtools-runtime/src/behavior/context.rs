//! Original building-block prototypes and their sparse graph ports.
use crate::{FrameInput, assets::effect_contract};
use ballance_host::{
    action::{BlockContext as HostContext, ParameterStore, Signals},
    binding::Operands,
};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
};

#[derive(Clone)]
pub(super) struct Ports(BTreeMap<u32, bool>);
impl FromIterator<(u32, bool)> for Ports {
    fn from_iter<I: IntoIterator<Item = (u32, bool)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}
impl Deref for Ports {
    type Target = BTreeMap<u32, bool>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl DerefMut for Ports {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Signals for Ports {
    fn active(&self, id: u32) -> bool {
        self.0[&id]
    }
    fn set(&mut self, id: u32, active: bool) {
        self.0.insert(id, active);
    }
}
pub struct BlockContext<'a> {
    call: HostContext<'a>,
    prototype: Option<([u32; 2], u32)>,
}
impl<'a> BlockContext<'a> {
    pub(super) fn authored(
        node: u32,
        behavior: &'a Operands,
        prototype: Option<([u32; 2], u32)>,
        input: &'a dyn FrameInput,
        parameters: &'a mut ParameterStore,
        ports: &'a mut Ports,
    ) -> Self {
        let effect = prototype.and_then(|(id, version)| effect_contract::identify(id, version));
        Self {
            call: HostContext::new(node, behavior, effect, input, parameters, ports),
            prototype,
        }
    }
    pub fn set_output(
        &mut self,
        slot: usize,
        value: crate::assets::parameter::Value,
    ) -> crate::Result<()> {
        self.call.set_output(slot, value)
    }
    pub fn set_local(
        &mut self,
        slot: usize,
        value: crate::assets::parameter::Value,
    ) -> crate::Result<()> {
        self.call.set_local(slot, value)
    }
    pub fn prototype(&self) -> Option<[u32; 2]> {
        self.prototype.map(|(guid, _)| guid)
    }
    pub fn version(&self) -> Option<u32> {
        self.prototype.map(|(_, version)| version)
    }
}
impl<'a> Deref for BlockContext<'a> {
    type Target = HostContext<'a>;
    fn deref(&self) -> &Self::Target {
        &self.call
    }
}
impl DerefMut for BlockContext<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.call
    }
}
