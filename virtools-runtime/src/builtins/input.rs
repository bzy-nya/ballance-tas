use crate::{
    Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    if matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x1616120f, 0x5b2f48ce], 0x20000)
    ) {
        return pick(c, r).map(Some);
    }
    if matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x52fd6294, 0x612f51a5], 0x10000)
    ) {
        return input_string(c, r, true).map(Some);
    }
    if matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x693e7e4b, 0x100104c4], 0x10000)
    ) {
        return input_string(c, r, false).map(Some);
    }
    if matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x016d010b, 0x017d010b] | [0x2ffb3ef0, 0x21807ae3], 0x10000)
    ) {
        if c.behavior.input_ports.len() > 1 && c.input_active(1)? {
            c.consume_input(1)?;
            return Ok(Some(BlockResult::Done));
        }
        let any_key = c
            .optional_local_value(0)?
            .map_or(Ok(false), |value| value.boolean())?;
        if any_key {
            let Some(key) = r.scene.borrow().first_buffered_key_press() else {
                return Ok(Some(BlockResult::ActivateNextFrame));
            };
            c.set_output(0, Value::word(c.output_value(0)?.guid, u32::from(key)))?;
        } else {
            let key = c.input_value(0)?.as_word()?;
            if !u8::try_from(key).is_ok_and(|key| c.input.key_held(key)) {
                return Ok(Some(BlockResult::ActivateNextFrame));
            }
        }
        c.consume_input(0)?;
        c.activate_output(0)?;
        return Ok(Some(BlockResult::Done));
    }
    if matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x14d325d1, 0x6748654e], 0x10000)
    ) {
        let target = r
            .target(c)?
            .ok_or_else(|| crate::Error("null push button".into()))?;
        let entered = c.input_active(0)?;
        if entered {
            c.consume_input(0)?;
            c.set_local(0, Value::integer(0))?;
            c.set_local(1, Value::truth(false))?;
        }
        if c.input_active(1)? {
            c.consume_input(1)?;
            return Ok(Some(BlockResult::Done));
        }
        let old = c.local_value(0)?.as_int()?;
        let old_down = c.local_value(1)?.as_word()? != 0;
        let down = c.input.mouse_button(0);
        let scene = r.scene.borrow();
        // The game hides the OS cursor while moving its own 2D cursor
        // sprite. Picking still uses the current guest mouse position.
        let picked = scene.pick_2d(scene.mouse_position)?;
        let state = i32::from(
            picked == Some(target) || picked.is_some_and(|id| graphics_row_hit(&scene, target, id)),
        );
        c.set_local(1, Value::truth(down))?;
        if state != old {
            c.set_local(0, Value::integer(state))?;
            c.activate_output(if state == 0 { 0 } else { 1 })?;
        }
        if down && !old_down && !entered && state == 1 {
            c.activate_output(2)?;
        }
        return Ok(Some(BlockResult::ActivateNextFrame));
    }
    if !matches!(
        (
            c.prototype().unwrap_or_default(),
            c.version().unwrap_or_default()
        ),
        ([0x014d010b, 0x015d010b], 0x10000)
    ) {
        return Ok(None);
    }
    let stay = c
        .optional_local_value(0)?
        .map(|v| v.as_word())
        .transpose()?
        .unwrap_or(1)
        != 0;
    if c.input_active(0)? {
        c.consume_input(0)?;
    }
    if stay && c.input_active(1)? {
        c.consume_input(1)?;
        return Ok(Some(BlockResult::Done));
    }
    let old = c.output_value(0)?.float_values()?;
    let position = r.scene.borrow().mouse_position;
    c.set_output(0, Value::floats(VECTOR2, position))?;
    let mask = c
        .optional_local_value(1)?
        .map(|v| v.as_word())
        .transpose()?
        .unwrap_or(0xffff);
    let mut constraint = c
        .optional_local_value(2)?
        .map(|v| v.as_word())
        .transpose()?
        .unwrap_or(0)
        != 0;
    if constraint {
        let scene = r.scene.borrow();
        if let Some(mode) = usize::try_from(scene.system.current_driver)
            .ok()
            .and_then(|i| scene.system.drivers.get(i))
            .and_then(|d| {
                usize::try_from(scene.system.current_mode)
                    .ok()
                    .and_then(|i| d.modes.get(i))
            })
            && position[0] >= 0.0
            && position[1] >= 0.0
            && position[0] <= mode.width as f32
            && position[1] <= mode.height as f32
        {
            constraint = false;
        }
    }
    let wheel = c.input.mouse_relative()[2];
    c.set_output(1, Value::real(FLOAT, wheel))?;
    let mut previous = [false; 3];
    let mut current = [false; 3];
    // CK mouse button order is left, right, middle. Saved output order is left, middle, right.
    for (i, button) in [0, 2, 1].into_iter().enumerate() {
        previous[i] = c.output_value(i + 2)?.as_word()? != 0;
        current[i] = c.input.mouse_button(button);
        c.set_output(i + 2, Value::truth(current[i]))?;
    }
    let events = [
        old.as_slice() != position,
        !previous[0] && current[0],
        previous[0] && !current[0],
        !previous[2] && current[2],
        previous[2] && !current[2],
        !previous[1] && current[1],
        previous[1] && !current[1],
        wheel != 0.0,
    ];
    let mut slot = 0;
    let mut triggered = false;
    for (bit, event) in events.into_iter().enumerate() {
        if mask & (1 << bit) != 0 {
            if event && (bit == 0 || !constraint) && slot < c.behavior.output_ports.len() {
                c.activate_output(slot)?;
                triggered = true;
            }
            slot += 1;
        }
    }
    Ok(Some(if stay || !triggered {
        BlockResult::ActivateNextFrame
    } else {
        BlockResult::Done
    }))
}

fn graphics_row_hit(scene: &crate::context::SceneContext, target: u32, picked: u32) -> bool {
    let (Ok(row), Ok(control)) = (scene.object(target), scene.object(picked)) else {
        return false;
    };
    if row.resource != "Menu" || control.resource != row.resource {
        return false;
    }
    // Menu_Opt_Graphics's Up/Down Switch enters a row on the field's
    // Roll Over output. Its higher-z controls are picked separately.
    matches!(
        (row.name.as_slice(), control.name.as_slice()),
        (
            b"M_Opt_Gra_ResField",
            b"M_Opt_Gra_ResButLeft" | b"M_Opt_Gra_ResButRight"
        ) | (
            b"M_Opt_Graph_SynchField",
            b"M_Opt_Gra_SynchYes" | b"M_Opt_Gra_SynchNo"
        ) | (
            b"M_Opt_Gra_CloudsField",
            b"M_Opt_Gra_CloudsYes" | b"M_Opt_Gra_CloudsNo"
        )
    ) && scene.visible_2d(target).unwrap_or(false)
}

fn pick(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
    let scene = r.scene.borrow();
    let position = if c.local_value(1)?.boolean()? {
        scene.mouse_position
    } else {
        // Both coordinate spaces share the virtual render window's origin.
        if c.local_value(0)?.boolean()? {
            let values = c.input_value(0)?.float_values()?;
            [values[0], values[1]]
        } else {
            [
                c.input_value(0)?.as_int()? as f32,
                c.input_value(1)?.as_int()? as f32,
            ]
        }
    };
    let position = position.map(f32::trunc);
    let sprite = scene.pick_2d(position)?;
    let hit = scene.screen_raycast(position)?;
    c.set_output(
        0,
        Value::object(c.output_value(0)?.guid, hit.as_ref().map(|hit| hit.object)),
    )?;
    c.set_output(6, Value::object(c.output_value(6)?.guid, sprite))?;
    if let Some(hit) = &hit {
        c.set_output(1, Value::floats(VECTOR, hit.point))?;
        c.set_output(2, Value::floats(VECTOR, hit.normal))?;
        c.set_output(3, Value::floats(VECTOR2, hit.uv))?;
        let distance = c.output_value(4)?.guid;
        let distance = if distance == VECTOR {
            Value::floats(distance, [hit.distance, 0., 0.])
        } else {
            Value::real(distance, hit.distance)
        };
        c.set_output(4, distance)?;
        c.set_output(5, Value::integer(hit.face as i32))?;
    }
    c.consume_input(0)?;
    c.activate_output(usize::from(sprite.is_none() && hit.is_none()))?;
    Ok(BlockResult::Done)
}

fn input_string(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    toolbox: bool,
) -> Result<BlockResult> {
    let max = c.local_value(0)?.as_int()?.max(1) as usize;
    if c.input_active(1)? {
        let text = c.local_value(6)?;
        c.set_output(0, text)?;
        c.set_local(5, Value::integer(0))?;
        c.consume_input(1)?;
        c.activate_output(1)?;
        return Ok(BlockResult::Done);
    }

    if c.input_active(0)? {
        let reset = c.optional_input_value(0)?;
        let reset = reset
            .as_ref()
            .map(Value::string)
            .transpose()?
            .unwrap_or_default();
        let text: Vec<_> = reset
            .iter()
            .copied()
            .filter(|&byte| byte != b'\x08')
            .take(max)
            .collect();
        write_string(c, &text, text.len(), toolbox)?;
        c.consume_input(0)?;
        c.activate_output(0)?;
        return Ok(BlockResult::ActivateNextFrame);
    }

    let mut text = c.local_value(6)?.string()?.to_vec();
    let mut cursor = (c.local_value(5)?.as_int()?.max(0) as usize).min(text.len());
    let multiline = c.local_value(2)?.boolean()?;
    let disabled = c.local_value(3)?.as_word()?;
    let end_key = if multiline {
        c.optional_input_value(1)?
            .map_or(Ok(0), |value| value.as_word())?
    } else {
        0
    };
    let held_shift = c.input.key_held(0x2a) || c.input.key_held(0x36);
    let pressed = r.scene.borrow().pressed_keys();
    let key_output = if toolbox { 2 } else { 1 };
    let mut changed = false;
    for key in 1..=u8::MAX {
        if pressed[usize::from(key / 64)] & (1 << (key % 64)) == 0 {
            continue;
        }
        c.set_output(
            key_output,
            Value::word(c.output_value(key_output)?.guid, u32::from(key)),
        )?;
        if u32::from(key) == end_key || (!toolbox && !multiline && matches!(key, 0x1c | 0x9c)) {
            c.set_output(0, Value::text(&text))?;
            c.set_local(5, Value::integer(0))?;
            c.activate_output(1)?;
            return Ok(BlockResult::Done);
        }
        let old_cursor = cursor;
        match key {
            0x0e if cursor > 0 => {
                cursor -= 1;
                text.remove(cursor);
                changed = true;
            }
            0xd3 if cursor < text.len() => {
                text.remove(cursor);
                changed = true;
            }
            0xcb if disabled & 2 == 0 => cursor = cursor.saturating_sub(1),
            0xcd if disabled & 2 == 0 => cursor = (cursor + 1).min(text.len()),
            0xc7 if disabled & 2 == 0 => {
                cursor = if multiline {
                    text[..cursor]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map_or(0, |i| i + 1)
                } else {
                    0
                };
            }
            0xcf if disabled & 2 == 0 => {
                cursor = if multiline {
                    text[cursor..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(text.len(), |i| cursor + i)
                } else {
                    text.len()
                };
            }
            0xc9 if disabled & 2 == 0 => cursor = 0,
            0xd1 if disabled & 2 == 0 => cursor = text.len(),
            _ => {
                let character = match key {
                    0x1c if multiline => Some(b'\n'),
                    0x9c if disabled & 1 == 0 => Some(b'\n'),
                    _ => scan_character(key, held_shift, disabled & 1 == 0),
                };
                if let Some(character) = character
                    && text.len() < max
                {
                    text.insert(cursor, character);
                    cursor += 1;
                    changed = true;
                }
            }
        }
        changed |= cursor != old_cursor;
    }
    if changed {
        write_string(c, &text, cursor, toolbox)?;
        c.activate_output(2)?;
    }
    Ok(BlockResult::ActivateNextFrame)
}

fn write_string(c: &mut BlockContext<'_>, text: &[u8], cursor: usize, toolbox: bool) -> Result<()> {
    let plain = Value::text(text);
    c.set_local(5, Value::integer(cursor as i32))?;
    c.set_local(6, plain.clone())?;
    if toolbox {
        c.set_output(1, plain.clone())?;
    }
    if c.local_value(4)?.boolean()? {
        let mut with_caret = text.to_vec();
        with_caret.insert(cursor, b'\x08');
        c.set_output(0, Value::text(with_caret))
    } else {
        c.set_output(0, plain)
    }
}

fn scan_character(key: u8, shift: bool, numpad: bool) -> Option<u8> {
    for (start, lower, upper) in [
        (0x02, b"1234567890-=".as_slice(), b"!@#$%^&*()_+".as_slice()),
        (0x10, b"qwertyuiop[]", b"QWERTYUIOP{}"),
        (0x1e, b"asdfghjkl;'\x60", b"ASDFGHJKL:\"~"),
        (0x2b, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
    ] {
        if let Some(index) = key.checked_sub(start)
            && let Some(&value) = (if shift { upper } else { lower }).get(usize::from(index))
        {
            return Some(value);
        }
    }
    match key {
        0x39 => Some(b' '),
        0x37 if numpad => Some(b'*'),
        0x47..=0x53 if numpad => Some(b"789-456+1230."[(key - 0x47) as usize]),
        0xb5 if numpad => Some(b'/'),
        _ => None,
    }
}
