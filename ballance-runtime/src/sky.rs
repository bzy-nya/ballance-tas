//! Geometry and camera tracking for Ballance's sky.
use crate::{Error, Result};
use ballance_host::{
    assets::{geometry::Mesh, parameter::Value},
    scene::{SceneContext, identity},
};

pub(crate) struct SkyGeometry {
    pub radius: f32,
    pub y: f32,
    pub height: Option<f32>,
    pub sides: i32,
    pub top: bool,
    pub bottom: bool,
}
impl SkyGeometry {
    pub(crate) fn create(
        &self,
        scene: &mut SceneContext,
        resource: &str,
        dynamic: bool,
        materials: &[Option<u32>],
        color: [f32; 4],
        distortion: Value,
        orientation: Value,
    ) -> Result<u32> {
        let Self {
            radius,
            y,
            height,
            sides,
            top,
            bottom,
        } = *self;
        let step = 2.0 * std::f32::consts::PI / sides as f32;
        let height = if let Some(height) = height {
            height
        } else {
            let cr = step.cos() * radius;
            let sr = step.sin() * radius;
            (sr * sr + (radius - cr) * (radius - cr)).sqrt()
        };
        let mut mesh = Mesh {
            flags: 0x82,
            positions: vec![],
            normals: vec![],
            uvs: vec![],
            colors: vec![],
            triangles: vec![],
            material_indices: vec![],
            materials: std::iter::once(None)
                .chain((0..materials.len()).map(|i| materials[i].map(|_| i as u32)))
                .collect(),
        };
        for side in 0..sides {
            let first = mesh.positions.len() as u16;
            let a = step * side as f32 + 1.25 * std::f32::consts::PI;
            let b = step * (side + 1) as f32 + 1.25 * std::f32::consts::PI;
            let (cb, sb, ca, sa) = (
                a.cos() * radius,
                a.sin() * radius,
                b.cos() * radius,
                b.sin() * radius,
            );
            let (yt, yb) = (y + height * 0.5, y - height * 0.5);
            mesh.positions
                .extend([[cb, yb, sb], [ca, yb, sa], [ca, yt, sa], [cb, yt, sb]]);
            mesh.uvs
                .extend([[1.0, 1.0], [0.0, 1.0], [0.0, 0.0], [1.0, 0.0]]);
            mesh.triangles
                .extend([[first + 2, first, first + 1], [first + 2, first + 3, first]]);
            mesh.material_indices.extend([side as u16 + 1; 2]);
            let uv = |x: f32, z: f32| {
                let scale = std::f32::consts::FRAC_PI_4.sin() / (x * x + z * z).sqrt();
                [x * scale + 0.5, -z * scale + 0.5]
            };
            if top {
                let i = mesh.positions.len() as u16;
                mesh.positions
                    .extend([[cb, yt, sb], [ca, yt, sa], [0.0, yt, 0.0]]);
                mesh.uvs.extend([uv(cb, sb), uv(ca, sa), [0.5, 0.5]]);
                mesh.triangles.push([i, i + 1, i + 2]);
                mesh.material_indices.push(sides as u16 + 1);
            }
            if bottom {
                let i = mesh.positions.len() as u16;
                mesh.positions
                    .extend([[cb, yb, sb], [0.0, yb, 0.0], [ca, yb, sa]]);
                mesh.uvs.extend([uv(cb, sb), [0.5, 0.5], uv(ca, sa)]);
                mesh.triangles.push([i, i + 1, i + 2]);
                mesh.material_indices
                    .push(sides as u16 + u16::from(top) + 1);
            }
        }
        mesh.normals.resize(mesh.positions.len(), [0.0; 3]);
        mesh.colors.resize(mesh.positions.len(), color);
        let mesh_id = scene.create(32, b"TT_Sky_Mesh".to_vec(), resource, dynamic)?;
        // Null slots have no triangles bound to a valid material.
        scene.generated_meshes.insert(
            mesh_id,
            (mesh, materials.iter().map(|id| id.unwrap_or(0)).collect()),
        );
        let entity = scene.create(33, b"TT_Sky_Entity".to_vec(), resource, dynamic)?;
        let object = scene.object_mut(entity)?;
        object.current_mesh = Some(mesh_id);
        object
            .properties
            .insert("sky_distortion".into(), distortion);
        object
            .properties
            .insert("sky_orientation".into(), orientation);
        object
            .properties
            .insert("render_first".into(), Value::truth(true));
        object
            .properties
            .insert("z_test".into(), Value::truth(false));
        object
            .properties
            .insert("z_write".into(), Value::truth(false));
        Ok(entity)
    }
}
pub(crate) fn update(
    scene: &mut SceneContext,
    entity: u32,
    materials: &[Option<u32>],
    color: [f32; 4],
    hidden: bool,
) -> Result<()> {
    let mesh_id = scene
        .object(entity)?
        .current_mesh
        .ok_or_else(|| Error("sky has no mesh".into()))?;
    let (mesh, map) = scene
        .generated_meshes
        .get_mut(&mesh_id)
        .ok_or_else(|| Error("sky mesh was deleted".into()))?;
    *map = materials.iter().map(|id| id.unwrap_or(0)).collect();
    mesh.materials = std::iter::once(None)
        .chain(
            materials
                .iter()
                .enumerate()
                .map(|(i, id)| id.map(|_| i as u32)),
        )
        .collect();
    mesh.colors.fill(color);
    scene.note_visual_dirty(mesh_id);
    scene.object_mut(entity)?.hidden = hidden;
    if hidden {
        return Ok(());
    }
    let orientation = scene.object(entity)?.properties["sky_orientation"].object_id()?;
    let mut matrix = orientation
        .map(|id| scene.matrix(id))
        .transpose()?
        .unwrap_or_else(identity);
    if let Some(camera) = scene
        .environment
        .get("active_camera")
        .map(|v| v.object_id())
        .transpose()?
        .flatten()
    {
        matrix[3] = scene.matrix(camera)?[3];
    }
    scene.set_matrix(entity, matrix, false)?;
    Ok(())
}
