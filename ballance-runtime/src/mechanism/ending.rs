//! The finale on levels 12 and 13. The UFO follows the level's timed flight path.
use crate::{Error, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{animation, curve::Curve, parameter::Value, scene::SceneResource},
    scene::{self, SceneContext, media::WaveTimeline, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ending {
    pub origin: u32,
    pub craft: u32,
    pub rotor: u32,
    pub target: u32,
    pub ball_frame: u32,
    pub waypoints: u32,
    pub camera: u32,
    pub player: u32,
    pub wood_ball: u32,
    pub engine: u32,
    pub grab_sound: u32,
    pub music: u32,
    pub approach: [f32; 3],
    pub camera_offset: [f32; 3],
    pub craft_axis: [f32; 3],
    pub rotor_axis: [f32; 3],
    pub rotation_speed: f32,
    pub sound_range: [f32; 2],
    pub speed_range: [f32; 2],
    pub grab_animation: u32,
    pub grab_ms: f32,
    pub grab_curve: Curve,
    pub flash: u32,
    pub flash_offset: [f32; 3],
    pub flash_scale: [[f32; 3]; 2],
    pub flash_ms: f32,
    pub flash_curve: Curve,
}
impl Ending {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        [
            self.origin,
            self.craft,
            self.rotor,
            self.target,
            self.ball_frame,
            self.waypoints,
            self.flash,
            self.grab_animation,
        ]
        .into_iter()
        .all(|i| (i as usize) < s.objects.len())
            && s.presentation
                .animation_groups
                .get(&self.grab_animation)
                .is_some_and(|tracks| {
                    !tracks.is_empty()
                        && tracks.iter().all(|id| {
                            s.presentation
                                .animations
                                .get(id)
                                .is_some_and(|track| track.is_ok())
                        })
                })
            && [
                self.camera,
                self.player,
                self.wood_ball,
                self.engine,
                self.grab_sound,
                self.music,
            ]
            .iter()
            .all(|i| s.parameters.entries.contains_key(i))
            && [self.grab_ms, self.flash_ms]
                .into_iter()
                .all(|d| d.is_finite() && d > 0.)
    }
}
#[derive(Clone, Default)]
pub(super) struct EndingState {
    row: usize,
    wait: f32,
    row_time: f32,
    next_row: bool,
    target_offset: [f32; 3],
    follow_ball: bool,
    stiffness: f32,
    damping: f32,
    flight: bool,
    previous_motion: Option<[f32; 3]>,
    previous_speed: [f32; 3],
    begin_follow: bool,
    start_engine: bool,
    start_music: bool,
    grab: Option<f32>,
    attach_next: bool,
    flash: Option<f32>,
}
fn coords(s: &SceneContext, id: u32) -> Result<[f32; 3]> {
    Ok(s.matrix(id)?[3][..3].try_into().unwrap())
}
fn place(
    s: &mut SceneContext,
    id: u32,
    reference: Option<u32>,
    offset: [f32; 3],
    hierarchy: bool,
) -> Result<()> {
    let pos = if let Some(reference) = reference {
        scene::point(s.matrix(reference)?, offset)
    } else {
        offset
    };
    let mut m = s.matrix(id)?;
    m[3] = [pos[0], pos[1], pos[2], 1.];
    s.set_matrix(id, m, hierarchy)
}
fn rotate(s: &mut SceneContext, id: u32, axis: [f32; 3], angle: f32, children: bool) -> Result<()> {
    let old = s.matrix(id)?;
    let axis = scene::vector(old, axis);
    let mut m = scene::multiply(old, crate::scene::sse_rotation(axis, angle));
    m[3] = old[3];
    s.set_matrix(id, m, children)
}
fn wave(s: &mut SceneContext, id: Option<u32>, play: bool, looping: bool) {
    if let Some((sound, t, audio)) = id.and_then(|id| s.wave_transport(id)) {
        if play {
            *t = WaveTimeline {
                playing: sound.duration_ms > 0.,
                looping,
                ..Default::default()
            }
        } else {
            t.playing = false;
            t.paused = false;
        }
        if audio {
            sound.set_timeline(*t);
        }
    }
}
impl EndingState {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
    pub(super) fn start(
        &mut self,
        d: &Ending,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.reset();
        let key = game.key;
        let mut s = game.scene.borrow_mut();
        if let Some(camera) = p.read_with(d.camera, Value::object_id)? {
            place(&mut s, camera, Some(camera), d.camera_offset, false)?;
        }
        let craft = s.resolve(key, d.craft)?;
        let origin = s.resolve(key, d.origin)?;
        place(&mut s, craft, Some(origin), d.approach, true)?;
        s.set_visibility(craft, true, true)?;
        self.flight = true;
        self.next_row = true;
        self.begin_follow = true;
        wave(
            &mut s,
            p.read_with(d.engine, Value::object_id)?,
            false,
            true,
        );
        drop(s);
        self.advance(d, dt, p, game)?;
        self.start_engine = true;
        Ok(())
    }
    pub(super) fn advance(
        &mut self,
        d: &Ending,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let key = game.key;
        let mut s = game.scene.borrow_mut();
        let craft = s.resolve(key, d.craft)?;
        let origin = s.resolve(key, d.origin)?;
        let target = s.resolve(key, d.target)?;
        let ball_frame = s.resolve(key, d.ball_frame)?;
        let engine = p.read_with(d.engine, Value::object_id)?;
        let music = p.read_with(d.music, Value::object_id)?;
        if std::mem::take(&mut self.start_engine) {
            wave(&mut s, engine, true, true);
        }
        if std::mem::take(&mut self.start_music) {
            wave(&mut s, music, true, false);
        }
        let follow = !std::mem::take(&mut self.begin_follow);
        if follow {
            let basis = if self.follow_ball { ball_frame } else { origin };
            place(&mut s, target, Some(basis), self.target_offset, true)?;
            place(
                &mut s,
                ball_frame,
                p.read_with(d.player, Value::object_id)?,
                [0.; 3],
                false,
            )?;
            let angle = d.rotation_speed * (dt * 0.001);
            rotate(&mut s, craft, d.craft_axis, angle, true)?;
            let rotor = s.resolve(key, d.rotor)?;
            rotate(&mut s, rotor, d.rotor_axis, -angle, false)?;
        }
        let mut grab_started = false;
        if self.next_row {
            self.next_row = false;
            let id = s.resolve(key, d.waypoints)?;
            let table = &s.tables[&id];
            if self.row < table.rows.len() {
                let get = |col| {
                    table
                        .cell_value(self.row as i32, col, game.parameters)?
                        .ok_or_else(|| Error("missing UFO waypoint field".into()))
                };
                self.target_offset = get(0)?.vector()?;
                self.stiffness = get(1)?.float()?;
                self.damping = get(2)?.float()?;
                self.wait = f32::from_bits(get(3)?.as_word()?);
                self.row_time = 0.;
                self.follow_ball = get(4)?.as_int()? != 0;
                if get(5)?.boolean()? {
                    self.grab = Some(0.);
                    grab_started = true;
                    wave(
                        &mut s,
                        p.read_with(d.grab_sound, Value::object_id)?,
                        true,
                        false,
                    );
                }
                if self.row == 11 {
                    wave(&mut s, music, false, false);
                    self.start_music = true;
                }
            } else {
                self.flight = false;
                wave(&mut s, engine, false, true);
                let flash = s.resolve(key, d.flash)?;
                place(&mut s, flash, Some(origin), d.flash_offset, false)?;
                s.set_visibility(flash, true, false)?;
                s.set_visibility(craft, false, true)?;
                self.flash = Some(0.);
            }
        }
        if self.flight {
            self.row_time += dt;
            if self.row_time >= self.wait {
                self.next_row = true;
                self.row += 1;
            }
        }
        if let Some(time) = &mut self.flash {
            *time += dt;
            let t = d.flash_curve.y((*time / d.flash_ms).min(1.));
            let id = s.resolve(key, d.flash)?;
            let mut matrix = s.matrix(id)?;
            for (i, row) in matrix[..3].iter_mut().enumerate() {
                let len = row[..3].iter().map(|v| v * v).sum::<f32>().sqrt();
                let scale = d.flash_scale[0][i] + (d.flash_scale[1][i] - d.flash_scale[0][i]) * t;
                let factor = if len > 0. { scale / len } else { 0. };
                for value in &mut row[..3] {
                    *value *= factor;
                }
            }
            s.set_matrix(id, matrix, false)?;
            if *time > d.flash_ms {
                s.set_visibility(id, false, false)?;
                self.flash = None;
            }
        }

        if !grab_started {
            self.move_craft(&mut s, craft, target, dt, follow)?;
        }
        if self.attach_next {
            if let Some(ball) = p.read_with(d.wood_ball, Value::object_id)? {
                place(&mut s, ball, Some(craft), [0.; 3], false)?;
            }
            self.attach_next = false;
        }
        if let Some(step) = &mut self.grab {
            if !grab_started {
                *step += dt / d.grab_ms;
            }
            let animation = s.resolve(key, d.grab_animation)?;
            animation::apply_group(&mut s, animation, d.grab_curve.y(step.min(1.)))?;
            if *step > 1. {
                if let Some(ball) = p.read_with(d.wood_ball, Value::object_id)? {
                    drop(s);
                    let r = crate::host::RuntimeContext {
                        resource: game.key,
                        scene: game.scene,
                        parameters: game.parameters,
                    };
                    game.host.mechanism_body(ball, None, &r)?;
                    s = game.scene.borrow_mut();
                    s.set_parent(ball, Some(craft))?;
                    self.attach_next = true;
                }
                self.grab = None;
            }
        }
        if grab_started {
            self.move_craft(&mut s, craft, target, dt, follow)?;
        }
        if let Some(sound) = engine {
            let pos = coords(&s, craft)?;
            let previous = self.previous_speed;
            let speed = ((pos[0] - previous[0]).powi(2)
                + (pos[1] - previous[1]).powi(2)
                + (pos[2] - previous[2]).powi(2))
            .sqrt()
                * 1000.
                / if dt > 0. { dt } else { 1. };
            self.previous_speed = pos;
            let [lo, hi] = d.speed_range;
            let ratio = if hi != lo {
                ((speed - lo) / (hi - lo)).clamp(0., 1.)
            } else {
                0.
            };
            let camera = p.read_with(d.camera, Value::object_id)?;
            let gain = if let Some(camera) = camera {
                let delta = scene::point(scene::inverse(s.matrix(craft)?)?, coords(&s, camera)?);
                let dist = delta.iter().map(|v| v * v).sum::<f32>();
                let [near, far] = d.sound_range.map(|x| x * x);
                let volume = if dist <= near {
                    1.
                } else if dist < far {
                    1. - (dist - near) / (far - near)
                } else {
                    0.
                };
                50.0_f32.powf(volume) * 0.02
            } else {
                0.
            };
            if let Some(sound) = s.sounds.get_mut(&sound) {
                sound.pitch = 1. + ratio;
                sound.gain = gain;
            }
        }
        Ok(())
    }
    fn move_craft(
        &mut self,
        s: &mut SceneContext,
        craft: u32,
        target: u32,
        dt: f32,
        follow: bool,
    ) -> Result<()> {
        let pos = coords(s, craft)?;
        if let Some(old) = self.previous_motion {
            let goal = coords(s, target)?;
            let mut next = pos;
            let force = (f64::from(dt) * f64::from(0.001_f32) * f64::from(self.stiffness)) as f32;
            for i in 0..3 {
                next[i] = (f64::from(goal[i] - pos[i]) * f64::from(force)
                    + f64::from(pos[i] - old[i]) * f64::from(self.damping)
                    + f64::from(pos[i])) as f32;
            }
            // The rotor has already used the craft's inverse during rotation.
            // The carried ball will read its translated form later in this tick.
            s.move_hierarchy(craft, next)?;
        }
        if follow {
            self.previous_motion = Some(pos);
        }
        Ok(())
    }
}
