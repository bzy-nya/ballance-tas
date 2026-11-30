//! Named entries and parameter bindings shared by original and compiled scenes.
use crate::{
    Error, Result,
    assets::{parameter::Parameter, scene::SceneResource},
};
use std::collections::BTreeSet;
pub struct Query<'a> {
    pub resource: &'a SceneResource,
}
impl<'a> Query<'a> {
    pub fn new(resource: &'a SceneResource) -> Self {
        Self { resource }
    }
    pub fn name(&self, id: u32) -> Result<&[u8]> {
        self.resource
            .objects
            .get(id as usize)
            .map(|o| o.name.as_slice())
            .ok_or_else(|| Error("query object outside resource".into()))
    }
    pub fn unique(&self, ids: impl IntoIterator<Item = u32>, description: &str) -> Result<u32> {
        let ids: BTreeSet<_> = ids.into_iter().collect();
        if ids.len() != 1 {
            return Err(Error(format!(
                "expected one {description}, found {}",
                ids.len()
            )));
        }
        Ok(*ids.first().unwrap())
    }
    pub fn script(&self, name: &[u8]) -> Result<u32> {
        self.unique(
            self.resource
                .owners
                .values()
                .flat_map(|o| o.scripts.iter().copied())
                .filter(|&id| self.name(id).is_ok_and(|n| n == name)),
            &format!("attached script {}", String::from_utf8_lossy(name)),
        )
    }
    pub fn source(&self, mut id: u32) -> Result<u32> {
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(id) {
                return Err(Error("query encountered cyclic parameter source".into()));
            }
            match self.resource.parameters.entries.get(&id) {
                Some(Parameter::Input {
                    source: Some(s), ..
                }) => id = *s,
                Some(Parameter::Data { .. }) | Some(Parameter::Owner) => return Ok(id),
                _ => return Err(Error(format!("parameter {id} has no real source"))),
            }
        }
    }
    pub fn input_source(&self, node: u32, slot: usize) -> Result<u32> {
        self.source(
            *self
                .resource
                .operands(node)
                .ok_or_else(|| Error("query target has no operands".into()))?
                .input_parameters
                .get(slot)
                .ok_or_else(|| Error("query input slot outside behavior".into()))?,
        )
    }
}
