use super::nmo::{Cursor, Object};
use crate::{Error, Result};
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entity2d {
    pub flags: u32,
    pub rect: [f32; 4],
    pub source: [f32; 4],
    pub z_order: i32,
    pub parent: Option<u32>,
    pub material: Option<u32>,
}
impl Entity2d {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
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
        Ok(Some(Self {
            flags,
            rect,
            source,
            z_order,
            parent,
            material,
        }))
    }
}
