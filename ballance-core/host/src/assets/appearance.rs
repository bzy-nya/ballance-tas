//! Authored fixed-function material and external bitmap bindings.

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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Texture {
    pub files: Vec<Vec<u8>>,
    pub transparent_color: Option<[u8; 3]>,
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
