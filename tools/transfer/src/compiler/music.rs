//! Bind the retail music playlists, mixer settings and finish cues.
use super::{SceneResource, platform_sensors};
use ballance_runtime::music::{Music, Playlist};
use virtools_runtime::{Error, Result, query::Query};

pub(super) fn extract(s: &SceneResource) -> Result<Option<Music>> {
    let Ok(controller) = s.find(b"Music_Manager", 8) else {
        return Ok(None);
    };
    let q = Query::new(s);
    let bind = || -> Option<Music> {
        let node = |id| s.graph.behaviors.get(&id);
        let source = |id, i: usize| q.source(*node(id)?.input_parameters.get(i)?).ok();
        let target = |id| q.source(node(id)?.target?).ok();
        let scalar = |id, i| {
            Some(f32::from_bits(
                s.parameters.value(source(id, i)?).ok()?.as_word().ok()?,
            ))
        };
        let playlist = |pick, weight, delay| {
            Some(Playlist {
                tracks: [source(pick, 0)?, source(pick, 1)?, source(pick, 2)?],
                weights: [scalar(weight, 0)?, scalar(weight, 1)?, scalar(weight, 2)?],
                interval_ms: [scalar(delay, 0)?, scalar(delay, 1)?],
            })
        };
        Some(Music {
            controller,
            owner: *s
                .owners
                .iter()
                .find(|(_, o)| o.scripts.contains(&controller))?
                .0,
            level: target(1315)?,
            placements: target(1304)?,
            options: target(1605)?,
            group: source(1613, 0)?,
            ambient: playlist(1390, 1373, 1329)?,
            theme: playlist(1501, 1485, 1441)?,
            theme_delay_ms: scalar(1899, 0)?,
            fade_ms: [scalar(1569, 0)?, scalar(1854, 0)?],
            checkpoint_track: target(1649)?,
            finale_tracks: [target(1711)?, target(1726)?],
            last_level: s.parameters.value(source(1735, 2)?).ok()?.as_int().ok()?,
            sensor: platform_sensors::distance_rule(s, node(1680)?, 12)?,
            respawn_ms: scalar(1755, 0)?,
            checkpoint_fade_ms: scalar(1764, 1)?,
            leave_fade_ms: scalar(1773, 1)?,
            finish_fade_ms: scalar(1806, 1)?,
        })
    };
    let score = bind().ok_or_else(|| Error("incomplete level music resources".into()))?;
    Ok(Some(score))
}
