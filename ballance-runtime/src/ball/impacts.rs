//! Paper uses one scatter sound. Six stone or wood fragments report impact speeds to their material’s sound cue.
use super::play_wave;
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    rigid_body::ImpactFilter,
    scene::parameters::ParameterView,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactSet {
    pub group: u32,
    pub listeners: [(u32, u32); 6],
    pub sound: Option<u32>,
    pub filter: ImpactFilter,
    pub duration_ms: f32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactSounds {
    pub controller: u32,
    pub group: u32,
    pub paper: u32,
    pub paper_sound: u32,
    pub sets: [ImpactSet; 2],
}
impl ImpactSounds {
    pub(super) fn valid(&self, scene: &SceneResource) -> bool {
        let channel = |id| scene.parameters.entries.contains_key(&id);
        let slot = |id: u32| (id as usize) < scene.objects.len();
        channel(self.group)
            && channel(self.paper_sound)
            && slot(self.paper)
            && self.sets.iter().all(|set| {
                slot(set.group)
                    && set
                        .listeners
                        .iter()
                        .all(|&(id, body)| slot(id) && slot(body))
                    && set.sound.is_none_or(channel)
                    && set.duration_ms.is_finite()
                    && set.duration_ms > 0.
            })
    }
}
#[derive(Clone, Default)]
pub(super) struct ImpactState {
    pub active: bool,
    begin: bool,
    time: f32,
    paper: Option<u32>,
    set: Option<usize>,
}
impl ImpactState {
    pub(super) fn activate(
        &mut self,
        d: &ImpactSounds,
        enabled: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if reset || !enabled {
            for set in &d.sets {
                for &(local, _) in &set.listeners {
                    game.host
                        .listen_impacts(game.context().global(local)?, None)?;
                }
            }
        }
        if reset {
            self.begin = true;
            self.time = 0.;
            self.paper = None;
            self.set = None;
        }
        self.active = enabled;
        Ok(())
    }
    pub(super) fn advance(
        &mut self,
        d: &ImpactSounds,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        if std::mem::take(&mut self.begin) {
            let group = p.read_with(d.group, Value::object_id)?;
            if group == Some(r.global(d.paper)?) {
                self.paper = p.read_with(d.paper_sound, Value::object_id)?;
                play_wave(&mut r.scene.borrow_mut(), self.paper);
            } else {
                for (index, set) in d.sets.iter().enumerate() {
                    if group != Some(r.global(set.group)?) {
                        continue;
                    }
                    self.set = Some(index);
                    for &(local, body) in &set.listeners {
                        game.host.listen_impacts(
                            r.global(local)?,
                            Some((r.global(body)?, set.filter)),
                        )?;
                    }
                }
            }
        }
        if let Some(index) = self.set {
            let set = &d.sets[index];
            let mut hit = None;
            for &(local, _) in &set.listeners {
                if let Some(received) = game.host.take_impact(r.global(local)?)
                    && hit.is_none_or(|(order, _)| received.0 > order)
                {
                    hit = Some(received);
                }
            }
            if let Some((_, gain)) = hit
                && let Some(cue) = set.sound
                && game.host.allow_sound_instance()
                && let Some(sound) = p.read_with(cue, Value::object_id)?
            {
                r.scene.borrow_mut().play_sound_instance(
                    sound,
                    true,
                    None,
                    [0.; 3],
                    [0., 0., 1.],
                    0.,
                    gain,
                );
            }
            self.time += dt;
            if self.time >= set.duration_ms {
                for &(local, _) in &set.listeners {
                    game.host.listen_impacts(r.global(local)?, None)?;
                }
                self.set = None;
            }
        }
        let playing = self
            .paper
            .and_then(|id| {
                r.scene
                    .borrow_mut()
                    .wave_transport(id)
                    .map(|(_, t, _)| t.playing)
            })
            .unwrap_or(false);
        self.active = self.set.is_some() || playing;
        Ok(self.active)
    }
}
