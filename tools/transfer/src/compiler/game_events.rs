//! Bind the authored checkpoint tables, camera and transition durations for a level.
use super::SceneResource;
use ballance_runtime::level::events::LevelEvents;
use virtools_runtime::{Error, Result, query::Query};

pub(super) fn extract(scene: &SceneResource) -> Result<Option<LevelEvents>> {
    let Ok(root) = scene.find(b"Gameplay_Events", 8) else {
        return Ok(None);
    };
    let def =
        bind(scene, root).ok_or_else(|| Error("incomplete level transition resources".into()))?;
    Ok(Some(def))
}

fn bind(s: &SceneResource, controller: u32) -> Option<LevelEvents> {
    let q = Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
    let source = |id, i| q.source(input(id, i)?).ok();
    let value = |id, i| s.parameters.value(input(id, i)?).ok();
    let target = |id| q.source(node(id)?.target?).ok();
    let target_object = |id| s.parameters.value(target(id)?).ok()?.object_id().ok()?;
    let number = |id, i| Some(f32::from_bits(value(id, i)?.as_word().ok()?));
    let color = |id, i| value(id, i)?.float_values().ok()?.try_into().ok();
    let param_dest = |id| {
        let out = *node(id)?.output_parameters.first()?;
        let ballance_host::assets::parameter::Parameter::Data { destinations, .. } =
            s.parameters.entries.get(&out)?
        else {
            return None;
        };
        let &[dst] = destinations.as_slice() else {
            return None;
        };
        Some(dst)
    };
    if target(5303).is_some()
        || source(5226, 0)? != param_dest(5335)?
        || target(5589)? != target(5593)?
    {
        return None;
    }
    Some(LevelEvents {
        owner: *s
            .owners
            .iter()
            .find(|(_, o)| o.scripts.contains(&controller))?
            .0,
        controller,
        level: target_object(5323)?,
        sectors: target_object(5271)?,
        sector_manager: value(5289, 1)?.object_id().ok()??,
        checkpoints: target(5181)?,
        reset_points: target(5312)?,
        checkpoint: param_dest(5335)?,
        disable_pause: param_dest(5410)?,
        was_paused: param_dest(5855)?,
        god_mode: source(5419, 1)?,
        level_manager: source(5372, 1)?,
        sounds: source(5746, 1)?,
        balls: source(5849, 1)?,
        ball: target(5589)?,
        camera_frame: target(5488)?,
        camera: target(5863)?,
        cloud: target(5808)?,
        clip: [number(5863, 0)?, number(5863, 1)?],
        sky_colors: [color(5777, 0)?, color(5777, 1)?],
        sky_fade_ms: number(5801, 0)?,
        game_over_ms: number(5385, 0)?,
        finish_ms: [number(5709, 0)?, number(5709, 1)?],
        restore_ms: number(5524, 0)?,
    })
}

pub(super) fn controls(s: &SceneResource) -> Result<ballance_runtime::player::InputSettings> {
    let controller = s.find(b"Gameplay_Refresh", 8)?;
    let bind = || -> Option<ballance_runtime::player::InputSettings> {
        let q = Query::new(s);
        let node = |id| s.graph.behaviors.get(&id);
        let input = |id, i: usize| node(id)?.input_parameters.get(i).copied();
        let target = |id| q.source(node(id)?.target?).ok();
        let value = |id, i| s.parameters.value(input(id, i)?).ok();
        let output = |id, i: usize| node(id)?.output_parameters.get(i).copied();
        let dest = |id, i| {
            let ballance_host::assets::parameter::Parameter::Data { destinations, .. } =
                s.parameters.entries.get(&output(id, i)?)?
            else {
                return None;
            };
            let &[destination] = destinations.as_slice() else {
                return None;
            };
            Some(destination)
        };
        let row = node(5078)?.output_parameters.as_slice();
        let ball_name = q.source(input(5102, 0)?).ok()?;
        let op = s.operations.values().find(|op| op.output == ball_name)?;
        if row.len() != 6 || dest(5065, 0)? != dest(4975, 1)? || dest(4975, 0)? != dest(5065, 1)? {
            return None;
        }
        Some(ballance_runtime::player::InputSettings {
            controller,
            keyboard: target(5078)?,
            ball_types: target(5102)?,
            ball: q.source(op.inputs[0]?).ok()?,
            options: target(5087)?,
            game_settings: target(5019)?,
            current_level: s.parameters.value(target(5030)?).ok()?.object_id().ok()??,
            keys: [
                dest(5078, 0)?,
                dest(5078, 1)?,
                dest(5078, 2)?,
                dest(5078, 3)?,
                dest(5078, 4)?,
                dest(5078, 5)?,
            ],
            camera_turn: [dest(4975, 0)?, dest(4975, 1)?],
            force: dest(5102, 7)?,
            freeze: q.source(input(5035, 0)?).ok()?,
            gravity: value(5010, 0)?.vector().ok()?,
            time_factors: [value(4997, 0)?.float().ok()?, value(4997, 1)?.float().ok()?],
        })
    };
    let def = bind().ok_or_else(|| Error("incomplete player controls".into()))?;
    Ok(def)
}
