//! Startup of the desktop game and headless replay, including optional opening titles.
use super::Base;
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{
        parameter::{OBJECT, StoredValue, Value},
        table::Cell,
    },
    scene::{parameters::ParameterView, system::RegistryValue},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Startup {
    pub controller: u32,
    pub show_intro: bool,
    pub message: u32,
    pub database_tables: Vec<u32>,
    pub init: u32,
    pub events: u32,
}
#[derive(Default, Clone)]
enum Stage {
    #[default]
    Configure,
    Database(usize),
    Screen(f32),
    IntroFile,
    Intro(Option<u32>),
    MainFiles,
    Sounds {
        remaining: usize,
    },
    WaitForIntro,
    IntroEnd(Option<u32>),
    UnloadIntro,
    Start(u8),
    Done,
}
#[derive(Default, Clone)]
enum OpeningMusic {
    #[default]
    Idle,
    Delay(f32),
    Playing(u32),
}
#[derive(Default, Clone)]
pub(super) struct StartupState {
    stage: Stage,
    loaded: bool,
    deleted: bool,
    main_elapsed: f32,
    opening_music: OpeningMusic,
    sounds: Vec<u32>,
    preload: crate::sound::SoundPreload,
}
impl StartupState {
    fn advance_music(
        &mut self,
        base: &Base,
        dt: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.opening_music = match self.opening_music {
            OpeningMusic::Delay(time) if time + dt >= 6000. => {
                let mut scene = game.scene.borrow_mut();
                let track = scene.find(game.key, b"Music_Theme_4_1", 25)?;
                crate::music::play(&mut scene, Some(track), false);
                OpeningMusic::Playing(track)
            }
            OpeningMusic::Delay(time) => OpeningMusic::Delay(time + dt),
            OpeningMusic::Playing(track)
                if game
                    .scene
                    .borrow_mut()
                    .wave_transport(track)
                    .is_none_or(|(_, clock, _)| !clock.playing) =>
            {
                game.retire_object(track, &base.dependencies)?;
                OpeningMusic::Idle
            }
            ref state => state.clone(),
        };
        Ok(())
    }
    pub fn receive(&mut self, signal: crate::Signal) {
        match (&self.stage, signal) {
            (Stage::IntroFile | Stage::MainFiles, crate::Signal::Loaded) => self.loaded = true,
            (Stage::UnloadIntro, crate::Signal::Deleted) => self.deleted = true,
            _ => (),
        }
    }
    fn configure(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let settings = game.required_object(b"GameSettings", 52)?;
        let drivers = game.required_object(b"Display Driver", 52)?;
        let modes = game.required_object(b"ScreenModes", 52)?;
        let mut scene = game.scene.borrow_mut();
        let editor = scene
            .environment
            .get("interface_mode")
            .is_some_and(|v| v.boolean().unwrap_or(false));
        let path = if editor {
            scene
                .system
                .variable(b"Gravity")
                .unwrap_or(b"..\\")
                .to_vec()
        } else {
            b"..\\".to_vec()
        };
        scene
            .environment
            .insert("cursor_visible".into(), Value::truth(false));
        scene.environment.insert(
            "background_color".into(),
            Value::floats(ballance_host::assets::parameter::COLOR, [0., 0., 0., 1.]),
        );
        let driver = scene.system.current_driver;
        let current = scene.system.current_mode;
        let driver_rows = scene
            .system
            .drivers
            .iter()
            .enumerate()
            .map(|(i, d)| {
                vec![
                    Cell::String(d.name.clone()),
                    Cell::Integer(i as i32),
                    Cell::String(d.description.clone()),
                ]
            })
            .collect();
        let mode_count = scene
            .system
            .drivers
            .get(driver as usize)
            .map_or(0, |driver| driver.modes.len());
        let mode_rows = scene
            .system
            .drivers
            .get(driver as usize)
            .into_iter()
            .flat_map(|d| d.modes.iter().enumerate())
            .filter(|(_, m)| {
                m.bpp == 16 && (640..=1600).contains(&m.width) && m.width * 3 == m.height * 4
            })
            .map(|(i, m)| {
                vec![
                    Cell::Integer(i as i32),
                    Cell::Integer(m.width),
                    Cell::Integer(m.height),
                    Cell::Integer(m.bpp),
                ]
            })
            .collect::<Vec<_>>();
        // ScreenModes owns a transient boolean cell for each candidate while
        // filtering aspect ratios. Retire these in the same frame as the rows.
        let mut aspect_cells = Vec::with_capacity(mode_count);
        for _ in 0..mode_count {
            aspect_cells.push(scene.new_table_parameter(
                modes,
                Value::truth(false),
                game.parameters,
            )?);
        }
        scene.tables.get_mut(&drivers).unwrap().rows = driver_rows;
        let mode = if editor {
            mode_rows
                .first()
                .and_then(|r| match r[0] {
                    Cell::Integer(i) => Some(i),
                    _ => None,
                })
                .unwrap_or(current)
        } else {
            current
        };
        scene.tables.get_mut(&modes).unwrap().rows = mode_rows;
        let low_mem = scene.system.memory.total_physical < 70 * 1024 * 1024;
        let root = scene.tables[&settings]
            .cell_value(0, 2, game.parameters)?
            .ok_or_else(|| Error("missing game registry section".into()))?;
        let section = [root.string()?, b"Settings\\"].concat();
        let language = match scene.system.registry(&section, b"Language") {
            Some(RegistryValue::Dword(n)) => n.wrapping_add(1) as i32,
            _ => 1,
        };
        drop(scene);
        game.retire_table_cells(modes, aspect_cells);
        for (col, v) in [
            (0, Value::integer(driver)),
            (1, Value::integer(mode)),
            (3, Value::text(&path)),
            (5, Value::truth(!editor)),
            (9, Value::integer(language)),
            (13, Value::truth(low_mem)),
        ] {
            game.set_table_cell(settings, 0, col, &v)?;
        }
        let file = game.table_cell(settings, 0, 4)?;
        game.scene
            .borrow_mut()
            .database
            .set_properties(&[path.as_slice(), file.string()?].concat(), true);
        Ok(())
    }
    fn batch(
        &mut self,
        base: &Base,
        start: i32,
        end: i32,
        batch: i32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.loaded = false;
        let params = game.context().global(base.load_request)?;
        let table = game.required_object(b"MainLoading", 52)?;
        for (i, v) in [
            Value::object(OBJECT, Some(table)),
            Value::integer(start),
            Value::integer(end),
            Value::integer(batch),
        ]
        .iter()
        .enumerate()
        {
            game.set_table_cell(params, 0, i as i32, v)?;
        }
        game.request(game.context().global(base.load)?, true, true, true)
    }
    fn actor(game: &mut ActionHost<'_, impl Host>, name: &[u8]) -> Result<Option<u32>> {
        let actor = game.scene.borrow().find_global(name, 8);
        if let Some(a) = actor {
            game.request(a, true, true, true)?;
        }
        Ok(actor)
    }
    fn prepare_menu(&mut self, base: &Base, game: &mut ActionHost<'_, impl Host>) -> Result<Stage> {
        for local in [base.startup.init, base.startup.events] {
            game.request(game.context().global(local)?, true, true, true)?;
        }
        Ok(Stage::Start(2))
    }
    pub fn advance(
        &mut self,
        base: &Base,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &base.startup;
        self.advance_music(base, dt, game)?;
        if matches!(
            self.stage,
            Stage::MainFiles | Stage::Sounds { .. } | Stage::WaitForIntro
        ) {
            self.main_elapsed += dt;
        }
        loop {
            self.stage = match self.stage {
                Stage::Configure => {
                    self.configure(game)?;
                    Stage::Database(0)
                }
                Stage::Database(i) if i < d.database_tables.len() => {
                    let local = d.database_tables[i];
                    let mut scene = game.scene.borrow_mut();
                    let id = scene.resolve(game.key, local)?;
                    let name = scene.object(id)?.name.clone();
                    if !scene.load_database_array(game.key, d.controller, &name, true)? {
                        return Ok(false);
                    }
                    self.stage = Stage::Database(i + 1);
                    return Ok(true);
                }
                Stage::Database(_) => {
                    let settings = game.required_object(b"GameSettings", 52)?;
                    if game.table_cell(settings, 0, 5)?.boolean()? {
                        let synced = game
                            .table_cell(game.required_object(b"DB_Options", 52)?, 0, 1)?
                            .as_word()?
                            != 0;
                        let mut scene = game.scene.borrow_mut();
                        scene.timing.frame_rate = if synced {
                            ballance_host::scene::timing::FrameRate::Synchronized
                        } else {
                            ballance_host::scene::timing::FrameRate::Limited
                        };
                        scene.timing.frame_limit = 60.;
                        scene.timing.maximum_ms = 1000.;
                    }
                    Stage::Screen(0.)
                }
                Stage::Screen(elapsed) => {
                    let dt = elapsed + dt;
                    if dt < 500. {
                        self.stage = Stage::Screen(dt);
                        return Ok(true);
                    }
                    if d.show_intro {
                        self.batch(base, 9, 9, 0, game)?;
                        self.stage = Stage::IntroFile;
                    } else {
                        self.batch(base, 0, 7, 0, game)?;
                        self.stage = Stage::MainFiles;
                    }
                    return Ok(true);
                }
                Stage::IntroFile if self.loaded => {
                    self.opening_music = OpeningMusic::Delay(dt);
                    let actor = Self::actor(game, b"Intro_Start")?;
                    self.stage = Stage::Intro(actor);
                    return Ok(true);
                }
                Stage::Intro(actor) if actor.is_none_or(|a| !game.is_scheduled(a)) => {
                    self.batch(base, 0, 7, 0, game)?;
                    self.main_elapsed = dt;
                    self.stage = Stage::MainFiles;
                    return Ok(true);
                }
                Stage::MainFiles if self.loaded => {
                    self.sounds = game
                        .group_members(b"All_Sound")
                        .into_iter()
                        .filter(|id| game.scene.borrow().object(*id).is_ok_and(|o| o.class == 25))
                        .collect();
                    Stage::Sounds {
                        remaining: self.sounds.len(),
                    }
                }
                Stage::Sounds { remaining } if remaining > 0 => {
                    self.preload.next(
                        &mut game.scene.borrow_mut(),
                        Some(self.sounds[self.sounds.len() - remaining]),
                    );
                    self.stage = Stage::Sounds {
                        remaining: remaining - 1,
                    };
                    return Ok(true);
                }
                Stage::Sounds { .. } => {
                    self.preload.next(&mut game.scene.borrow_mut(), None);
                    if !d.show_intro {
                        self.stage = self.prepare_menu(base, game)?;
                        return Ok(true);
                    }
                    Stage::WaitForIntro
                }
                Stage::WaitForIntro if self.main_elapsed >= 2000. => {
                    let actor = Self::actor(game, b"Intro_End")?;
                    self.stage = Stage::IntroEnd(actor);
                    return Ok(true);
                }
                Stage::IntroEnd(actor) if actor.is_none_or(|a| !game.is_scheduled(a)) => {
                    let group = game.scene.borrow().find_global(b"All_Intro", 23);
                    let table = game.context().global(base.unload_request)?;
                    game.set_table_cell(table, 0, 0, &Value::object(OBJECT, group))?;
                    game.request(game.context().global(base.unload_group)?, true, true, true)?;
                    self.stage = Stage::UnloadIntro;
                    return Ok(true);
                }
                Stage::UnloadIntro if self.deleted => {
                    self.stage = self.prepare_menu(base, game)?;
                    return Ok(true);
                }
                Stage::Start(n) if n > 1 => {
                    self.stage = Stage::Start(n - 1);
                    return Ok(true);
                }
                Stage::Start(_) => {
                    let StoredValue::Manager { index, .. } = p.read(d.message)?.stored else {
                        return Err(Error("invalid startup message".into()));
                    };
                    let signal = game
                        .scene
                        .borrow()
                        .messages
                        .get(index as usize)
                        .and_then(|name| crate::Signal::from_bytes(name))
                        .ok_or_else(|| Error("unknown startup message".into()))?;
                    let level = game.context().global(base.owner)?;
                    game.send_to(signal, level);
                    Stage::Done
                }
                Stage::Done => return Ok(!matches!(self.opening_music, OpeningMusic::Idle)),
                _ => return Ok(true),
            };
        }
    }
}
