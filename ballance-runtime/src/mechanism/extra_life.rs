//! The life pickup wakes near the player, pulses, then bursts and grants a life.
use super::proximity::{DistanceRule, FloorProbe, Sensor, Trigger};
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

    pub(crate) fn actors(&self) -> [u32; 2] {
        [self.controller, self.animation]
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
    can_pick_up: bool,
    visibility: Sensor,
    pickup: Sensor,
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
                self.can_pick_up = false;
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
        self.can_pick_up = visible;
        Ok(())
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if self.controller_active
            && self.watching
            && !self.start_controller
            && self.floor_group.is_none()
        {
            if self.can_pick_up {
                self.visibility
                    .sleep_frames()
                    .min(self.pickup.sleep_frames())
            } else {
                self.visibility.sleep_frames()
            }
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        self.visibility.fast_forward(skipped);
        if self.can_pick_up {
            self.pickup.fast_forward(skipped);
        }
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
        let mut start_pickup = false;
        if std::mem::take(&mut self.start_controller) {
            if let Some(level) = p.read_with(def.level, Value::object_id)? {
                let enabled = game
                    .scene
                    .borrow()
                    .tables
                    .get(&level)
                    .ok_or_else(|| Error("missing life pickup level table".into()))?
                    .cell_value(0, 4, game.parameters)?
                    .map(|v| v.boolean())
                    .transpose()?;
                match enabled {
                    Some(true) => {
                        self.floor_group =
                            Some(game.scene.borrow().find_global(&def.floor.group, 23))
                    }
                    Some(false) => {
                        self.watching = false;
                        self.show(def, false, game)?;
                    }
                    None => {}
                }
            }
        } else if let Some(group) = self.floor_group.take() {
            self.on_floor = def.floor.hit(&game.scene.borrow(), owner, group)?;
            if !self.on_floor {
                let shadow = game.context().global(def.shadow)?;
                game.scene.borrow_mut().object_mut(shadow)?.hidden = true;
            }
            self.watching = true;
            start_visible = true;
        }
        if self.watching {
            let change = self.visibility.tick_player(
                start_visible,
                def.visible_range,
                def.player,
                def.owner,
                p,
                game,
            )?;
            if matches!(change, Some(Trigger::Enter | Trigger::Leave)) {
                start_pickup = change == Some(Trigger::Enter);
                self.show(def, start_pickup, game)?;
            }
        }
        if self.can_pick_up
            && self.pickup.tick_player(
                start_pickup,
                def.pickup_range,
                def.player,
                def.owner,
                p,
                game,
            )? == Some(Trigger::Enter)
        {
            for emitter in def.bursts {
                game.request(game.context().global(emitter)?, true, true, true)?;
            }
            for group in [def.gameplay, def.sound] {
                if let Some(recipient) = p.read_with(group, Value::object_id)? {
                    game.send_to(crate::Signal::LifeUp, recipient);
                }
            }
            self.watching = false;
            self.show(def, false, game)?;
        }
        self.controller_active = self.watching || self.can_pick_up || self.floor_group.is_some();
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
                    let phase =
                        (i as f32 / count as f32 - 0.5) * 4.0 + time * def.texture_velocity;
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
                time = (f64::from(time)
                    - std::f64::consts::TAU / f64::from(def.texture_velocity))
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
