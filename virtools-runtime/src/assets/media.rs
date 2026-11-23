//! Saved wave sound properties.
use super::nmo::{Cursor, Object};
use crate::{Result, media::Sound};
impl Sound {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if object.class_id != 25 {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let mut file = chunk
            .section(0x100000)?
            .map(|d| Cursor::new(d).string())
            .transpose()?
            .unwrap_or_default();
        // CKSound's base-class filename is used by current wave resources;
        // 0x100000 is the older CKWaveSound override.
        if file.is_empty()
            && let Some(data) = chunk.section(0x1000)?
        {
            let mut c = Cursor::new(data);
            c.word()?; // save options
            file = c.string()?;
        }
        let duration_ms = chunk
            .section(0x800000)?
            .map(|d| Cursor::new(d).word())
            .transpose()?
            .unwrap_or(0) as i32 as f32;
        let mut sound = Self {
            file,
            duration_ms,
            gain: 1.0,
            pitch: 1.0,
            pan: 0.0,
            looping: false,
            playing: false,
            paused: false,
            position_ms: 0.0,
            fade_out_ms: None,
        };
        if chunk.data_version >= 3
            && let Some(data) = chunk.section(0x400000)?
        {
            let mut c = Cursor::new(data);
            let state = c.word()?;
            sound.looping = state & 8 != 0;
            c.word()?; // priority
            sound.gain = f32::from_bits(c.word()?);
            sound.pan = f32::from_bits(c.word()?);
            sound.pitch = f32::from_bits(c.word()?);
        }
        Ok(Some(sound))
    }
}
