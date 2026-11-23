//! Bind native mechanism effects to the live host's ports, input and scene.
use super::RuntimeContext;
use crate::{
    Error, Result,
    assets::parameter::{FLOAT, VECTOR, Value},
    behavior::{BlockContext, BlockResult},
};
use ballance_runtime::{
    DistanceRule, KeyTransition, Proximity, delay, key_transition, machines::Action,
};
use serde::Serialize;

#[derive(Debug, Default, Serialize)]
pub struct GameplayRuntimeStats {
    pub key_polls: u64,
    pub key_wakes: u64,
    pub bound_key_polls: u64,
    pub message_checks: u64,
    pub message_wakes: u64,
    pub music_fade_batches: u64,
    pub music_fade_tracks: u64,
    pub depth_scan_polls: u64,
    pub depth_scan_hits: u64,
    pub ball_scan_polls: u64,
    pub ball_scan_hits: u64,
    pub delay_polls: u64,
    pub energy_polls: u64,
    pub energy_frames: u64,
    pub energy_deductions: u64,
    pub energy_point_awards: u64,
    pub energy_life_grants: u64,
    pub energy_life_losses: u64,
    pub reward_frames: u64,
    pub reward_position_updates: u64,
    pub reward_direct_frames: u64,
    pub reward_piece_hits: u64,
    pub level_assembly_operations: u64,
    pub level_layout_operations: u64,
    pub proximity_polls: u64,
    pub proximity_samples: u64,
    pub proximity_wakes: u64,
}

pub(crate) fn execute_mechanism(
    stats: &mut GameplayRuntimeStats,
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    let result = match c.action() {
        Some(Action::KeyTransition) => {
            let (result, woke, bound) = key(c)?;
            stats.key_wakes += u64::from(woke);
            stats.key_polls += 1;
            stats.bound_key_polls += u64::from(bound);
            result
        }
        Some(Action::ProximitySample) => {
            let (result, sampled, woke) = proximity(c, r)?;
            stats.proximity_wakes += u64::from(woke);
            stats.proximity_polls += 1;
            stats.proximity_samples += u64::from(sampled);
            result
        }
        Some(Action::Timer) => {
            let result = timing_gate(c)?;
            stats.delay_polls += 1;
            result
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

fn timing_gate(c: &mut BlockContext<'_>) -> Result<BlockResult> {
    let channel = c.output_value(0)?.guid;
    if c.input_active(0)? {
        c.consume_input(0)?;
        c.set_output(0, Value::word(channel, 0))?;
    }
    let duration = f32::from_bits(c.input_value(0)?.as_word()?);
    let elapsed = f32::from_bits(c.output_value(0)?.as_word()?);
    let next = delay(elapsed, duration, c.input.delta_millis())
        .ok_or_else(|| Error("non-finite delayer time".into()))?;
    c.set_output(0, Value::real(channel, next.elapsed_ms))?;
    if next.complete {
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    } else {
        Ok(BlockResult::ActivateNextFrame)
    }
}

fn key(c: &mut BlockContext<'_>) -> Result<(BlockResult, bool, bool)> {
    if c.input_active(1)? {
        c.consume_input(1)?;
        return Ok((BlockResult::Done, true, false));
    }
    let &output = c
        .behavior
        .output_parameters
        .first()
        .ok_or_else(|| Error("output parameter slot outside block".into()))?;
    let restart = c.input_active(0)?;
    if restart {
        c.consume_input(0)?;
        c.parameters.write_boolean(output, false)?;
    }
    let old = c.parameters.read_with(output, Value::boolean)?;
    let (held, bound) = if let Some(keys) = c
        .parameters
        .bound_keys(c.node, &c.behavior.input_parameters)
    {
        (keys.iter().all(|&scan| c.input.key_held(scan)), true)
    } else {
        let mut held = true;
        for slot in 0..c.behavior.input_parameters.len() {
            let scan = u8::try_from(c.input_with(slot, Value::as_word)?)
                .map_err(|_| Error("key outside CK scan-code range".into()))?;
            if !c.input.key_held(scan) {
                held = false;
                break;
            }
        }
        (held, false)
    };
    let transition = key_transition(old, held, restart);
    match transition {
        KeyTransition::Pressed => c.activate_output(0)?,
        KeyTransition::Released => c.activate_output(1)?,
        KeyTransition::Held => (),
    }
    c.parameters.write_boolean(output, held)?;
    Ok((
        BlockResult::ActivateNextFrame,
        restart || transition != KeyTransition::Held,
        bound,
    ))
}

fn proximity(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<(BlockResult, bool, bool)> {
    if c.input_active(1)? {
        c.consume_input(1)?;
        return Ok((BlockResult::Done, false, true));
    }
    let restart = c.input_active(0)?;
    if restart {
        c.consume_input(0)?;
        c.set_local(0, Value::integer(2))?;
    }
    let delay = c.local_with(1, Value::as_int)?;
    let remaining = delay.wrapping_sub(1);
    if remaining > 0 {
        c.set_local(1, Value::integer(remaining))?;
        return Ok((BlockResult::ActivateNextFrame, false, restart));
    }
    let mut proximity = Proximity::new(c.local_with(0, Value::as_int)?, delay, restart);
    let object = |slot| -> Result<u32> {
        c.input_value(slot)?
            .object_id()?
            .ok_or_else(|| Error("null proximity object".into()))
    };
    let threshold = c.input_value(0)?.float()?;
    let (a, b) = (object(1)?, object(2)?);
    let barycenter = c.input_value(3)?.boolean()?;
    let a = r.object_position(a, barycenter)?;
    let b = r.object_position(b, barycenter)?;
    let rule = DistanceRule {
        threshold,
        axes: c.local_value(3)?.as_word()?,
        min_distance: c.input_value(4)?.float()?,
        max_distance: c.input_value(5)?.float()?,
        min_delay: c.input_value(6)?.as_int()?,
        max_delay: c.input_value(7)?.as_int()?,
        squared: c.local_value(4)?.boolean()?,
    };
    let sample = proximity.sample(a, b, rule);
    c.set_output(0, Value::real(FLOAT, sample.distance))?;
    if c.behavior.output_parameters.len() > 1 {
        c.set_output(1, Value::floats(VECTOR, sample.offset))?;
    }
    c.set_local(1, Value::integer(proximity.delay))?;
    c.set_local(0, Value::integer(i32::from(sample.inside)))?;
    if let Some(port) = sample.trigger.port(c.local_value(2)?.as_word()?) {
        c.activate_output(port)?;
    }
    Ok((BlockResult::ActivateNextFrame, true, true))
}
