//! Bevy rendering of Ballance scene resources and fixed-function materials.

pub mod fixed;
mod movie;
pub mod scene;

pub mod background;
pub mod overlay;
pub mod particles;
pub mod sprites;

use bevy::prelude::*;

pub struct RenderAssets<'a> {
    pub meshes: &'a mut Assets<Mesh>,
    pub materials: &'a mut Assets<fixed::FixedMaterial>,
    pub images: &'a mut Assets<Image>,
}
