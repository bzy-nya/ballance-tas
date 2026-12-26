//! The moving camera, rolling stone and Twilight Zone portal behind the menus.
use crate::{Error, Result, host::Host, runtime::ActionHost, sky::SkyGeometry};
use ballance_host::{
    assets::{
        animation,
        curve::Curve,
        curve3d,
        parameter::{COLOR, ENTITY_3D, OBJECT, PERCENTAGE, Value},
        scene::SceneResource,
    },
    scene::{SceneContext, media::WaveTimeline, parameters::ParameterGraph},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortalLight {
    pub object: u32,
    pub offset: [f32; 3],
    pub axis: i32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuBackground {
    /// Slot permutation for the compiled headless player. The sky and its
    /// textures are registered separately after loading the scene.
    pub release_order: Vec<u32>,
    pub initialize: u32,
    pub roll: u32,
    pub face_camera: u32,
    pub group: u32,
    pub flames: [u32; 4],
    pub camera: u32,
    pub camera_path: u32,
    pub camera_curve: Curve,
    pub camera_ms: f32,
    pub ball_animation: u32,
    pub ball_curve: Curve,
    pub ball_ms: f32,
    pub lights: [PortalLight; 3],
    pub light_color: [f32; 4],
    pub fog: [Value; 5],
    pub sky_materials: u32,
    pub sky_row: i32,
    pub sky_names: [Vec<u8>; 5],
    pub sky_material_prefix: Vec<u8>,
    pub texture_path: Vec<u8>,
    pub sky_dirs: [Vec<u8>; 2],
    pub extensions: [Vec<u8>; 2],
    pub color: [[f32; 4]; 2],
    pub sky_radius: f32,
    pub distortion: f32,
    pub texture_format: Value,
    pub texture_address: Value,
    pub thunder: u32,
    pub thunder_delay: [f32; 2],
}

impl MenuBackground {
    pub(crate) fn actors(&self) -> [u32; 3] {
        [self.initialize, self.roll, self.face_camera]
    }
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        let slots = s.objects.len()
            + s.structures
                .values()
                .map(|v| v.members.len())
                .sum::<usize>();
        let mut seen = vec![false; slots];
        if self.release_order.len() != slots
            || !self.release_order.iter().all(|&id| {
                seen.get_mut(id as usize)
                    .is_some_and(|v| !std::mem::replace(v, true))
            })
        {
            return false;
        }
        self.actors()
            .into_iter()
            .chain(self.flames)
            .all(|id| s.owners.values().any(|o| o.scripts.contains(&id)))
            && [
                self.group,
                self.camera,
                self.camera_path,
                self.ball_animation,
                self.sky_materials,
                self.thunder,
            ]
            .into_iter()
            .chain(self.lights.iter().map(|v| v.object))
            .all(|id| (id as usize) < s.objects.len())
            && [
                self.ball_ms,
                self.camera_ms,
                self.sky_radius,
                self.thunder_delay[0],
                self.thunder_delay[1],
            ]
            .into_iter()
            .all(|v| v.is_finite() && v > 0.)
    }
}

#[derive(Clone, Copy, Default)]
enum Thunder {
    #[default]
    Choose,
    Waiting {
        elapsed: f32,
        duration: f32,
    },
    Playing,
}
#[derive(Clone, Default)]
pub(crate) struct BackgroundState {
    active: [bool; 3],
    initialize: bool,
    start_ball: bool,
    camera_ms: f32,
    ball_progress: f32,
    thunder: Thunder,
    sky: Option<u32>,
    new_sky: bool,
    zone: bool,
    materials: [Option<u32>; 5],
}

impl BackgroundState {
    pub(crate) fn active(&self, def: &MenuBackground, actor: u32) -> Option<bool> {
        def.actors()
            .iter()
            .position(|&id| id == actor)
            .map(|index| self.active[index])
    }
    pub(crate) fn activate(
        &mut self,
        def: &MenuBackground,
        actor: u32,
        enabled: bool,
        reset: bool,
    ) {
        let n = def
            .actors()
            .iter()
            .position(|&id| id == actor)
            .expect("background controller");
        if enabled && reset {
            if n == 0 {
                self.initialize = true;
            }
            if n == 1 {
                self.start_ball = true;
            }
        }
        self.active[n] = enabled;
    }
    pub(crate) fn release_sky(&mut self, scene: &mut SceneContext) {
        if let Some(sky) = self.sky.take() {
            scene.delete(&[sky].into());
        }
    }
    pub(crate) fn advance(
        &mut self,
        def: &MenuBackground,
        id: u32,
        dt: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let key = game.key;
        if id == def.roll {
            if std::mem::take(&mut self.start_ball) {
                self.ball_progress = 0.;
            } else {
                self.ball_progress += dt / def.ball_ms;
                if self.ball_progress > 1. {
                    self.ball_progress -= self.ball_progress as i32 as f32;
                }
            }
            let mut s = game.scene.borrow_mut();
            let animation = s.resolve(key, def.ball_animation)?;
            animation::apply(&mut s, animation, def.ball_curve.y(self.ball_progress))?;
            return Ok(true);
        }
        if id == def.face_camera {
            let mut s = game.scene.borrow_mut();
            let camera = s.resolve(key, def.camera)?;
            for light in &def.lights {
                let object = s.resolve(key, light.object)?;
                crate::scene::orient(
                    &mut s,
                    object,
                    light.offset,
                    Some(camera),
                    1.,
                    light.axis,
                    0.,
                    [false; 3],
                )?;
            }
            return Ok(true);
        }
        let owner = game.context().global(def.group)?;
        let changed = game
            .received(owner)
            .iter()
            .filter_map(|s| match s {
                crate::Signal::EnterZone => Some(true),
                crate::Signal::ExitZone => Some(false),
                _ => None,
            })
            .next_back();
        let mut s = game.scene.borrow_mut();
        let camera = s.resolve(key, def.camera)?;
        let starting = std::mem::take(&mut self.initialize);
        if starting {
            self.camera_ms = 0.;
            self.thunder = Thunder::Choose;
            self.release_sky(&mut s);
            self.materials = def.load_sky(&mut s, key, game.parameters)?;
            drop(s);
            for local in def.flames {
                let global = game.context().global(local)?;
                game.request(global, true, true, true)?;
            }
            {
                let mut s = game.scene.borrow_mut();
                if let Some(light) = s.find_global(b"Light_Ingame", 38) {
                    s.object_mut(light)?
                        .properties
                        .insert("light_color".into(), Value::floats(COLOR, def.light_color));
                }
            }
            game.request(game.context().global(def.roll)?, true, true, true)?;
            s = game.scene.borrow_mut();
            for (name, value) in [
                "fog_mode",
                "fog_start",
                "fog_end",
                "fog_density",
                "fog_color",
            ]
            .into_iter()
            .zip(&def.fog)
            {
                s.environment.insert(name.into(), value.clone());
            }
            self.new_sky = true;
        }
        if self.new_sky {
            self.new_sky = false;
            let dynamic = s.object(owner)?.dynamic;
            self.sky = Some(
                SkyGeometry {
                    sides: 4,
                    top: false,
                    bottom: true,
                    height: None,
                    radius: def.sky_radius,
                    y: 0.,
                }
                .create(
                    &mut s,
                    key,
                    dynamic,
                    &self.materials,
                    def.color[self.zone as usize],
                    Value::real(PERCENTAGE, def.distortion),
                    Value::object(ENTITY_3D, None),
                )?,
            );
        }
        if let Some(zone) = changed {
            // The active sky tracks the camera before the menu changes its tint.
            if let Some(sky) = self.sky {
                crate::sky::update(
                    &mut s,
                    sky,
                    &self.materials,
                    def.color[self.zone as usize],
                    false,
                )?;
            }
            self.zone = zone;
            self.new_sky = true;
        }
        if let Some(sky) = self.sky {
            crate::sky::update(
                &mut s,
                sky,
                &self.materials,
                def.color[self.zone as usize],
                changed.is_some(),
            )?;
        }
        if starting {
            s.environment.insert(
                "active_camera".into(),
                Value::object(ENTITY_3D, Some(camera)),
            );
        }
        if self.camera_ms > def.camera_ms {
            self.camera_ms = 0.;
        }
        self.camera_ms += dt;
        let curve = s.resolve(key, def.camera_path)?;
        let progress = def.camera_curve.y((self.camera_ms / def.camera_ms).min(1.));
        let pos = curve3d::position(&s, curve, progress)?;
        let mut m = s.matrix(camera)?;
        m[3][..3].copy_from_slice(&pos);
        s.set_matrix(camera, m, true)?;
        let sound = s.resolve(key, def.thunder)?;
        if matches!(self.thunder, Thunder::Choose) {
            let [min, max] = def.thunder_delay;
            let duration = min + s.system.random() as f32 * (max - min) / 32767.;
            self.thunder = Thunder::Waiting {
                elapsed: 0.,
                duration,
            };
        }
        match &mut self.thunder {
            Thunder::Waiting { elapsed, duration } => {
                *elapsed += dt;
                if *elapsed >= *duration
                    && let Some((sound, timeline, audible)) = s.wave_transport(sound)
                {
                    *timeline = WaveTimeline {
                        playing: sound.duration_ms > 0.,
                        ..Default::default()
                    };
                    if audible {
                        sound.set_timeline(*timeline);
                    }
                    self.thunder = Thunder::Playing;
                }
            }
            Thunder::Playing if s.wave_transport(sound).is_none_or(|(_, t, _)| !t.playing) => {
                self.thunder = Thunder::Choose;
            }
            _ => {}
        }
        Ok(true)
    }
}
impl MenuBackground {
    fn load_sky(
        &self,
        s: &mut SceneContext,
        key: &str,
        params: &ParameterGraph,
    ) -> Result<[Option<u32>; 5]> {
        let cell = |name: &[u8], row, col| {
            let id = s
                .find_global(name, 52)
                .ok_or_else(|| Error("missing menu settings table".into()))?;
            s.tables[&id]
                .cell_value(row, col, params)?
                .ok_or_else(|| Error("missing menu sky setting".into()))
        };
        let extension = &self.extensions[usize::from(cell(b"GameSettings", 0, 8)?.as_int()? != 0)];
        let dir = &self.sky_dirs[usize::from(cell(b"GameSettings", 0, 13)?.as_int()? == 1)];
        let prefix = cell(b"AllLevel", self.sky_row, 3)?.string()?.to_vec();
        let group = s.resolve(key, self.group)?;
        let format = self.texture_format.as_int()?;
        let supported = usize::try_from(s.system.current_driver)
            .ok()
            .and_then(|i| s.system.drivers.get(i))
            .is_some_and(|driver| driver.texture_formats.contains(&format));
        for name in &self.sky_names {
            let material_name = [self.sky_material_prefix.as_slice(), name].concat();
            let material = s
                .find_global(&material_name, 30)
                .ok_or_else(|| Error("missing menu sky material".into()))?;
            let texture_name = [prefix.as_slice(), name].concat();
            let file = [self.texture_path.as_slice(), dir, &texture_name, extension].concat();
            let texture = s.create(31, texture_name, key, true)?;
            let props = &mut s.object_mut(material)?.properties;
            props.insert("texture".into(), Value::object(OBJECT, Some(texture)));
            props.insert("perspective_correction".into(), Value::truth(true));
            props.insert("texture_address_mode".into(), self.texture_address.clone());
            if s.system.file(&file).is_some() {
                s.object_mut(texture)?
                    .properties
                    .insert("texture_file:0".into(), Value::text(file));
            } else if s
                .environment
                .get("debug_enabled")
                .map(Value::boolean)
                .transpose()?
                .unwrap_or(false)
            {
                s.diagnostics.push((
                    key.into(),
                    self.initialize,
                    [b"Skytexture not loaded ".as_slice(), &file].concat(),
                ));
            }
            let props = &mut s.object_mut(texture)?.properties;
            props.insert("desired_video_format".into(), self.texture_format.clone());
            if supported {
                props.insert("video_format".into(), self.texture_format.clone());
            }
            s.insert_group_member(group, texture)?;
        }
        let id = s.resolve(key, self.sky_materials)?;
        let mut materials = [None; 5];
        for (i, m) in materials.iter_mut().enumerate() {
            *m = s.tables[&id]
                .cell_value(0, i as i32, params)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
        }
        Ok(materials)
    }
}
