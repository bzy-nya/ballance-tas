//! Text Display manages a real SpriteText object; font rasterization is external.
use crate::{
    Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::{Lifecycle, RuntimeContext},
};
pub(super) const GUID: Guid = [0xf22d010a, 0xf2cd010a];
fn sprite(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<u32> {
    if let Some(id) = c.local_value(0)?.object_id()?
        && r.scene.borrow().object(id).is_ok()
    {
        return Ok(id);
    }
    let mut scene = r.scene.borrow_mut();
    let behavior = scene.resolve(r.resource, c.node)?;
    let dynamic = scene.object(behavior)?.dynamic;
    let id = scene.create(29, b"TextDisplay Sprite".to_vec(), r.resource, dynamic)?;
    let size = c
        .optional_local_value(4)?
        .map(|v| v.float_values())
        .transpose()?
        .unwrap_or(vec![320.0, 32.0]);
    let object = scene.object_mut(id)?;
    object.hidden = true;
    object
        .properties
        .insert("size_2d".into(), Value::floats(VECTOR2, size));
    object
        .properties
        .insert("homogeneous_coordinates".into(), Value::truth(false));
    c.set_local(0, Value::object(c.local_value(0)?.guid, Some(id)))?;
    Ok(id)
}
pub(super) fn lifecycle(
    event: Lifecycle,
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<()> {
    if event == Lifecycle::Load {
        c.set_local(0, Value::object(c.local_value(0)?.guid, None))?;
        sprite(c, r)?;
    } else if let Some(id) = c.local_value(0)?.object_id()? {
        if event == Lifecycle::Delete {
            r.scene.borrow_mut().delete(&[id].into());
        } else if let Ok(object) = r.scene.borrow_mut().object_mut(id)
            && matches!(event, Lifecycle::Reset | Lifecycle::Deactivate)
        {
            object.hidden = true;
        }
    }
    Ok(())
}
pub(super) fn execute(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
    let id = sprite(c, r)?;
    if c.input_active(1)? {
        c.consume_input(1)?;
        c.activate_output(1)?;
        r.scene.borrow_mut().object_mut(id)?.hidden = true;
        return Ok(BlockResult::Done);
    }
    let entered = c.input_active(0)?;
    if entered {
        c.consume_input(0)?;
        c.activate_output(0)?;
        r.scene.borrow_mut().object_mut(id)?.hidden = false;
    }
    let mut text = Vec::new();
    for i in 4..c.behavior.input_parameters.len() {
        if let Some(value) = c.optional_input_value(i)? {
            if let StoredValue::Object(id) = value.stored {
                if let Some(id) = id {
                    text.extend(&r.scene.borrow().object(id)?.name);
                }
            } else {
                text.extend(crate::value::convert(&value, STRING)?.string()?);
            }
        }
    }
    let mut scene = r.scene.borrow_mut();
    let object = scene.object_mut(id)?;
    object
        .properties
        .insert("position_2d".into(), c.input_value(0)?);
    if entered
        || object
            .properties
            .get("text")
            .is_none_or(|value| value.string().ok() != Some(text.as_slice()))
    {
        for (name, slot) in [("text_color", 1), ("text_alignment", 2), ("font_size", 3)] {
            object.properties.insert(name.into(), c.input_value(slot)?);
        }
        object.properties.insert("text".into(), Value::text(text));
        object
            .properties
            .insert("font_info".into(), c.local_value(1)?);
    }
    Ok(BlockResult::ActivateNextFrame)
}
