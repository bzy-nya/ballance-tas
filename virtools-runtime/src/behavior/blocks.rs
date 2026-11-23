//! Rust adaptation of logic/keyboard functions from doyaGu/CKBuildingBlocks
//! 6876da735ece8e7953b1c57df8002fcc7d9dce85 (Apache-2.0). Changed to checked
//! Rust values and file indices; source and upstream license: third-party/README.md.
//! Physics, rendering, object loading and other unknown blocks remain errors.

use super::{BlockContext, BlockResult, BlockRunner};
use crate::assets::parameter::{BOOL, COMP_OPERATOR, INT, Parameter, STRING, StoredValue, Value};
use crate::behavior::Dispatch;
use crate::{Error, Result};
use ballance_runtime::effect::Effect;

#[derive(Debug, Default)]
pub struct BasicBlocks;
impl BasicBlocks {
    pub fn supports(guid: crate::assets::parameter::Guid, version: u32) -> bool {
        matches!(
            (guid, version),
            (
                [0x17d66d26, 0x726b7dec]
                    | [0x302561c4, 0x0d282980]
                    | [0xeb506901, 0x984afccc]
                    | [0x15151652, 0xaeefffd5]
                    | [0x63eb2b0c, 0x27e2767e]
                    | [0x1af2274b, 0x6b8c1524]
                    | [0x55bc3115, 0x1dfe1e40]
                    | [0x655e6af4, 0x08c0596f]
                    | [0xd02d67dd, 0x10211fdd]
                    | [0xc044a999, 0xfdfefaf7],
                0x10000
            ) | (
                [0x42530844, 0x257b6053] | [0x998f000f, 0xf000f899],
                0x10000 | 0x20000
            ) | ([0x15d472a5, 0x3bea409f] | [0x2d5d6d01, 0x6a353eb0], 0x20000)
        )
    }
}

impl BlockRunner for BasicBlocks {
    fn execute(&mut self, context: &mut BlockContext<'_>) -> Result<BlockResult> {
        let guid = context
            .behavior
            .prototype
            .ok_or_else(|| Error("missing block prototype".into()))?;
        let version = context.behavior.version.unwrap_or(0);
        match context.dispatch() {
            Dispatch::Native(Effect::Threshold)
            | Dispatch::Legacy([0x655e6af4, 0x08c0596f], 0x10000) => {
                context.consume_input(0)?;
                let x = f32::from_bits(context.input_value(0)?.as_word()?);
                let min = f32::from_bits(context.input_value(1)?.as_word()?);
                // The native order matters for reversed bounds and NaNs. The
                // maximum input is not read at all when the minimum wins.
                let (result, port) = if x < min {
                    (min, 0)
                } else {
                    let max = f32::from_bits(context.input_value(2)?.as_word()?);
                    if x > max { (max, 1) } else { (x, 2) }
                };
                context.set_output(0, Value::real(context.output_value(0)?.guid, result))?;
                context.activate_output(port)?;
            }
            Dispatch::Native(Effect::MiniCalculator)
            | Dispatch::Legacy([0x55bc3115, 0x1dfe1e40], 0x10000) => {
                // Mini Calculator accepts a legacy string (first character)
                // or CK_BINARYOPERATOR's 1-based enum. Read/write float bits
                // directly: derived float types and IEEE exceptional results
                // must survive, rather than going through finite-only float().
                let pin =
                    *context.behavior.input_parameters.first().ok_or_else(|| {
                        Error("Mini Calculator requires an operator input".into())
                    })?;
                let string_operator = matches!(
                    context.parameters.definition(pin)?,
                    Parameter::Input { guid: STRING, .. }
                );
                let operator = if string_operator {
                    match context.input_value(0)?.string()?.first() {
                        Some(b'+') => 1,
                        Some(b'-') => 2,
                        Some(b'*') => 3,
                        Some(b'/') => 4,
                        _ => return Err(Error("invalid Mini Calculator operator".into())),
                    }
                } else {
                    context
                        .optional_input_value(0)?
                        .map(|v| v.as_word())
                        .transpose()?
                        .unwrap_or(1)
                };
                let a = f32::from_bits(context.input_value(1)?.as_word()?);
                let b = f32::from_bits(context.input_value(2)?.as_word()?);
                let result = match operator {
                    1 => a + b,
                    2 => a - b,
                    3 => a * b,
                    4 => a / b,
                    // Upstream leaves x uninitialized for an invalid operator.
                    // Reject that undefined case instead of inventing a value.
                    _ => return Err(Error("invalid Mini Calculator operator".into())),
                };
                context.set_output(0, Value::real(context.output_value(0)?.guid, result))?;
                context.consume_input(0)?;
                context.activate_output(0)?;
            }
            Dispatch::Native(Effect::WaitForAll)
            | Dispatch::Legacy([0xc044a999, 0xfdfefaf7], 0x10000) => {
                for slot in 0..context.behavior.input_ports.len() {
                    if !context.input_active(slot)? {
                        return Ok(BlockResult::ActivateNextFrame);
                    }
                }
                for slot in 0..context.behavior.input_ports.len() {
                    context.consume_input(slot)?;
                }
                context.activate_output(0)?;
            }
            Dispatch::Native(Effect::BinaryMemory)
            | Dispatch::Legacy([0xd02d67dd, 0x10211fdd], 0x10000) => {
                let first = context.input_active(0)?;
                let slot = usize::from(!first);
                context.consume_input(slot)?;
                context.activate_output(slot)?;
                context.set_output(0, Value::truth(first))?;
            }
            Dispatch::Native(Effect::CounterV1 | Effect::CounterV2)
            | Dispatch::Legacy([0x998f000f, 0xf000f899], 0x10000 | 0x20000) => {
                let count = context.input_value(0)?.as_int()?;
                let start = context.input_value(1)?.as_int()?;
                let step = context.input_value(2)?.as_int()?;
                if version == 0x20000 {
                    let step = if step == 0 { 1 } else { step };
                    let value = if context.input_active(0)? {
                        context.consume_input(0)?;
                        start
                    } else {
                        context.consume_input(1)?;
                        context.output_value(0)?.as_int()?.wrapping_add(step)
                    };
                    context.set_output(0, Value::integer(value))?;
                    let current = value
                        .wrapping_sub(start)
                        .checked_div(step)
                        .ok_or_else(|| Error("counter division fault".into()))?;
                    context.activate_output(usize::from(current < count))?;
                } else {
                    let value = if context.input_active(0)? {
                        context.consume_input(0)?;
                        start
                    } else {
                        context.consume_input(1)?;
                        context.output_value(0)?.as_int()?.wrapping_add(step)
                    };
                    let finished = if step > 0 {
                        value > count.wrapping_add(start.wrapping_sub(1))
                    } else {
                        start.wrapping_sub(value) >= count.wrapping_mul(step.wrapping_neg())
                    };
                    if !finished {
                        context.set_output(0, Value::integer(value))?;
                    }
                    context.activate_output(usize::from(!finished))?;
                }
            }
            Dispatch::Native(Effect::Op) | Dispatch::Legacy([0x2d5d6d01, 0x6a353eb0], 0x20000) => {
                let operation = [
                    context.local_with(1, Value::as_word)?,
                    context.local_with(2, Value::as_word)?,
                ];
                let result = if let Some(bound) =
                    context.arithmetic.filter(|op| op.guid == operation)
                {
                    let operand = |slot| {
                        context
                            .optional_input_with(slot, |value| Ok((value.guid, value.as_word())))
                            .map(|value| value.unwrap_or((INT, Ok(0))))
                    };
                    let (a, b) = (operand(0)?, operand(1)?);
                    bound.calculation.evaluate_words(a, b, bound.target)?
                } else {
                    let a = context
                        .optional_input_value(0)?
                        .unwrap_or_else(|| Value::integer(0));
                    let b = context
                        .optional_input_value(1)?
                        .unwrap_or_else(|| Value::integer(0));
                    let old = context.output_value(0)?;
                    context
                        .parameters
                        .evaluate(operation, &a, &b, old.guid)?
                        .unwrap_or(old)
                };
                context.set_output(0, result)?;
                context.consume_input(0)?;
                context.activate_output(0)?;
            }
            Dispatch::Native(Effect::Test)
            | Dispatch::Legacy([0x17d66d26, 0x726b7dec], 0x10000) => {
                context.consume_input(0)?;
                let operator = context.input_value(0)?;
                if operator.guid != COMP_OPERATOR {
                    return Err(Error("Test requires a comparison operator".into()));
                }
                let operator = word(&operator)? as i32;
                // Upstream activates no output for zero/negative operators.
                if operator > 0 {
                    let left = context.input_value(1)?;
                    let right = context.input_value(2)?;
                    let result = if left.guid == STRING && right.guid == STRING {
                        let ordering = left
                            .string()?
                            .to_ascii_lowercase()
                            .cmp(&right.string()?.to_ascii_lowercase());
                        use std::cmp::Ordering::*;
                        match operator {
                            1 => ordering == Equal,
                            2 => ordering != Equal,
                            3 => ordering == Less,
                            4 => ordering != Greater,
                            5 => ordering == Greater,
                            6 => ordering != Less,
                            _ => return Err(Error("Test operator outside 1..=6".into())),
                        }
                    } else {
                        let a = test_number(&left)?;
                        let b = test_number(&right)?;
                        match operator {
                            1 => a == b,
                            2 => a != b,
                            3 => a < b,
                            4 => a <= b,
                            5 => a > b,
                            6 => a >= b,
                            _ => return Err(Error("Test operator outside 1..=6".into())),
                        }
                    };
                    context.activate_output(usize::from(!result))?;
                }
            }
            Dispatch::Native(Effect::Nop) | Dispatch::Legacy([0x302561c4, 0x0d282980], 0x10000) => {
                for slot in 0..context.behavior.input_ports.len() {
                    context.consume_input(slot)?;
                }
                for slot in 0..context.behavior.output_ports.len() {
                    context.activate_output(slot)?;
                }
            }
            Dispatch::Native(Effect::BinarySwitch)
            | Dispatch::Legacy([0xeb506901, 0x984afccc], 0x10000) => {
                context.consume_input(0)?;
                let condition = context.input_value(0)?.as_word()? != 0;
                context.activate_output(usize::from(!condition))?;
            }
            Dispatch::Native(Effect::Identity)
            | Dispatch::Legacy([0x15151652, 0xaeefffd5], 0x10000) => {
                for slot in 0..context.behavior.input_parameters.len() {
                    let value = context.input_value(slot)?.clone();
                    context.set_output(slot, value)?;
                }
                context.consume_input(0)?;
                context.activate_output(0)?;
            }
            Dispatch::Native(Effect::ParameterSelector)
            | Dispatch::Legacy([0x63eb2b0c, 0x27e2767e], 0x10000) => {
                for slot in 0..context.behavior.input_ports.len() {
                    if context.input_active(slot)? {
                        context.consume_input(slot)?;
                        let value = context.input_value(slot)?.clone();
                        context.set_output(0, value)?;
                        break;
                    }
                }
                context.activate_output(0)?;
            }
            Dispatch::Native(Effect::Sequencer)
            | Dispatch::Legacy([0x42530844, 0x257b6053], 0x20000) => {
                if context.input_active(1)? {
                    context.consume_input(1)?;
                    let current = word(&context.output_value(0)?)? as i32;
                    let next = current.wrapping_add(1);
                    let next = if next >= context.behavior.output_ports.len() as i32 - 1 {
                        0
                    } else {
                        next
                    };
                    set_output_word(context, 0, next as u32)?;
                    context.activate_output(
                        usize::try_from(next + 1)
                            .map_err(|_| Error("negative sequencer slot".into()))?,
                    )?;
                }
                if context.input_active(0)? {
                    context.consume_input(0)?;
                    set_output_word(context, 0, u32::MAX)?;
                    context.activate_output(0)?;
                }
            }
            Dispatch::Legacy([0x42530844, 0x257b6053], 0x10000) => {
                let local = *context
                    .behavior
                    .local_parameters
                    .first()
                    .ok_or_else(|| Error("missing sequencer local".into()))?;
                if context.input_active(0)? {
                    context.consume_input(0)?;
                    let mut value = context.parameters.read(local)?.clone();
                    let current = word(&value)? as i32;
                    context.activate_output(
                        usize::try_from(current)
                            .map_err(|_| Error("negative sequencer slot".into()))?,
                    )?;
                    let next = current.wrapping_add(1);
                    let next = if next >= context.behavior.output_ports.len() as i32 {
                        0
                    } else {
                        next
                    };
                    value.stored = StoredValue::Bytes(next.to_le_bytes().to_vec());
                    context.parameters.write(local, value)?;
                }
                if context.input_active(1)? {
                    context.consume_input(1)?;
                    let mut value = context.parameters.read(local)?.clone();
                    value.stored = StoredValue::Bytes(1_i32.to_le_bytes().to_vec());
                    context.parameters.write(local, value)?;
                    context.activate_output(0)?;
                }
            }
            Dispatch::Native(Effect::KeyEvent)
            | Dispatch::Legacy([0x1af2274b, 0x6b8c1524], 0x10000) => {
                // Off has priority and deliberately leaves the Key State value
                // unchanged. IsKeyDown uses held, not the TAS release flag.
                if context.input_active(1)? {
                    context.consume_input(1)?;
                    return Ok(BlockResult::Done);
                }
                if context.input_active(0)? {
                    context.consume_input(0)?;
                    set_output_word(context, 0, 0)?;
                }
                let old = context.output_value(0)?.boolean()?;
                let mut pressed = true;
                for slot in 0..context.behavior.input_parameters.len() {
                    let scan = u8::try_from(word(&context.input_value(slot)?)?)
                        .map_err(|_| Error("key outside CK scan-code range".into()))?;
                    if !context.input.key_held(scan) {
                        pressed = false;
                        break;
                    }
                }
                if old && !pressed {
                    context.activate_output(1)?;
                } else if !old && pressed {
                    context.activate_output(0)?;
                }
                if context.output_value(0)?.guid != BOOL {
                    return Err(Error("Key Event output is not boolean".into()));
                }
                set_output_word(context, 0, u32::from(pressed))?;
                return Ok(BlockResult::ActivateNextFrame);
            }
            Dispatch::Native(Effect::Delayer)
            | Dispatch::Legacy([0x15d472a5, 0x3bea409f], 0x20000) => {
                if context.input_active(0)? {
                    context.consume_input(0)?;
                    set_output_word(context, 0, 0)?;
                }
                // CKPGUID_TIME is a float in milliseconds, distinct from FLOAT.
                let max = f32::from_bits(word(&context.input_value(0)?)?);
                let old = f32::from_bits(word(&context.output_value(0)?)?);
                let elapsed = old + context.input.delta_millis();
                if !max.is_finite() || !elapsed.is_finite() {
                    return Err(Error("non-finite delayer time".into()));
                }
                set_output_word(context, 0, elapsed.to_bits())?;
                if elapsed >= max {
                    context.activate_output(0)?;
                } else {
                    return Ok(BlockResult::ActivateNextFrame);
                }
            }
            _ => {
                return Err(Error(format!(
                    "unsupported building block {:08x}:{:08x} version {version:#x}",
                    guid[0], guid[1]
                )));
            }
        }
        Ok(BlockResult::Done)
    }
}

pub(super) fn word(value: &Value) -> Result<u32> {
    let StoredValue::Bytes(bytes) = &value.stored else {
        return Err(Error("block requires a four-byte parameter".into()));
    };
    Ok(u32::from_le_bytes(bytes.as_slice().try_into().map_err(
        |_| Error("block parameter is not four bytes".into()),
    )?))
}
fn test_number(value: &Value) -> Result<f32> {
    match value.guid {
        guid if crate::value::float_type(guid) => value.as_word().map(f32::from_bits),
        BOOL => Ok(f32::from(value.boolean()?)),
        _ => value.as_word().map(|word| (word as i32) as f32),
    }
}
fn set_output_word(context: &mut BlockContext<'_>, slot: usize, word: u32) -> Result<()> {
    let mut value = context.output_value(slot)?.clone();
    value.stored = StoredValue::Bytes(word.to_le_bytes().to_vec());
    context.set_output(slot, value)
}
