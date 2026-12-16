//! The sky follows the active camera. Clouds scroll independently, and storms
//! continue their current flash and thunder during a game pause.
use crate::runtime::{ActionHost, Notification};
use crate::{Result, ball::LightColor, host::Host, sky};
use ballance_host::{
    assets::{
        parameter::{COLOR, ENTITY_3D, PERCENTAGE, Value},
        scene::SceneResource,
    },
    scene::{
        SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Weather {
    pub owner: u32,
    pub sky: u32,
    pub current_level: u32,
    pub levels: u32,
    pub materials: u32,
    pub options: u32,
    pub sunlight: u32,
    pub cloud_reference: u32,
    pub radius: f32,
    pub distortion: f32,
    pub tint: [f32; 4],
    pub storm: u32,
    pub storm_light: u32,
    pub sounds: u32,
    pub first_storm_ms: f32,
    pub storm_interval_ms: [f32; 2],
    pub flash: LightColor,
    pub thunder_delay_ms: f32,
}

impl Weather {
    pub(crate) fn controllers(&self) -> [u32; 2] {
        [self.sky, self.storm]
    }
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        self.sky != self.storm
            && scene
                .owners
                .get(&self.owner)
                .is_some_and(|o| self.controllers().iter().all(|id| o.scripts.contains(id)))
            && [self.sunlight, self.storm_light].iter().all(|&id| {
                scene
                    .objects
                    .get(id as usize)
                    .is_some_and(|o| ballance_host::scene::value::is_child_class(o.class, 38))
            })
            && [
                self.current_level,
                self.levels,
                self.materials,
                self.options,
                self.cloud_reference,
                self.sounds,
            ]
            .iter()
            .all(|id| scene.parameters.entries.contains_key(id))
            && [
                self.radius,
                self.first_storm_ms,
                self.thunder_delay_ms,
                self.flash.duration_ms,
            ]
            .into_iter()
            .chain(self.storm_interval_ms)
            .all(|n| n.is_finite() && n > 0.)
            && self.storm_interval_ms[1] >= self.storm_interval_ms[0]
    }
}

#[derive(Default, Clone)]
pub(crate) struct WeatherState {
    sky_active: bool,
    storm_active: bool,
    sky: LevelSky,
    storm: Storm,
}
impl WeatherState {
    pub(super) fn refresh(&mut self) -> bool {
        self.sky.refresh.receive()
    }
    pub(crate) fn release_sky(&mut self, scene: &mut SceneContext) {
        self.sky.release(scene);
    }
    pub(crate) fn active(&self, def: &Weather, id: u32) -> Option<bool> {
        if id == def.sky {
            Some(self.sky_active)
        } else if id == def.storm {
            Some(self.storm_active)
        } else {
            None
        }
    }
    pub(crate) fn activate(
        &mut self,
        def: &Weather,
        id: u32,
        on: bool,
        reset: bool,
        scene: &mut SceneContext,
    ) {
        if id == def.sky {
            self.sky_active = on;
            if reset {
                self.sky.release(scene);
                self.sky = LevelSky::default();
            }
        } else {
            self.storm_active = on;
            if reset {
                self.storm = Storm::default();
            }
        }
    }
    pub(crate) fn advance(
        &mut self,
        def: &Weather,
        id: u32,
        dt: f32,
        params: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let owner = game.context().global(def.owner)?;
        if id == def.sky {
            self.sky.tick(def, dt, owner, params, game)?;
        } else {
            self.storm.tick(def, dt, owner, params, game)?;
        }
        Ok(true)
    }
}

fn cell(
    scene: &SceneContext,
    params: &ParameterView<'_>,
    reference: u32,
    row: i32,
    column: i32,
    values: &ParameterGraph,
) -> Result<Option<Value>> {
    let Some(table) = params
        .read_with(reference, Value::object_id)?
        .and_then(|id| scene.tables.get(&id))
    else {
        return Ok(None);
    };
    table.cell_value(row, column, values)
}

#[derive(Default, Clone)]
struct LevelSky {
    started: bool,
    entity: Option<u32>,
    materials: [Option<u32>; 5],
    cloud: Option<u32>,
    cloud_mesh: Option<u32>,
    velocity: [f32; 2],
    clouds_enabled: bool,
    scrolling: bool,
    update_visibility: bool,
    refresh: Notification,
}
impl LevelSky {
    fn release(&mut self, scene: &mut SceneContext) {
        if let Some(id) = self.entity.take() {
            scene.delete(&[id].into());
        }
    }
    fn tick(
        &mut self,
        def: &Weather,
        dt: f32,
        owner: u32,
        params: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let refresh = self.refresh.take();
        let mut scene = game.scene.borrow_mut();
        if !self.started {
            self.started = true;
            if let Some(level) = cell(&scene, params, def.current_level, 0, 0, game.parameters)? {
                let row = level.as_int()?.wrapping_sub(1);
                if let (Some(color), Some(speed)) = (
                    cell(&scene, params, def.levels, row, 4, game.parameters)?,
                    cell(&scene, params, def.levels, row, 5, game.parameters)?,
                ) {
                    let light = scene.resolve(game.key, def.sunlight)?;
                    scene
                        .object_mut(light)?
                        .properties
                        .insert("light_color".into(), color);
                    if let [x, y] = speed.float_values()?.as_slice() {
                        self.velocity = [*x, *y];
                    }
                    if cell(&scene, params, def.materials, 0, 0, game.parameters)?.is_some() {
                        for (column, material) in self.materials.iter_mut().enumerate() {
                            *material = cell(
                                &scene,
                                params,
                                def.materials,
                                0,
                                column as i32,
                                game.parameters,
                            )?
                            .map(|v| v.object_id())
                            .transpose()?
                            .flatten();
                        }
                        let dynamic = scene.object(owner)?.dynamic;
                        self.entity = Some(
                            sky::SkyGeometry {
                                radius: def.radius,
                                y: 0.,
                                height: None,
                                sides: 4,
                                top: false,
                                bottom: true,
                            }
                            .create(
                                &mut scene,
                                game.key,
                                dynamic,
                                &self.materials,
                                def.tint,
                                Value::real(PERCENTAGE, def.distortion),
                                Value::object(ENTITY_3D, None),
                            )?,
                        );
                    }
                }
            }
            self.cloud = scene.find_global(b"SkyLayer", 33);
            params.write(def.cloud_reference, Value::object(ENTITY_3D, self.cloud))?;
            self.cloud_mesh = self
                .cloud
                .and_then(|id| scene.object(id).ok()?.current_mesh);
            self.clouds_enabled = cell(&scene, params, def.options, 0, 10, game.parameters)?
                .is_some_and(|v| v.as_int().is_ok_and(|n| n != 0));
            self.update_visibility = self.clouds_enabled;
            if self.cloud.is_some() {
                self.refresh = Notification::Waiting;
            }
        } else if let Some(cloud) = self.cloud {
            if std::mem::take(&mut self.update_visibility) {
                scene.set_visibility(cloud, self.clouds_enabled, false)?;
                // Refresh also scrolls a visible layer immediately. Its regular
                // animation still advances once on the same frame.
                if self.scrolling
                    && self.clouds_enabled
                    && let Some(mesh) = self.cloud_mesh
                {
                    scene.scroll_uvs(mesh, self.velocity.map(|v| v * (dt * 0.001)))?;
                }
                self.scrolling = self.clouds_enabled;
            }
            if self.scrolling
                && let Some(mesh) = self.cloud_mesh
            {
                if self.clouds_enabled {
                    let seconds = dt * 0.001;
                    scene.scroll_uvs(mesh, self.velocity.map(|v| v * seconds))?;
                } else {
                    scene.set_visibility(cloud, false, false)?;
                    self.scrolling = false;
                }
            }
            if refresh {
                self.clouds_enabled = cell(&scene, params, def.options, 0, 10, game.parameters)?
                    .is_some_and(|v| v.as_int().is_ok_and(|n| n != 0));
                self.update_visibility = true;
            }
            if !refresh {
                self.refresh = Notification::Waiting;
            }
        }
        if let Some(entity) = self.entity {
            sky::update(&mut scene, entity, &self.materials, def.tint, false)?;
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
enum StormClock {
    #[default]
    Starting,
    First(f32),
    Choose,
    Interval {
        elapsed: f32,
        duration: f32,
        advance: bool,
    },
}
#[derive(Default, Clone)]
struct Storm {
    clock: StormClock,
    paused: bool,
    flash: Option<f32>,
    thunder: Option<f32>,
}
impl Storm {
    fn tick(
        &mut self,
        def: &Weather,
        dt: f32,
        owner: u32,
        params: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let messages = game.received(owner);
        let pause = messages.contains(&crate::Signal::PauseLevel);
        let resume = messages.contains(&crate::Signal::UnpauseLevel);
        let mut scene = game.scene.borrow_mut();
        let mut strike = false;
        if matches!(self.clock, StormClock::Starting) {
            self.clock = StormClock::First(0.);
        }
        if let StormClock::First(elapsed) = &mut self.clock {
            *elapsed += dt;
            if *elapsed >= def.first_storm_ms {
                strike = true;
                self.clock = StormClock::Choose;
            }
        }
        if matches!(self.clock, StormClock::Choose) {
            let [min, max] = def.storm_interval_ms;
            self.clock = StormClock::Interval {
                elapsed: 0.,
                duration: min + scene.system.random() as f32 * (max - min) / 32767.,
                advance: true,
            };
        }
        if let StormClock::Interval {
            elapsed,
            duration,
            advance,
        } = &mut self.clock
        {
            if *advance {
                *elapsed += dt;
            }
            // A scheduled sample still runs on the pause frame. Resuming checks
            // the gate on the next frame and schedules the sample after that.
            *advance = !self.paused && !pause;
            if *elapsed >= *duration {
                strike = true;
                self.clock = StormClock::Choose;
            }
        }
        if resume {
            self.paused = false;
        }
        if pause {
            self.paused = true;
        }
        if strike {
            self.thunder = Some(0.);
            if !game.skip_view_motion() {
                self.flash = Some(0.);
                let light = scene.resolve(game.key, def.storm_light)?;
                scene.set_visibility(light, true, false)?;
            }
        }
        if let Some(t) = &mut self.flash {
            let light = scene.resolve(game.key, def.storm_light)?;
            *t += dt;
            let brightness = def.flash.curve.y((*t / def.flash.duration_ms).min(1.));
            let color = std::array::from_fn::<_, 4, _>(|i| {
                def.flash.start[i] + (def.flash.end[i] - def.flash.start[i]) * brightness
            });
            scene
                .object_mut(light)?
                .properties
                .insert("light_color".into(), Value::floats(COLOR, color));
            if *t > def.flash.duration_ms {
                scene.set_visibility(light, false, false)?;
                self.flash = None;
            }
        }
        drop(scene);
        if let Some(t) = &mut self.thunder {
            *t += dt;
            if *t >= def.thunder_delay_ms {
                self.thunder = None;
                if let Some(sounds) = params.read_with(def.sounds, Value::object_id)? {
                    game.send_signal(crate::DispatchedSignal {
                        kind: crate::Signal::Thunder,
                        target: crate::SignalTarget::Group(sounds),
                    });
                }
            }
        }
        Ok(())
    }
}
