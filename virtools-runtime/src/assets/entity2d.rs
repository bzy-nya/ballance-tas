use super::nmo::{Cursor, Object};
use crate::{Error, Result};

pub use ballance_host::assets::entity2d::*;

pub fn overlay(object: &Object) -> Result<Option<Entity2d>> {
    if !crate::value::is_child_class(object.class_id, 27) {
        return Ok(None);
    }
    let Some(chunk) = &object.chunk else {
        return Ok(None);
    };
    let Some(data) = chunk.section(0x10f000)? else {
        return Err(Error("legacy 2D entity".into()));
    };
    let mut c = Cursor::new(data);
    let flags = c.word()?;
    let mut f = || c.word().map(f32::from_bits);
    let rect = [f()?, f()?, f()?, f()?];
    let source = if flags & 0x10000 != 0 {
        [f()?, f()?, f()?, f()?]
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };
    let z_order = if flags & 0x20000 != 0 {
        c.word()? as i32
    } else {
        0
    };
    let parent = if flags & 0x40000 != 0 {
        super::geometry::reference(c.word()?)
    } else {
        None
    };
    c.finish()?;
    let material = if object.class_id == 27 {
        chunk
            .section(0x200000)?
            .map(|data| {
                let mut c = Cursor::new(data);
                let reference = super::geometry::reference(c.word()?);
                c.finish()?;
                Ok(reference)
            })
            .transpose()?
            .flatten()
    } else {
        None
    };
    Ok(Some(Entity2d {
        flags,
        rect,
        source,
        z_order,
        parent,
        material,
    }))
}
