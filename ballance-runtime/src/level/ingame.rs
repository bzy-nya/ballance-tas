//! Spawn, control, transform and respawn the player ball during a level.
use super::{
    LevelGameplay,
    camera::{Camera, follow},
    checks::{LevelCheck, Outcome},
    setup::request,
    tutorial::message,
};
use crate::runtime::ActionHost;
use crate::{
    Error, FrameInput, Result,
    host::{Host, Movement},
    player::{ControlBindings, PlayerController},
};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{ENTITY_3D, FLOAT, OBJECT, Value},
        scene::SceneResource,
    },
    rigid_body::{CollisionShape, RigidBody},
    scene::{Matrix, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ingame {
    pub controller: u32,
    pub movement: Arc<ControlBindings>,
    pub fall: LevelCheck,
    pub ball_loss: LevelCheck,
    pub fall_group: u32,
    pub loss_group: u32,
    pub limit: u32,
    pub ball_frame: u32,
    pub material_attribute: u32,
    pub turn_curve: Curve,
}
impl Ingame {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        let parameter = |id| s.parameters.entries.contains_key(&id);
        self.movement.valid(s)
            && self.fall.valid(parameter)
            && self.ball_loss.valid(parameter)
            && [
                self.fall_group,
                self.loss_group,
                self.limit,
                self.ball_frame,
            ]
            .into_iter()
            .all(parameter)
            && s.attribute_types
                .get(self.material_attribute as usize)
                .is_some_and(Option::is_some)
    }
}
#[derive(Default, Clone, Copy)]
enum Phase {
    #[default]
    Initialize,
    Prepare(u8),
    Sector(u32),
    Tutorial,
    Lightning(f32),
    Wake,
    Playing,
    BallOff(u8),
    Remove(f32),
    Reset(u32),
    Respawn,
    GameOver,
}
#[derive(Default, Clone, Copy)]
enum Transformation {
    #[default]
    Ready,
    Start(u8, u32),
    Draw {
        pad: u32,
        elapsed: f32,
    },
    Explosion {
        pad: u32,
        elapsed: f32,
    },
    Replace {
        pad: u32,
        elapsed: f32,
    },
    Install(u8),
    Cooldown(u8),
}
#[derive(Default, Clone)]
pub(super) struct PlayState {
    pub active: bool,
    phase: Phase,
    movement: Option<PlayerController>,
    camera: Camera,
    camera_running: bool,
    camera_delayed: bool,
    navigation: bool,
    nav_message: Option<bool>,
    camera_message: Option<bool>,
    camera_waiting_for_off: bool,
    start_navigation: bool,
    tutorial_ready: bool,
    ball: u32,
    frame: u32,
    depth_restart: bool,
    contact_restart: bool,
    fall_check: super::checks::CheckState,
    loss_check: super::checks::CheckState,
    pads: Vec<u32>,
    transformation: Transformation,
    pull_position: Option<[f32; 3]>,
}

fn object(p: &mut ParameterView<'_>, slot: u32, id: Option<u32>) -> Result<()> {
    p.write(slot, Value::object(p.read(slot)?.guid, id))
}
fn read_matrix(v: &Value) -> Result<Matrix> {
    let values = v.float_values()?;
    let (rows, tail) = values.as_chunks::<4>();
    Matrix::try_from(rows)
        .ok()
        .filter(|_| tail.is_empty())
        .ok_or_else(|| Error("invalid ball respawn matrix".into()))
}
fn flag(game: &mut ActionHost<'_, impl Host>, name: &[u8], col: i32, v: Value) -> Result<()> {
    game.set_table_cell(game.required_object(name, 52)?, 0, col, &v)
}
fn restore(game: &ActionHost<'_, impl Host>, name: &[u8], hierarchy: bool) -> Result<()> {
    let id = game.scene.borrow().find_global(name, 33);
    if let Some(id) = id {
        let mut scene = game.scene.borrow_mut();
        scene.restore_initial_hierarchy(id, hierarchy)?;
    }
    Ok(())
}
fn named_visibility(game: &ActionHost<'_, impl Host>, name: &[u8], hierarchy: bool) -> Result<()> {
    let id = game.scene.borrow().find_global(name, 1);
    if let Some(id) = id {
        game.scene
            .borrow_mut()
            .set_visibility(id, true, hierarchy)?;
    }
    Ok(())
}
impl PlayState {
    pub fn activate(&mut self, on: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = on;
    }
    pub fn receive(&mut self, kind: crate::Signal) {
        if !self.camera_running {
            return;
        }
        use crate::Signal;
        match kind {
            Signal::TutorialReady if matches!(self.phase, Phase::Tutorial) => {
                self.tutorial_ready = true
            }
            Signal::BallNavActivate if !self.navigation => self.nav_message = Some(true),
            Signal::BallNavDeactivate if self.navigation => self.nav_message = Some(false),
            Signal::CamNavActivate if !self.camera_waiting_for_off => {
                self.camera_message = Some(true);
                self.camera_waiting_for_off = true;
            }
            Signal::CamNavDeactivate if self.camera_waiting_for_off => {
                self.camera_message = Some(false);
                self.camera_waiting_for_off = false;
            }
            _ => (),
        }
    }
    fn initialize(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let current = game.required_object(b"CurrentLevel", 52)?;
        let catalog = game.required_object(b"AllLevel", 52)?;
        let row = game.table_cell(current, 0, 0)?.as_int()? - 1;
        let reset = game.table_cell(catalog, row, 2)?.as_int()?;
        let matrix = game.table_cell(game.required_object(b"ResetPoints", 52)?, reset, 0)?;
        let kind = game.table_cell(catalog, row, 1)?;
        self.ball = game.required_object(kind.string()?, 41)?;
        self.frame = game
            .table_cell(current, 0, 2)?
            .object_id()?
            .ok_or_else(|| Error("missing ball position frame".into()))?;
        game.set_table_cell(current, 0, 3, &matrix)?;
        game.set_table_cell(current, 0, 1, &Value::object(ENTITY_3D, Some(self.ball)))?;
        let sector = game.required_object(b"IngameParameter", 52)?;
        for col in [1, 2] {
            game.set_table_cell(sector, 0, col, &Value::integer(1))?;
        }
        let loss = game.scene.borrow().find_global(b"DepthTestCubes", 23);
        self.loss_check.group = loss;
        self.loss_check.ball = Some(self.ball);
        object(p, d.ingame.loss_group, loss)?;
        object(p, d.ingame.ball_frame, Some(self.frame))?;
        object(p, d.controls.ball, Some(self.ball))?;
        let energy = game.required_object(b"Energy", 52)?;
        for (col, initial) in [(0, 2), (1, 3)] {
            game.set_table_cell(energy, 0, col, &game.table_cell(energy, 0, initial)?)?;
        }
        let transform = read_matrix(&matrix)?;
        {
            let mut s = game.scene.borrow_mut();
            s.set_matrix(self.ball, transform, true)?;
            s.set_matrix(self.frame, transform, true)?;
            s.set_parent(self.frame, Some(self.ball))?;
        }
        request(game, b"Music_Manager")?;
        self.movement = Some(PlayerController::new(d.ingame.movement.clone()));
        Ok(())
    }
    fn prepare(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<u32> {
        message(game, d.events.owner, b"Start Music", b"All_Sound")?;
        for id in [d.controls.freeze, d.events.disable_pause] {
            p.write(id, Value::truth(false))?;
        }
        flag(game, b"CurrentLevel", 4, Value::truth(true))?;
        flag(game, b"IngameParameter", 4, Value::truth(true))?;
        request(game, b"Gameplay_Refresh")?;
        game.host.set_physics_globals(d.controls.gravity, 2.)?;
        let r = game.context();
        let source = r.scene.borrow().resources[game.key].source.clone();
        let attr = source.attribute_types[d.ingame.material_attribute as usize]
            .as_ref()
            .ok_or_else(|| Error("missing transformer material".into()))?;
        self.pads = r
            .scene
            .borrow()
            .objects()
            .filter(|o| o.attributes.contains_key(&attr.name))
            .map(|o| o.id)
            .collect();
        let group = r
            .scene
            .borrow_mut()
            .create(23, b"Trafos".to_vec(), game.key, true)?;
        for &id in &self.pads {
            r.scene.borrow_mut().insert_group_member(group, id)?;
        }
        for (name, material) in [
            (b"Ball_Paper".as_slice(), b"paper".as_slice()),
            (b"Ball_Wood", b"wood"),
            (b"Ball_Stone", b"stone"),
        ] {
            if let Some(id) = { game.scene.borrow().find_global(name, 41) } {
                r.set_attribute(id, attr, Some(&Value::text(material)))?;
            }
        }
        for name in [b"Cam_Pos".as_slice(), b"InGameCam", b"Light_Ingame"] {
            restore(game, name, false)?;
        }
        request(game, b"Gameplay_SectorManager")?
            .ok_or_else(|| Error("missing sector controller".into()))
    }
    fn begin(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Phase> {
        request(game, b"Gameplay_Sky")?;
        if game
            .table_cell(game.required_object(b"CurrentLevel", 52)?, 0, 0)?
            .as_int()?
            == 12
        {
            request(game, b"Gameplay_Blitz")?;
        }
        request(game, b"Gameplay_Events")?;
        request(game, b"Gameplay_Energy")?;
        named_visibility(game, b"InGameCam", true)?;
        named_visibility(game, b"HUD_sprites", true)?;
        p.write(d.events.was_paused, Value::truth(false))?;
        p.write(d.events.checkpoint, Value::integer(1))?;
        flag(game, b"IngameParameter", 3, Value::truth(true))?;
        message(game, d.events.owner, b"Blend FadeOut", b"Level")?;
        let depth = game.scene.borrow().find_global(b"DepthTest", 23);
        self.fall_check.group = depth;
        object(p, d.ingame.fall_group, depth)?;
        let mut lowest = 0.0f32;
        {
            let s = game.scene.borrow();
            for id in game.group_members(b"DepthTestCubes") {
                lowest = lowest.min(s.bounding_box(id, false)?[4]);
            }
        }
        self.fall_check.limit = lowest - 200.;
        p.write(d.ingame.limit, Value::real(FLOAT, lowest - 200.))?;
        self.depth_restart = true;
        self.contact_restart = true;
        self.camera_running = true;
        self.camera_delayed = true;
        self.camera.enabled = true;
        let cam = p.read_with(d.events.camera, Value::object_id)?;
        game.scene
            .borrow_mut()
            .environment
            .insert("active_camera".into(), Value::object(ENTITY_3D, cam));
        self.spawn(d, p, game)
    }
    fn spawn(
        &mut self,
        d: &LevelGameplay,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Phase> {
        let current = game.required_object(b"CurrentLevel", 52)?;
        let m = read_matrix(&game.table_cell(current, 0, 3)?)?;
        game.scene.borrow_mut().set_matrix(self.ball, m, true)?;
        let pivot = game.required_object(b"Cam_MF", 33)?;
        {
            let mut s = game.scene.borrow_mut();
            s.restore_initial_hierarchy(pivot, true)?;
            s.set_matrix(pivot, m, true)?;
        }
        let tutorial = game.table_cell(current, 0, 0)?.as_int()? == 1
            && game
                .table_cell(game.required_object(b"GameSettings", 52)?, 0, 12)?
                .as_word()?
                != 0
            && game
                .table_cell(game.required_object(b"IngameParameter", 52)?, 0, 3)?
                .as_word()?
                != 0
            && p.read_with(d.events.checkpoint, Value::as_int)? == 1;
        self.contact_restart = true;
        if tutorial {
            request(game, b"Gameplay_Tutorial")?;
            Ok(Phase::Tutorial)
        } else {
            self.lightning(d, game)
        }
    }
    fn lightning(&self, d: &LevelGameplay, game: &mut ActionHost<'_, impl Host>) -> Result<Phase> {
        message(game, d.events.owner, b"CamNav activate", b"All_Gameplay")?;
        message(game, d.events.owner, b"Ball_Lightning", b"All_Sound")?;
        request(game, b"Ball_LightningSphere")?;
        Ok(Phase::Lightning(0.))
    }
    fn install(
        &self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let table = game.required_object(b"Physicalize_GameBall", 52)?;
        let name = game.scene.borrow().object(self.ball)?.name.clone();
        let row = game.scene.borrow().tables[&table]
            .find_row(0, 1, &Value::text(&name), 0, game.parameters)?
            .ok_or_else(|| Error("missing player ball material".into()))? as i32;
        let value = |i| game.table_cell(table, row, i);
        let mass = value(3)?.float()?;
        p.write(d.ingame.movement.lift_strength, Value::real(FLOAT, mass))?;
        p.write(d.controls.force, value(7)?)?;
        let body = RigidBody {
            mass,
            friction: value(1)?.float()?,
            elasticity: value(2)?.float()?,
            group: String::from_utf8_lossy(value(4)?.string()?).into_owned(),
            linear_damping: value(5)?.float()?,
            angular_damping: value(6)?.float()?,
            fixed: false,
            frozen: false,
            collision: true,
            mass_center: Some([0.; 3]),
            shape: if name == b"Ball_Paper" {
                CollisionShape::CurrentMesh
            } else {
                CollisionShape::Sphere { radius: 2. }
            },
        };
        game.host
            .mechanism_body(self.ball, Some(&body), &game.context())?;
        game.scene
            .borrow_mut()
            .set_visibility(self.ball, true, false)
    }
    fn wake(&self, d: &LevelGameplay, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = game.context();
        game.host.movement(
            Movement::Wake {
                handle: r.global(d.ingame.movement.wake_handle)?,
                ball: r.global(d.controls.ball)?,
            },
            game.scene,
            game.parameters,
        )
    }
    fn loss(&mut self, d: &LevelGameplay, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        for (kind, group) in [
            (b"Counter inactive".as_slice(), b"All_Gameplay".as_slice()),
            (b"BallNav deactivate", b"All_Gameplay"),
            (b"BallNav deactivate", b"All_Sound"),
            (b"CamNav deactivate", b"All_Gameplay"),
            (b"Ball Off", b"All_Gameplay"),
            (b"Ball Off", b"All_Sound"),
        ] {
            message(game, d.events.owner, kind, group)?;
        }
        Ok(())
    }
    fn depth(
        &mut self,
        d: &Ingame,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let result = d
            .fall
            .poll(&mut self.fall_check, self.depth_restart, p, game)?;
        self.depth_restart = matches!(result, None | Some(Outcome::End));
        if let Some(Outcome::Hit(id)) = result {
            game.host.mechanism_body(id, None, &game.context())?;
            let mut s = game.scene.borrow_mut();
            s.set_visibility(id, false, false)?;
            let mut m = s.matrix(id)?;
            m[3][..3].fill(0.);
            s.set_matrix(id, m, true)?;
        }
        Ok(())
    }
    fn run_ball(
        &mut self,
        d: &LevelGameplay,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.phase = match self.phase.clone() {
            Phase::Initialize => {
                self.initialize(d, p, game)?;
                Phase::Prepare(2)
            }
            Phase::Prepare(1) => Phase::Sector(self.prepare(d, p, game)?),
            Phase::Prepare(n) => Phase::Prepare(n - 1),
            Phase::Sector(actor) if !game.is_scheduled(actor) => self.begin(d, p, game)?,
            Phase::Tutorial if std::mem::take(&mut self.tutorial_ready) => {
                flag(game, b"IngameParameter", 4, Value::truth(true))?;
                self.lightning(d, game)?
            }
            Phase::Wake => {
                self.wake(d, game)?;
                request(game, b"Ball_Shadow")?;
                for (kind, dest) in [
                    (b"Counter active".as_slice(), b"All_Gameplay".as_slice()),
                    (b"BallNav activate", b"All_Gameplay"),
                    (b"BallNav activate", b"All_Sound"),
                ] {
                    message(game, d.events.owner, kind, dest)?;
                }
                Phase::Playing
            }
            Phase::BallOff(1) => {
                let lives = game
                    .table_cell(game.required_object(b"Energy", 52)?, 0, 1)?
                    .as_int()?;
                if lives <= 0 {
                    message(game, d.events.owner, b"Game Over", b"All_Gameplay")?;
                    Phase::GameOver
                } else {
                    for name in [
                        b"Ball_ResetPieces_Paper".as_slice(),
                        b"Ball_ResetPieces_Wood",
                        b"Ball_ResetPieces_Stone",
                    ] {
                        request(game, name)?;
                    }
                    Phase::Remove(dt)
                }
            }
            Phase::BallOff(n) => Phase::BallOff(n - 1),
            Phase::Remove(time) if time + dt >= 1000. => {
                game.host.mechanism_body(self.ball, None, &game.context())?;
                game.scene
                    .borrow_mut()
                    .set_visibility(self.ball, false, false)?;
                let energy = game.required_object(b"Energy", 52)?;
                game.set_table_cell(
                    energy,
                    0,
                    1,
                    &Value::integer(game.table_cell(energy, 0, 1)?.as_int()?.wrapping_sub(1)),
                )?;
                let sector = d.events.checkpoint;
                let index = p.read_with(sector, Value::as_int)?;
                for col in [1, 2] {
                    flag(game, b"IngameParameter", col, Value::integer(index))?;
                }
                let id = game.context().global(d.sectors.controller)?;
                game.request(id, true, true, true)?;
                Phase::Reset(id)
            }
            Phase::Remove(time) => Phase::Remove(time + dt),
            Phase::Reset(id) if !game.is_scheduled(id) => {
                self.camera.reset_follow();
                Phase::Respawn
            }
            Phase::Respawn => self.spawn(d, p, game)?,
            other => other,
        };
        if let Phase::Lightning(time) = &mut self.phase {
            *time += dt;
            if *time >= 3000. {
                self.install(d, p, game)?;
                self.phase = Phase::Wake;
            }
        } else if matches!(self.phase, Phase::Playing) {
            let result =
                d.ingame
                    .ball_loss
                    .poll(&mut self.loss_check, self.contact_restart, p, game)?;
            self.contact_restart = matches!(result, None | Some(Outcome::End));
            if matches!(result, Some(Outcome::Hit(_))) {
                self.loss(d, game)?;
                self.phase = Phase::BallOff(2);
            }
        }
        Ok(())
    }

    fn transform(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        dt: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.transformation = match self.transformation.clone() {
            Transformation::Ready => {
                let scene = game.scene.borrow();
                let pos = scene.matrix(self.ball)?[3];
                let mut closest = None;
                let mut minimum = f32::MAX;
                for &id in &self.pads {
                    if let Ok(m) = scene.matrix(id) {
                        let distance = (0..3).map(|i| (m[3][i] - pos[i]).powi(2)).sum::<f32>();
                        if distance < minimum {
                            minimum = distance;
                            closest = Some(id);
                        }
                    }
                }
                let material = |id| -> Result<Option<Value>> {
                    scene
                        .object(id)?
                        .attributes
                        .get(b"TrafoType".as_slice())
                        .copied()
                        .flatten()
                        .map(|v| game.parameters.read(v))
                        .transpose()
                };
                let pad = closest.filter(|_| minimum.sqrt() < 4.3);
                let change = if let Some(id) = pad {
                    material(id)? != material(self.ball)?
                } else {
                    false
                };
                drop(scene);
                if let Some(pad) = pad.filter(|_| change) {
                    p.write(d.events.disable_pause, Value::truth(true))?;
                    message(game, d.events.owner, b"BallNav deactivate", b"All_Gameplay")?;
                    message(game, d.events.owner, b"BallNav deactivate", b"All_Sound")?;
                    message(game, d.events.owner, b"Trafo", b"All_Sound")?;
                    Transformation::Start(2, pad)
                } else {
                    Transformation::Ready
                }
            }
            Transformation::Start(1, pad) => {
                flag(
                    game,
                    b"IngameParameter",
                    0,
                    Value::object(OBJECT, Some(pad)),
                )?;
                request(game, b"AnimTrafo_MF Script")?;
                game.host.mechanism_body(self.ball, None, &game.context())?;
                self.pull_position = None;
                follow(
                    &mut game.scene.borrow_mut(),
                    self.ball,
                    pad,
                    &mut self.pull_position,
                    Some(pad),
                    [2.; 3],
                    [0.7; 3],
                    [0., -3., 0.],
                    dt,
                )?;
                Transformation::Draw { pad, elapsed: dt }
            }
            Transformation::Start(frames, pad) => Transformation::Start(frames - 1, pad),
            Transformation::Draw { pad, elapsed } => {
                follow(
                    &mut game.scene.borrow_mut(),
                    self.ball,
                    pad,
                    &mut self.pull_position,
                    Some(pad),
                    [2.; 3],
                    [0.7; 3],
                    [0., -3., 0.],
                    dt,
                )?;
                if elapsed + dt >= 1350. {
                    follow(
                        &mut game.scene.borrow_mut(),
                        self.ball,
                        pad,
                        &mut self.pull_position,
                        Some(pad),
                        [2.; 3],
                        [0.7; 3],
                        [0., -3., 0.],
                        dt,
                    )?;
                    Transformation::Explosion { pad, elapsed: dt }
                } else {
                    Transformation::Draw {
                        pad,
                        elapsed: elapsed + dt,
                    }
                }
            }
            Transformation::Explosion { pad, elapsed } if elapsed + dt >= 1000. => {
                let name = game.scene.borrow().object(self.ball)?.name.clone();
                let actor = [b"Ball_Explosion_".as_slice(), &name[5..]].concat();
                request(game, b"BallParticle_Frame script")?;
                request(game, &actor)?;
                Transformation::Replace { pad, elapsed: dt }
            }
            Transformation::Explosion { pad, elapsed } => Transformation::Explosion {
                pad,
                elapsed: elapsed + dt,
            },
            Transformation::Replace { pad, elapsed } if elapsed + dt >= 150. => {
                let m = game.scene.borrow().matrix(self.ball)?;
                let material = game.scene.borrow().object(pad)?.attributes[b"TrafoType".as_slice()]
                    .ok_or_else(|| Error("missing transformer type".into()))?;
                let v = game.parameters.read(material)?;
                let name = match v.string()? {
                    b"paper" => b"Ball_Paper".as_slice(),
                    b"stone" => b"Ball_Stone",
                    _ => b"Ball_Wood",
                };
                let new = game.required_object(name, 41)?;
                game.scene
                    .borrow_mut()
                    .set_visibility(self.ball, false, true)?;
                named_visibility(game, b"Ball_Particle_Frame", false)?;
                self.ball = new;
                self.loss_check.ball = Some(new);
                object(p, d.controls.ball, Some(new))?;
                flag(
                    game,
                    b"CurrentLevel",
                    1,
                    Value::object(ENTITY_3D, Some(new)),
                )?;
                {
                    let mut s = game.scene.borrow_mut();
                    s.set_matrix(new, m, true)?;
                    s.set_matrix(self.frame, m, true)?;
                    s.set_parent(self.frame, Some(new))?;
                }
                request(game, b"Gameplay_Refresh")?;
                Transformation::Install(1)
            }
            Transformation::Replace { pad, elapsed } => Transformation::Replace {
                pad,
                elapsed: elapsed + dt,
            },
            Transformation::Install(1) => {
                self.install(d, p, game)?;
                self.wake(d, game)?;
                message(game, d.events.owner, b"BallNav activate", b"All_Gameplay")?;
                message(game, d.events.owner, b"BallNav activate", b"All_Sound")?;
                Transformation::Cooldown(2)
            }
            Transformation::Install(n) => Transformation::Install(n - 1),
            Transformation::Cooldown(0) => Transformation::Ready,
            Transformation::Cooldown(n) => {
                if n == 1 {
                    p.write(d.events.disable_pause, Value::truth(false))?;
                }
                Transformation::Cooldown(n - 1)
            }
        };
        Ok(())
    }
    pub fn advance(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.run_ball(d, input.delta_millis(), p, game)?;
        if !self.camera_running {
            return Ok(true);
        }
        self.depth(&d.ingame, p, game)?;
        self.transform(d, p, input.delta_millis(), game)?;
        if let Some(enabled) = self.camera_message.take() {
            self.camera.enabled = enabled;
        }
        let delayed = std::mem::take(&mut self.camera_delayed);
        let (modifier, changed, finished_turn) = if delayed {
            (false, false, false)
        } else {
            self.camera
                .update(&mut game.scene.borrow_mut(), input, p, d, self.frame)?
        };
        let signal = self.nav_message.take();
        if let Some(value) = signal {
            self.navigation = value;
        }
        let resume = std::mem::replace(&mut self.start_navigation, finished_turn && !modifier);
        let start = self.navigation
            && !modifier
            && !finished_turn
            && (signal == Some(true) || changed || resume);
        let stop = signal == Some(false) || (changed && modifier) || (finished_turn && !modifier);
        self.movement
            .as_mut()
            .expect("initialized ball controls")
            .sample(start, stop, input, p, game)?;
        Ok(true)
    }
}
