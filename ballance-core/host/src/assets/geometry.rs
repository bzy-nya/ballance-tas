//! Authored mesh topology and entity world transforms. Physicalization still
//! needs the game's behavior graph; a visible mesh is not automatically solid.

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

/// Warp an authored texture coordinate at the given animation phase.
pub fn wave_uv([u, v]: [f32; 2], amplitude: [f32; 2], phase: f32) -> [f32; 2] {
    [
        u + (0.5 - u) * amplitude[0] * phase.cos(),
        v + (0.5 - v) * amplitude[1] * phase.sin(),
    ]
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

fn default_pickable() -> bool {
    true
}
