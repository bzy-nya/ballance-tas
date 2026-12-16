//! The authored camera track, sky textures and lights of the menu level.
use super::{SceneResource, emitters};
use ballance_runtime::{
    menu_background::{MenuBackground, PortalLight},
    scene::Gameplay,
};
use virtools_runtime::{Error, Result};

pub fn extract(s: &SceneResource) -> Result<Gameplay> {
    background(s).ok_or_else(|| Error("unrecognized 3D menu background".into()))
}
fn background(s: &SceneResource) -> Option<Gameplay> {
    if !s.operations.is_empty() {
        return None;
    }
    let node = |id| s.graph.behaviors.get(&id);
    let val = |id, i: usize| s.parameters.value(*node(id)?.input_parameters.get(i)?).ok();
    let local = |id, i: usize| s.parameters.value(*node(id)?.local_parameters.get(i)?).ok();
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let obj = |id, i| val(id, i)?.object_id().ok()?;
    let time = |id, i| Some(f32::from_bits(val(id, i)?.as_word().ok()?));
    let rgba = |id, i| val(id, i)?.float_values().ok()?.try_into().ok();
    let name = |id, i| Some(val(id, i)?.string().ok()?.to_vec());
    let owner = |actor| {
        s.owners
            .iter()
            .find(|(_, o)| o.scripts.contains(&actor))
            .map(|(&id, _)| id)
    };
    let initialize = s.find(b"MenuLevel_Init", 8).ok()?;
    let roll = s.find(b"Ball_Stone Script", 8).ok()?;
    let face_camera = s.find(b"I_Zone_SuDu_Innen Script", 8).ok()?;
    let group = owner(initialize)?;
    let camera = target(347)?;
    let lamp = |id| {
        if obj(id, 1)? != camera
            || time(id, 2)? != 1.
            || local(id, 0)?.boolean().ok()?
            || local(id, 2)?.as_word().ok()? != 0
        {
            return None;
        }
        Some(PortalLight {
            object: if node(id)?.target.is_some() {
                target(id)?
            } else {
                owner(face_camera)?
            },
            offset: val(id, 0)?.vector().ok()?,
            axis: local(id, 1)?.as_int().ok()?,
        })
    };
    let fog = (0..5)
        .map(|i| Some(val(377, i)?.clone()))
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()?;
    let mut removed = Default::default();
    let emitters = emitters::extract(s, &mut removed);
    if ![39, 284, 276, 355]
        .into_iter()
        .all(|id| obj(id, 1).is_some_and(|actor| emitters.contains_key(&actor)))
        || obj(363, 1)? != roll
        || obj(53, 0)? != group
        || target(20)? != camera
        || val(20, 2)?.boolean().ok()?
        || val(20, 3)?.boolean().ok()?
        || local(325, 0)?.as_int().ok()? != 4
        || local(325, 1)?.boolean().ok()?
        || !local(325, 2)?.boolean().ok()?
        || !val(325, 4)?.boolean().ok()?
        || val(325, 6)?.float().ok()? != 0.
        || val(325, 2)?.object_id().ok()?.is_some()
        || !local(83, 0)?.boolean().ok()?
        || val(83, 0)?.as_int().ok()? != 31
        || !val(1075, 3)?.boolean().ok()?
        || !val(134, 1)?.boolean().ok()?
    {
        return None;
    }
    let def = MenuBackground {
        // The transfer pass resolves this permutation after binding the native scene.
        release_order: (0..(s.objects.len()
            + s.structures
                .values()
                .map(|v| v.members.len())
                .sum::<usize>()) as u32)
            .collect(),
        initialize,
        roll,
        face_camera,
        group,
        flames: [obj(39, 1)?, obj(284, 1)?, obj(276, 1)?, obj(355, 1)?],
        camera,
        camera_path: obj(20, 0)?,
        camera_curve: val(342, 3)?.clone().into_curve().ok()?,
        camera_ms: time(342, 0)?,
        ball_animation: obj(1075, 0)?,
        ball_curve: val(1075, 2)?.clone().into_curve().ok()?,
        ball_ms: time(1075, 1)?,
        lights: [lamp(1129)?, lamp(1115)?, lamp(1099)?],
        light_color: rgba(469, 0)?,
        fog,
        sky_materials: target(297)?,
        sky_row: val(198, 0)?.as_int().ok()?,
        sky_names: [
            name(189, 0)?,
            name(189, 1)?,
            name(189, 2)?,
            name(189, 3)?,
            name(189, 4)?,
        ],
        sky_material_prefix: name(164, 1)?,
        texture_path: name(104, 1)?,
        sky_dirs: [name(236, 1)?, name(236, 0)?],
        extensions: [name(414, 0)?, name(414, 1)?],
        color: [rgba(486, 0)?, rgba(486, 1)?],
        sky_radius: val(325, 3)?.float().ok()?,
        distortion: time(325, 0)?,
        texture_format: val(47, 0)?.clone(),
        texture_address: val(134, 2)?.clone(),
        thunder: target(392)?,
        thunder_delay: [time(405, 0)?, time(405, 1)?],
    };
    Some(Gameplay {
        menu_background: Some(def.into()),
        emitters,
        members: super::template_members(s),
        ..Default::default()
    })
}
