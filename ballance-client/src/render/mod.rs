//! Bevy rendering of Ballance scene resources and fixed-function materials.

pub mod fixed;
pub(crate) mod fixed_pass;
pub(crate) mod game_pass;
mod movie;
pub mod rt;
pub mod scene;

pub mod background;
pub mod overlay;
pub mod particles;
pub mod sprites;

use bevy::prelude::*;

// Shared by raster instances and meshes baked into the static ray-tracing BLAS.
fn normal_matrix(world: Mat4) -> Mat3 {
    Mat3::from_mat4(world).inverse_or_zero().transpose()
}

pub struct RenderAssets<'a> {
    pub meshes: &'a mut Assets<Mesh>,
    pub materials: &'a mut Assets<fixed::FixedMaterial>,
    pub images: &'a mut Assets<Image>,
}
