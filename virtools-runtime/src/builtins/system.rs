//! TT system queries over the configured guest environment.
use ballance_runtime::effect::Effect;
use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::{
        parameter::*,
        table::{Cell, Column, ColumnType, Table},
    },
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
    system::RegistryValue,
};
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    match c.dispatch() {
        Dispatch::Native(Effect::ExitToSystem)
        | Dispatch::Legacy([0x5bc50af4, 0x41e92536], 0x10000) => {
            // TT_InterfaceManager_RT 0x10005720 posts the player's exit
            // command and activates Out. The host handles it after the frame.
            r.scene.borrow_mut().exit_requested = true;
            c.consume_input(0)?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::TimeSettings)
        | Dispatch::Legacy([0x060a0f8c, 0x09203b5f], 0x10000) => {
            use crate::timing::{BehaviorRate, FrameRate};
            let values: Vec<_> = (0..7)
                .map(|i| c.optional_input_value(i))
                .collect::<Result<_>>()?;
            let mut scene = r.scene.borrow_mut();
            let time = &mut scene.timing;
            if let Some(frame) = &values[0] {
                time.frame_rate = match frame.as_int()? {
                    1 => FrameRate::Free,
                    2 => FrameRate::Synchronized,
                    _ => FrameRate::Limited,
                };
            }
            if time.frame_rate == FrameRate::Limited {
                let limit = if let Some(value) = &values[1] {
                    value.as_int()?
                } else {
                    crate::value::convert(&Value::real(FLOAT, time.frame_limit), INT)?.as_int()?
                }
                .wrapping_abs() as f32;
                if limit > 0.0 {
                    time.frame_limit = limit;
                }
            }
            time.scale = values[2]
                .as_ref()
                .map(|v| v.as_word().map(f32::from_bits))
                .transpose()?
                .unwrap_or(time.scale)
                .abs();
            if let Some(behavior) = &values[3] {
                time.behavior_rate = if behavior.as_int()? == 1 {
                    BehaviorRate::Synchronized
                } else {
                    BehaviorRate::Limited
                };
                if time.behavior_rate == BehaviorRate::Limited {
                    let limit = if let Some(value) = &values[4] {
                        value.as_int()?
                    } else {
                        crate::value::convert(&Value::real(FLOAT, time.behavior_limit), INT)?
                            .as_int()?
                    }
                    .wrapping_abs() as f32;
                    if limit > 0.0 {
                        time.behavior_limit = limit;
                    }
                }
            }
            for (input, target) in [
                (&values[5], &mut time.minimum_ms),
                (&values[6], &mut time.maximum_ms),
            ] {
                let value = input
                    .as_ref()
                    .map(|v| v.as_word().map(f32::from_bits))
                    .transpose()?
                    .unwrap_or(*target)
                    .abs();
                if value > 0.0 {
                    *target = value;
                }
            }
            c.consume_input(0)?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::ListDriver)
        | Dispatch::Legacy([0x62d00456, 0x30eb4245], 0x10000) => {
            let Some(array) = c.input_value(0)?.object_id()? else {
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            };
            let mut scene = r.scene.borrow_mut();
            if !scene.tables.contains_key(&array) {
                return Err(Error("driver destination is not a data array".into()));
            }
            let rows = scene
                .system
                .drivers
                .iter()
                .enumerate()
                .map(|(id, d)| {
                    vec![
                        Cell::String(d.name.clone()),
                        Cell::Integer(id as i32),
                        Cell::String(d.description.clone()),
                    ]
                })
                .collect();
            scene.tables.insert(
                array,
                Table {
                    columns: vec![
                        Column {
                            name: b"DriverName".to_vec(),
                            kind: ColumnType::String,
                        },
                        Column {
                            name: b"DriverID".to_vec(),
                            kind: ColumnType::Integer,
                        },
                        Column {
                            name: b"DriverDesc".to_vec(),
                            kind: ColumnType::String,
                        },
                    ],
                    rows,
                    order: 0,
                    column_index: 0,
                    key_column: -1,
                },
            );
            c.set_output(0, Value::integer(scene.system.current_driver))?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::ListScreenModes)
        | Dispatch::Legacy([0x4e7a0194, 0x040328fd], 0x10000) => {
            let driver = c.input_value(0)?.as_int()?;
            let Some(array) = c.input_value(1)?.object_id()? else {
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            };
            let mut scene = r.scene.borrow_mut();
            if !scene.tables.contains_key(&array) {
                return Err(Error("mode destination is not a data array".into()));
            }
            let mut table = Table {
                columns: [b"Mode".as_slice(), b"Width", b"Height", b"Bpp"]
                    .into_iter()
                    .map(|name| Column {
                        name: name.to_vec(),
                        kind: ColumnType::Integer,
                    })
                    .collect(),
                rows: vec![],
                order: 0,
                column_index: 0,
                key_column: -1,
            };
            let Some(driver) = usize::try_from(driver)
                .ok()
                .and_then(|i| scene.system.drivers.get(i))
            else {
                scene.tables.insert(array, table);
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            };
            // Player 0.3.3 replaces this callback at 0x407553. Its loop
            // admits the highest refresh rates for each consecutive size
            // group while keeping the driver indices (0x40769c–0x4077b1).
            let mut first = 0;
            while first < driver.modes.len() {
                let size = (driver.modes[first].width, driver.modes[first].height);
                let end = (first..driver.modes.len())
                    .find(|&i| (driver.modes[i].width, driver.modes[i].height) != size)
                    .unwrap_or(driver.modes.len());
                let refresh = driver.modes[first..end]
                    .iter()
                    .filter(|m| m.bpp > 8)
                    .map(|m| m.refresh_rate)
                    .max()
                    .unwrap_or(0);
                for (i, m) in driver.modes.iter().enumerate().take(end).skip(first) {
                    if m.bpp > 8 && m.refresh_rate == refresh {
                        table.rows.push(
                            [i as i32, m.width, m.height, m.bpp]
                                .into_iter()
                                .map(Cell::Integer)
                                .collect(),
                        );
                    }
                }
                first = end;
            }
            scene.tables.insert(array, table);
            c.set_output(0, Value::integer(scene.system.current_mode))?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::ChangeScreenMode)
        | Dispatch::Legacy([0x38b84d97, 0x13932f28], 0x10000) => {
            let driver = c.input_value(0)?.as_int()?;
            let mode = c.input_value(1)?.as_int()?;
            let mut scene = r.scene.borrow_mut();
            let valid = usize::try_from(driver)
                .ok()
                .and_then(|d| scene.system.drivers.get(d))
                .and_then(|d| usize::try_from(mode).ok().and_then(|i| d.modes.get(i)))
                .is_some_and(|m| m.bpp >= 16);
            if valid {
                scene.system.current_driver = driver;
                scene.system.current_mode = mode;
            }
            c.activate_output(usize::from(!valid))?;
        }
        Dispatch::Native(Effect::OperationSystem)
        | Dispatch::Legacy([0x4c94621d, 0x24fe2cf3], 0x10000) => {
            for (i, v) in (if r.scene.borrow().system.windows {
                [2, 0, 6]
            } else {
                [0, 0, 0]
            })
            .into_iter()
            .enumerate()
            {
                c.set_output(i, Value::word(c.output_value(i)?.guid, v))?;
            }
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::GetMemoryStatus)
        | Dispatch::Legacy([0x3b826e04, 0x6e764285], 0x10000) => {
            let memory = r.scene.borrow().system.memory.clone();
            c.set_output(0, Value::word(c.output_value(0)?.guid, memory.load_percent))?;
            for (slot, bytes) in [
                memory.total_physical,
                memory.available_physical,
                memory.total_virtual,
                memory.available_virtual,
            ]
            .into_iter()
            .enumerate()
            {
                c.set_output(
                    slot + 1,
                    Value::real(
                        c.output_value(slot + 1)?.guid,
                        bytes as f32 / (1024.0 * 1024.0),
                    ),
                )?;
            }
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::GetEnvironmentVariable)
        | Dispatch::Legacy([0x4c6513e9, 0x20e11177], 0x10000) => {
            let name = c.input_value(0)?.string()?.to_vec();
            c.consume_input(0)?;
            let value = r.scene.borrow().system.variable(&name).map(<[u8]>::to_vec);
            if let Some(value) = value {
                c.set_output(0, Value::text(&value))?;
                c.activate_output(0)?;
            } else {
                c.activate_output(1)?;
                return Err(Error(format!(
                    "virtual guest environment variable {} is absent",
                    String::from_utf8_lossy(&name)
                )));
            }
        }
        Dispatch::Native(Effect::ReadRegistry)
        | Dispatch::Legacy([0x460044b5, 0x6e927b66], 0x10000) => {
            let array = c.local_value(0)?.as_word()? != 0;
            let section = c.input_value(0)?.string()?.to_vec();
            if !array {
                if c.behavior.output_parameters.is_empty() {
                    return Ok(Some(BlockResult::Done));
                }
                let entry = c.input_value(1)?.string()?.to_vec();
                let old = c.output_value(0)?;
                let value = r.scene.borrow().system.registry(&section, &entry).cloned();
                if ![INT, FLOAT, BOOL, STRING].contains(&old.guid) {
                    return Ok(Some(BlockResult::Done));
                }
                let value = match (old.guid, value) {
                    (STRING, Some(RegistryValue::String(mut v))) => {
                        v.truncate(255);
                        Some(Value::text(&v))
                    }
                    (guid, Some(RegistryValue::Dword(v))) if guid != STRING => {
                        Some(Value::word(guid, v))
                    }
                    _ => None,
                };
                if let Some(value) = value {
                    c.set_output(0, value)?;
                } else {
                    c.activate_output(1)?;
                }
                // Retail fires OK as well as FAILED on a missing scalar value.
                c.activate_output(0)?;
            } else {
                let Some(id) = c.input_value(2)?.object_id()? else {
                    c.activate_output(1)?;
                    return Ok(Some(BlockResult::Done));
                };
                let name = c.input_value(3)?.string()?.to_vec();
                let mut scene = r.scene.borrow_mut();
                let mut table = scene
                    .tables
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| Error("registry destination is not a data array".into()))?;
                for column in 0..table.columns.len() {
                    let mut key = section.clone();
                    key.push(b'\\');
                    key.extend(&name);
                    key.push(b'\\');
                    key.extend(column.to_string().as_bytes());
                    key.push(b'\\');
                    for row in 0..table.rows.len() {
                        let entry = row.to_string();
                        let value = scene.system.registry(&key, entry.as_bytes());
                        match (&table.columns[column].kind, value) {
                            (
                                ColumnType::Integer | ColumnType::Float,
                                Some(RegistryValue::Dword(v)),
                            ) => {
                                table.set_cell(
                                    row as i32,
                                    column as i32,
                                    &Value::word(INT, *v),
                                    r.parameters,
                                )?;
                            }
                            (ColumnType::Integer | ColumnType::Float, _) => {
                                table.set_cell(
                                    row as i32,
                                    column as i32,
                                    &Value::integer(0),
                                    r.parameters,
                                )?;
                                c.activate_output(1)?;
                            }
                            (ColumnType::String, Some(RegistryValue::String(v))) => {
                                table.set_cell(
                                    row as i32,
                                    column as i32,
                                    &Value::text(&v[..v.len().min(255)]),
                                    r.parameters,
                                )?;
                            }
                            (ColumnType::String, _) => {
                                table.set_cell(
                                    row as i32,
                                    column as i32,
                                    &Value::text(b""),
                                    r.parameters,
                                )?;
                                c.activate_output(1)?;
                            }
                            (ColumnType::Parameter(_), v) => {
                                if let Cell::Parameter(Some(id)) = table.rows[row][column]
                                    && r.parameters.read(id)?.guid == BOOL
                                {
                                    if let Some(RegistryValue::Dword(v)) = v {
                                        r.parameters.write(id, Value::word(BOOL, *v))?;
                                    } else {
                                        c.activate_output(1)?;
                                    }
                                }
                            }
                            _ => (),
                        }
                    }
                }
                scene.tables.insert(id, table);
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(BlockResult::Done))
}
