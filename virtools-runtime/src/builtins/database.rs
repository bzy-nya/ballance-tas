//! TT database blocks using the current instance's manager and virtual files.
use ballance_runtime::effect::Effect;
use crate::behavior::Dispatch;
use crate::{
    Result,
    behavior::{BlockContext, BlockResult},
    database::{decode_array, encode_arrays},
    host::RuntimeContext,
};
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    let slot = match c.dispatch() {
        Dispatch::Native(Effect::SetDatabaseProperties)
        | Dispatch::Legacy([0x1436624f, 0x34e1290a], 0x10000) => {
            c.consume_input(0)?;
            let filename = c.input_value(0)?;
            let crypted = c.input_value(1)?.as_word()? != 0;
            r.scene
                .borrow_mut()
                .database
                .set_properties(filename.string()?, crypted);
            0
        }
        Dispatch::Native(Effect::RegisterArray)
        | Dispatch::Legacy([0x348773dc, 0x19ae6322], 0x10000) => {
            if c.input_active(0)? {
                c.consume_input(0)?;
                let target = c.input_value(0)?.object_id()?;
                let mut scene = r.scene.borrow_mut();
                let name = target.and_then(|id| {
                    scene
                        .object(id)
                        .ok()
                        .filter(|o| o.class == 52)
                        .map(|o| o.name.clone())
                });
                usize::from(!name.is_some_and(|name| scene.database.register(&name)))
            } else if c.input_active(1)? {
                c.consume_input(1)?;
                r.scene.borrow_mut().database.clear();
                0
            } else {
                return Ok(Some(BlockResult::Done));
            }
        }
        Dispatch::Native(Effect::LoadDatabase)
        | Dispatch::Legacy([0x05441494, 0x38ac7789], 0x10000) => {
            c.consume_input(0)?;
            let auto = c.input_value(0)?.as_word()? == 1;
            let name = c.input_value(1)?.string()?.to_vec();
            let mut scene = r.scene.borrow_mut();
            let file = scene
                .database
                .filename
                .as_ref()
                .and_then(|f| scene.system.files.get(f));
            if let Some(file) = file {
                match decode_array(&file, scene.database.crypted, &name) {
                    Ok(Some(table)) => {
                        let id = scene
                            .objects()
                            .find(|o| o.name == name && o.class == 52)
                            .map(|o| o.id);
                        let id = if let Some(id) = id {
                            id
                        } else {
                            scene.create(52, name.clone(), r.resource, true)?
                        };
                        scene.tables.insert(id, table);
                        if auto {
                            scene.database.register(&name);
                        }
                        0
                    }
                    Ok(None) => {
                        scene.diagnostics.push((
                            r.resource.into(),
                            c.node,
                            b"TT_LoadDatabase: requested array does not exist".to_vec(),
                        ));
                        1
                    }
                    Err(error) => {
                        scene
                            .diagnostics
                            .push((r.resource.into(), c.node, error.0.into_bytes()));
                        1
                    }
                }
            } else {
                scene.diagnostics.push((
                    r.resource.into(),
                    c.node,
                    b"TT_LoadDatabase: Error when opening file".to_vec(),
                ));
                1
            }
        }
        Dispatch::Native(Effect::SaveDatabase)
        | Dispatch::Legacy([0x5d303e9d, 0x552c0af2], 0x10000) => {
            c.consume_input(0)?;
            let mut scene = r.scene.borrow_mut();
            let arrays: Option<Vec<_>> = scene
                .database
                .registered
                .iter()
                .map(|name| {
                    scene
                        .objects()
                        .find(|o| o.class == 52 && o.name == *name)
                        .and_then(|o| scene.tables.get(&o.id))
                        .map(|t| (name.as_slice(), t))
                })
                .collect();
            let encoded = arrays
                .filter(|v| !v.is_empty())
                .and_then(|arrays| encode_arrays(arrays, scene.database.crypted).ok());
            if let (Some(filename), Some(encoded)) = (
                scene.database.filename.clone().filter(|f| !f.is_empty()),
                encoded,
            ) {
                scene.system.files.insert(&filename, encoded);
                0
            } else {
                scene.diagnostics.push((
                    r.resource.into(),
                    c.node,
                    b"TT_SaveDatabase: missing filename/registered array or invalid content"
                        .to_vec(),
                ));
                1
            }
        }
        _ => return Ok(None),
    };
    c.activate_output(slot)?;
    Ok(Some(BlockResult::Done))
}
