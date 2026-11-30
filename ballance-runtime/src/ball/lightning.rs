//! The lightning sphere shown when the player respawns.
use super::play_wave;
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, TEXTURE, Value},
        scene::SceneResource,
    },
    scene::{self, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightColor {
    pub duration_ms: f32,
    pub curve: Curve,
    pub start: [f32; 4],
    pub end: [f32; 4],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lightning {
    pub controller: u32,
    pub sphere: u32,
    pub material: u32,
    pub textures: [u32; 3],
    pub light: u32,
    pub flashes: [LightColor; 2],
    pub scale_ms: f32,
    pub scale_curve: Curve,
    pub scale: [[f32; 3]; 2],
    pub spin_axis: [f32; 3],
    pub spin_rate: f32,
    pub spin_ms: f32,
    pub particles: u32,
    pub burst_ms: f32,
    pub sound: u32,
    pub texture_mode: Value,
}
impl Lightning {
    pub(super) fn valid(&self, scene: &SceneResource) -> bool {
        let object = |id: u32| (id as usize) < scene.objects.len();
        [self.sphere, self.material, self.light, self.particles]
            .into_iter()
            .chain(self.textures)
            .all(object)
            && scene.parameters.entries.contains_key(&self.sound)
            && [self.spin_ms, self.burst_ms, self.scale_ms]
                .into_iter()
                .chain(self.flashes.iter().map(|f| f.duration_ms))
                .all(|d| d.is_finite() && d > 0.)
    }
}
#[derive(Clone, Default)]
pub(super) struct LightningState {
    pub active: bool,
    time: f32,
    flash_time: f32,
    flash: usize,
    texture: usize,
    burst: bool,
    first: bool,
}
impl LightningState {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                first: true,
                texture: self.texture,
                ..Default::default()
            };
        }
        self.active = active;
    }
    pub(super) fn advance(
        &mut self,
        d: &Lightning,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        let sphere = r.global(d.sphere)?;
        let light = r.global(d.light)?;
        let mut s = r.scene.borrow_mut();
        if std::mem::take(&mut self.first) {
            s.set_visibility(sphere, true, false)?;
            s.set_visibility(light, true, false)?;
            play_wave(&mut s, p.read_with(d.sound, Value::object_id)?);
        }
        let previous = self.time;
        self.time += dt;
        // Scaling precedes rotation in the respawn effect, including the first tick.
        if previous <= d.scale_ms {
            let t = d.scale_curve.y((self.time / d.scale_ms).min(1.));
            let mut matrix = s.matrix(sphere)?;
            for (i, row) in matrix[..3].iter_mut().enumerate() {
                let scale = d.scale[0][i] + (d.scale[1][i] - d.scale[0][i]) * t;
                let scale = if scale == 0. { 1e-6 } else { scale };
                let len = row[..3].iter().map(|v| v * v).sum::<f32>().sqrt();
                let factor = if len > 0. { scale / len } else { 0. };
                for v in &mut row[..3] {
                    *v *= factor;
                }
            }
            s.set_matrix(sphere, matrix, false)?;
        }
        if self.time < d.spin_ms {
            let old = s.matrix(sphere)?;
            let rotation =
                scene::rotation_matrix(scene::vector(old, d.spin_axis), d.spin_rate * (dt * 0.001));
            let mut matrix = scene::multiply(old, rotation);
            matrix[3] = old[3];
            s.set_matrix(sphere, matrix, false)?;
            let texture = s.resolve(game.key, d.textures[self.texture])?;
            self.texture = (self.texture + 1) % d.textures.len();
            let material = s.resolve(game.key, d.material)?;
            let properties = &mut s.object_mut(material)?.properties;
            properties.insert("texture".into(), Value::object(TEXTURE, Some(texture)));
            properties.insert("perspective_correction".into(), Value::truth(true));
            properties.insert("texture_address_mode".into(), d.texture_mode.clone());
        } else if previous < d.spin_ms {
            s.set_visibility(sphere, false, false)?;
        }
        self.flash_time += dt;
        if let Some(flash) = d.flashes.get(self.flash) {
            let t = flash.curve.y((self.flash_time / flash.duration_ms).min(1.));
            let color = std::array::from_fn::<_, 4, _>(|i| {
                flash.start[i] + (flash.end[i] - flash.start[i]) * t
            });
            s.object_mut(light)?
                .properties
                .insert("light_color".into(), Value::floats(COLOR, color));
            if self.flash_time > flash.duration_ms {
                // The second curve starts on this tick. The first curve's final color is applied last.
                self.flash += 1;
                self.flash_time = dt;
                if self.flash == 1 && dt > d.flashes[1].duration_ms {
                    self.flash += 1;
                }
                if self.flash == d.flashes.len() {
                    s.set_visibility(light, false, false)?;
                }
            }
        }
        let playing = p
            .read_with(d.sound, Value::object_id)?
            .and_then(|id| s.wave_transport(id))
            .is_some_and(|(_, t, _)| t.playing);
        drop(s);
        if self.time >= d.burst_ms && !self.burst {
            self.burst = true;
            game.request(r.global(d.particles)?, true, true, true)?;
        }
        self.active = self.time < d.spin_ms
            || self.flash < d.flashes.len()
            || self.time <= d.scale_ms
            || !self.burst
            || playing;
        Ok(self.active)
    }
}
