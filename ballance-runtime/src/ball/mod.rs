//! Live effects of the player ball, independent of its movement and physics integrator.
pub mod fragments;
mod impacts;
mod lightning;
mod shadow;
use crate::{
    Result,
    host::{Host, Lifecycle},
    runtime::ActionHost,
};
use ballance_host::{
    assets::scene::SceneResource,
    scene::{SceneContext, media::WaveTimeline, parameters::ParameterView},
};
pub use impacts::{ImpactSet, ImpactSounds};
pub use lightning::{LightColor, Lightning};
use serde::{Deserialize, Serialize};
pub use shadow::Shadow;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BallEffects {
    pub fragments: fragments::BallPieces,
    pub lightning: Lightning,
    pub shadow: Shadow,
    pub impacts: ImpactSounds,
}
impl BallEffects {
    pub(crate) fn actors(&self) -> impl Iterator<Item = u32> + '_ {
        self.fragments.actors().chain([
            self.lightning.controller,
            self.shadow.controller,
            self.impacts.controller,
        ])
    }
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        self.fragments.valid(s)
            && self.lightning.valid(s)
            && self.shadow.valid(s)
            && self.impacts.valid(s)
            && self.fragments.impact_sounds == self.impacts.controller
            && self
                .actors()
                .all(|id| s.owners.values().any(|o| o.scripts.contains(&id)))
    }
    pub(crate) fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.fragments
            .wind_forces
            .iter()
            .map(|f| f.handle)
            .chain([self.shadow.material_handle])
            .chain(
                self.impacts
                    .sets
                    .iter()
                    .flat_map(|s| s.listeners.iter().map(|&(id, _)| id)),
            )
    }
}
#[derive(Clone, Default)]
pub(crate) struct BallState {
    fragments: fragments::PieceState,
    lightning: lightning::LightningState,
    shadow: shadow::ShadowState,
    impacts: impacts::ImpactState,
}
impl BallState {
    pub(crate) fn active(&self, d: &BallEffects, slot: u32) -> Option<bool> {
        if slot == d.lightning.controller {
            Some(self.lightning.active)
        } else if slot == d.shadow.controller {
            Some(self.shadow.active)
        } else if slot == d.impacts.controller {
            Some(self.impacts.active)
        } else {
            self.fragments.active(&d.fragments, slot)
        }
    }
    pub(crate) fn activate(
        &mut self,
        d: &BallEffects,
        slot: u32,
        on: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if slot == d.lightning.controller {
            self.lightning.activate(on, reset);
            Ok(())
        } else if slot == d.shadow.controller {
            self.shadow.activate(&d.shadow, on, reset, game)
        } else if slot == d.impacts.controller {
            self.impacts.activate(&d.impacts, on, reset, game)
        } else {
            self.fragments.activate(&d.fragments, slot, on, reset, game)
        }
    }
    pub(crate) fn advance_lightning(
        &mut self,
        d: &BallEffects,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.lightning.advance(&d.lightning, dt, p, game)
    }
    pub(crate) fn advance_shadow(
        &mut self,
        d: &BallEffects,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.shadow.advance(&d.shadow, p, game)
    }
    pub(crate) fn advance_impacts(
        &mut self,
        d: &BallEffects,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.impacts.advance(&d.impacts, dt, p, game)
    }
    pub(crate) fn advance_fragments(
        &mut self,
        d: &BallEffects,
        slot: u32,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.fragments.advance(&d.fragments, slot, dt, p, game)
    }
    pub(crate) fn notify(
        &mut self,
        d: &BallEffects,
        slot: u32,
        event: Lifecycle,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if slot == d.shadow.material_handle {
            if matches!(
                event,
                Lifecycle::Reset | Lifecycle::Deactivate | Lifecycle::Delete
            ) {
                self.shadow
                    .clear(&d.shadow, &mut game.scene.borrow_mut(), game.key)?;
            }
        } else if d
            .impacts
            .sets
            .iter()
            .any(|s| s.listeners.iter().any(|&(id, _)| id == slot))
        {
            if matches!(
                event,
                Lifecycle::Load | Lifecycle::Reset | Lifecycle::Delete | Lifecycle::Attach
            ) {
                game.host
                    .listen_impacts(game.context().global(slot)?, None)?;
            }
        } else if d.fragments.wind_forces.iter().any(|f| f.handle == slot) {
            d.fragments.notify(slot, event, game)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
fn play_wave(scene: &mut SceneContext, id: Option<u32>) {
    if let Some((sound, t, audible)) = id.and_then(|id| scene.wave_transport(id)) {
        *t = WaveTimeline {
            playing: sound.duration_ms > 0.,
            ..Default::default()
        };
        if audible {
            sound.set_timeline(*t);
        }
    }
}
