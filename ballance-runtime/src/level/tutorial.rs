//! The ten lessons in level one. The opening choice releases the ball spawn delay.
use super::{LevelGameplay, scoreboard::ScoreText};
use crate::runtime::ActionHost;
use crate::{FrameInput, Result, host::Host};
use ballance_host::{
    assets::parameter::Value,
    scene::{parameters::ParameterView},
};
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

pub(super) fn message(
    game: &mut ActionHost<'_, impl Host>,
    owner: u32,
    kind: &[u8],
    recipient: &[u8],
) -> Result<()> {
    let dest = game.scene.borrow().find_global(recipient, 1);
    if let (Some(id), Some(signal)) = (dest, crate::Signal::from_bytes(kind)) {
        let _ = owner;
        game.send_to(signal, id);
    }
    Ok(())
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

fn near(
    game: &ActionHost<'_, impl Host>,
    p: &ParameterView<'_>,
    ball: u32,
    target: &[u8],
    radius: f32,
) -> Result<bool> {
    let scene = game.scene.borrow();
    let Some(ball) = p.read_with(ball, Value::object_id)? else {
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
        let energy = game.required_object(b"Energy", 52)?;
        game.set_table_cell(energy, 0, 0, &game.table_cell(energy, 0, 2)?)?;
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
        let settings = game.required_object(b"IngameParameter", 52)?;
        game.set_table_cell(settings, 0, 4, &Value::truth(false))?;
        game.set_table_cell(settings, 0, 3, &Value::truth(true))?;
        message(game, d.events.owner, b"CamNav deactivate", b"All_Gameplay")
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
            message(game, d.events.owner, b"Tutorial Ready", b"All_Gameplay")?;
            message(game, d.events.owner, b"Menu_Click", b"All_Sound")?;
            if confirm {
                Lesson::Next(dt)
            } else {
                game.host.set_physics_globals(d.controls.gravity, 2.)?;
                message(game, d.events.owner, b"CamNav activate", b"All_Gameplay")?;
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
                p.read_with(d.controls.ball, Value::object_id)?,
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
                        message(game, d.events.owner, b"CamNav activate", b"All_Gameplay")?;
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
                    message(game, d.events.owner, b"Menu_Click", b"All_Sound")?;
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
                        near(game, p, d.controls.ball, name, distance)?
                    }
                    9 => time + dt >= 4000.,
                    _ => true,
                };
                if reached {
                    if self.chapter == 6
                        && p.read_with(d.controls.ball, Value::object_id)?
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
                message(game, d.events.owner, b"Menu_Click", b"All_Sound")?;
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
                    || near(game, p, d.controls.ball, target, distance)?
                    || (self.chapter == 7 && !near(game, p, d.controls.ball, target, 40.)?)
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
                game.set_table_cell(
                    game.required_object(b"IngameParameter", 52)?,
                    0,
                    3,
                    &Value::truth(false),
                )?;
                self.active = false;
                Lesson::Done
            }
            Lesson::Closing(time) => Lesson::Closing(time + dt),
            ref other => other.clone(),
        };
        Ok(self.active)
    }
}
