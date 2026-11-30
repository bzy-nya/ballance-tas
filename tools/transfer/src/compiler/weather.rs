//! Export the game's sky resources and storm timings.
use super::SceneResource;
use ballance_runtime::{ball::LightColor, level::weather::Weather};
use virtools_runtime::{Error, Result, query::Query};

pub(super) fn extract(scene: &SceneResource) -> Result<Option<Weather>> {
    let Ok(sky) = scene.find(b"Gameplay_Sky", 8) else {
        return Ok(None);
    };
    let storm = scene.find(b"Gameplay_Blitz", 8)?;
    let def = weather(scene, sky, storm)
        .ok_or_else(|| Error("incomplete level sky or storm resources".into()))?;
    Ok(Some(def))
}
fn weather(s: &SceneResource, sky: u32, storm: u32) -> Option<Weather> {
    let q = Query::new(s);
    let node = |id| s.graph.behaviors.get(&id);
    let param = |id, slot: usize| node(id)?.input_parameters.get(slot).copied();
    let value = |id, slot| s.parameters.value(param(id, slot)?).ok();
    let scalar = |id, slot| Some(f32::from_bits(value(id, slot)?.as_word().ok()?));
    let rgba = |id, slot| value(id, slot)?.float_values().ok()?.try_into().ok();
    let target = |id| q.source(node(id)?.target?).ok();
    let light = |id| s.parameters.value(target(id)?).ok()?.object_id().ok()?;
    let owner = s
        .owners
        .iter()
        .find(|(_, o)| o.scripts.contains(&sky) && o.scripts.contains(&storm))?
        .0;
    let shape = node(3649)?;
    if shape.input_parameters.len() != 12
        || shape
            .local_parameters
            .iter()
            .take(3)
            .map(|id| s.parameters.value(*id).ok()?.as_word().ok())
            .collect::<Option<Vec<_>>>()?
            != [4, 0, 1]
        || !value(3649, 4)?.boolean().ok()?
        || scalar(3649, 6)? != 0.
        || value(3649, 2)?.object_id().ok()?.is_some()
    {
        return None;
    }
    Some(Weather {
        owner: *owner,
        sky,
        storm,
        current_level: target(3677)?,
        levels: target(3700)?,
        materials: target(3656)?,
        options: target(3666)?,
        sunlight: light(3706)?,
        cloud_reference: *node(3725)?.output_parameters.first()?,
        radius: scalar(3649, 3)?,
        distortion: scalar(3649, 0)?,
        tint: rgba(3649, 1)?,
        storm_light: light(10604)?,
        sounds: q.source(param(10663, 1)?).ok()?,
        first_storm_ms: scalar(10675, 0)?,
        storm_interval_ms: [scalar(10620, 0)?, scalar(10620, 1)?],
        flash: LightColor {
            duration_ms: scalar(10643, 0)?,
            curve: value(10643, 3)?.clone().into_curve().ok()?,
            start: rgba(10589, 0)?,
            end: rgba(10589, 1)?,
        },
        thunder_delay_ms: scalar(10669, 0)?,
    })
}
