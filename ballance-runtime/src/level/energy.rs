//! Ballance score, life and clock rules.

use serde::{Deserialize, Serialize};

/// Bindings to the game's clock, countdown settings and score. The elapsed time
/// and the deadline are also visible to initialization and pause/resume logic.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Countdown {
    pub elapsed: u32,
    pub deadline: u32,
    pub interval: u32,
    pub table: u32,
    pub points: u32,
}

pub fn deadline_reached(elapsed_ms: f32, deadline_ms: f32) -> bool {
    (elapsed_ms - deadline_ms) >= 0.0
}

use crate::Result;
use ballance_host::{
    assets::parameter::Value,
    scene::parameters::ParameterView,
};

pub(crate) fn read_interval(parameters: &ParameterView<'_>, def: &Countdown) -> Result<f32> {
    parameters.read_with(def.interval, time)
}

fn time(value: &Value) -> Result<f32> {
    value.as_word().map(f32::from_bits)
}
