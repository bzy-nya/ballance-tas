//! TT database blocks using the current instance's manager and virtual files.
use crate::{
    Result,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    let slot = match (
        c.prototype().unwrap_or_default(),
        c.version().unwrap_or_default(),
    ) {
        ([0x1436624f, 0x34e1290a], 0x10000) => {
            c.consume_input(0)?;
            let filename = c.input_value(0)?;
            let crypted = c.input_value(1)?.as_word()? != 0;
            r.scene
                .borrow_mut()
                .database
                .set_properties(filename.string()?, crypted);
            0
        }
        ([0x348773dc, 0x19ae6322], 0x10000) => {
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
        ([0x05441494, 0x38ac7789], 0x10000) => {
            c.consume_input(0)?;
            let auto = c.input_value(0)?.as_word()? == 1;
            let name = c.input_value(1)?.string()?.to_vec();
            usize::from(
                !r.scene
                    .borrow_mut()
                    .load_database_array(r.resource, c.node, &name, auto)?,
            )
        }
        ([0x5d303e9d, 0x552c0af2], 0x10000) => {
            c.consume_input(0)?;
            usize::from(!r.scene.borrow_mut().save_database(r.resource, c.node))
        }
        _ => return Ok(None),
    };
    c.activate_output(slot)?;
    Ok(Some(BlockResult::Done))
}
