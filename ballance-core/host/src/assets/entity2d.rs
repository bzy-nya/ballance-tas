#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entity2d {
    pub flags: u32,
    pub rect: [f32; 4],
    pub source: [f32; 4],
    pub z_order: i32,
    pub parent: Option<u32>,
    pub material: Option<u32>,
}
