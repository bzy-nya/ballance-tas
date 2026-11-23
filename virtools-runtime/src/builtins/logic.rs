use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
use ballance_runtime::effect::Effect;
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    match c.dispatch() {
        Dispatch::Native(Effect::Counter) | Dispatch::Legacy([0x750f20fc, 0x3741186d], 0x10000) => {
            let mut start = c.input_value(0)?.as_int()?;
            let min = c.input_value(1)?.as_int()?;
            let max = c.input_value(2)?.as_int()?;
            let mut count = c.local_value(0)?.as_int()?;
            // TT_Toolbox_RT.dll checks Start up front and handles each
            // active input in order: initialize, increment, then decrement.
            if start < min || start > max {
                start = min;
                r.scene.borrow_mut().diagnostics.push((
                    r.resource.into(),
                    c.node,
                    b"TT_Counter: Start value invalid!".to_vec(),
                ));
            }
            if c.input_active(0)? {
                c.consume_input(0)?;
                count = start;
                c.activate_output(0)?;
            }
            if c.input_active(1)? {
                c.consume_input(1)?;
                count = count.wrapping_add(1);
                if count > max {
                    count = min;
                }
                c.activate_output(1)?;
            }
            if c.input_active(2)? {
                c.consume_input(2)?;
                count = count.wrapping_sub(1);
                if count < min {
                    count = max;
                }
                c.activate_output(2)?;
            }
            c.set_output(0, Value::integer(count))?;
            c.set_local(0, Value::integer(count))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::LoadString)
        | Dispatch::Legacy([0x391555d6, 0x42f2500e], 0x10000) => {
            c.consume_input(0)?;
            let file = c.input_value(0)?.string()?.to_vec();
            let bytes = r.scene.borrow().system.file(&file);
            if let Some(bytes) = bytes {
                // The Win32 block uses fopen("r"): CRLF is translated and
                // Ctrl-Z terminates text input. Keep the original byte encoding.
                let mut text = Vec::with_capacity(bytes.len());
                let mut i = 0;
                while i < bytes.len() && bytes[i] != 0x1a {
                    if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    text.push(bytes[i]);
                    i += 1;
                }
                c.set_output(0, Value::text(text))?;
                c.activate_output(0)?;
            } else {
                c.activate_output(1)?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::PerSecond)
        | Dispatch::Legacy([0x448e54ce, 0x75a655c5], 0x10000) => {
            let delta = c.input.delta_millis() * 0.001;
            for slot in 0..c.behavior.output_parameters.len() {
                if let Some(input) = c.optional_input_value(slot)? {
                    let guid = c.output_value(slot)?.guid;
                    c.set_output(
                        slot,
                        Value::floats(
                            guid,
                            input.float_values()?.into_iter().map(|value| value * delta),
                        ),
                    )?;
                }
            }
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        // TT_SplitString uses the same nonempty substring walk as Split String
        // (retail TT_Toolbox_RT 0x10012220); its GUID is a separate prototype.
        Dispatch::Native(Effect::ScanString | Effect::SplitString)
        | Dispatch::Legacy([0x4afa2f11, 0x034872e2] | [0x5ae74e2f, 0x799c49b5], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(text) = c.optional_input_value(0)? else {
                return Ok(Some(BlockResult::Done));
            };
            let text = text.string()?;
            let delimiter = c.optional_input_value(1)?;
            let delimiter = delimiter
                .as_ref()
                .map(Value::string)
                .transpose()?
                .filter(|s| !s.is_empty())
                .unwrap_or(b" ");
            let mut remaining = text;
            let mut elements = 0;
            while let Some(position) = remaining
                .windows(delimiter.len())
                .position(|s| s == delimiter)
            {
                if position != 0 {
                    elements += 1;
                    if elements >= c.behavior.output_parameters.len() {
                        break;
                    }
                    let guid = c.output_value(elements)?.guid;
                    c.set_output(
                        elements,
                        crate::value::convert(&Value::text(&remaining[..position]), guid)?,
                    )?;
                }
                remaining = &remaining[position + delimiter.len()..];
            }
            if !remaining.is_empty() {
                elements += 1;
                if elements >= c.behavior.output_parameters.len() {
                    return Ok(Some(BlockResult::Done));
                }
                let guid = c.output_value(elements)?.guid;
                c.set_output(
                    elements,
                    crate::value::convert(&Value::text(remaining), guid)?,
                )?;
            }
            c.set_output(0, Value::word(c.output_value(0)?.guid, elements as u32))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::ObjectsWithAttributeIterator)
        | Dispatch::Legacy([0x6bc1494c, 0x0c816ad3], 0x10000) => {
            let value = c.input_value(0)?;
            let index = match value.stored {
                StoredValue::Manager { index, .. } => index,
                _ => value.as_int()?,
            };
            let name = usize::try_from(index)
                .ok()
                .and_then(|index| {
                    r.scene.borrow().resources[r.resource]
                        .source
                        .attribute_types
                        .get(index)
                        .cloned()
                })
                .flatten()
                .map(|kind| kind.name);
            let mut index = c.local_value(0)?.as_int()?;
            if c.input_active(0)? {
                c.consume_input(0)?;
                index = 0;
            } else {
                c.consume_input(1)?;
                index = index.wrapping_add(1);
            }
            let next = name.and_then(|name| {
                r.scene
                    .borrow()
                    .objects()
                    .filter(|o| o.attributes.contains_key(&name))
                    .nth(index as usize)
                    .map(|o| (o.id, o.attributes[&name]))
            });
            if let Some((id, parameter)) = next {
                c.set_output(0, Value::object(c.output_value(0)?.guid, Some(id)))?;
                c.set_local(0, Value::integer(index))?;
                if let Some(parameter) = parameter
                    && c.behavior.output_parameters.len() > 1
                {
                    c.set_output(
                        1,
                        crate::value::convert(
                            &r.parameters.read(parameter)?,
                            c.output_value(1)?.guid,
                        )?,
                    )?;
                }
                c.activate_output(1)?;
            } else {
                c.activate_output(0)?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::Timer) | Dispatch::Legacy([0x6ac67901, 0x7d2a6059], 0x10000) => {
            let mut scene = r.scene.borrow_mut();
            let timer = &mut scene.toolbox_timer;
            if c.input_active(0)? {
                *timer = Default::default();
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            if c.input_active(1)? {
                timer.running = false;
                c.consume_input(1)?;
                c.activate_output(1)?;
                return Ok(Some(BlockResult::ActivateNextFrame));
            }
            if c.input_active(2)? {
                timer.running = true;
                c.consume_input(2)?;
                c.activate_output(2)?;
                return Ok(Some(BlockResult::ActivateNextFrame));
            }
            if c.input_active(3)? {
                *timer = Default::default();
                c.consume_input(3)?;
                c.activate_output(3)?;
                return Ok(Some(BlockResult::Done));
            }
            let elapsed = timer.elapsed_ms + c.input.delta_millis();
            if timer.running {
                timer.elapsed_ms += c.input.delta_millis();
            }
            c.set_output(0, Value::real(c.output_value(0)?.guid, elapsed))?;
            return Ok(Some(BlockResult::ActivateNextFrame));
        }
        Dispatch::Native(Effect::StreamingEvent)
        | Dispatch::Legacy([0x1f0b52bf, 0x4c3342dd], 0x10000 | 0x20000) => {
            let modern = c.behavior.version == Some(0x20000);
            let mut previous = if modern {
                c.local_value(0)?.as_word()?
            } else {
                c.output_value(0)?.as_word()?
            };
            for slot in 0..c.behavior.input_ports.len() {
                let mask = 1u32.wrapping_shl(slot as u32);
                if c.input_active(slot)? {
                    c.consume_input(slot)?;
                    if if modern {
                        previous & mask == 0
                    } else {
                        previous != slot as u32
                    } {
                        if modern {
                            previous |= mask;
                        } else {
                            previous = slot as u32;
                        }
                        c.set_output(0, Value::integer(slot as i32))?;
                        c.activate_output(slot)?;
                        if !modern {
                            break;
                        }
                    }
                } else if modern {
                    previous &= !mask;
                }
            }
            if modern {
                c.set_local(0, Value::word(c.local_value(0)?.guid, previous))?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::TimerA2A5)
        | Dispatch::Legacy([0xa2a5a63a, 0xe4e7e8e5], 0x10000..=0x10005) => {
            let duration = c.input_value(0)?;
            let old = c.behavior.version.unwrap_or(0) < 0x10005 && duration.guid == INT;
            let reset = c.input_active(0)?;
            c.consume_input(if reset { 0 } else { 1 })?;
            let (elapsed, delta, done) = if old {
                let elapsed = if reset {
                    0
                } else {
                    c.output_value(0)?.as_int()?
                };
                let delta = c.input.delta_millis() as i32;
                let elapsed = elapsed.wrapping_add(delta);
                (
                    Value::word(c.output_value(0)?.guid, elapsed as u32),
                    Value::integer(delta),
                    elapsed >= duration.as_int()?,
                )
            } else {
                let elapsed = if reset {
                    0.0
                } else {
                    f32::from_bits(c.output_value(0)?.as_word()?)
                } + c.input.delta_millis();
                (
                    Value::real(c.output_value(0)?.guid, elapsed),
                    Value::real(FLOAT, c.input.delta_millis()),
                    elapsed >= f32::from_bits(duration.as_word()?),
                )
            };
            c.set_output(0, elapsed)?;
            if c.behavior.output_parameters.len() > 1 {
                c.set_output(1, Value::word(c.output_value(1)?.guid, delta.as_word()?))?;
            }
            c.activate_output(usize::from(!done))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::RandomSwitch)
        | Dispatch::Legacy([0x79d72fde, 0x2e9d0912], 0x10000) => {
            c.consume_input(0)?;
            let forbid = c
                .optional_local_value(0)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let old = if forbid {
                c.local_value(1)?.as_int()?
            } else {
                -1
            };
            let mut coefficients = Vec::new();
            let mut total = 0.0;
            for slot in 0..c.behavior.input_parameters.len() {
                let value = if slot as i32 == old {
                    0.0
                } else {
                    c.optional_input_value(slot)?
                        .map(|v| v.as_word().map(f32::from_bits))
                        .transpose()?
                        .unwrap_or(1.0)
                };
                coefficients.push(value);
                total += value;
            }
            let random = total * r.scene.borrow_mut().system.random() as f32 / 32767.0;
            let mut total = 0.0;
            for (slot, value) in coefficients.into_iter().enumerate() {
                if slot as i32 == old {
                    continue;
                }
                total += value;
                if random <= total {
                    c.activate_output(slot)?;
                    if forbid {
                        c.set_local(1, Value::integer(slot as i32))?;
                    }
                    break;
                }
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::HasAttribute)
        | Dispatch::Legacy([0x25b54079, 0x6ff90545], 0x10000) => {
            c.consume_input(0)?;
            let target = r.target(c)?;
            let value = c.input_value(0)?;
            let index = match value.stored {
                StoredValue::Manager { index, .. } => index,
                _ => value.as_int()?,
            };
            let kind = usize::try_from(index)
                .ok()
                .and_then(|i| {
                    r.scene.borrow().resources[r.resource]
                        .source
                        .attribute_types
                        .get(i)
                        .cloned()
                })
                .flatten();
            let parameter = if let (Some(target), Some(kind)) = (target, kind) {
                r.scene
                    .borrow()
                    .object(target)?
                    .attributes
                    .get(&kind.name)
                    .copied()
            } else {
                None
            };
            c.activate_output(usize::from(parameter.is_none()))?;
            if let Some(Some(parameter)) = parameter
                && !c.behavior.output_parameters.is_empty()
            {
                let guid = c.output_value(0)?.guid;
                c.set_output(
                    0,
                    crate::value::convert(&r.parameters.read(parameter)?, guid)?,
                )?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetAttribute)
        | Dispatch::Native(Effect::RemoveAttribute)
        | Dispatch::Legacy([0x6b6340c4, 0x61e94a41], 0x10000)
        | Dispatch::Legacy([0x373040f2, 0x05e01b34], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Done));
            };
            let index = match c.input_value(0)?.stored {
                StoredValue::Manager { index, .. } => index,
                _ => c.input_value(0)?.as_int()?,
            };
            let kind = usize::try_from(index)
                .ok()
                .and_then(|i| {
                    r.scene.borrow().resources[r.resource]
                        .source
                        .attribute_types
                        .get(i)
                        .cloned()
                })
                .flatten();
            if let Some(kind) = kind {
                if matches!(
                    c.dispatch(),
                    Dispatch::Native(Effect::RemoveAttribute)
                        | Dispatch::Legacy([0x6b6340c4, 0x61e94a41], 0x10000)
                ) {
                    r.scene
                        .borrow_mut()
                        .object_mut(target)?
                        .attributes
                        .remove(&kind.name);
                    return Ok(Some(BlockResult::Done));
                }
                // A supplied value can be copied directly, including manager
                // structures whose default constructor is not registered.
                let value = c.optional_input_value(1)?;
                let parameter = {
                    let mut scene = r.scene.borrow_mut();
                    if let Some(parameter) = scene.object(target)?.attributes.get(&kind.name) {
                        *parameter
                    } else {
                        let parameter = if kind.parameter_type == [0, 0] {
                            None
                        } else {
                            let parameter = scene.create(3, kind.name.clone(), r.resource, true)?;
                            let initial = match &value {
                                Some(value) => crate::value::convert(value, kind.parameter_type)?,
                                None => Value::zero(kind.parameter_type)?,
                            };
                            r.parameters.insert(parameter, initial)?;
                            Some(parameter)
                        };
                        scene
                            .object_mut(target)?
                            .attributes
                            .insert(kind.name, parameter);
                        parameter
                    }
                };
                if let (Some(parameter), Some(value)) = (parameter, value) {
                    let guid = r.parameters.read(parameter)?.guid;
                    r.parameters
                        .write(parameter, crate::value::convert(&value, guid)?)?;
                }
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetComponent)
        | Dispatch::Legacy([0x6e800755, 0x57b64acb], 0x10000 | 0x20000) => {
            for output in 0..c.behavior.output_parameters.len() {
                let guid = c.output_value(output)?.guid;
                let value = if matches!(guid, VECTOR | VECTOR2 | COLOR | EULER) {
                    let count = if guid == VECTOR2 {
                        2
                    } else if guid == COLOR {
                        4
                    } else {
                        3
                    };
                    Value::floats(
                        guid,
                        (0..count)
                            .map(|slot| c.input_value(slot)?.as_word().map(f32::from_bits))
                            .collect::<Result<Vec<_>>>()?,
                    )
                } else if matches!(guid, RECT | BOX) {
                    let a = c.input_value(0)?.float_values()?;
                    let b = c.input_value(1)?.float_values()?;
                    let mode = c
                        .optional_local_value(0)?
                        .map(|v| v.as_int())
                        .transpose()?
                        .unwrap_or(1);
                    let (first, last) = match mode {
                        1 => (a.clone(), b.clone()),
                        2 => (a.clone(), a.iter().zip(&b).map(|(a, b)| a + b).collect()),
                        3 => (
                            a.iter().zip(&b).map(|(a, b)| a - b * 0.5).collect(),
                            a.iter().zip(&b).map(|(a, b)| a + b * 0.5).collect(),
                        ),
                        _ => return Err(Error("invalid rectangle/box component mode".into())),
                    };
                    let values = if guid == BOX {
                        last.into_iter().chain(first).collect::<Vec<_>>()
                    } else {
                        first.into_iter().chain(last).collect::<Vec<_>>()
                    };
                    Value::floats(guid, values)
                } else {
                    return Err(Error(format!(
                        "Set Component structure {:08x?} is not implemented",
                        guid
                    )));
                };
                c.set_output(output, value)?;
            }
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::Random) | Dispatch::Legacy([0x0c622386, 0x1c3054f7], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let guid = c.output_value(0)?.guid;
            if guid == BOOL {
                let n = r.scene.borrow_mut().system.random();
                c.set_output(0, Value::word(BOOL, (n & 1) as u32))?;
                return Ok(Some(BlockResult::Done));
            }
            let (Some(a), Some(b)) = (c.optional_input_value(0)?, c.optional_input_value(1)?)
            else {
                return Ok(Some(BlockResult::Done));
            };
            if a.guid != guid || b.guid != guid {
                return Ok(Some(BlockResult::Done));
            }
            let mut scene = r.scene.borrow_mut();
            let value = if guid == INT {
                let (a, b) = (a.as_int()?, b.as_int()?);
                Value::integer(
                    a.wrapping_add(scene.system.random().wrapping_mul(b.wrapping_sub(a)) / 32767),
                )
            } else if crate::value::float_type(guid)
                || matches!(guid, VECTOR | VECTOR2 | RECT | COLOR)
            {
                let mut values = a
                    .float_values()?
                    .into_iter()
                    .zip(b.float_values()?)
                    .map(|(a, b)| a + scene.system.random() as f32 * (b - a) / 32767.0)
                    .collect::<Vec<_>>();
                if guid == RECT {
                    if values[0] > values[2] {
                        values.swap(0, 2)
                    }
                    if values[1] > values[3] {
                        values.swap(1, 3)
                    }
                }
                Value::floats(guid, values)
            } else {
                return Ok(Some(BlockResult::Done));
            };
            c.set_output(0, value)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::CreateString)
        | Dispatch::Legacy([0x4bcd2f9d, 0x382652e2], 0x10000 | 0x20000) => {
            if c.behavior.version == Some(0x10000) {
                c.activate_output(0)?;
            }
            if c.input_active(2)? {
                c.consume_input(2)?;
                c.activate_output(2)?;
                c.set_output(0, Value::text(b""))?;
                if !c.input_active(0)? && !c.input_active(1)? {
                    return Ok(Some(BlockResult::Done));
                }
            }
            let delimiter = c
                .optional_input_value(0)?
                .map(|v| v.string().map(|v| v.to_vec()))
                .transpose()?
                .unwrap_or_default();
            let mut buffer = Vec::new();
            for i in 1..c.behavior.input_parameters.len() {
                let Some(value) = c.optional_input_value(i)? else {
                    continue;
                };
                let text = if crate::value::class_for_type(value.guid).is_some() {
                    value
                        .object_id()?
                        .and_then(|id| r.scene.borrow().object(id).ok().map(|o| o.name.clone()))
                        .unwrap_or_default()
                } else {
                    crate::value::convert(&value, STRING)?.string()?.to_vec()
                };
                let format = c
                    .optional_local_value(i - 1)?
                    .map(|v| v.string().map(|v| v.to_vec()))
                    .transpose()?
                    .unwrap_or_default();
                if i != 1 {
                    buffer.extend(&delimiter);
                }
                if !format.is_empty() && !matches!(format.as_slice(), b"%s" | b"%d" | b"%i" | b"%g")
                {
                    return Err(Error(format!(
                        "unsupported Create String format {}",
                        String::from_utf8_lossy(&format)
                    )));
                }
                buffer.extend(text);
            }
            let first = c.input_active(0)?;
            c.consume_input(usize::from(!first))?;
            c.activate_output(usize::from(!first))?;
            if !first {
                let mut old = c.output_value(0)?.string()?.to_vec();
                if c.behavior.local_parameters.is_empty() || !old.is_empty() {
                    old.push(b'\n');
                }
                old.extend(buffer);
                buffer = old;
            }
            c.set_output(0, Value::text(buffer))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::BezierProgression | Effect::LinearProgression)
        | Dispatch::Legacy(
            [0xfff45680, 0xaa512a39] | [0x6bb8699a, 0x29fb6a4b],
            0x10000..=0x10005,
        ) => {
            let guid = c.behavior.prototype.unwrap();
            let curve = if guid[0] == 0x6bb8699a {
                Some(crate::assets::curve::Curve::decode(&c.input_value(3)?)?)
            } else {
                None
            };
            let a = c.input_value(1)?.float()?;
            let b = c.input_value(2)?.float()?;
            let first = c.input_active(0)?;
            c.consume_input(usize::from(!first))?;
            let timed = c
                .optional_local_value(0)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let duration = c.input_value(0)?;
            let (current, maximum, elapsed) = if timed && duration.guid == TIME {
                let t = if first {
                    0.0
                } else {
                    f32::from_bits(c.output_value(0)?.as_word()?)
                } + c.input.delta_millis();
                (
                    t,
                    f32::from_bits(duration.as_word()?),
                    Value::real(c.output_value(0)?.guid, t),
                )
            } else {
                let t = (if first {
                    0
                } else {
                    c.output_value(0)?.as_int()?
                })
                .wrapping_add(if timed {
                    c.input.delta_millis() as i32
                } else {
                    1
                });
                (
                    t as f32,
                    duration.as_int()? as f32,
                    Value::word(c.output_value(0)?.guid, t as u32),
                )
            };
            let mut progression = current / maximum;
            if curve.is_some() && progression > 1.0 {
                progression = 1.0;
            }
            let position = if let Some(curve) = &curve {
                a + (b - a) * curve.y(progression)
            } else if current > maximum {
                b
            } else {
                a + (b - a) * progression
            };
            let old = if first {
                curve.as_ref().map_or(a, |curve| a + (b - a) * curve.y(0.0))
            } else {
                c.output_value(1)?.float()?
            };
            c.set_output(0, elapsed)?;
            for (i, value) in [(1, position), (2, position - old), (3, progression)] {
                c.set_output(i, Value::real(c.output_value(i)?.guid, value))?;
            }
            c.activate_output(usize::from(current <= maximum))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::Interpolator)
        | Dispatch::Legacy([0x35503950, 0x2dde7a65], 0x10000) => {
            let a = c.input_value(0)?;
            let b = c.input_value(1)?;
            let t = f32::from_bits(c.input_value(2)?.as_word()?);
            let output = c.output_value(0)?;
            let value = if a.guid == INT {
                let n = a.as_int()? as f32 + b.as_int()?.wrapping_sub(a.as_int()?) as f32 * t;
                crate::value::convert(&Value::real(FLOAT, n), INT)?
            } else if crate::value::float_type(a.guid)
                || matches!(a.guid, VECTOR | VECTOR2 | COLOR | RECT | EULER)
            {
                if a.guid == COLOR
                    && c.optional_local_value(0)?
                        .map(|v| v.boolean())
                        .transpose()?
                        .unwrap_or(false)
                {
                    return Err(Error("HSV color interpolation is not implemented".into()));
                }
                let (StoredValue::Bytes(a), StoredValue::Bytes(b)) = (&a.stored, &b.stored) else {
                    return Err(Error("invalid interpolation data".into()));
                };
                if a.len() != b.len() || a.len() % 4 != 0 {
                    return Err(Error("interpolation operand sizes differ".into()));
                }
                let floats = a
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(b.as_chunks::<4>().0.iter())
                    .map(|(a, b)| {
                        let a = f32::from_le_bytes(*a);
                        let b = f32::from_le_bytes(*b);
                        a + (b - a) * t
                    });
                Value::floats(output.guid, floats)
            } else {
                return Err(Error(format!(
                    "unsupported interpolation type {:08x?}",
                    a.guid
                )));
            };
            c.set_output(0, value)?;
        }
        Dispatch::Native(Effect::CollectionIterator | Effect::GroupIterator)
        | Dispatch::Legacy([0x6050252f, 0x3aa82d40] | [0x419602ec, 0x7822779e], 0x10000) => {
            let guid = c.behavior.prototype.unwrap();
            let Some(value) = c.optional_input_value(0)? else {
                c.activate_output(0)?;
                return Ok(Some(BlockResult::Done));
            };
            let group = if guid[0] == 0x419602ec {
                None
            } else {
                let Some(group) = value.object_id()? else {
                    c.activate_output(0)?;
                    return Ok(Some(BlockResult::Done));
                };
                r.scene.borrow().object(group)?;
                Some(group)
            };
            let array = group.is_none().then(|| value.object_array()).transpose()?;
            let first = c.input_active(0)?;
            let index = if first {
                0
            } else {
                if c.behavior.output_parameters.len() > 1 {
                    c.output_value(1)?.as_int()?
                } else {
                    c.local_value(0)?.as_int()?
                }
                .wrapping_add(1)
            };
            c.consume_input(usize::from(!first))?;
            let member = if let Ok(index) = usize::try_from(index) {
                let scene = r.scene.borrow();
                let member = if let Some(group) = group {
                    scene.object(group)?.group.get(index).copied().map(Some)
                } else {
                    array
                        .expect("collection iterator source")
                        .get(index)
                        .copied()
                };
                member.map(|id| id.filter(|id| scene.object(*id).is_ok()))
            } else {
                None
            };
            if let Some(member) = member {
                c.set_output(0, Value::object(c.output_value(0)?.guid, member))?;
                if c.behavior.output_parameters.len() > 1 {
                    c.set_output(1, Value::integer(index))?;
                } else {
                    c.set_local(0, Value::integer(index))?;
                }
                c.activate_output(1)?;
            } else {
                c.activate_output(0)?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::GetSubString)
        | Dispatch::Legacy([0x10b16051, 0x26173b39], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            if let Some(value) = c.optional_input_value(0)? {
                let string = value.string()?;
                let start = c
                    .optional_input_value(1)?
                    .map(|v| v.as_int())
                    .transpose()?
                    .unwrap_or(1) as i64;
                let length = c
                    .optional_input_value(2)?
                    .map(|v| v.as_int())
                    .transpose()?
                    .unwrap_or(0) as i64;
                let end = if length == 0 {
                    string.len() as i64
                } else {
                    (start + length).min(string.len() as i64)
                };
                let start = start.max(0).min(string.len() as i64) as usize;
                let end = end.max(start as i64) as usize;
                c.set_output(0, Value::text(&string[start..end]))?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::DebugOn) | Dispatch::Legacy([0x3d00718f, 0x2c8b33a2], 0x10000) => {
            r.scene
                .borrow_mut()
                .environment
                .insert("debug_enabled".into(), Value::truth(true));
        }
        Dispatch::Native(Effect::Debug) | Dispatch::Legacy([0x4a446c43, 0x66fa2375], 0x10000) => {
            let enabled = c.input_value(3)?.as_word()? != 0;
            let debug = r
                .scene
                .borrow()
                .environment
                .get("debug_enabled")
                .map_or(Ok(false), |v| v.boolean())?;
            if enabled && debug {
                let text = c.input_value(0)?.string()?.to_vec();
                let console = c.input_value(1)?.as_word()? != 0;
                let logfile = c.input_value(2)?.as_word()? != 0;
                if console || logfile {
                    r.scene
                        .borrow_mut()
                        .diagnostics
                        .push((r.resource.into(), c.node, text));
                }
                c.consume_input(0)?;
            }
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SwitchOnParameter)
        | Dispatch::Legacy([0x4c42aace, 0x1da45635], 0x10000) => {
            let value = c.input_value(0)?;
            let epsilon = c
                .optional_local_value(0)?
                .map(|v| v.as_word().map(f32::from_bits))
                .transpose()?
                .unwrap_or(0.0);
            let mut out = 0;
            for i in 1..c.behavior.input_parameters.len() {
                let Some(candidate) = c.optional_input_value(i)? else {
                    continue;
                };
                if candidate.guid != value.guid {
                    continue;
                }
                let equal = if crate::value::float_type(value.guid) && epsilon != 0.0 {
                    let a = f32::from_bits(value.as_word()?);
                    let b = f32::from_bits(candidate.as_word()?);
                    b >= a - epsilon && b < a + epsilon
                } else if value.guid == BOOL {
                    (value.as_word()? != 0) == (candidate.as_word()? != 0)
                } else if value.guid == STRING {
                    value.string()? == candidate.string()?
                } else {
                    value.stored == candidate.stored
                };
                if equal {
                    out = i;
                    break;
                }
            }
            c.consume_input(0)?;
            c.activate_output(out)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::AddToGroup)
        | Dispatch::Legacy([0x00024125, 0x785420ab], 0x10000) => {
            let target = r.target(c)?;
            let group = c
                .input_value(0)?
                .object_id()?
                .ok_or_else(|| Error("null Add To Group group".into()))?;
            if let Some(target) = target {
                r.scene.borrow_mut().insert_group_member(group, target)?;
            }
        }
        Dispatch::Native(Effect::FillGroupByClass)
        | Dispatch::Legacy([0x4445257b, 0x70016c57], 0x10000) => {
            let group = r
                .target(c)?
                .ok_or_else(|| Error("null Fill Group target".into()))?;
            let class = c.input_value(0)?.as_word()?;
            let derived = c.input_value(1)?.as_word()? != 0;
            // All loaded objects currently belong to the context's level scene.
            let _this_scene = c.input_value(2)?.as_word()? != 0;
            let mut ids: Vec<_> = r
                .scene
                .borrow()
                .objects()
                .filter(|o| {
                    o.id != group
                        // FillGroupByType's native loop is inclusive at both
                        // ends: with Derived=false it still checks class+1.
                        && crate::value::is_child_class(o.class, class)
                        && (derived || o.class == class || class.checked_add(1) == Some(o.class))
                })
                .map(|o| (o.class, o.id))
                .collect();
            ids.sort_unstable();
            let mut scene = r.scene.borrow_mut();
            let members = &mut scene.object_mut(group)?.group;
            for (_, id) in ids {
                if !members.contains(&id) {
                    members.push(id)
                }
            }
        }
        _ => return Ok(None),
    }
    c.consume_input(0)?;
    c.activate_output(0)?;
    Ok(Some(BlockResult::Done))
}
