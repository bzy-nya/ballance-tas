//! TT Sky's procedural objects and control state; projection callbacks belong
//! to the renderer consuming the sky properties.
use crate::{
    Error, Result,
    assets::{geometry::Mesh, parameter::*},
    behavior::{BlockContext, BlockResult},
    context::identity,
    host::RuntimeContext,
};
pub(super) fn execute(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
    let key = format!("sky:{}", r.global(c.node)?);
    let sides = c.local_value(0)?.as_int()?;
    let top = c.local_value(1)?.boolean()?;
    let bottom = c.local_value(2)?.boolean()?;
    if !(1..=6000).contains(&sides) {
        return Err(Error("invalid sky side count".into()));
    }
    let color: [f32; 4] = c
        .input_value(1)?
        .float_values()?
        .try_into()
        .map_err(|_| Error("invalid sky color".into()))?;
    let materials = (7..7 + sides as usize + usize::from(top) + usize::from(bottom))
        .map(|slot| {
            c.optional_input_value(slot)?
                .map(|v| v.object_id())
                .transpose()
                .map(Option::flatten)
        })
        .collect::<Result<Vec<_>>>()?;
    if c.input_active(0)? {
        c.consume_input(0)?;
        c.activate_output(0)?;
        let radius = c.input_value(3)?.float()?;
        let y = c.input_value(6)?.float()?;
        let quadratic = c.input_value(4)?.boolean()?;
        let step = 2.0 * std::f32::consts::PI / sides as f32;
        let height = if quadratic {
            let cr = step.cos() * radius;
            let sr = step.sin() * radius;
            (sr * sr + (radius - cr) * (radius - cr)).sqrt()
        } else {
            c.input_value(5)?.float()?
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
        let distortion = c.input_value(0)?;
        let orientation = c.input_value(2)?;
        let behavior = r.global(c.node)?;
        let mut scene = r.scene.borrow_mut();
        let dynamic = scene.object(behavior)?.dynamic;
        let mesh_id = scene.create(32, b"TT_Sky_Mesh".to_vec(), r.resource, dynamic)?;
        // Null slots have no triangles bound to a valid material.
        scene.generated_meshes.insert(
            mesh_id,
            (mesh, materials.iter().map(|id| id.unwrap_or(0)).collect()),
        );
        let entity = scene.create(33, b"TT_Sky_Entity".to_vec(), r.resource, dynamic)?;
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
        scene
            .environment
            .insert(key.clone(), Value::object(ENTITY_3D, Some(entity)));
    }
    let mut scene = r.scene.borrow_mut();
    let entity = scene
        .environment
        .get(&key)
        .map(|v| v.object_id())
        .transpose()?
        .flatten()
        .ok_or_else(|| Error("sky has not been started".into()))?;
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
    if c.input_active(1)? {
        c.consume_input(1)?;
        c.activate_output(1)?;
        scene.object_mut(entity)?.hidden = true;
        return Ok(BlockResult::Done);
    }
    scene.object_mut(entity)?.hidden = false;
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
    Ok(BlockResult::ActivateNextFrame)
}

pub(super) fn reset(c: &BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<()> {
    let key = format!("sky:{}", r.global(c.node)?);
    let mut scene = r.scene.borrow_mut();
    if let Some(value) = scene.environment.remove(&key)
        && let Some(entity) = value.object_id()?
    {
        // SkyCallBack destroys the entity without its mesh
        // (TT_Gravity_RT.dll 0x10005fd8).
        scene.delete(&[entity].into());
    }
    Ok(())
}
