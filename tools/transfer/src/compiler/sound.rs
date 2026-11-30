//! Read collision filters, game sound assets and rolling-material settings.
use super::{SceneResource, emitters, object_refs, template_members, vacant_slots};
use ballance_host::rigid_body::ImpactFilter;
use ballance_runtime::{
    scene::Gameplay,
    sound::{GameCues, ImpactCue, SoundEffects},
};
use virtools_runtime::{Error, Result, query::Query};

pub fn extract(s: &SceneResource) -> Result<Gameplay> {
    let mut removed = Default::default();
    let references = object_refs::extract(s, &mut removed);
    let music = super::music::extract(s)?.ok_or_else(|| Error("missing music manager".into()))?;
    let q = Query::new(s);
    let bind = || -> Option<SoundEffects> {
        let node = |id| s.graph.behaviors.get(&id);
        let source = |id, slot: usize| q.source(*node(id)?.input_parameters.get(slot)?).ok();
        let target = |id| q.source(node(id)?.target?).ok();
        let value = |id, slot| s.parameters.value(source(id, slot)?).ok();
        let scalar = |id, slot| Some(f32::from_bits(value(id, slot)?.as_word().ok()?));
        let local_track = |id| s.parameters.value(target(id)?).ok()?.object_id().ok()?;
        let impact = |handle| {
            let filter = ImpactFilter {
                material: if s
                    .parameters
                    .value(*node(handle)?.local_parameters.get(1)?)
                    .ok()?
                    .boolean()
                    .ok()?
                {
                    Some(value(handle, 3)?.as_int().ok()?)
                } else {
                    None
                },
                min_speed: scalar(handle, 0)?,
                max_speed: scalar(handle, 1)?,
                cooldown_seconds: scalar(handle, 2)?,
            };
            Some(ImpactCue { handle, filter })
        };
        let cues = GameCues {
            life: target(757)?,
            life_echo: target(805)?,
            life_delay_ms: scalar(931, 0)?,
            ball_off: target(835)?,
            checkpoint: target(742)?,
            click: target(820)?,
            load: target(895)?,
            dong: target(727)?,
            start: target(850)?,
            highscore: target(865)?,
            transform: target(880)?,
            lightning: target(712)?,
            thunder: target(1177)?,
        };
        let play_hits = node(47).is_some();
        if [62, 93, 108, 138, 153, 183, 198]
            .into_iter()
            .any(|id| node(id).is_some() != play_hits)
        {
            return None;
        }
        let contact_delays = [scalar(378, 0)?, scalar(378, 1)?];
        if contact_delays != [scalar(434, 0)?, scalar(434, 1)?] {
            return None;
        }
        Some(SoundEffects {
            controller: s.find(b"Sound_Manager", 8).ok()?,
            owner: music.owner,
            level: target(601)?,
            options: target(666)?,
            ball_sounds: s.parameters.value(target(489)?).ok()?.object_id().ok()??,
            gain_per_speed: scalar(342, 1)?,
            contact_handles: [378, 434],
            contact_delays,
            impacts: [impact(248)?, impact(230)?, impact(266)?, impact(30)?],
            flap: impact(1105)?,
            flap_sound: local_track(1070),
            play_hits,
            extra_start: local_track(1150),
            extra_hit: local_track(1015),
            resume_fade_ms: scalar(640, 0)?,
            cues,
        })
    };
    let effects = bind().ok_or_else(|| Error("incomplete game sound resources".into()))?;
    if s.owners.values().flat_map(|o| &o.scripts).any(|id| {
        *id != effects.controller && *id != music.controller && !references.contains_key(id)
    }) {
        return Err(Error("unsupported sound controller".into()));
    }
    Ok(Gameplay {
        music: Some(music.into()),
        sound: Some(effects.into()),
        members: template_members(s),
        references,
        emitters: emitters::extract(s, &mut removed),
        vacant_slots: vacant_slots(s),
        ..Default::default()
    })
}
