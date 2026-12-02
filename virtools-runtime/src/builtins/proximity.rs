//! Toolbox distance monitor, including its distance-dependent sampling cadence.
use crate::{
    Error, Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
pub(super) fn execute(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
    if c.input_active(1)? {
        c.consume_input(1)?;
        return Ok(BlockResult::Done);
    }
    if c.input_active(0)? {
        c.consume_input(0)?;
        c.set_local(0, Value::integer(2))?;
    }
    let mut delay = c.local_value(1)?.as_int()?.wrapping_sub(1);
    if delay > 0 {
        c.set_local(1, Value::integer(delay))?;
        return Ok(BlockResult::ActivateNextFrame);
    }
    let mut distance = c.input_value(0)?.float()?;
    let a = c
        .input_value(1)?
        .object_id()?
        .ok_or_else(|| Error("null proximity object A".into()))?;
    let b = c
        .input_value(2)?
        .object_id()?
        .ok_or_else(|| Error("null proximity object B".into()))?;
    let barycenter = c.input_value(3)?.boolean()?;
    let (a, b) = (
        r.object_position(a, barycenter)?,
        r.object_position(b, barycenter)?,
    );
    let axes = c.local_value(3)?.as_word()?;
    let mut vector = [0.0; 3];
    let mut current = 0.0;
    for i in (0..3).rev() {
        if axes & (1 << i) != 0 {
            vector[i] = b[i] - a[i];
            current += vector[i] * vector[i];
        }
    }
    let mut min = c.input_value(4)?.float()?;
    let mut max = c.input_value(5)?.float()?;
    let min_delay = c.input_value(6)?.as_int()?;
    let max_delay = c.input_value(7)?.as_int()?;
    if c.local_value(4)?.boolean()? {
        distance *= distance;
        min *= min;
        max *= max;
    } else {
        current = current.powf(0.5);
    }
    c.set_output(0, Value::real(FLOAT, current))?;
    if c.behavior.output_parameters.len() > 1 {
        c.set_output(1, Value::floats(VECTOR, vector))?;
    }
    delay = if current < max {
        if current > min {
            min_delay.wrapping_add(
                (f64::from(current - min) / f64::from(max - min)
                    * f64::from(max_delay.wrapping_sub(min_delay))) as i32,
            )
        } else {
            min_delay
        }
    } else {
        max_delay
    };
    c.set_local(1, Value::integer(delay.max(1)))?;
    let previous = c.local_value(0)?.as_int()?;
    let inside = current < distance;
    let activation = if inside {
        if previous == 0 || previous == 2 { 4 } else { 1 }
    } else if previous == 1 || previous == 2 {
        8
    } else {
        2
    };
    c.set_local(0, Value::integer(i32::from(inside)))?;
    let outputs = c.local_value(2)?.as_word()?;
    let mut slot = 0;
    for i in 0..4 {
        if outputs & (1 << i) != 0 {
            if activation & (1 << i) != 0 {
                c.activate_output(slot)?;
            }
            slot += 1;
        }
    }
    Ok(BlockResult::ActivateNextFrame)
}
