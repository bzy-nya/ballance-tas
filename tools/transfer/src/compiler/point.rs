//! Bind the stock point crystal and its orbiting pieces.
use super::{SceneResource, emitters, object_refs, platform_sensors, swing::wired};
use ballance_host::binding::Effect;
use ballance_runtime::{
    mechanism::point::PointCrystal,
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result};
fn matches_controller(scene: &SceneResource) -> Option<bool> {
    use Effect::*;
    let expected = [
        (132, Extra),
        (138, BinarySwitch),
        (160, RayIntersection),
        (171, Op),
        (181, SetCell),
        (189, ParameterSelector),
        (198, Op),
        (224, ScaleableProximity),
        (233, GetCell),
        (242, ParameterSelector),
        (250, Op),
        (255, RestoreIc7E0F),
        (260, DeactivateScript),
        (265, DeactivateScript),
        (270, DeactivateScript),
        (275, DeactivateScript),
        (280, DeactivateScript),
        (285, DeactivateScript),
        (290, DeactivateScript),
        (309, GetCell),
        (315, SendMessage),
        (326, GetCell),
        (344, IteratorIf),
        (354, SetCell),
        (362, Test),
        (375, SendMessage),
        (381, SendMessage),
        (409, CreateString),
        (419, Debug),
    ];
    Some(
        expected.into_iter().all(|(slot, kind)| {
            scene.graph.behaviors.get(&slot).and_then(|b| b.effect()) == Some(kind)
        }) && wired(
            scene,
            300,
            &[
                (275, 0, 255, 0, 0),
                (300, 0, 265, 0, 0),
                (265, 0, 260, 0, 0),
                (260, 0, 290, 0, 0),
                (290, 0, 285, 0, 0),
                (285, 0, 270, 0, 0),
                (270, 0, 280, 0, 0),
                (280, 0, 275, 0, 0),
            ],
        )? && wired(
            scene,
            369,
            &[
                (362, 0, 354, 0, 0),
                (326, 0, 344, 0, 0),
                (362, 1, 344, 1, 1),
                (344, 1, 362, 0, 0),
                (369, 0, 326, 0, 0),
            ],
        )? && wired(
            scene,
            447,
            &[
                (233, 0, 138, 0, 0),
                (447, 0, 233, 0, 0),
                (198, 0, 160, 0, 1),
                (160, 1, 189, 1, 0),
                (160, 0, 189, 0, 0),
                (138, 0, 198, 0, 0),
                (189, 0, 132, 2, 0),
                (189, 0, 224, 0, 1),
                (224, 0, 132, 0, 0),
                (224, 1, 132, 1, 0),
                (132, 0, 224, 1, 0),
                (242, 0, 250, 0, 0),
                (250, 0, 309, 0, 0),
                (309, 0, 171, 0, 0),
                (171, 0, 181, 0, 0),
                (138, 1, 300, 0, 0),
                (138, 1, 132, 1, 0),
                (132, 2, 132, 1, 0),
                (181, 0, 315, 0, 0),
                (132, 0, 375, 0, 0),
                (375, 0, 242, 0, 0),
                (381, 0, 242, 1, 0),
                (132, 1, 381, 0, 0),
                (132, 0, 369, 0, 0),
                (181, 0, 409, 0, 0),
                (409, 0, 419, 0, 0),
            ],
        )?,
    )
}
pub fn point(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized point crystal resource".into()))
}
fn extract(scene: &SceneResource) -> Option<Gameplay> {
    if !scene.operations.is_empty() || !matches_controller(scene)? {
        return None;
    }
    let mut removed = Default::default();
    let references = object_refs::extract(scene, &mut removed);
    let emitters = emitters::extract(scene, &mut removed);
    let mut roots = scene
        .owners
        .iter()
        .flat_map(|(&owner, o)| o.scripts.iter().map(move |&actor| (owner, actor)))
        .filter(|(_, id)| !references.contains_key(id) && !emitters.contains_key(id));
    let (owner, controller) = roots.next()?;
    if roots.next().is_some()
        || controller != 447
        || scene.graph.behaviors.len() != 32 + removed.len()
    {
        return None;
    }
    let node = |id| scene.graph.behaviors.get(&id);
    let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let val = |id, i| scene.parameters.value(input(id, i)?).ok();
    let int = |id, i| val(id, i)?.as_int().ok();
    let local = |id, i: usize| {
        scene
            .parameters
            .value(*node(id)?.local_parameters.get(i)?)
            .ok()
    };
    let slot = |name: &[u8]| {
        scene.entities.iter().find_map(|(&id, v)| {
            (v.parent == Some(owner) && scene.objects[id as usize].name == name).then_some(id)
        })
    };
    let stop_actors = [265, 260, 290, 285, 270, 280, 275]
        .map(|id| val(id, 0)?.object_id().ok()?)
        .into_iter()
        .collect::<Option<Vec<_>>>()?;
    let count = usize::try_from(int(132, 1)?).ok()?;
    if !(1..=9).contains(&count)
        || val(160, 2)?.object_id().ok()? != Some(owner)
        || val(224, 2)?.object_id().ok()? != Some(owner)
        || !local(160, 1)?.boolean().ok()?
        || local(160, 0)?.boolean().ok()?
        || !val(255, 0)?.boolean().ok()?
        || [(233, 4), (326, 1), (309, 0), (181, 0)]
            .into_iter()
            .any(|(n, col)| int(n, 0) != Some(0) || int(n, 1) != Some(col))
        || int(344, 0)? != 3
        || int(344, 1)? != 1
        || int(354, 1)? != 4
        || val(354, 2)?.boolean().ok()?
        || int(362, 0)? != 1
        || val(189, 0)?.boolean().ok()?
        || !val(189, 1)?.boolean().ok()?
    {
        return None;
    }
    let satellites = (1..=count)
        .map(|i| slot(format!("P_Extra_Point_Ball{i}").as_bytes()))
        .collect::<Option<Vec<_>>>()?;
    let def = PointCrystal {
        controller,
        owner,
        pieces_handle: 132,
        player: input(132, 0)?,
        level: node(233)?.target?,
        sector: node(326)?.target?,
        objects: node(344)?.target?,
        energy: node(309)?.target?,
        gameplay_group: input(315, 1)?,
        sound_group: input(375, 1)?,
        points: [int(242, 0)?, int(242, 1)?],
        distance: platform_sensors::distance_rule(scene, node(224)?, 12)?,
        ground: ballance_runtime::mechanism::proximity::FloorProbe {
            group: val(198, 0)?.string().ok()?.to_vec(),
            origin: val(160, 0)?.vector().ok()?,
            direction: val(160, 1)?.vector().ok()?,
            depth: val(160, 3)?.float().ok()?,
        },
        floor: slot(b"P_Extra_Point_Floor")?,
        center: slot(b"P_Extra_Point_Ball0")?,
        satellites,
        hit_effects: input(132, 11)?,
        stop_actors,
        trigger_radius: val(132, 2)?.float().ok()?,
        hit_distance_squared: val(132, 3)?.float().ok()?,
        orbit_speed: val(132, 4)?.float().ok()?,
        scatter_strength: val(132, 5)?.float().ok()?,
        scatter_damping: val(132, 6)?.float().ok()?,
        pull_strength: val(132, 7)?.float().ok()?,
        pull_damping: val(132, 8)?.float().ok()?,
        pull_spread: val(132, 9)?.float().ok()?,
        scatter_ms: val(132, 10)?.float().ok()?,
        sample_frames: local(132, 11)?.boolean().ok()?.then_some(int(132, 13)?),
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::PointCrystal(def.into())),
        references,
        emitters,
        members: super::template_members(scene),
        ..Default::default()
    })
}
