//! A shattered ball is a group of wood, paper or stone bodies. The same
//! pieces are used for prewarming, the explosion and the subsequent fade.
use crate::{
    Error, Result,
    host::{Host, Lifecycle},
    runtime::ActionHost,
    scene::object_refs::ObjectReferences,
};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    rigid_body::{AppliedForce, RigidBody},
    scene::{self, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PieceMaterial {
    pub material: u32,
    pub from: [f32; 4],
    pub to: [f32; 4],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fragments {
    pub scatter: u32,
    pub reset: u32,
    pub group: u32,
    pub frame: u32,
    pub body: RigidBody,
    pub impulse_point: [f32; 3],
    pub impulse_direction: [f32; 3],
    pub impulse_range: [f32; 2],
    pub fade_ms: f32,
    pub fade: Curve,
    pub materials: Vec<PieceMaterial>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BallPieces {
    pub initialize: u32,
    pub references: ObjectReferences,
    pub prewarm: RigidBody,
    pub center: u32,
    pub play_explosion: bool,
    pub impact_sounds: u32,
    pub sound_group: u32,
    pub wind: u32,
    pub wind_enabled: u32,
    pub wind_forces: Vec<AppliedForce>,
    pub paper_mass: [f32; 2],
    pub paper_friction: [f32; 2],
    /// Paper, stone, wood. Prewarming registers surfaces in this order.
    pub pieces: [Fragments; 3],
}
impl BallPieces {
    pub(crate) fn actors(&self) -> impl Iterator<Item = u32> + '_ {
        [self.initialize, self.wind]
            .into_iter()
            .chain(self.pieces.iter().flat_map(|f| [f.scatter, f.reset]))
    }
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        let owned = |slot| scene.owners.values().any(|o| o.scripts.contains(&slot));
        let object = |slot: u32| (slot as usize) < scene.objects.len();
        let channel = |slot| scene.parameters.entries.contains_key(&slot);
        self.actors().chain([self.impact_sounds]).all(owned)
            && self.references.validate(scene)
            && object(self.center)
            && channel(self.sound_group)
            && channel(self.wind_enabled)
            && self.pieces.iter().all(|f| {
                object(f.group)
                    && object(f.frame)
                    && f.fade_ms.is_finite()
                    && f.fade_ms > 0.
                    && f.materials.iter().all(|m| object(m.material))
            })
            && self
                .wind_forces
                .iter()
                .all(|f| object(f.handle) && f.channels().into_iter().all(channel))
    }
    fn members(&self, f: &Fragments, game: &ActionHost<'_, impl Host>) -> Result<Vec<u32>> {
        let s = game.scene.borrow();
        Ok(s.object(s.resolve(game.key, f.group)?)?.group.clone())
    }
    fn prewarm(&self, enabled: bool, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = game.context();
        for f in &self.pieces {
            for member in self.members(f, game)? {
                game.host
                    .mechanism_body(member, enabled.then_some(&self.prewarm), &r)?;
            }
        }
        Ok(())
    }
    pub(crate) fn notify(
        &self,
        handle: u32,
        event: Lifecycle,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Delete | Lifecycle::Reset
        ) && let Some(f) = self.wind_forces.iter().find(|f| f.handle == handle)
        {
            game.host.mechanism_force(*f, false, &game.context())?;
        }
        Ok(())
    }
    fn set_wind(
        &self,
        enabled: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        p.write(self.wind_enabled, Value::truth(enabled))?;
        let id = game.scene.borrow().resolve(game.key, self.wind)?;
        game.request(id, true, true, true)
    }
    fn scatter(
        &self,
        index: usize,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if !self.play_explosion {
            return Ok(());
        }
        let f = &self.pieces[index];
        let group = {
            let mut s = game.scene.borrow_mut();
            let frame = s.resolve(game.key, f.frame)?;
            let center = s.matrix(s.resolve(game.key, self.center)?)?;
            let mut m = s.matrix(frame)?;
            m[3] = center[3];
            s.set_matrix(frame, m, true)?;
            s.set_visibility(frame, true, true)?;
            s.resolve(game.key, f.group)?
        };
        let rand = |range: [f32; 2]| {
            range[0]
                + game.scene.borrow_mut().system.random() as f32 * (range[1] - range[0]) / 32767.
        };
        let r = game.context();
        let mut body = f.body.clone();
        for member in self.members(f, game)? {
            if index == 0 {
                body.mass = rand(self.paper_mass);
                body.friction = rand(self.paper_friction);
            }
            game.host.mechanism_body(member, Some(&body), &r)?;
            let strength = rand(f.impulse_range);
            let m = game.scene.borrow().matrix(member)?;
            game.host.impulse_at(
                member,
                scene::point(m, f.impulse_point),
                scene::vector(m, f.impulse_direction),
                strength,
            )?;
        }
        if index == 0 {
            self.set_wind(true, p, game)?;
        }
        let kind = p.read_with(self.sound_group, |v| Ok(v.guid))?;
        p.write(self.sound_group, Value::object(kind, Some(group)))?;
        let sounds = game.scene.borrow().resolve(game.key, self.impact_sounds)?;
        game.request(sounds, true, true, true)
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Ready,
    Waiting(u8),
    Fading(f32),
    Restore,
    Idle,
}
#[derive(Clone)]
pub(crate) struct PieceState {
    active: [bool; 8],
    phases: [Phase; 8],
}
impl Default for PieceState {
    fn default() -> Self {
        let mut phases = [Phase::Ready; 8];
        phases[1] = Phase::Idle;
        Self {
            active: [false; 8],
            phases,
        }
    }
}
impl PieceState {
    pub(crate) fn active(&self, d: &BallPieces, slot: u32) -> Option<bool> {
        d.actors().position(|id| id == slot).map(|i| self.active[i])
    }
    pub(crate) fn activate(
        &mut self,
        d: &BallPieces,
        slot: u32,
        on: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let i = d
            .actors()
            .position(|id| id == slot)
            .ok_or_else(|| Error("unknown ball piece controller".into()))?;
        self.active[i] = on;
        if reset {
            self.phases[i] = Phase::Ready;
            if slot == d.wind {
                let mut forces: Vec<_> = d.wind_forces.iter().collect();
                forces.sort_by_key(|f| f.handle);
                for &force in forces {
                    game.host.mechanism_force(force, false, &game.context())?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn advance(
        &mut self,
        d: &BallPieces,
        slot: u32,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let i = d
            .actors()
            .position(|id| id == slot)
            .ok_or_else(|| Error("unknown ball piece controller".into()))?;
        let phase = self.phases[i];
        let next = if i == 0 {
            match phase {
                Phase::Ready => {
                    d.references.bind(p, game)?;
                    d.prewarm(true, game)?;
                    Phase::Waiting(3)
                }
                Phase::Waiting(1) => {
                    d.prewarm(false, game)?;
                    Phase::Idle
                }
                Phase::Waiting(n) => Phase::Waiting(n - 1),
                _ => Phase::Idle,
            }
        } else if i == 1 {
            if matches!(phase, Phase::Ready) {
                let enabled = p.read_with(d.wind_enabled, Value::boolean)?;
                for &f in &d.wind_forces {
                    game.host.mechanism_force(f, enabled, &game.context())?;
                }
            }
            Phase::Idle
        } else {
            let index = (i - 2) / 2;
            let f = &d.pieces[index];
            if slot == f.scatter {
                if matches!(phase, Phase::Ready) {
                    d.scatter(index, p, game)?;
                }
                Phase::Idle
            } else if matches!(phase, Phase::Restore) {
                let mut s = game.scene.borrow_mut();
                for mat in &f.materials {
                    let material = s.resolve(game.key, mat.material)?;
                    s.restore_initial(material)?;
                }
                let root = s.resolve(game.key, f.frame)?;
                let children = s.descendants(root)?;
                s.restore_initial(root)?;
                for id in children {
                    s.restore_initial(id)?;
                }
                Phase::Idle
            } else if matches!(phase, Phase::Idle) {
                Phase::Idle
            } else {
                let elapsed = if let Phase::Fading(t) = phase {
                    t + dt
                } else {
                    if index == 0 {
                        d.set_wind(false, p, game)?;
                    }
                    dt
                };
                let t = f.fade.y((elapsed / f.fade_ms).min(1.));
                {
                    let mut s = game.scene.borrow_mut();
                    for m in &f.materials {
                        let id = s.resolve(game.key, m.material)?;
                        let color = std::array::from_fn::<_, 4, _>(|i| {
                            m.from[i] + (m.to[i] - m.from[i]) * t
                        });
                        s.object_mut(id)?
                            .properties
                            .insert("diffuse".into(), Value::floats(COLOR, color));
                    }
                }
                if elapsed > f.fade_ms {
                    let r = game.context();
                    for member in d.members(f, game)? {
                        game.host.mechanism_body(member, None, &r)?;
                    }
                    Phase::Restore
                } else {
                    Phase::Fading(elapsed)
                }
            }
        };
        self.phases[i] = next;
        self.active[i] = !matches!(next, Phase::Idle);
        Ok(self.active[i])
    }
}
