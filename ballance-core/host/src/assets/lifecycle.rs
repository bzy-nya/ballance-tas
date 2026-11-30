//! Scene activation flags and object dependency policies.
use crate::{Error, Result};
use std::collections::BTreeMap;

pub const START_ACTIVATE: u32 = 1;
pub const ACTIVE: u32 = 8;
pub const START_DEACTIVATE: u32 = 0x10;
pub const START_LEAVE: u32 = 0x20;
pub const START_RESET: u32 = 0x40;
pub const INTERNAL_IC: u32 = 0x80;
#[derive(Debug, Clone, Default)]
pub struct SavedScene {
    pub descriptors: BTreeMap<u32, u32>,
    pub settings: Option<[u32; 9]>,
    pub environment: u32,
    pub level: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Dependencies {
    None,
    Full,
    Custom(BTreeMap<u32, u32>),
}
impl Dependencies {
    pub fn decode(value: &super::parameter::Value) -> Result<Self> {
        if let super::parameter::StoredValue::LoadPolicy(policy) = &value.stored {
            return Ok(policy.clone());
        }
        Err(Error("expected a load policy parameter".into()))
    }
    pub fn mask(&self, class: u32) -> u32 {
        match self {
            Self::None => 0,
            Self::Full => 0xffff,
            Self::Custom(entries) => entries.get(&class).copied().unwrap_or(match class {
                1 | 11 | 19 => 1,
                33 => 6,
                27 | 52 => 2,
                _ => 0,
            }),
        }
    }
}
