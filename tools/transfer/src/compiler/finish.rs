//! Extract the finish platform rig and the finale's camera, sound and animation assets.
use super::{
    SceneResource,
    moving_fixture::{body, body_shape, joint},
    object_refs,
};
use ballance_host::rigid_body::AppliedForce;
use ballance_runtime::{
    mechanism::{
        ending::Ending, finish::FinishBalloon, moving_fixture::Mount, proximity::DistanceRule,
    },
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result, query::Query};

pub fn finish(s: &SceneResource) -> Result<Gameplay> {
    extract(s).ok_or_else(|| Error("unrecognized finish balloon".into()))
}
fn extract(s: &SceneResource) -> Option<Gameplay> {
    if s.operations.len() != 4 {
        return None;
    }
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let val = |id, i| s.parameters.value(input(id, i)?).ok();
    let local = |id, i: usize| s.parameters.value(*node(id)?.local_parameters.get(i)?).ok();
    let target = |id| {
        s.parameters
            .value(node(id)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let obj = |id, i| val(id, i)?.object_id().ok()?;
    let vec = |id, i| val(id, i)?.vector().ok();
    let time = |id, i| Some(f32::from_bits(val(id, i)?.as_word().ok()?));
    let q = Query::new(s);
    let channel = |id, i| q.source(input(id, i)?).ok();
    let target_channel = |id| q.source(node(id)?.target?).ok();
    let controller = s.find(b"PE_Balloon Script", 8).ok()?;
    let owner = *s
        .owners
        .iter()
        .find(|(_, o)| o.scripts.contains(&controller))?
        .0;
    let mut parts = vec![body(s, node(895)?)?, body(s, node(940)?)?];
    for (selector, physics) in [(841, 815), (745, 695)] {
        let prototype = body_shape(s, node(physics)?, true)?;
        if node(selector)?.input_parameters.len() != 8 {
            return None;
        }
        for &entity in &node(selector)?.input_parameters {
            if s.parameters.value(entity).ok()?.object_id().ok()?? as usize >= s.objects.len() {
                return None;
            }
            let mut part = prototype.clone();
            part.entity = q.source(entity).ok()?;
            parts.push(part);
        }
    }
    let mut mounts = Vec::new();
    for id in [
        601, 621, 647, 238, 220, 328, 292, 256, 346, 274, 310, 440, 530, 494, 458, 422, 476, 387,
        404, 512,
    ] {
        let b = node(id)?;
        let effect = b.effect()?;
        mounts.push(Mount {
            handle: id,
            entity: b.target?,
            joint: joint(effect, &b.input_parameters)?,
        });
    }
    let force = |id| {
        Some(AppliedForce {
            handle: id,
            target: node(id)?.target?,
            position: input(id, 0)?,
            position_frame: input(id, 1)?,
            direction: input(id, 2)?,
            direction_frame: input(id, 3)?,
            magnitude: input(id, 4)?,
        })
    };
    let sensor = |id| {
        if local(id, 2)?.as_word().ok()? != 4 || val(id, 3)?.boolean().ok()? {
            return None;
        }
        Some(DistanceRule {
            threshold: val(id, 0)?.float().ok()?,
            axes: local(id, 3)?.as_word().ok()?,
            squared: local(id, 4)?.boolean().ok()?,
            min_distance: val(id, 4)?.float().ok()?,
            max_distance: val(id, 5)?.float().ok()?,
            min_delay: val(id, 6)?.as_int().ok()?,
            max_delay: val(id, 7)?.as_int().ok()?,
        })
    };
    if target(1159)? != target(940)?
        || obj(1215, 2)? != target(1159)?
        || obj(1184, 2)? != target(1159)?
        || obj(1678, 1)? != owner
        || obj(1305, 1)? != owner
        || val(1231, 2)?.as_int().ok()? != 12
        || val(1549, 2)?.as_int().ok()? != 11
        || channel(1215, 1)? != channel(1184, 1)?
        || val(1626, 0)?.object_id().ok()?.is_some()
    {
        return None;
    }
    let grab_animation = obj(1453, 0)?;
    if s.presentation.animation_groups.get(&grab_animation)?.len() != 8 {
        return None;
    }
    let ending = Ending {
        origin: owner,
        craft: target(1305)?,
        rotor: target(1576)?,
        target: target(1325)?,
        ball_frame: target(1315)?,
        waypoints: target(1363)?,
        camera: target_channel(1288)?,
        player: channel(1315, 1)?,
        wood_ball: target_channel(1433)?,
        engine: target_channel(1512)?,
        music: target_channel(1563)?,
        grab_sound: target_channel(1477)?,
        approach: vec(1305, 0)?,
        camera_offset: vec(1288, 0)?,
        craft_axis: vec(1337, 0)?,
        rotor_axis: vec(1576, 0)?,
        rotation_speed: time(1294, 0)?,
        sound_range: [time(1498, 2)?, time(1498, 3)?],
        speed_range: [time(1526, 0)?, time(1526, 1)?],
        grab_animation,
        grab_ms: time(1453, 1)?,
        grab_curve: val(1453, 2)?.clone().into_curve().ok()?,
        flash: target(1678)?,
        flash_offset: vec(1678, 0)?,
        flash_scale: [vec(1667, 0)?, vec(1667, 1)?],
        flash_ms: time(1695, 0)?,
        flash_curve: val(1695, 3)?.clone().into_curve().ok()?,
    };
    let balloon = FinishBalloon {
        controller,
        owner,
        level: target_channel(1142)?,
        player: channel(1215, 1)?,
        platform: target(1159)?,
        platform_channel: target_channel(1159)?,
        wake_handle: 1159,
        parts,
        mounts,
        lift: [
            force(1007)?,
            force(992)?,
            force(1094)?,
            force(1109)?,
            force(1043)?,
            force(1061)?,
            force(1025)?,
            force(1079)?,
        ],
        departure: force(582)?,
        wake_range: sensor(1215)?,
        first_wake_check: local(1215, 1)?.as_int().ok()?,
        boarding_range: sensor(1184)?,
        first_boarding_check: local(1184, 1)?.as_int().ok()?,
        receivers: [channel(1221, 1)?, channel(1190, 1)?],
        ending,
    };
    let mut removed = Default::default();
    let references = object_refs::extract(s, &mut removed);
    Some(Gameplay {
        mechanism: Some(Mechanism::Finish(balloon.into())),
        references,
        members: super::template_members(s),
        ..Default::default()
    })
}
