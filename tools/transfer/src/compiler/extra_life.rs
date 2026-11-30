//! Extract the pickup radius, particle bursts and animation tracks of the life bonus.
use super::{SceneResource, emitters, object_refs, platform_sensors, swing::wired};
use ballance_host::binding::Effect;
use ballance_runtime::{
    mechanism::{extra_life::ExtraLife, proximity::FloorProbe},
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result};

pub fn extra_life(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized extra life resource".into()))
}

fn extract(scene: &SceneResource) -> Option<Gameplay> {
    use Effect::*;
    if !scene.operations.is_empty() {
        return None;
    }
    if ![
        (56, Show),
        (66, GetCell),
        (71, BinarySwitch),
        (97, ScaleableProximity),
        (105, ActivateScript),
        (111, Hide),
        (118, Hide),
        (125, Hide),
        (150, ScaleableProximity),
        (158, ActivateScript),
        (164, Show),
        (186, RayIntersection),
        (195, Op),
        (202, BinaryMemory),
        (206, DeactivateScript),
        (212, SendMessage),
        (218, SendMessage),
        (225, Hide),
        (233, ActivateScript),
    ]
    .into_iter()
    .all(|(id, kind)| scene.graph.behaviors.get(&id).and_then(|b| b.effect()) == Some(kind))
        || !wired(
            scene,
            261,
            &[
                (66, 0, 71, 0, 0),
                (261, 0, 66, 0, 0),
                (97, 0, 56, 0, 0),
                (97, 1, 111, 0, 0),
                (71, 1, 97, 1, 0),
                (195, 0, 186, 0, 1),
                (71, 0, 195, 0, 0),
                (186, 0, 202, 0, 0),
                (186, 1, 202, 1, 0),
                (202, 0, 97, 0, 0),
                (56, 0, 164, 0, 0),
                (111, 0, 125, 0, 0),
                (125, 0, 118, 0, 0),
                (164, 0, 105, 0, 0),
                (118, 0, 206, 0, 0),
                (150, 0, 158, 0, 0),
                (105, 0, 150, 0, 0),
                (206, 0, 150, 1, 0),
                (71, 1, 111, 0, 0),
                (212, 0, 218, 0, 0),
                (218, 0, 97, 1, 0),
                (218, 0, 111, 0, 0),
                (202, 1, 225, 0, 0),
                (225, 0, 97, 0, 0),
                (158, 0, 233, 0, 0),
                (233, 0, 212, 0, 0),
            ],
        )?
    {
        return None;
    }
    if ![
        (272, Interpolator),
        (283, Interpolator),
        (300, BezierProgression),
        (310, Scale),
        (326, BezierProgression),
        (332, SetEmissive),
        (343, SetPosition),
        (352, Interpolator),
        (357, BinarySwitch),
        (364, Show),
        (379, TextureSine),
    ]
    .into_iter()
    .all(|(id, kind)| scene.graph.behaviors.get(&id).and_then(|b| b.effect()) == Some(kind))
        || !wired(
            scene,
            398,
            &[
                (272, 0, 332, 0, 0),
                (300, 0, 300, 0, 1),
                (300, 1, 300, 1, 1),
                (326, 0, 326, 0, 1),
                (326, 1, 352, 0, 0),
                (343, 0, 272, 0, 0),
                (352, 0, 343, 0, 0),
                (300, 1, 283, 0, 0),
                (283, 0, 310, 0, 0),
                (300, 0, 283, 0, 0),
                (326, 1, 326, 1, 1),
                (326, 0, 352, 0, 0),
                (357, 0, 364, 0, 0),
                (398, 0, 357, 0, 0),
                (364, 0, 326, 0, 0),
                (398, 0, 300, 0, 0),
                (310, 0, 379, 0, 0),
            ],
        )?
    {
        return None;
    }

    let mut removed = Default::default();
    let references = object_refs::extract(scene, &mut removed);
    let emitters = emitters::extract(scene, &mut removed);
    if scene.graph.behaviors.len() != 32 + removed.len() {
        return None;
    }
    let node = |id| scene.graph.behaviors.get(&id);
    let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let val = |id, i| scene.parameters.value(input(id, i)?).ok();
    let value_slot = |id| scene.parameters.value(id).ok();
    let target = |id| value_slot(node(id)?.target?)?.object_id().ok()?;
    let read_object = |id, i| val(id, i)?.object_id().ok()?;
    let owner = scene
        .owners
        .iter()
        .find(|(_, o)| o.scripts.contains(&261) && o.scripts.contains(&398))?
        .0;
    if read_object(97, 2)? != *owner
        || read_object(150, 2)? != *owner
        || read_object(186, 2)? != *owner
        || read_object(343, 1)? != *owner
        || read_object(105, 1)? != 398
        || read_object(206, 0)? != 398
        || target(56)? != target(111)?
        || target(56)? != target(343)?
        || target(56)? != target(310)?
        || target(125)? != target(164)?
        || target(118)? != target(225)?
        || target(118)? != target(364)?
        || val(66, 0)?.as_int().ok()? != 0
        || val(66, 1)?.as_int().ok()? != 4
        || val(300, 0)?.as_word().ok()? != val(326, 0)?.as_word().ok()?
        || val(379, 3)?.as_int().ok()? != -1
        || val(310, 1)?.boolean().ok()?
        || !val(310, 2)?.boolean().ok()?
        || !val(343, 2)?.boolean().ok()?
        || ![56, 111, 118, 125, 164, 225, 364]
            .into_iter()
            .all(|id| val(id, 0).is_some_and(|v| v.boolean() == Ok(false)))
    {
        return None;
    }
    let vector = |id, i| val(id, i)?.vector().ok();
    let scalar = |id, i| val(id, i)?.float().ok();
    let color = |id, i| val(id, i)?.float_values().ok()?.try_into().ok();
    let def = ExtraLife {
        controller: 261,
        animation: 398,
        owner: *owner,
        level: node(66)?.target?,
        player: input(97, 1)?,
        gameplay: input(212, 1)?,
        sound: input(218, 1)?,
        bursts: [read_object(158, 1)?, read_object(233, 1)?],
        visible_range: platform_sensors::distance_rule_with_previous(scene, node(97)?, 12, 1)?,
        pickup_range: platform_sensors::distance_rule_with_previous(scene, node(150)?, 4, 1)?,
        floor: FloorProbe {
            group: val(195, 0)?.string().ok()?.to_vec(),
            origin: vector(186, 0)?,
            direction: vector(186, 1)?,
            depth: scalar(186, 3)?,
        },
        sphere: target(56)?,
        silver_ball: target(164)?,
        shadow: target(364)?,
        shadow_material: target(332)?,
        surface: target(379)?,
        pulse_ms: f32::from_bits(val(300, 0)?.as_word().ok()?),
        scale_curve: val(300, 3)?.clone().into_curve().ok()?,
        height_curve: val(326, 3)?.clone().into_curve().ok()?,
        scale: [vector(283, 0)?, vector(283, 1)?],
        offset: [vector(352, 0)?, vector(352, 1)?],
        color: [color(272, 0)?, color(272, 1)?],
        texture_amplitude: [scalar(379, 0)?, scalar(379, 1)?],
        texture_velocity: scalar(379, 2)?,
        texture_time: *node(379)?.local_parameters.get(1)?,
        initial_uvs: *node(379)?.local_parameters.first()?,
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::ExtraLife(def.into())),
        emitters,
        references,
        members: super::template_members(scene),
        ..Default::default()
    })
}
