//! Opening logo, clouds and the transition to the main menu.
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, VECTOR2, Value},
        scene::SceneResource,
    },
    scene::{SceneContext, media::WaveTimeline, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ColorFade {
    pub material: u32,
    pub duration_ms: f32,
    pub colors: [[f32; 4]; 2],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cloud {
    pub sprite: u32,
    pub duration_ms: f32,
    pub curve: Curve,
    pub position: [[f32; 2]; 2],
    pub size: [[f32; 2]; 2],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opening {
    pub initialize: u32,
    pub play: u32,
    pub exit: u32,
    pub movie_texture: u32,
    pub logo_sound: u32,
    pub mode: u32,
    pub media_modes: [i32; 3],
    pub video_path: Vec<u8>,
    pub still_path: Vec<u8>,
    pub lead_ms: f32,
    pub video_ms: f32,
    pub still_ms: f32,
    pub cover: u32,
    pub logo: [u32; 2],
    pub cloud_layers: [u32; 7],
    pub exit_layers: [u32; 3],
    pub logo_reveal: ColorFade,
    pub logo_cover: ColorFade,
    pub cloud_reveal: ColorFade,
    pub exit_cover: ColorFade,
    pub clouds: [Cloud; 2],
    pub title_delay: f32,
    pub title_fade: ColorFade,
    pub title_curve: Curve,
}
impl Opening {
    pub(crate) fn actors(&self) -> [u32; 3] {
        [self.initialize, self.play, self.exit]
    }
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        self.actors()
            .iter()
            .all(|a| scene.owners.values().any(|o| o.scripts.contains(a)))
            && [
                self.movie_texture,
                self.logo_sound,
                self.cover,
                self.logo_reveal.material,
                self.logo_cover.material,
                self.cloud_reveal.material,
                self.exit_cover.material,
                self.title_fade.material,
            ]
            .into_iter()
            .chain(self.logo)
            .chain(self.cloud_layers)
            .chain(self.exit_layers)
            .chain(self.clouds.iter().map(|c| c.sprite))
            .all(|id| (id as usize) < scene.objects.len())
            && scene.parameters.entries.contains_key(&self.mode)
            && [
                self.lead_ms,
                self.video_ms,
                self.still_ms,
                self.logo_reveal.duration_ms,
                self.logo_cover.duration_ms,
                self.cloud_reveal.duration_ms,
                self.exit_cover.duration_ms,
                self.title_delay,
                self.title_fade.duration_ms,
                self.clouds[0].duration_ms,
                self.clouds[1].duration_ms,
            ]
            .into_iter()
            .all(|n| n.is_finite() && n > 0.)
    }
}

#[derive(Clone, Default)]
enum Phase {
    #[default]
    Idle,
    Waiting(f32),
    Movie {
        time: f32,
        reveal: f32,
        film_done: bool,
        sound_done: bool,
    },
    Still(f32),
    Cover(f32),
    Clouds {
        times: [Option<f32>; 2],
        reveal: Option<f32>,
        title: Option<f32>,
        delay: Option<f32>,
    },
}

#[derive(Clone, Default)]
pub(crate) struct OpeningState {
    active: [bool; 3],
    phase: Phase,
    exit_elapsed: f32,
}

fn mix<const N: usize>(ab: [[f32; N]; 2], t: f32) -> [f32; N] {
    std::array::from_fn(|i| ab[0][i] + (ab[1][i] - ab[0][i]) * t)
}
fn visible(scene: &mut SceneContext, key: &str, slot: u32, show: bool) -> Result<()> {
    scene.set_visibility(scene.resolve(key, slot)?, show, false)
}
impl ColorFade {
    fn apply(&self, scene: &mut SceneContext, key: &str, progress: f32) -> Result<()> {
        let id = scene.resolve(key, self.material)?;
        scene.object_mut(id)?.properties.insert(
            "diffuse".into(),
            Value::floats(COLOR, mix(self.colors, progress)),
        );
        Ok(())
    }
}
impl Cloud {
    fn apply(&self, scene: &mut SceneContext, key: &str, time: f32) -> Result<()> {
        let t = self.curve.y((time / self.duration_ms).min(1.));
        let id = scene.resolve(key, self.sprite)?;
        let props = &mut scene.object_mut(id)?.properties;
        props.insert(
            "position_2d".into(),
            Value::floats(VECTOR2, mix(self.position, t)),
        );
        props.insert("size_2d".into(), Value::floats(VECTOR2, mix(self.size, t)));
        props.insert("homogeneous_coordinates".into(), Value::truth(true));
        Ok(())
    }
}
impl OpeningState {
    pub(crate) fn active(&self, def: &Opening, id: u32) -> Option<bool> {
        def.actors()
            .iter()
            .position(|&v| v == id)
            .map(|i| self.active[i])
    }
    pub(crate) fn activate(&mut self, def: &Opening, id: u32, enabled: bool, reset: bool) {
        let index = def
            .actors()
            .iter()
            .position(|&x| x == id)
            .expect("opening actor");
        self.active[index] = enabled;
        if enabled && (reset || matches!(self.phase, Phase::Idle)) && id == def.play {
            self.phase = Phase::Waiting(0.);
        }
        if reset && id == def.exit {
            self.exit_elapsed = 0.;
        }
    }
    pub(crate) fn advance(
        &mut self,
        def: &Opening,
        id: u32,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let mut scene = game.scene.borrow_mut();
        let key = game.key;
        if id == def.initialize {
            let settings = scene
                .find_global(b"GameSettings", 52)
                .and_then(|id| scene.tables.get(&id));
            if let Some(table) = settings
                && let Some(path) = table.cell_value(0, 3, game.parameters)?
            {
                let base = path.string()?;
                let video = [base, def.video_path.as_slice()].concat();
                let still = [base, def.still_path.as_slice()].concat();
                let texture = scene.resolve(key, def.movie_texture)?;
                let count = scene
                    .system
                    .file(&video)
                    .and_then(|bytes| movie_frames(&bytes));
                let mode = if let Some(count) = count {
                    let props = &mut scene.object_mut(texture)?.properties;
                    props.insert("slot_count".into(), Value::integer(count));
                    props.insert("current_slot".into(), Value::integer(0));
                    props.insert("movie_file".into(), Value::text(video));
                    def.media_modes[0]
                } else {
                    debug_media(&mut scene, key, id, b"Error loading Video: ", &video)?;
                    if scene.system.file(&still).is_some() {
                        scene
                            .object_mut(texture)?
                            .properties
                            .insert("texture_file:0".into(), Value::text(still));
                        def.media_modes[1]
                    } else {
                        debug_media(&mut scene, key, id, b"Error loading Texture: ", &still)?;
                        def.media_modes[2]
                    }
                };
                p.write(def.mode, Value::integer(mode))?;
            }
            self.active[0] = false;
            return Ok(false);
        }
        if id == def.exit {
            if self.exit_elapsed == 0. {
                visible(&mut scene, key, def.cover, true)?;
            }
            self.exit_elapsed += dt;
            def.exit_cover.apply(
                &mut scene,
                key,
                (self.exit_elapsed / def.exit_cover.duration_ms).min(1.),
            )?;
            self.active[2] = self.exit_elapsed <= def.exit_cover.duration_ms;
            if !self.active[2] {
                for slot in def.exit_layers {
                    visible(&mut scene, key, slot, false)?;
                }
            }
            return Ok(self.active[2]);
        }
        if matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Waiting(0.);
        }
        // Phases connected without a frame delay consume this same tick.
        loop {
            match &mut self.phase {
                Phase::Idle => break,
                Phase::Waiting(time) => {
                    *time += dt;
                    if *time < def.lead_ms {
                        break;
                    }
                    match p.read_with(def.mode, Value::as_int)? {
                        0 => {
                            let sound = scene.resolve(key, def.logo_sound)?;
                            let sound_done =
                                if let Some((s, t, audible)) = scene.wave_transport(sound) {
                                    *t = WaveTimeline {
                                        playing: s.duration_ms > 0.,
                                        ..Default::default()
                                    };
                                    if audible {
                                        s.set_timeline(*t);
                                    }
                                    false
                                } else {
                                    true
                                };
                            self.phase = Phase::Movie {
                                time: 0.,
                                reveal: 0.,
                                film_done: false,
                                sound_done,
                            };
                            // Movie playback samples its first slot at time zero.
                            let texture = scene.resolve(key, def.movie_texture)?;
                            scene
                                .object_mut(texture)?
                                .properties
                                .insert("current_slot".into(), Value::integer(0));
                            def.logo_reveal.apply(
                                &mut scene,
                                key,
                                (dt / def.logo_reveal.duration_ms).min(1.),
                            )?;
                            if let Phase::Movie { reveal, .. } = &mut self.phase {
                                *reveal = dt;
                            }
                            break;
                        }
                        1 => self.phase = Phase::Still(0.),
                        2 => self.start_clouds(def, &mut scene, key)?,
                        _ => self.phase = Phase::Idle,
                    }
                }
                Phase::Movie {
                    time,
                    reveal,
                    film_done,
                    sound_done,
                } => {
                    if !*film_done {
                        let texture = scene.resolve(key, def.movie_texture)?;
                        let props = &mut scene.object_mut(texture)?.properties;
                        let frames = props
                            .get("slot_count")
                            .map(Value::as_int)
                            .transpose()?
                            .unwrap_or(1);
                        let rate = frames as f32 / def.video_ms;
                        let prev = (*time * rate) as i32;
                        *time += dt;
                        *film_done = *time >= def.video_ms;
                        let frame = (*time * rate) as i32;
                        if !*film_done && frame != prev {
                            props.insert("current_slot".into(), Value::integer(frame));
                        }
                    }
                    if *reveal <= def.logo_reveal.duration_ms {
                        *reveal += dt;
                        def.logo_reveal.apply(
                            &mut scene,
                            key,
                            (*reveal / def.logo_reveal.duration_ms).min(1.),
                        )?;
                        if *reveal > def.logo_reveal.duration_ms {
                            visible(&mut scene, key, def.cover, false)?;
                        }
                    }
                    if !*sound_done {
                        let sound = scene.resolve(key, def.logo_sound)?;
                        *sound_done = scene
                            .wave_transport(sound)
                            .is_none_or(|(_, t, _)| !t.playing);
                    }
                    if !(*film_done && *sound_done) {
                        break;
                    }
                    self.phase = Phase::Cover(0.);
                }
                Phase::Still(time) => {
                    *time += dt;
                    if *time < def.still_ms {
                        break;
                    }
                    self.phase = Phase::Cover(0.);
                }
                Phase::Cover(time) => {
                    if *time == 0. {
                        visible(&mut scene, key, def.cover, true)?
                    }
                    *time += dt;
                    def.logo_cover.apply(
                        &mut scene,
                        key,
                        (*time / def.logo_cover.duration_ms).min(1.),
                    )?;
                    if *time <= def.logo_cover.duration_ms {
                        break;
                    }
                    for slot in def.logo {
                        visible(&mut scene, key, slot, false)?;
                    }
                    self.start_clouds(def, &mut scene, key)?;
                }
                Phase::Clouds {
                    times,
                    reveal,
                    title,
                    delay,
                } => {
                    for (clock, cloud) in times.iter_mut().zip(&def.clouds) {
                        if let Some(time) = clock {
                            *time += dt;
                            cloud.apply(&mut scene, key, *time)?;
                            if *time > cloud.duration_ms {
                                *clock = None;
                            }
                        }
                    }
                    if let Some(time) = reveal {
                        *time += dt;
                        def.cloud_reveal.apply(
                            &mut scene,
                            key,
                            (*time / def.cloud_reveal.duration_ms).min(1.),
                        )?;
                        if *time > def.cloud_reveal.duration_ms {
                            visible(&mut scene, key, def.cover, false)?;
                            *reveal = None;
                        }
                    }
                    if let Some(time) = delay {
                        *time += dt;
                        if *time >= def.title_delay {
                            *delay = None;
                            *title = Some(0.);
                        }
                    }
                    if let Some(time) = title {
                        *time += dt;
                        let t = def
                            .title_curve
                            .y((*time / def.title_fade.duration_ms).min(1.));
                        def.title_fade.apply(&mut scene, key, t)?;
                        if *time > def.title_fade.duration_ms {
                            *title = None;
                        }
                    }
                    if times == &[None, None]
                        && reveal.is_none()
                        && delay.is_none()
                        && title.is_none()
                    {
                        self.phase = Phase::Idle;
                    }
                    break;
                }
            }
        }
        self.active[1] = !matches!(self.phase, Phase::Idle);
        Ok(self.active[1])
    }
    fn start_clouds(&mut self, def: &Opening, scene: &mut SceneContext, key: &str) -> Result<()> {
        for slot in def.cloud_layers {
            visible(scene, key, slot, true)?;
        }
        self.phase = Phase::Clouds {
            times: [Some(0.); 2],
            reveal: Some(0.),
            title: None,
            delay: Some(0.),
        };
        Ok(())
    }
}
fn debug_media(
    scene: &mut SceneContext,
    key: &str,
    actor: u32,
    kind: &[u8],
    file: &[u8],
) -> Result<()> {
    if scene
        .environment
        .get("debug_enabled")
        .map(Value::boolean)
        .transpose()?
        .unwrap_or(false)
    {
        scene
            .diagnostics
            .push((key.into(), actor, [kind, file].concat()));
    }
    Ok(())
}

fn movie_frames(bytes: &[u8]) -> Option<i32> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"AVI " {
        return None;
    }
    fn chunks(mut bytes: &[u8]) -> Option<i32> {
        while bytes.len() >= 8 {
            let size = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
            let data = bytes.get(8..8usize.checked_add(size)?)?;
            if &bytes[..4] == b"avih" {
                return i32::try_from(u32::from_le_bytes(data.get(16..20)?.try_into().ok()?))
                    .ok()
                    .filter(|n| *n > 0);
            }
            if &bytes[..4] == b"LIST" && data.get(..4)? == b"hdrl" {
                return chunks(&data[4..]);
            }
            bytes = bytes.get(8usize.checked_add(size)?.checked_add(size & 1)?..)?;
        }
        None
    }
    chunks(bytes.get(12..)?)
}
