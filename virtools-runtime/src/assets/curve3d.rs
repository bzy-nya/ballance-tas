use super::nmo::{Cursor, Object};
use crate::Result;

pub use ballance_host::assets::curve3d::*;

pub fn path(object: &Object) -> Result<Option<Path>> {
    let Some(chunk) = &object.chunk else {
        return Ok(None);
    };
    let Some(data) = chunk.section(0xffc00000)? else {
        return Ok(None);
    };
    let mut c = Cursor::new(data);
    let locals = c.list(true)?;
    let fitting = f32::from_bits(c.word()?);
    c.word()?;
    let opened = c.word()? != 0;
    c.finish()?;
    Ok(Some(Path {
        locals,
        fitting,
        opened,
    }))
}

pub fn waypoint(object: &Object) -> Result<Option<Waypoint>> {
    let Some(chunk) = &object.chunk else {
        return Ok(None);
    };
    let Some(data) = chunk.section(0x10000000)? else {
        return Ok(None);
    };
    let mut c = Cursor::new(data);
    c.word()?;
    let tcb = c.word()? != 0;
    let linear = c.word()? != 0;
    let mut number = || c.word().map(f32::from_bits);
    let coefficients = [number()?, number()?, number()?];
    let incoming = [number()?, number()?, number()?];
    let outgoing = [number()?, number()?, number()?];
    c.finish()?;
    Ok(Some(Waypoint {
        tcb,
        linear,
        coefficients,
        incoming,
        outgoing,
    }))
}
