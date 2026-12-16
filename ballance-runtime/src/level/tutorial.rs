//! The ten lessons in level one. The opening choice releases the ball spawn delay.
use super::{LevelGameplay, scoreboard::ScoreText};
use crate::{FrameInput, Result, host::Host};
use crate::{
    Signal,
    runtime::{ActionHost, Role},
};
use ballance_host::{assets::parameter::Value, scene::parameters::ParameterView};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tutorial {
    pub controller: u32,
    pub display: ScoreText,
    pub sprite: u32,
}

#[derive(Clone, Default)]
enum Lesson {
    #[default]
    Begin,
    Open(f32),
    Show,
    Choice(f32),
    Approach(f32),
    Reveal,
    Guide(f32),
    Read,
    Practice,
    LeaveMovement(f32),
    Next(f32),
    Advance,
    Closing(f32),
    Done,
}

#[derive(Clone, Default)]
pub(super) struct LessonState {
    pub active: bool,
    lesson: Lesson,
    chapter: usize,
    enter: bool,
    quit: bool,
    directions: u8,
    ball_off: bool,
}

fn visible(game: &ActionHost<'_, impl Host>, name: &[u8], on: bool) -> Result<()> {
    let entity = game.scene.borrow().find_global(name, 1);
    if let Some(id) = entity {
        game.scene.borrow_mut().set_visibility(id, on, false)?;
    }
    Ok(())
}

fn lesson_text(game: &mut ActionHost<'_, impl Host>) -> Result<()> {
    let settings = game.required_object(b"GameSettings", 52)?;
    let mut path = game.table_cell(settings, 0, 3)?.string()?.to_vec();
    let language = game.table_cell(settings, 0, 9)?.as_int()?;
    path.extend(format!("Text\\Tutorial{language}.txt").bytes());
    let file = game.scene.borrow().system.file(&path);
    if let Some(file) = file {
        let words = file
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .filter(|c| *c != b'\r')
            .collect::<Vec<_>>();
        let table = game.required_object(b"Tutorialtext", 52)?;
        for (index, part) in words
            .split(|c| *c == b'*')
            .filter(|part| !part.is_empty())
            .take(10)
            .enumerate()
        {
            game.set_table_cell(table, 0, index as i32, &Value::text(part))?;
        }
    }
    Ok(())
}

const LANDMARKS: [(&[u8], f32, f32); 5] = [
    (b"Tut_ExtraLife", 16., 3.),
    (b"Tut_SteinTrafo", 14., 5.),
    (b"Tut_Rampe", 4.5, 2.5),
    (b"Tut_ExtraPoint", 18., 3.),
    (b"Tut_Checkpoint", 20., 2.5),
];

fn near(game: &ActionHost<'_, impl Host>, target: &[u8], radius: f32) -> Result<bool> {
    let scene = game.scene.borrow();
    let Some(ball) = game.level().active_ball else {
        return Ok(false);
    };
    let Some(target) = scene.find_global(target, 33) else {
        return Ok(false);
    };
    let (a, b) = (scene.matrix(ball)?[3], scene.matrix(target)?[3]);
    Ok((0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>() < radius * radius)
}

impl LessonState {
    pub fn receive(&mut self, kind: crate::Signal) {
        if self.active
            && self.chapter == 3
            && matches!(self.lesson, Lesson::Practice)
            && kind == crate::Signal::BallOff
        {
            self.ball_off = true;
        }
    }
    pub fn activate(&mut self, on: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = on;
    }
    fn initialize(
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        game.update_level(|level| level.score = level.initial_score);
        let elements = game.group_members(b"All_Tutorial");
        {
            let mut scene = game.scene.borrow_mut();
            for id in elements {
                match scene.object(id)?.class {
                    30 => scene.restore_initial(id)?,
                    c if ballance_host::scene::value::is_child_class(c, 33) => {
                        scene.restore_initial_hierarchy(id, true)?
                    }
                    _ => (),
                }
            }
            if let Some(table) = scene.find_global(b"TutorialArray", 52) {
                scene.restore_initial(table)?;
            }
            let sprite = scene.find_global(b"Tutorial_Interface", 27);
            let value = Value::object(p.read(d.tutorial.sprite)?.guid, sprite);
            p.write(d.tutorial.sprite, value)?;
        }
        lesson_text(game)?;
        p.write(d.controls.freeze, Value::truth(true))?;
        game.host.set_physics_globals(d.controls.gravity, 0.)?;
        game.update_level(|state| {
            state.rolling_sound = false;
            state.tutorial_active = true;
        });
        game.notify(Role::Gameplay, Signal::CamNavDeactivate);
        Ok(())
    }
    fn display(
        &self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let value = game.table_cell(
            game.required_object(b"Tutorialtext", 52)?,
            0,
            self.chapter as i32,
        )?;
        p.write(d.tutorial.display.sample, value)?;
        d.tutorial.display.show(p, game)?;
        visible(game, b"Tutorial_Interface", true)?;
        visible(game, b"Tutorial_Interface_Back", true)
    }
    fn hide(&self, d: &LevelGameplay, game: &ActionHost<'_, impl Host>) -> Result<()> {
        game.scene
            .borrow_mut()
            .render_bindings
            .remove(&(game.key.into(), d.tutorial.display.sample));
        visible(game, b"Tutorial_Interface", false)?;
        visible(game, b"Tutorial_Interface_Back", false)
    }
    fn arrows(&self, game: &ActionHost<'_, impl Host>, show: bool) -> Result<()> {
        let group: &[u8] = match self.chapter {
            1 => b"Pfeile_Orientation",
            2 => return visible(game, b"Pfeil_Hoch", show),
            3 => b"Pfeile_Richtung",
            4..=8 => {
                let mut scene = game.scene.borrow_mut();
                if let Some(arrow) = scene.find_global(b"Pfeil_Runter", 33) {
                    if show {
                        let name = if self.chapter == 6 {
                            b"Tut_HolzTrafo".as_slice()
                        } else {
                            LANDMARKS[self.chapter - 4].0
                        };
                        if let Some(marker) = scene.find_global(name, 33) {
                            scene.set_parent(arrow, None)?;
                            scene.restore_initial(arrow)?;
                            let mut m = scene.matrix(arrow)?;
                            m[3] = scene.matrix(marker)?[3];
                            scene.set_matrix(arrow, m, false)?;
                            scene.set_parent(arrow, Some(marker))?;
                        }
                    }
                    scene.set_visibility(arrow, show, false)?;
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        let arrows = game.group_members(group);
        let mut scene = game.scene.borrow_mut();
        for arrow in arrows {
            scene.set_visibility(arrow, show, false)?;
        }
        Ok(())
    }
    fn choose(
        &mut self,
        confirm: bool,
        skip: bool,
        dt: f32,
        d: &LevelGameplay,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let Lesson::Choice(elapsed) = self.lesson else {
            unreachable!()
        };
        self.lesson = if confirm || skip || elapsed + dt >= 25000. {
            game.notify(Role::Gameplay, Signal::TutorialReady);
            game.notify(Role::Sound, Signal::MenuClick);
            if confirm {
                Lesson::Next(dt)
            } else {
                game.host.set_physics_globals(d.controls.gravity, 2.)?;
                game.notify(Role::Gameplay, Signal::CamNavActivate);
                Lesson::Closing(dt)
            }
        } else {
            Lesson::Choice(elapsed + dt)
        };
        Ok(true)
    }
    pub fn advance(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let dt = input.delta_millis();
        let enter = input.key_held(28);
        let quit = input.key_held(16);
        let confirm = enter && !self.enter;
        let skip = quit && !self.quit;
        self.enter = enter;
        self.quit = quit;
        if (1..=3).contains(&self.chapter) {
            let mut scene = game.scene.borrow_mut();
            if let (Some(arrows), Some(camera), Some(ball)) = (
                scene.find_global(b"Tut_Pfeile", 33),
                p.read_with(d.events.camera, Value::object_id)?,
                game.level().active_ball,
            ) {
                crate::scene::orient(
                    &mut scene,
                    arrows,
                    [0.; 3],
                    Some(camera),
                    1.,
                    3,
                    0.,
                    [false; 3],
                )?;
                let mut m = scene.matrix(arrows)?;
                m[3] = scene.matrix(ball)?[3];
                scene.set_matrix(arrows, m, true)?;
            }
        }
        self.lesson = match self.lesson {
            Lesson::Begin => {
                Self::initialize(d, p, game)?;
                Lesson::Open(dt)
            }
            Lesson::Open(time) if time + dt >= 100. => {
                self.display(d, p, game)?;
                Lesson::Show
            }
            Lesson::Open(time) => Lesson::Open(time + dt),
            Lesson::Show if self.chapter == 0 => {
                self.lesson = Lesson::Choice(0.);
                return self.choose(enter, quit, dt, d, game);
            }
            Lesson::Show => {
                self.arrows(game, true)?;
                p.write(d.controls.freeze, Value::truth(self.chapter != 3))?;
                if self.chapter >= 4 {
                    game.host.set_physics_globals(d.controls.gravity, 0.)?;
                }
                match self.chapter {
                    1 => {
                        game.notify(Role::Gameplay, Signal::CamNavActivate);
                        Lesson::Read
                    }
                    2 | 9 => Lesson::Read,
                    3 => {
                        game.host.set_physics_globals(d.controls.gravity, 2.)?;
                        Lesson::Practice
                    }
                    _ => Lesson::Guide(dt),
                }
            }
            Lesson::Guide(time) => {
                if self.chapter >= 4 && enter && p.read_with(d.controls.freeze, Value::boolean)? {
                    game.notify(Role::Sound, Signal::MenuClick);
                    p.write(d.controls.freeze, Value::truth(false))?;
                    game.host.set_physics_globals(d.controls.gravity, 2.)?;
                }
                if time + dt < 500. {
                    Lesson::Guide(time + dt)
                } else {
                    if p.read_with(d.controls.freeze, Value::boolean)? {
                        Lesson::Read
                    } else {
                        Lesson::Practice
                    }
                }
            }
            Lesson::Choice(_) => return self.choose(confirm, skip, dt, d, game),
            Lesson::Next(time) if time + dt >= 510. => {
                self.arrows(game, false)?;
                Lesson::Advance
            }
            Lesson::Advance => {
                self.hide(d, game)?;
                let table = game.scene.borrow().find_global(b"TutorialArray", 52);
                if let Some(table) = table {
                    game.set_table_cell(table, self.chapter as i32, 2, &Value::truth(false))?;
                }
                self.chapter += 1;
                Lesson::Approach(0.)
            }
            Lesson::Next(time) => {
                if time <= 200. && time + dt > 200. {
                    visible(game, b"Tutorial_Interface", false)?;
                }
                Lesson::Next(time + dt)
            }
            Lesson::Approach(_) if self.chapter >= 10 => Lesson::Closing(500.),
            Lesson::Approach(time) => {
                let reached = match self.chapter {
                    4..=8 => {
                        let (name, distance, _) = LANDMARKS[self.chapter - 4];
                        near(game, name, distance)?
                    }
                    9 => time + dt >= 4000.,
                    _ => true,
                };
                if reached {
                    if self.chapter == 6
                        && game.level().active_ball
                            == game.scene.borrow().find_global(b"Ball_Wood", 41)
                    {
                        self.chapter += 1;
                        Lesson::Approach(0.)
                    } else {
                        Lesson::Reveal
                    }
                } else {
                    Lesson::Approach(time + dt)
                }
            }
            Lesson::Reveal => {
                self.display(d, p, game)?;
                Lesson::Show
            }
            Lesson::Read if enter => {
                game.notify(Role::Sound, Signal::MenuClick);
                if self.chapter >= 4 {
                    p.write(d.controls.freeze, Value::truth(false))?;
                    game.host.set_physics_globals(d.controls.gravity, 2.)?;
                }
                if (4..=8).contains(&self.chapter) {
                    Lesson::Practice
                } else {
                    Lesson::Next(dt)
                }
            }
            Lesson::Practice => {
                if self.chapter == 3
                    && !input.key_held(p.read_with(d.controls.keys[4], Value::as_word)? as u8)
                {
                    for (index, key) in d.controls.keys[..4].iter().enumerate() {
                        if input.key_held(p.read_with(*key, Value::as_word)? as u8) {
                            self.directions |= 1 << index;
                        }
                    }
                }
                let (target, distance) = if self.chapter == 3 {
                    (b"Tut_KeyEnd".as_slice(), 4.)
                } else {
                    let (name, _, d) = LANDMARKS[self.chapter - 4];
                    (
                        if self.chapter == 6 {
                            b"Tut_HolzTrafo"
                        } else {
                            name
                        },
                        d,
                    )
                };
                if (self.chapter == 3 && (self.directions == 15 || self.ball_off))
                    || near(game, target, distance)?
                    || (self.chapter == 7 && !near(game, target, 40.)?)
                {
                    if self.chapter == 3 {
                        Lesson::LeaveMovement(dt)
                    } else {
                        Lesson::Next(dt)
                    }
                } else {
                    Lesson::Practice
                }
            }
            Lesson::LeaveMovement(time) if time + dt >= 500. => {
                self.arrows(game, false)?;
                Lesson::Next(dt)
            }
            Lesson::LeaveMovement(time) => Lesson::LeaveMovement(time + dt),
            Lesson::Closing(time) if time + dt >= 500. => {
                p.write(d.controls.freeze, Value::truth(false))?;
                self.hide(d, game)?;
                game.update_level(|state| state.tutorial_active = false);
                self.active = false;
                Lesson::Done
            }
            Lesson::Closing(time) => Lesson::Closing(time + dt),
            ref other => other.clone(),
        };
        Ok(self.active)
    }
}
