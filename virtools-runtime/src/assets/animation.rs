use super::nmo::Cursor;
use crate::{Error, Result};

pub use ballance_host::assets::animation::*;

pub fn animation(object: &super::nmo::Object) -> Result<Option<Animation>> {
    if object.class_id != 15 {
        return Ok(None);
    }
    let chunk = object
        .chunk
        .as_ref()
        .ok_or_else(|| Error("missing animation chunk".into()))?;
    let shared = chunk.section(0x2000000)?;
    let Some(data) = shared.or(chunk.section(0x4000000)?) else {
        return Err(Error("legacy animation controllers".into()));
    };
    let mut c = Cursor::new(data);
    let reference = if shared.is_some() {
        super::geometry::reference(c.word()?)
    } else {
        None
    };
    c.take(7 * 4)?;
    let flags = c.word()?;
    let entity = super::geometry::reference(c.word()?);
    if flags & 0x80 != 0 {
        return Err(Error(
            "merged animation controllers are not implemented".into(),
        ));
    }
    if shared.is_some() {
        return Ok(Some(Animation {
            entity,
            length: 0.0,
            shared: reference,
            tracks: vec![],
        }));
    }
    let length = f32::from_bits(c.word()?);
    let mut tracks = Vec::new();
    loop {
        let kind = c.word()?;
        if kind == 0 {
            break;
        }
        let size = c.count(4)?;
        let data = c.take(size * 4)?;
        let mut keys = Cursor::new(data);
        if kind == 0x45b52a02 {
            let count = keys.count(40)?;
            if data.len() != 4 + count * 40 {
                return Err(Error("invalid TCB rotation track length".into()));
            }
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                let mut read = || keys.word().map(f32::from_bits);
                samples.push(rotation::RotationKey {
                    time: read()?,
                    rotation: [read()?, read()?, read()?, read()?],
                    tension: read()?,
                    continuity: read()?,
                    bias: read()?,
                    ease_in: read()?,
                    ease_out: read()?,
                });
            }
            keys.finish()?;
            tracks.push(rotation::rotation_track(&samples));
            continue;
        }
        let (kind, width) = match kind {
            0x637c4301 => (TrackKind::Translation, 3),
            0x654a3a04 => (TrackKind::Scale, 3),
            0x49ed4002 => (TrackKind::Rotation, 4),
            0x2f200b08 => (TrackKind::ScaleAxis, 4),
            _ => {
                return Err(Error(format!(
                    "animation controller {kind:#x} is not implemented"
                )));
            }
        };
        let stride = (1 + width) * 4;
        let count = keys.count(stride)?;
        if data.len() != 4 + count * stride {
            return Err(Error("invalid animation track length".into()));
        }
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            let time = f32::from_bits(keys.word()?);
            let value = (0..width)
                .map(|_| keys.word().map(f32::from_bits))
                .collect::<Result<Vec<_>>>()?;
            values.push((time, value));
        }
        keys.finish()?;
        tracks.push(Track {
            kind,
            keys: values,
            rotation_curve: Vec::new(),
        });
    }
    c.finish()?;
    Ok(Some(Animation {
        entity,
        length,
        shared: None,
        tracks,
    }))
}
