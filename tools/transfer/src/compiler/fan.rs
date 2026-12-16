//! Read the stock fan prefab into its wind zones, rotor, sound pool and emitters.
use super::{SceneResource, platform_sensors::distance_rule, swing::wired};
use ballance_host::binding::Effect;
use ballance_runtime::{
    mechanism::fan::Fan,
    particles::{ParticleSource, Shape},
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result};

// Slots here identify parts of the original prefab during conversion.
fn matches_fan(scene: &SceneResource) -> Option<bool> {
    use Effect::*;
    let expected = [
        (10, Op),
        (26, CreateString),
        (37, SetCell),
        (46, Op),
        (57, CounterV2),
        (77, GetCell),
        (175, PlanarParticleSystem),
        (188, Rotate),
        (281, PlanarParticleSystem),
        (286, PerSecond),
        (306, BinarySwitch),
        (314, ActivateScript),
        (340, ScaleableProximity),
        (350, GetCell),
        (361, Identity),
        (387, ScaleableProximity),
        (398, BoxBoxIntersection),
        (403, BinarySwitch),
        (412, Identity),
        (417, BinarySwitch),
        (433, SetPhysicsForce),
        (458, GetCell),
        (462, DeactivateScript),
        (467, DeactivateScript),
        (472, DeactivateScript),
        (498, ScaleableProximity),
        (513, RowSearch),
        (523, GetCell),
        (534, SetCell),
        (549, WavePlayer),
        (560, SetCell),
        (573, ProximityVolumeControl),
        (581, Op),
        (587, BinarySwitch),
        (597, Identity),
        (602, BinarySwitch),
        (611, Identity),
        (620, Identity),
    ];
    Some(
        scene.graph.behaviors.len() == 44
            && scene.operations.is_empty()
            && super::source_effects(scene).into_iter().eq(expected)
            && wired(
                scene,
                66,
                &[
                    (57, 1, 46, 0, 0),
                    (37, 0, 57, 1, 0),
                    (26, 0, 37, 0, 0),
                    (46, 0, 26, 0, 0),
                    (66, 0, 57, 0, 0),
                    (57, 0, 66, 0, 0),
                ],
            )?
            && wired(
                scene,
                82,
                &[(10, 0, 77, 0, 0), (82, 0, 10, 0, 0), (77, 0, 66, 0, 0)],
            )?
            && wired(
                scene,
                293,
                &[
                    (293, 0, 281, 0, 0),
                    (293, 0, 175, 0, 0),
                    (286, 0, 188, 0, 0),
                    (188, 0, 286, 0, 1),
                    (293, 0, 286, 0, 0),
                ],
            )?
            && wired(
                scene,
                449,
                &[
                    (387, 1, 350, 0, 0),
                    (387, 0, 398, 0, 0),
                    (449, 1, 387, 1, 0),
                    (403, 0, 361, 0, 0),
                    (417, 0, 412, 0, 0),
                    (398, 0, 417, 0, 0),
                    (398, 1, 403, 0, 0),
                    (412, 0, 433, 0, 0),
                    (361, 0, 433, 1, 0),
                    (449, 2, 403, 0, 0),
                    (449, 0, 387, 0, 0),
                    (449, 0, 361, 0, 0),
                ],
            )?
            && wired(
                scene,
                642,
                &[
                    (560, 0, 573, 0, 0),
                    (573, 0, 549, 0, 0),
                    (573, 1, 549, 1, 0),
                    (513, 0, 523, 0, 0),
                    (642, 1, 498, 1, 0),
                    (523, 0, 581, 0, 0),
                    (581, 0, 560, 0, 0),
                    (549, 1, 534, 0, 2),
                    (642, 0, 597, 0, 0),
                    (597, 0, 498, 0, 0),
                    (498, 0, 587, 0, 0),
                    (498, 1, 602, 0, 0),
                    (587, 0, 611, 0, 0),
                    (611, 0, 513, 0, 0),
                    (602, 0, 620, 0, 0),
                    (620, 0, 573, 1, 0),
                    (642, 2, 498, 1, 0),
                    (642, 2, 602, 0, 0),
                ],
            )?
            && wired(
                scene,
                658,
                &[
                    (458, 0, 306, 0, 0),
                    (306, 1, 467, 0, 0),
                    (658, 0, 458, 0, 0),
                    (340, 0, 314, 0, 0),
                    (314, 0, 449, 0, 0),
                    (340, 1, 462, 0, 0),
                    (462, 0, 449, 1, 0),
                    (467, 0, 472, 0, 0),
                    (472, 0, 340, 1, 0),
                    (306, 0, 340, 0, 0),
                    (340, 0, 642, 0, 0),
                    (340, 1, 642, 1, 0),
                    (472, 0, 642, 2, 0),
                    (472, 0, 449, 2, 0),
                ],
            )?,
    )
}

pub fn fan(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized fan prefab or wind parameters".into()))
}

fn extract(scene: &SceneResource) -> Option<Gameplay> {
    if !matches_fan(scene)? {
        return None;
    }
    let g = &scene.graph;
    let node = |id| g.behaviors.get(&id);
    let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let out = |id| node(id)?.output_parameters.first().copied();
    let val = |id, i| scene.parameters.value(input(id, i)?).ok();
    let int = |id, i| val(id, i)?.as_int().ok();
    let object = |id| scene.parameters.value(id).ok()?.object_id().ok();
    let owners: Vec<_> = scene
        .owners
        .iter()
        .flat_map(|(&owner, b)| b.scripts.iter().map(move |&s| (s, owner)))
        .collect();
    let owner = |id| {
        owners
            .iter()
            .find(|(s, _)| *s == id)
            .map(|(_, owner)| *owner)
    };
    if owners.len() != 3
        || [82, 293, 658].into_iter().any(|n| {
            owner(n).is_none()
                || !node(n).is_some_and(|b| {
                    b.input_ports.len() == 1 && g.ports[&b.input_ports[0]].flags & 0x100 != 0
                })
        })
    {
        return None;
    }
    let rotor = node(188)?.target?;
    if object(rotor)? != object(input(188, 2)?)?
        || val(188, 3)?.boolean().ok()?
        || val(433, 0)?.vector().ok()? != [0.; 3]
        || int(57, 1)? != 0
        || int(57, 2)? != 1
        || int(46, 1)? != 1
        || val(26, 0)?.string().ok()? != b""
        || val(10, 0)?.string().ok()? != b"CurrentLevel"
        || [(77, 2), (350, 1), (458, 4)]
            .into_iter()
            .any(|(id, col)| int(id, 0) != Some(0) || int(id, 1) != Some(col))
        || val(398, 2)?.boolean().ok()?
        || val(398, 3)?.boolean().ok()?
        || !val(314, 0)?.boolean().ok()?
        || object(input(314, 1)?)? != Some(293)
        || object(input(467, 0)?)? != Some(658)
        || object(input(472, 0)?)? != Some(293)
        || object(input(462, 0)?)? != Some(293)
        || !val(549, 2)?.boolean().ok()?
        || val(549, 1)?.float().ok()? != 0.
        || (0..4)
            .map(|i| int(513, i))
            .ne([Some(1), Some(0), Some(1), Some(0)])
    {
        return None;
    }
    let stream = |id| {
        let b = node(id)?;
        Some(ParticleSource {
            handle: id,
            entity: owner(293)?,
            shape: Shape::Planar,
            burst_frames: None,
            properties: b.input_parameters.iter().copied().map(Some).collect(),
            settings: b.local_parameters.clone(),
            initially_requested: true,
        })
    };
    let sound_pool = node(37)?.target?;
    let table = scene.tables.get(&object(sound_pool)??)?;
    let count = usize::try_from(int(57, 0)?).ok()?;
    if count != table.rows.len() {
        return None;
    }
    let prefix = val(26, 1)?.string().ok()?;
    let sounds = (1..=count)
        .map(|n| [prefix, n.to_string().as_bytes()].concat())
        .collect();
    let def = Fan {
        setup: 82,
        controller: 658,
        blades: 293,
        level: node(458)?.target?,
        level_output: out(10)?,
        position_output: out(77)?,
        ball_output: out(350)?,
        ball_position: input(340, 1)?,
        wake_center: input(340, 2)?,
        sound_center: input(498, 2)?,
        wind_center: input(387, 2)?,
        air_column: input(398, 1)?,
        wake_distance: distance_rule(scene, node(340)?, 12)?,
        wind_distance: distance_rule(scene, node(387)?, 5)?,
        sound_distance: distance_rule(scene, node(498)?, 12)?,
        wind_handle: 433,
        strength: input(433, 4)?,
        basis: input(433, 3)?,
        direction: val(433, 2)?.vector().ok()?,
        sound_pool,
        sound_row: out(513)?,
        sound: out(581)?,
        can_start_sound: virtools_runtime::query::Query::new(scene)
            .source(input(587, 0)?)
            .ok()?,
        can_stop_sound: virtools_runtime::query::Query::new(scene)
            .source(input(602, 0)?)
            .ok()?,
        sounds,
        volume_near: val(573, 2)?.float().ok()?,
        volume_far: val(573, 3)?.float().ok()?,
        rotor,
        axis: val(188, 0)?.vector().ok()?,
        angular_speed: val(286, 0)?.float().ok()?,
        streams: [stream(281)?, stream(175)?],
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::Fan(def.into())),
        members: super::template_members(scene),
        ..Default::default()
    })
}
