//! Authored mesh topology and entity world transforms. Physicalization still
//! needs the game's behavior graph; a visible mesh is not automatically solid.

use super::nmo::{Cursor, Object};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Mesh {
    /// VXMESH flags: visibility (0x2), authored prelit colors (0x80), etc.
    pub flags: u32,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Unpacked ARGB diffuse colors in linear component order RGBA.
    pub colors: Vec<[f32; 4]>,
    pub triangles: Vec<[u16; 3]>,
    pub material_indices: Vec<u16>,
    /// Render-group references, including the reserved unassigned group at 0.
    /// Script material indices start at group 1; face indices address this table.
    pub materials: Vec<Option<u32>>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entity {
    #[serde(default = "default_pickable")]
    pub pickable: bool,
    /// Virtools row-major world matrix, translation in the fourth row.
    pub world_matrix: [[f32; 4]; 4],
    pub parent: Option<u32>,
    pub current_mesh: Option<u32>,
    pub meshes: Vec<Option<u32>>,
}

impl Mesh {
    pub fn decode(object: &Object) -> Result<Self> {
        if object.class_id != 32 {
            return invalid("object is not a mesh");
        }
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing mesh chunk".into()))?;
        if chunk.data_version < 9 {
            return invalid("mesh data before v9 is unsupported");
        }
        let mut positions = Vec::new();
        let flags = chunk
            .section(0x2000)?
            .map(|data| Cursor::new(data).word())
            .transpose()?
            .unwrap_or(2);
        let mut normals = Vec::new();
        let mut uvs = Vec::new();
        let mut colors = Vec::new();
        if let Some(data) = chunk.section(0x20000)? {
            let mut cursor = Cursor::new(data);
            let count = cursor.count(12)?;
            if count != 0 {
                let flags = cursor.word()?;
                if flags & !31 != 0 || flags & 16 != 0 {
                    return invalid("procedural/unknown vertex layout");
                }
                let words = cursor.count(4)?;
                if words == 0 {
                    return invalid("empty vertex buffer");
                }
                let mut buffer = Cursor::new(cursor.take((words - 1) * 4)?);
                for _ in 0..count {
                    positions.push(vector(&mut buffer)?);
                }
                // Uniform attributes occupy one entry; expand for renderers.
                for bit in [1, 2] {
                    let size = if flags & bit != 0 { 1 } else { count };
                    let values = (0..size)
                        .map(|_| buffer.word())
                        .collect::<Result<Vec<_>>>()?;
                    if bit == 1 {
                        colors = (0..count)
                            .map(|i| super::appearance::rgba(values[i % size]))
                            .collect();
                    }
                }
                if flags & 4 == 0 {
                    for _ in 0..count {
                        normals.push(vector(&mut buffer)?);
                    }
                }
                let size = if flags & 8 != 0 { 1 } else { count };
                for _ in 0..size {
                    let uv = [
                        f32::from_bits(buffer.word()?),
                        f32::from_bits(buffer.word()?),
                    ];
                    if uv.iter().any(|v| !v.is_finite()) {
                        return invalid("non-finite UV");
                    }
                    uvs.push(uv);
                }
                if size == 1 {
                    uvs.resize(count, uvs[0]);
                }
                buffer.finish()?;
            }
            cursor.finish()?;
        }
        let mut materials = Vec::new();
        if let Some(data) = chunk.section(0x100000)? {
            let mut cursor = Cursor::new(data);
            let count = cursor.count(8)?;
            for _ in 0..count {
                materials.push(reference(cursor.word()?));
                cursor.word()?;
            }
            cursor.finish()?;
        }
        let mut triangles = Vec::new();
        let mut material_indices = Vec::new();
        if let Some(data) = chunk.section(0x10000)? {
            let mut cursor = Cursor::new(data);
            let count = cursor.count(8)?;
            for _ in 0..count {
                let ab = cursor.word()?;
                let cm = cursor.word()?;
                let triangle = [ab as u16, (ab >> 16) as u16, cm as u16];
                if triangle.iter().any(|i| usize::from(*i) >= positions.len()) {
                    return invalid("triangle vertex index");
                }
                triangles.push(triangle);
                material_indices.push((cm >> 16) as u16);
            }
            cursor.finish()?;
        }
        Ok(Self {
            flags,
            positions,
            normals,
            uvs,
            colors,
            triangles,
            material_indices,
            materials,
        })
    }
}

fn default_pickable() -> bool {
    true
}

impl Entity {
    pub fn decode(object: &Object) -> Result<Self> {
        if !crate::value::is_child_class(object.class_id, 33) {
            return invalid("object is not a 3D entity");
        }
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing entity chunk".into()))?;
        let data = chunk
            .section(0x100000)?
            .ok_or_else(|| Error("unsupported legacy entity transform".into()))?;
        let mut cursor = Cursor::new(data);
        let flags = cursor.word()?;
        let pickable = cursor.word()? & 1 != 0;
        let mut world_matrix = [[0.0; 4]; 4];
        for row in &mut world_matrix {
            row[..3].copy_from_slice(&vector(&mut cursor)?);
        }
        world_matrix[3][3] = 1.0;
        if flags & 0x10000 != 0 {
            cursor.word()?;
        }
        let parent = if flags & 0x20000 != 0 {
            reference(cursor.word()?)
        } else {
            None
        };
        if flags & 0x100000 != 0 {
            cursor.word()?;
        }
        cursor.finish()?;
        let mut current_mesh = None;
        let mut meshes = Vec::new();
        if let Some(data) = chunk.section(0x4000)? {
            let mut cursor = Cursor::new(data);
            current_mesh = reference(cursor.word()?);
            let count = cursor.count(4)?;
            for _ in 0..count {
                meshes.push(reference(cursor.word()?));
            }
            cursor.finish()?;
        }
        Ok(Self {
            pickable,
            world_matrix,
            parent,
            current_mesh,
            meshes,
        })
    }
}

fn vector(cursor: &mut Cursor<'_>) -> Result<[f32; 3]> {
    let vector = [
        f32::from_bits(cursor.word()?),
        f32::from_bits(cursor.word()?),
        f32::from_bits(cursor.word()?),
    ];
    if vector.iter().any(|v| !v.is_finite()) {
        return invalid("non-finite geometry");
    }
    Ok(vector)
}

pub(super) fn reference(word: u32) -> Option<u32> {
    if word == u32::MAX { None } else { Some(word) }
}
fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO geometry: {why}")))
}
