//! The life pickup wakes near the player, pulses, then bursts and grants a life.
use super::proximity::{
    ContactPriority, ContactZone, DistanceRule, FloorProbe, PlayerZone, Trigger,
};
use crate::{Error, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    scene::{self, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraLife {
    pub controller: u32,
    pub animation: u32,
    pub owner: u32,
    pub level: u32,
    pub player: u32,
    pub gameplay: u32,
    pub sound: u32,
    pub bursts: [u32; 2],
    pub visible_range: DistanceRule,
    pub pickup_range: DistanceRule,
    pub floor: FloorProbe,
    pub sphere: u32,
    pub silver_ball: u32,
    pub shadow: u32,
    pub shadow_material: u32,
    pub surface: u32,
    pub pulse_ms: f32,
    pub scale_curve: Curve,
    pub height_curve: Curve,
    pub scale: [[f32; 3]; 2],
    pub offset: [[f32; 3]; 2],
    pub color: [[f32; 4]; 2],
    pub texture_amplitude: [f32; 2],
    pub texture_velocity: f32,
    pub texture_time: u32,
    pub initial_uvs: u32,
}

impl ExtraLife {
    pub(crate) fn valid(&self, resource: &SceneResource) -> bool {
        resource.owners.get(&self.owner).is_some_and(|o| {
            o.scripts.contains(&self.controller) && o.scripts.contains(&self.animation)
        }) && [
            self.sphere,
            self.silver_ball,
            self.shadow,
            self.shadow_material,
            self.surface,
        ]
        .iter()
        .all(|&id| (id as usize) < resource.objects.len())
            && [
                self.level,
                self.player,
                self.gameplay,
                self.sound,
                self.texture_time,
                self.initial_uvs,
            ]
            .iter()
            .all(|id| resource.parameters.entries.contains_key(id))
            && self.floor.valid()
            && self.pulse_ms.is_finite()
            && self.pulse_ms > 0.
    }
}

#[derive(Clone, Default)]
pub(crate) struct LifeState {
    controller_active: bool,
    animation_active: bool,
    start_controller: bool,
    start_animation: bool,
    floor_group: Option<Option<u32>>,
    on_floor: bool,
    watching: bool,
    zone: ContactZone,
    cached_owner: Option<u32>,
    cached_sphere: Option<u32>,
    cached_shadow_mat: Option<u32>,
    scale_time: f32,
    height_time: Option<f32>,
}

impl LifeState {
    pub(crate) fn new() -> Self {
        Self {
            start_controller: true,
            start_animation: true,
            ..Default::default()
        }
    }

    pub(crate) fn active(&self, def: &ExtraLife, actor: u32) -> bool {
        (actor == def.controller && self.controller_active)
            || (actor == def.animation && self.animation_active)
    }

    pub(crate) fn activate(
        &mut self,
        def: &ExtraLife,
        actor: u32,
        active: bool,
        reset: bool,
    ) -> Result<()> {
        if actor == def.animation {
            self.animation_active = active;
            self.start_animation |= reset;
        } else if actor == def.controller {
            self.controller_active = active;
            if reset {
                self.start_controller = true;
                self.floor_group = None;
                self.watching = false;
                self.zone.near = false;
                self.cached_owner = None;
            }
        } else {
            return Err(Error("unknown life pickup controller".into()));
        }
        Ok(())
    }

    fn show(
        &mut self,
        def: &ExtraLife,
        visible: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.zone.near = visible;
        if game.skip_view_motion() {
            return Ok(());
        }
        {
            let mut scene = game.scene.borrow_mut();
            for slot in [def.sphere, def.silver_ball]
                .into_iter()
                .chain((!visible).then_some(def.shadow))
            {
                let id = scene.resolve(game.key, slot)?;
                scene.object_mut(id)?.hidden = !visible;
            }
        }
        let animation = game.context().global(def.animation)?;
        game.request(animation, visible, visible, visible)?;
        Ok(())
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if self.controller_active
            && self.watching
            && !self.start_controller
            && self.floor_group.is_none()
        {
            self.zone.sleep_frames()
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        self.zone.fast_forward(skipped);
    }

    pub(crate) fn advance(
        &mut self,
        def: &ExtraLife,
        actor: u32,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if actor == def.animation {
            self.animate(def, dt, p, game)?;
            return Ok(true);
        }
        let owner = match self.cached_owner {
            Some(id) => id,
            None => {
                let id = game.context().global(def.owner)?;
                self.cached_owner = Some(id);
                id
            }
        };
        let mut start_visible = false;
        if std::mem::take(&mut self.start_controller) {
            if game.level().fixtures_enabled {
                self.floor_group = Some(game.scene.borrow().find_global(&def.floor.group, 23));
            } else {
                self.watching = false;
                self.show(def, false, game)?;
            }
        } else if let Some(group) = self.floor_group.take() {
            self.on_floor =
                !game.skip_view_motion() && def.floor.hit(&game.scene.borrow(), owner, group)?;
            if !game.skip_view_motion() && !self.on_floor {
                let shadow = game.context().global(def.shadow)?;
                game.scene.borrow_mut().object_mut(shadow)?.hidden = true;
            }
            self.watching = true;
            start_visible = true;
        }
        let mut picked_up = false;
        if self.watching {
            let zone = PlayerZone {
                player: def.player,
                approach: (def.owner, def.visible_range),
                contact: (def.owner, def.pickup_range),
                priority: ContactPriority::Approach,
            };
            let (change, hit) = self.zone.sample(start_visible, zone, p, game)?;
            if matches!(change, Some(Trigger::Enter | Trigger::Leave)) {
                self.show(def, change == Some(Trigger::Enter), game)?;
            }
            picked_up = hit;
        }
        if picked_up {
            for emitter in def.bursts {
                game.request(game.context().global(emitter)?, true, true, true)?;
            }
            game.trigger(
                crate::MechanismTrigger::ExtraLifePickedUp,
                game.run
                    .pickup(game.context().global(def.owner)?, game.level().sector)
                    .map(|p| p.0),
                [
                    p.read_with(def.gameplay, Value::object_id)?,
                    p.read_with(def.sound, Value::object_id)?,
                ],
            );
            self.watching = false;
            self.show(def, false, game)?;
        }
        self.controller_active = self.watching || self.zone.near || self.floor_group.is_some();
        Ok(self.controller_active)
    }

    fn animate(
        &mut self,
        def: &ExtraLife,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let mut scene = game.scene.borrow_mut();
        let sphere = match self.cached_sphere {
            Some(id) => id,
            None => {
                let id = scene.resolve(game.key, def.sphere)?;
                self.cached_sphere = Some(id);
                id
            }
        };
        if std::mem::take(&mut self.start_animation) {
            self.scale_time = 0.;
            self.height_time = self.on_floor.then_some(0.);
            if self.on_floor {
                let shadow = scene.resolve(game.key, def.shadow)?;
                scene.object_mut(shadow)?.hidden = false;
            }
        }
        // The two animation tracks restart independently on the tick after the end.
        let scale = lerp(
            def.scale,
            phase(&mut self.scale_time, dt, def.pulse_ms, &def.scale_curve),
        );
        let mut matrix = scene.matrix(sphere)?;
        for (row, scale) in matrix[..3].iter_mut().zip(scale) {
            let length = row[..3].iter().map(|v| v * v).sum::<f32>().sqrt();
            let factor = if length > 0. {
                (if scale == 0. { 1e-6 } else { scale }) / length
            } else {
                0.
            };
            for v in &mut row[..3] {
                *v *= factor;
            }
        }
        scene.set_matrix(sphere, matrix, false)?;
        if let Some(time) = &mut self.height_time {
            let t = phase(time, dt, def.pulse_ms, &def.height_curve);
            let owner = match self.cached_owner {
                Some(id) => id,
                None => {
                    let id = scene.resolve(game.key, def.owner)?;
                    self.cached_owner = Some(id);
                    id
                }
            };
            let pos = scene::point(scene.matrix(owner)?, lerp(def.offset, t));
            let mut matrix = scene.matrix(sphere)?;
            matrix[3] = [pos[0], pos[1], pos[2], 1.];
            scene.set_matrix(sphere, matrix, true)?;
            let mat = match self.cached_shadow_mat {
                Some(id) => id,
                None => {
                    let id = scene.resolve(game.key, def.shadow_material)?;
                    self.cached_shadow_mat = Some(id);
                    id
                }
            };
            scene
                .object_mut(mat)?
                .properties
                .insert("emissive".into(), Value::floats(COLOR, lerp(def.color, t)));
        }
        if !scene.headless_presentation() {
            let mesh = scene.resolve(game.key, def.surface)?;
            let mut time = p.read_with(def.texture_time, Value::float)?;
            let uvs = &mut scene.mesh_mut(mesh)?.uvs;
            let count = uvs.len();
            p.read_with(def.initial_uvs, |v| {
                let ballance_host::assets::parameter::StoredValue::Bytes(bytes) = &v.stored else {
                    return Err(Error("invalid life pickup surface coordinates".into()));
                };
                if bytes.len() < 8 * count {
                    return Err(Error("incomplete life pickup surface coordinates".into()));
                }
                for (i, (uv, xy)) in uvs.iter_mut().zip(bytes.chunks_exact(8)).enumerate() {
                    let x = f32::from_le_bytes(xy[..4].try_into().unwrap());
                    let y = f32::from_le_bytes(xy[4..].try_into().unwrap());
                    let phase = (i as f32 / count as f32 - 0.5) * 4.0 + time * def.texture_velocity;
                    *uv = ballance_host::assets::geometry::wave_uv(
                        [x, y],
                        def.texture_amplitude,
                        phase,
                    );
                }
                Ok(())
            })?;
            time += dt * 0.001;
            if def.texture_velocity != 0.
                && f64::from((time * def.texture_velocity).abs()) > std::f64::consts::TAU
            {
                time = (f64::from(time) - std::f64::consts::TAU / f64::from(def.texture_velocity))
                    as f32;
            }
            p.write(
                def.texture_time,
                Value::real(ballance_host::assets::parameter::FLOAT, time),
            )?;
        }
        self.animation_active = true;
        Ok(())
    }
}

fn phase(elapsed: &mut f32, dt: f32, duration: f32, curve: &Curve) -> f32 {
    *elapsed += dt;
    let t = curve.y((*elapsed / duration).min(1.));
    if *elapsed > duration {
        *elapsed = 0.;
    }
    t
}
fn lerp<const N: usize>(values: [[f32; N]; 2], t: f32) -> [f32; N] {
    std::array::from_fn(|i| values[0][i] + (values[1][i] - values[0][i]) * t)
}
