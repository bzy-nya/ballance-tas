//! Authored fixed-function material and external bitmap bindings.
//! CKRenderEngine CKMaterial::Load / CKBitmapData::ReadFromChunk are the format
//! references; presentation policy belongs to the consuming renderer.
use super::{
    geometry::reference,
    nmo::{Cursor, Object},
};
use crate::{Error, Result};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Material {
    pub diffuse: [f32; 4],
    pub ambient: [f32; 4],
    pub specular: [f32; 4],
    pub emissive: [f32; 4],
    pub power: f32,
    pub texture: Option<u32>,
    pub modes: u32,
    pub flags: u32,
}
impl Material {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if object.class_id != 30 {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x1000)? else {
            return Ok(None);
        };
        if chunk.data_version < 5 {
            return Err(Error("legacy material layout".into()));
        }
        let mut c = Cursor::new(data);
        let diffuse = rgba(c.word()?);
        let ambient = rgba(c.word()?);
        let specular = rgba(c.word()?);
        let emissive = rgba(c.word()?);
        let power = f32::from_bits(c.word()?);
        let texture = reference(c.word()?);
        c.word()?; // border color
        let modes = c.word()?;
        let flags = c.word()?;
        c.finish()?;
        if !power.is_finite() {
            return Err(Error("non-finite material power".into()));
        }
        Ok(Some(Self {
            diffuse,
            ambient,
            specular,
            emissive,
            power,
            texture,
            modes,
            flags,
        }))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Texture {
    pub files: Vec<Vec<u8>>,
    pub transparent_color: Option<[u8; 3]>,
}
impl Texture {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if object.class_id != 31 {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x10000)? else {
            return Ok(None);
        };
        let mut c = Cursor::new(data);
        let count = c.count(4)?;
        let files = (0..count).map(|_| c.string()).collect::<Result<Vec<_>>>()?;
        c.finish()?;
        let transparent_color = if let Some(data) = chunk.section(0x2ff000)? {
            let mut c = Cursor::new(data);
            let flags = c.word()?;
            let color = if data.len() >= 8 { c.word()? } else { 0 };
            (flags & 0x100 != 0).then_some([(color >> 16) as u8, (color >> 8) as u8, color as u8])
        } else {
            None
        };
        Ok(Some(Self {
            files,
            transparent_color,
        }))
    }
}

pub fn rgba(argb: u32) -> [f32; 4] {
    [
        ((argb >> 16) & 255) as f32 / 255.,
        ((argb >> 8) & 255) as f32 / 255.,
        (argb & 255) as f32 / 255.,
        (argb >> 24) as f32 / 255.,
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sprite3d {
    pub mode: u32,
    pub half_size: [f32; 2],
    pub offset: [f32; 2],
    pub uv: [f32; 4],
    pub material: Option<u32>,
}

impl Sprite3d {
    /// CKSprite3D::Save writes the size, offset, UV rectangle and material
    /// reference in CK_STATESAVE_SPRITE3DDATA after the base entity data.
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if object.class_id != 37 {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x400000)? else {
            return Ok(None);
        };
        let mut cursor = Cursor::new(data);
        let mode = cursor.word()?;
        let mut geometry = [0.0; 8];
        for value in &mut geometry {
            *value = f32::from_bits(cursor.word()?);
        }
        let material = reference(cursor.word()?);
        cursor.finish()?;
        if mode > 3 || geometry.iter().any(|value| !value.is_finite()) {
            return Err(Error("invalid Sprite3D geometry".into()));
        }
        let [w, h, x, y, left, top, right, bottom] = geometry;
        Ok(Some(Self {
            mode,
            half_size: [w, h],
            offset: [x, y],
            uv: [left, top, right, bottom],
            material,
        }))
    }
}

/// CKCamera::Load's current layout. The FOV spans the horizontal axis.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Camera {
    pub projection: u32,
    pub horizontal_fov: f32,
    pub orthographic_zoom: f32,
    pub dimensions: [u16; 2],
    pub near: f32,
    pub far: f32,
}
impl Camera {
    /// CKTargetCamera saves its target as a file-local object reference.
    pub fn decode_target(object: &Object) -> Result<Option<u32>> {
        if object.class_id != 35 {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x10000000)? else {
            return Ok(None);
        };
        let mut cursor = Cursor::new(data);
        let target = reference(cursor.word()?);
        cursor.finish()?;
        Ok(target)
    }

    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if ![34, 35].contains(&object.class_id) {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0xfc00000)? else {
            return Ok(None);
        };
        let mut c = Cursor::new(data);
        let projection = c.word()?;
        let horizontal_fov = f32::from_bits(c.word()?);
        let orthographic_zoom = f32::from_bits(c.word()?);
        let dimensions = c.word()?;
        let near = f32::from_bits(c.word()?);
        let far = f32::from_bits(c.word()?);
        c.finish()?;
        if [horizontal_fov, orthographic_zoom, near, far]
            .iter()
            .any(|v| !v.is_finite())
        {
            return Err(Error("non-finite camera parameters".into()));
        }
        Ok(Some(Self {
            projection,
            horizontal_fov,
            orthographic_zoom,
            dimensions: [dimensions as u16, (dimensions >> 16) as u16],
            near,
            far,
        }))
    }
}

/// CKLight::Load's packed light data. Directions and positions are supplied by
/// the entity transform, independently of the renderer's lighting model.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Light {
    pub kind: u32,
    pub active: bool,
    pub specular: bool,
    pub color: [f32; 4],
    pub attenuation: [f32; 3],
    pub range: f32,
    pub power: f32,
}
impl Light {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if ![38, 39].contains(&object.class_id) {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x400000)? else {
            return Ok(None);
        };
        if chunk.data_version < 5 {
            return Err(Error("legacy light layout".into()));
        }
        let (words, remainder) = data.as_chunks::<4>();
        if !remainder.is_empty() || words.len() < 6 {
            return Err(Error("invalid light data size".into()));
        }
        let word = |i: usize| u32::from_le_bytes(words[i]);
        let flags = word(0);
        let color = rgba(word(1));
        let attenuation = [
            f32::from_bits(word(2)),
            f32::from_bits(word(3)),
            f32::from_bits(word(4)),
        ];
        let range = f32::from_bits(word(5));
        if words.len() != if flags & 0xff == 2 { 9 } else { 6 } {
            return Err(Error("invalid light data size".into()));
        }
        let power = chunk
            .section(0x800000)?
            .map(|data| {
                let bytes: [u8; 4] = data
                    .try_into()
                    .map_err(|_| Error("invalid light power size".into()))?;
                Ok::<_, Error>(f32::from_le_bytes(bytes))
            })
            .transpose()?
            .unwrap_or(1.);
        if attenuation
            .iter()
            .chain([&range, &power])
            .any(|v| !v.is_finite())
        {
            return Err(Error("non-finite light parameters".into()));
        }
        Ok(Some(Self {
            kind: flags & 0xff,
            active: flags & 0x100 != 0,
            specular: flags & 0x200 != 0,
            color,
            attenuation,
            range,
            power,
        }))
    }
}
