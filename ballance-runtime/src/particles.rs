//! Particle emission and transport used by gameplay and scene effects.
use crate::{
    Error, FrameInput, Result,
    host::{Lifecycle, RuntimeContext},
};
use ballance_host::{
    assets::parameter::*,
    scene::{
        self, SceneContext,
        parameters::ParameterView,
        particles::{Emitter, Particle, ParticleMode},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Point,
    Planar,
    Spherical,
    Trail,
}

/// A scene-owned particle source. Its properties may follow live game parameters.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticleSource {
    pub handle: u32,
    pub entity: u32,
    pub shape: Shape,
    /// A finite burst stops spawning after this many simulation frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_frames: Option<std::num::NonZeroU16>,
    pub properties: Vec<u32>,
    pub settings: Vec<u32>,
    pub initially_requested: bool,
}

impl ParticleSource {
    pub(crate) fn valid(
        &self,
        actor: u32,
        scene: &ballance_host::assets::scene::SceneResource,
    ) -> bool {
        (self.handle as usize) < scene.objects.len()
            && scene
                .owners
                .get(&self.entity)
                .is_some_and(|owner| owner.scripts.contains(&actor))
            && self.properties.len() >= 34
            && self.settings.len() >= 13
            && self
                .properties
                .iter()
                .chain(&self.settings)
                .all(|id| scene.parameters.entries.contains_key(id))
    }

    pub(crate) fn notify(
        &self,
        event: Lifecycle,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        notify(self.shape, self.handle, self.settings[2], event, p, r)
    }
}

pub(crate) fn notify(
    shape: Shape,
    handle: u32,
    age: u32,
    event: Lifecycle,
    p: &mut ParameterView<'_>,
    r: &RuntimeContext<'_>,
) -> Result<()> {
    let mut scene = r.scene.borrow_mut();
    let id = scene.resolve(r.resource, handle)?;
    if matches!(
        event,
        Lifecycle::Load | Lifecycle::Attach | Lifecycle::Delete
    ) {
        scene.emitters.remove(&id);
    }
    if matches!(event, Lifecycle::Load | Lifecycle::Attach) {
        match shape {
            Shape::Point => create_point_mesh(&mut scene, r.resource)?,
            Shape::Planar => create_planar_mesh(&mut scene, r.resource)?,
            Shape::Spherical => create_spherical_mesh(&mut scene, r.resource)?,
            Shape::Trail => {}
        }
        p.write(age, Value::real(FLOAT, 0.0))?;
    }
    if let Some(emitter) = scene.emitters.get_mut(&id) {
        match event {
            Lifecycle::Reset => emitter.clear_particles(),
            Lifecycle::Activate => emitter.visible = true,
            Lifecycle::Deactivate => emitter.visible = false,
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct SourceState {
    pub active: bool,
    start: bool,
    emitting: bool,
    until_stop: u16,
}

impl SourceState {
    pub(crate) fn new(def: &ParticleSource) -> Self {
        Self {
            active: false,
            start: def.initially_requested,
            emitting: false,
            until_stop: 0,
        }
    }

    pub(crate) fn activate(
        &mut self,
        def: &ParticleSource,
        enabled: bool,
        reset: bool,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.active = enabled;
        if reset {
            self.start = true;
            self.emitting = false;
            self.until_stop = 0;
            def.notify(Lifecycle::Reset, p, r)?;
        }
        def.notify(
            if enabled {
                Lifecycle::Activate
            } else {
                Lifecycle::Deactivate
            },
            p,
            r,
        )
    }

    pub(crate) fn advance(
        &mut self,
        def: &ParticleSource,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<bool> {
        let start = std::mem::take(&mut self.start);
        let stop = !start && self.until_stop == 1;
        if start {
            self.until_stop = if r.scene.borrow().particle_mode() == ParticleMode::Skip {
                0
            } else {
                def.burst_frames.map_or(0, |n| n.get())
            };
        } else {
            self.until_stop = self.until_stop.saturating_sub(1);
        }
        if start || stop || self.emitting {
            let frame = EmitterFrame {
                id: r.global(def.handle)?,
                owner: r.global(def.entity)?,
                shape: def.shape,
                command: if start {
                    Command::Start
                } else if stop {
                    Command::Stop
                } else {
                    Command::Advance
                },
                dt: input.delta_millis(),
            };
            let mut props = Properties {
                inputs: &def.properties,
                locals: &def.settings,
                parameters: *p,
            };
            self.emitting = matches!(advance(&mut props, r, frame)?, Status::Running);
        }
        self.active = self.emitting || self.until_stop != 0;
        Ok(self.active)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Start,
    Stop,
    Refresh,
    Advance,
}

pub(crate) enum Status {
    Running,
    Frozen,
    Empty,
}

pub(crate) struct Properties<'a> {
    pub inputs: &'a [u32],
    pub locals: &'a [u32],
    pub parameters: ParameterView<'a>,
}

impl Properties<'_> {
    fn optional_input_with<T>(
        &self,
        i: usize,
        read: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(&id) = self.inputs.get(i) else {
            return Ok(None);
        };
        if self.parameters.unbound_input(id)? {
            return Ok(None);
        }
        self.parameters.read_with(id, read).map(Some)
    }

    fn input_with<T>(&self, i: usize, read: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        self.parameters.read_with(
            *self
                .inputs
                .get(i)
                .ok_or_else(|| Error("missing emitter parameter".into()))?,
            read,
        )
    }

    fn local_with<T>(&self, i: usize, read: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        self.parameters.read_with(
            *self
                .locals
                .get(i)
                .ok_or_else(|| Error("missing emitter setting".into()))?,
            read,
        )
    }

    fn set_local(&mut self, i: usize, value: Value) -> Result<()> {
        self.parameters.write(
            *self
                .locals
                .get(i)
                .ok_or_else(|| Error("missing emitter setting".into()))?,
            value,
        )
    }
}

pub(crate) fn create_point_mesh(scene: &mut SceneContext, resource: &str) -> Result<()> {
    // ParticleManager::CreateNewEmitter calls CreatePointMesh during Load
    // and Attach. The manager retains the first mesh (0x2508cf56–0x2508cf90).
    if scene.point_emitter_mesh.is_some() {
        return Ok(());
    }
    let positions = vec![
        [0., 0., 0.],
        [0., 0., 1.],
        [-0.5, 0., 0.5],
        [0.5, 0., 0.5],
        [0., 0., 0.5],
    ];
    let id = register_guide_mesh(scene, resource, b"Point Mesh", positions)?;
    scene.point_emitter_mesh = Some(id);
    Ok(())
}

pub(crate) fn create_planar_mesh(scene: &mut SceneContext, resource: &str) -> Result<()> {
    // The planar emitter creates one manager-owned mesh at 0x25087749.
    // The constructor records it at 0x2508d360 for later emitters.
    if scene.planar_emitter_mesh.is_some() {
        return Ok(());
    }
    let positions = vec![
        [0., 0., 0.],
        [0., 0., 1.],
        [-0.5, 0., 0.5],
        [0.5, 0., 0.5],
        [-1., -1., 0.],
        [1., -1., 0.],
        [-1., 1., 0.],
        [1., 1., 0.],
        [0., 0., 0.5],
    ];
    let id = register_guide_mesh(scene, resource, b"Planar Mesh", positions)?;
    scene.planar_emitter_mesh = Some(id);
    Ok(())
}

pub(crate) fn create_spherical_mesh(scene: &mut SceneContext, resource: &str) -> Result<()> {
    // TT_ParticleSystems_RT 0x250879d8 calls CreateSphericalMesh during
    // emitter load. The manager retains the first mesh at 0x2508dc3e.
    if scene.spherical_emitter_mesh.is_some() {
        return Ok(());
    }
    let mut positions = Vec::with_capacity(96);
    for (radius, height) in [
        (0.42, 0.72),
        (0.77, 0.44),
        (0.96, 0.16),
        (0.98, -0.12),
        (0.8, -0.4),
        (0.48, -0.68),
    ] {
        let mut angle = 0.0_f32;
        for _ in 0..16 {
            positions.push([radius * angle.cos(), height, radius * angle.sin()]);
            angle += std::f32::consts::TAU / 16.0;
        }
    }
    let id = register_guide_mesh(scene, resource, b"Spherical Mesh", positions)?;
    scene.spherical_emitter_mesh = Some(id);
    Ok(())
}

fn register_guide_mesh(
    scene: &mut SceneContext,
    resource: &str,
    name: &[u8],
    positions: Vec<[f32; 3]>,
) -> Result<u32> {
    let id = scene.create(32, name.to_vec(), resource, false)?;
    let mesh = ballance_host::assets::geometry::Mesh {
        flags: 2,
        colors: vec![[1., 178. / 255., 0., 1.]; positions.len()],
        positions,
        normals: vec![],
        uvs: vec![],
        // This editing guide consists of lines and has no triangle surface.
        triangles: vec![],
        material_indices: vec![],
        materials: vec![],
    };
    scene.generated_meshes.insert(id, (mesh, Vec::new()));
    Ok(id)
}

fn scalar(c: &Properties<'_>, slot: usize) -> Result<f32> {
    Ok(
        c.optional_input_with(slot, |value| value.as_word().map(f32::from_bits))?
            .unwrap_or(0.0),
    )
}
fn integer(c: &Properties<'_>, slot: usize) -> Result<i32> {
    Ok(c.optional_input_with(slot, Value::as_int)?.unwrap_or(0))
}
fn color(c: &Properties<'_>, slot: usize) -> Result<[f32; 4]> {
    c.input_with(slot, |value| {
        let StoredValue::Bytes(bytes) = &value.stored else {
            return Err(Error("expected float storage".into()));
        };
        let (channels, trailing) = bytes.as_chunks::<4>();
        if !trailing.is_empty() {
            return Err(Error("unaligned float storage".into()));
        }
        let channels: &[[u8; 4]; 4] = channels
            .try_into()
            .map_err(|_| Error("invalid particle color".into()))?;
        Ok(channels.map(f32::from_le_bytes))
    })
}
pub(crate) struct EmitterFrame {
    pub id: u32,
    pub owner: u32,
    pub shape: Shape,
    pub command: Command,
    pub dt: f32,
}

pub(crate) fn advance(
    c: &mut Properties<'_>,
    r: &RuntimeContext<'_>,
    frame: EmitterFrame,
) -> Result<Status> {
    let mode = r.scene.borrow().particle_mode();
    match mode {
        ParticleMode::Skip => Ok(Status::Empty),
        ParticleMode::Headless => execute_mode::<false>(c, r, frame),
        ParticleMode::Full => execute_mode::<true>(c, r, frame),
    }
}

fn execute_mode<const VISUAL: bool>(
    c: &mut Properties<'_>,
    r: &RuntimeContext<'_>,
    frame: EmitterFrame,
) -> Result<Status> {
    let EmitterFrame {
        id,
        owner,
        shape,
        command,
        dt,
    } = frame;
    let time_point = shape == Shape::Trail;
    let variances = c.local_with(9, Value::as_word)?;
    let evolutions = c.local_with(8, Value::as_word)?;
    if c.local_with(10, Value::as_word)? != 0 || c.local_with(12, Value::as_word)? != 0 {
        return Err(Error(
            "particle interactors/deflectors are not implemented".into(),
        ));
    }
    let appended_parameter = |slot: usize| {
        let Some(index) = slot.checked_sub(c.inputs.len()) else {
            return Ok(None);
        };
        let input = r.scene.borrow().appended_behavior_input(id, index);
        input.map(|input| r.parameters.read(input)).transpose()
    };
    let real_time = match appended_parameter(34)? {
        Some(value) => value.boolean()?,
        None => c.optional_input_with(34, Value::boolean)?.unwrap_or(true),
    };
    let dt = if real_time {
        dt
    } else if let Some(value) = appended_parameter(35)? {
        f32::from_bits(value.as_word()?)
    } else {
        scalar(c, 35)?
    };
    if !dt.is_finite() || dt < 0.0 {
        return Err(Error("invalid particle timestep".into()));
    }
    let matrix = r.scene.borrow().matrix(owner)?;
    let mut emitter = r
        .scene
        .borrow_mut()
        .emitters
        .remove(&id)
        .unwrap_or(Emitter {
            owner,
            render_mode: c.local_with(4, Value::as_int)?,
            source_blend: c.local_with(5, Value::as_int)?,
            destination_blend: c.local_with(6, Value::as_int)?,
            ..Default::default()
        });
    let mut activity = c.local_with(1, Value::as_int)?;
    let mut time = scalar_local(c, 2)?;
    if command != Command::Refresh {
        match command {
            Command::Start => {
                time = scalar(c, 0)?;
                activity |= 1;
                emitter.visible = true;
            }
            Command::Stop => activity = 0,
            Command::Advance | Command::Refresh => {}
        }
        c.set_local(1, Value::integer(activity))?;
        emitter.active = activity != 0;
        emitter.frozen = activity & 2 != 0;
        if !emitter.frozen {
            if !VISUAL {
                emitter.prepare_headless_particles(dt);
            }
            let mut scene = r.scene.borrow_mut();
            let random = |scene: &mut SceneContext| {
                (scene.system.random() - 16383) as f32 * f32::from_bits(0x38800203)
            };
            time += dt;
            if activity != 0 {
                let mut position: [f32; 3] = matrix[3][..3].try_into().unwrap();
                let mut step = [0.0; 3];
                let time_emits = if time_point {
                    let rate = scalar(c, 0)?
                        + if variances & 8 != 0 {
                            integer(c, 12)? as f32 * random(&mut scene)
                        } else {
                            0.0
                        };
                    let count = rate * ((emitter.emission_time + dt) * 0.001);
                    if count <= 0.9 || emitter.previous_position.is_none() {
                        emitter.emission_time += dt;
                        if emitter.previous_position.is_none() {
                            emitter.previous_position = Some(position);
                        }
                        Some(0)
                    } else {
                        let count = (count as i32).max(1);
                        let previous = emitter.previous_position.unwrap();
                        step = std::array::from_fn(|i| {
                            (previous[i] - position[i]) * (1.0 / count as f32)
                        });
                        emitter.previous_position = Some(position);
                        emitter.emission_time = 0.0;
                        Some(count)
                    }
                } else {
                    None
                };
                let delay = if time_point {
                    0.0
                } else {
                    scalar(c, 0)? + scalar(c, 1)? * random(&mut scene)
                };
                let bursts = if time_point {
                    1
                } else if delay > 0.0 {
                    let n = (time / delay) as usize;
                    if n > 1_000_000 {
                        return Err(Error("particle emission limit".into()));
                    }
                    for _ in 0..n {
                        time -= delay;
                    }
                    n
                } else {
                    1
                };
                let maximum = integer(c, 10)?
                    .max(0)
                    .min(c.local_with(3, Value::as_int)?.max(0))
                    as usize;
                let start_color = color(c, 23)?;
                let start_variation = color(c, 24)?;
                let end_color = color(c, 25)?;
                let end_variation = color(c, 26)?;
                for _ in 0..bursts {
                    let emits = time_emits.unwrap_or(integer(c, 11)?.wrapping_add(
                        if variances & 8 != 0 && !time_point {
                            (integer(c, 12)? as f32 * random(&mut scene)) as i32
                        } else {
                            0
                        },
                    ));
                    for _ in 0..emits.max(0) as usize {
                        if emitter.particle_count() >= maximum {
                            break;
                        }
                        let radial = shape == Shape::Spherical;
                        let mut local_position = match shape {
                            Shape::Planar => [random(&mut scene), random(&mut scene), 0.0],
                            Shape::Spherical => std::array::from_fn(|_| random(&mut scene)),
                            _ => [0.0; 3],
                        };
                        if VISUAL && radial {
                            let length = local_position.iter().map(|v| v * v).sum::<f32>().sqrt();
                            if length > 0.0 {
                                local_position.iter_mut().for_each(|v| *v /= length);
                            }
                        }
                        let mut velocity = if radial {
                            if VISUAL {
                                let mut direction = scene::vector(matrix, local_position);
                                let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
                                if length > 0.0 {
                                    direction.iter_mut().for_each(|v| *v /= length);
                                }
                                direction
                            } else {
                                [0.0; 3]
                            }
                        } else {
                            // Pull angles in both modes so subsequent nodes get
                            // the same values from the shared scene RNG.
                            let angle = scalar(c, 3)? * random(&mut scene);
                            let mut z = if VISUAL { angle.cos() } else { 0.0 };
                            let angle = scalar(c, 2)? * random(&mut scene);
                            let x = if VISUAL { z * angle.sin() } else { 0.0 };
                            let angle = scalar(c, 2)? * random(&mut scene);
                            if VISUAL {
                                z *= angle.cos();
                            }
                            let angle = scalar(c, 3)? * random(&mut scene);
                            if VISUAL {
                                scene::vector(matrix, [x, angle.sin(), z])
                            } else {
                                [0.; 3]
                            }
                        };
                        let emitted_position = if !VISUAL || time_point {
                            position
                        } else {
                            scene::point(matrix, local_position)
                        };
                        scene.system.random(); // density, consumed even without deflectors
                        let speed = scalar(c, 4)?
                            + if variances & 1 != 0 {
                                scalar(c, 5)? * random(&mut scene)
                            } else {
                                0.0
                            };
                        velocity.iter_mut().for_each(|v| *v *= speed);
                        let angular_speed = if matches!(emitter.render_mode, 2 | 5 | 6) {
                            scalar(c, 7)?
                        } else if variances & 2 != 0 {
                            scalar(c, 6)? + scalar(c, 7)? * random(&mut scene)
                        } else {
                            0.0
                        };
                        let life = (scalar(c, 8)?
                            + if variances & 4 != 0 {
                                scalar(c, 9)? * random(&mut scene)
                            } else {
                                0.0
                            })
                        .max(0.001);
                        let mut col = start_color;
                        if variances & 0x200 != 0 {
                            for k in 0..4 {
                                col[k] += start_variation[k] * random(&mut scene);
                            }
                        }
                        let mut delta = [0.0; 4];
                        if evolutions & 2 != 0 {
                            for k in 0..4 {
                                let end = end_color[k]
                                    + if variances & 0x400 != 0 {
                                        end_variation[k] * random(&mut scene)
                                    } else {
                                        0.0
                                    };
                                delta[k] = (end - col[k]) * (1.0 / life);
                            }
                        }
                        let size = scalar(c, 13)?
                            + if variances & 0x10 != 0 {
                                scalar(c, 14)? * random(&mut scene)
                            } else {
                                0.0
                            };
                        let size_delta = if evolutions & 1 != 0 {
                            (scalar(c, 15)?
                                + if variances & 0x20 != 0 {
                                    scalar(c, 16)? * random(&mut scene)
                                } else {
                                    0.0
                                }
                                - size)
                                * (1.0 / life)
                        } else {
                            0.0
                        };
                        let frame = integer(c, 28)?
                            + if variances & 0x800 != 0 {
                                (integer(c, 29)? as f32
                                    * scene.system.random() as f32
                                    * f32::from_bits(0x380000fd))
                                    as i32
                            } else {
                                0
                            };
                        let interval = if evolutions & 4 != 0 && integer(c, 32)? > 1 {
                            integer(c, 30)? as f32
                                + if variances & 0x1000 != 0 {
                                    integer(c, 31)? as f32 * random(&mut scene)
                                } else {
                                    0.0
                                }
                        } else {
                            0.0
                        };
                        let angle = if matches!(emitter.render_mode, 2 | 5 | 6) {
                            scalar(c, 6)?
                        } else {
                            0.0
                        };
                        if VISUAL {
                            emitter.particles.insert(
                                0,
                                Particle {
                                    position: emitted_position,
                                    velocity,
                                    color: col,
                                    color_delta: delta,
                                    size,
                                    size_delta,
                                    life_ms: life,
                                    angle,
                                    angular_speed,
                                    texture_frame: frame,
                                    texture_time: 0.0,
                                    texture_interval: interval,
                                },
                            );
                        } else {
                            emitter.push_headless_particle(life, interval != 0.0, dt);
                        }
                        for i in 0..3 {
                            position[i] += step[i];
                        }
                    }
                }
            }
            if VISUAL {
                // Native removes particles which were already dead at entry; a
                // particle reaching zero this tick remains until the following tick.
                emitter.particles.retain(|p| p.life_ms > 0.0);
                for p in &mut emitter.particles {
                    let dt = dt.min(p.life_ms);
                    p.angle += p.angular_speed * dt;
                    for k in 0..3 {
                        p.position[k] += p.velocity[k] * dt;
                    }
                    p.size += p.size_delta * dt;
                    for k in 0..4 {
                        p.color[k] += p.color_delta[k] * dt;
                    }
                    p.life_ms -= dt;
                    if p.texture_interval != 0.0 {
                        p.texture_time += dt;
                        let interval = p.texture_interval.abs();
                        let frames = integer(c, 32)?;
                        let looping = integer(c, 33)?;
                        while p.texture_time > interval {
                            p.texture_frame += if p.texture_interval < 0.0 { -1 } else { 1 };
                            if p.texture_frame >= frames {
                                match looping {
                                    1 => p.texture_frame = 0,
                                    2 => {
                                        p.texture_frame = frames - 2;
                                        p.texture_interval = -p.texture_interval
                                    }
                                    _ => p.texture_frame = frames - 1,
                                }
                            } else if p.texture_frame < 0 {
                                match looping {
                                    1 => p.texture_frame = frames - 1,
                                    2 => {
                                        p.texture_frame = 1;
                                        p.texture_interval = -p.texture_interval
                                    }
                                    _ => p.texture_frame = 0,
                                }
                            }
                            p.texture_time -= interval;
                        }
                    }
                }
            } else if emitter.advance_headless_particles(dt) {
                // These reads can evaluate and propagate lazy parameter operations.
                for _ in 0..emitter.animated_headless_particle_count() {
                    integer(c, 32)?;
                    integer(c, 33)?;
                }
            }
            c.set_local(2, Value::real(FLOAT, time))?;
        }
    }
    emitter.texture = c.optional_input_with(27, Value::object_id)?.flatten();
    let result = if activity & 2 != 0 {
        Status::Frozen
    } else if activity == 0 && emitter.particle_count() == 0 {
        Status::Empty
    } else {
        Status::Running
    };
    r.scene.borrow_mut().emitters.insert(id, emitter);
    Ok(result)
}
fn scalar_local(c: &Properties<'_>, slot: usize) -> Result<f32> {
    c.local_with(slot, |value| value.as_word().map(f32::from_bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_emitter_mesh_outlives_its_first_owner_and_is_reused() {
        let mut scene = SceneContext::default();
        let owner = scene.create(33, b"Emitter".to_vec(), "menu", true).unwrap();
        create_point_mesh(&mut scene, "menu").unwrap();
        let mesh = scene.point_emitter_mesh.unwrap();
        scene.delete(&[owner].into_iter().collect());
        create_point_mesh(&mut scene, "level").unwrap();
        assert_eq!(scene.point_emitter_mesh, Some(mesh));
        assert_eq!(scene.objects().count(), 1);
        let object = scene.object(mesh).unwrap();
        assert_eq!(object.class, 32);
        assert!(!object.dynamic);
        assert_eq!(scene.mesh(mesh).unwrap().0.positions.len(), 5);
    }
}
