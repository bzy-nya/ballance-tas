//! Spawn, control, transform and respawn the player ball during a level.
use super::{
    LevelGameplay,
    camera::{Camera, follow},
    checks::{GroupScan, LossDetector},
    setup::request,
};
use crate::{
    Error, FrameInput, Result,
    host::{Host, Movement, MovementTarget},
    player::{ControlBindings, PlayerController},
};
use crate::{
    Signal,
    runtime::{ActionHost, Controller, Role},
};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{ENTITY_3D, FLOAT, Value},
        scene::SceneResource,
    },
    rigid_body::{CollisionShape, RigidBody},
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ingame {
    pub controller: u32,
    pub movement: Arc<ControlBindings>,
    pub ball_loss: LossDetector,
    pub ball_frame: u32,
    pub material_attribute: u32,
    pub turn_curve: Curve,
}
impl Ingame {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        self.movement.valid(s)
            && s.parameters.entries.contains_key(&self.ball_frame)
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
struct BallControls {
    mass: f32,
    force: Value,
}

impl BallControls {
    fn apply(self, d: &LevelGameplay, p: &mut ParameterView<'_>) -> Result<()> {
        p.write(
            d.ingame.movement.lift_strength,
            Value::real(FLOAT, self.mass),
        )?;
        p.write(d.controls.force, self.force)?;
        Ok(())
    }
}

/// Physics effects of the Cloudfall Flight script. Keep all mutable state
/// in the play state so a branch restored on either side of the tower gate
/// also restores its one-shot material override.
#[derive(Default, Clone)]
struct CloudfallFlight {
    tower_sector: i32,
    boosted: bool,
    refresh_stone: bool,
}

impl CloudfallFlight {
    fn detect(scene: &SceneContext) -> Self {
        if scene.find_global(b"HT_Observatory", 41).is_none()
            || scene.find_global(b"HT_IV_NeedleLaunch", 41).is_none()
        {
            return Self::default();
        }
        // The tower practice file has one extra checkpoint at its entrance.
        let full = scene.find_global(b"HT_Launch", 41).is_some();
        Self {
            tower_sector: if full { 4 } else { 2 },
            ..Default::default()
        }
    }

    fn enter(&mut self, sector: i32) {
        let enabled = self.tower_sector != 0 && sector == self.tower_sector;
        if enabled != self.boosted {
            self.boosted = enabled;
            self.refresh_stone = enabled;
        }
    }

    fn stone_force(&self) -> f32 {
        if self.boosted { 1.84 } else { 0.92 }
    }
}

#[derive(Default, Clone)]
pub(super) struct PlayState {
    flight: CloudfallFlight,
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
    fall_limit: f32,
    fall_check: GroupScan,
    loss_check: GroupScan,
    pads: Arc<[u32]>,
    transformation: Transformation,
    pull_position: Option<[f32; 3]>,
}

fn object(p: &mut ParameterView<'_>, slot: u32, id: Option<u32>) -> Result<()> {
    p.write(slot, Value::object(p.read(slot)?.guid, id))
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
/// Keep the original iteration order for ties and test the rounded square
/// root at the boundary. All pads keep live poses across sector transitions.
#[inline]
fn nearby_pad(scene: &SceneContext, ids: &[u32], pos: [f32; 3]) -> Option<u32> {
    const RADIUS: f32 = 4.3;
    let mut minimum = RADIUS * RADIUS;
    let mut closest = None;
    for &id in ids {
        let Ok([x, y, z]) = scene.world_position(id) else {
            continue;
        };
        let dx = x - pos[0];
        let xx = dx * dx;
        if xx >= minimum {
            continue;
        }
        let dy = y - pos[1];
        let dz = z - pos[2];
        let squared = (xx + dy * dy) + dz * dz;
        if squared < minimum {
            closest = Some(id);
            minimum = squared;
        }
    }
    closest.filter(|_| minimum.sqrt() < RADIUS)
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
            Signal::LevelFinish => self.camera.finished = true,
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
        let catalog = game.required_object(b"AllLevel", 52)?;
        let row = game.level().level_id - 1;
        let reset = game.table_cell(catalog, row, 2)?.as_int()?;
        let transform = game.run.respawn(reset)?;
        let bonus = game.table_cell(catalog, row, 6)?.as_int()?;
        let kind = game.table_cell(catalog, row, 1)?;
        let ball = game.required_object(kind.string()?, 41)?;
        let frame = game.ball_frame()?;
        game.update_level(|level| level.begin(ball, transform, bonus));
        let loss = game.scene.borrow().find_global(b"DepthTestCubes", 23);
        self.loss_check.reset(loss);
        self.flight = CloudfallFlight::detect(&game.scene.borrow());
        if self.flight.tower_sector != 0 {
            // The stock controls and physicalization independently read
            // this table. Keep the two consumers on the same parameters.
            let table = game.required_object(b"Physicalize_GameBall", 52)?;
            game.set_table_cell(table, 1, 5, &Value::real(FLOAT, 0.1))?;
            game.set_table_cell(table, 1, 6, &Value::real(FLOAT, 1.0 / 30.0))?;
            game.set_table_cell(table, 1, 7, &Value::real(FLOAT, 0.92))?;
        }
        object(p, d.ingame.ball_frame, Some(frame))?;
        {
            let mut s = game.scene.borrow_mut();
            s.set_matrix(ball, transform, true)?;
            s.set_matrix(frame, transform, true)?;
            s.set_parent(frame, Some(ball))?;
        }
        game.start_controller(Controller::Music)?;
        self.camera.lossless_turns_264 = game.replay_fixes().lossless_turns_264;
        self.movement = Some(PlayerController::new(d.ingame.movement.clone()));
        Ok(())
    }
    fn prepare(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<u32> {
        game.notify(Role::Sound, Signal::StartMusic);
        p.write(d.controls.freeze, Value::truth(false))?;
        // The initial lightning sequence blocks Escape just like a respawn.
        // Phase::Wake enables pause when ball navigation becomes available.
        p.write(d.events.disable_pause, Value::truth(true))?;
        game.update_level(|level| {
            level.fixtures_enabled = true;
            level.rolling_sound = true;
        });
        game.start_controller(Controller::Controls)?;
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
        for &id in self.pads.iter() {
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
        game.start_controller(Controller::Sectors)?
            .ok_or_else(|| Error("missing sector controller".into()))
    }
    fn begin(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Phase> {
        game.start_controller(Controller::Sky)?;
        if game.level().level_id == 12 {
            game.start_controller(Controller::Storm)?;
        }
        game.start_controller(Controller::Events)?;
        game.start_controller(Controller::Scoreboard)?;
        named_visibility(game, b"InGameCam", true)?;
        named_visibility(game, b"HUD_sprites", true)?;
        p.write(d.events.was_paused, Value::truth(false))?;
        game.update_level(|level| level.tutorial_active = true);
        game.notify(Role::Game, Signal::BlendFadeOut);
        let depth = game.scene.borrow().find_global(b"DepthTest", 23);
        self.fall_check.reset(depth);
        let mut lowest = 0.0f32;
        {
            let s = game.scene.borrow();
            for id in game.group_members(b"DepthTestCubes") {
                lowest = lowest.min(s.bounding_box(id, false)?[4]);
            }
        }
        self.fall_limit = lowest - 200.;
        self.loss_check.restart();
        self.camera_running = true;
        self.camera_delayed = true;
        self.camera.enabled = true;
        let cam = p.read_with(d.events.camera, Value::object_id)?;
        game.scene
            .borrow_mut()
            .environment
            .insert("active_camera".into(), Value::object(ENTITY_3D, cam));
        self.spawn(game)
    }
    fn spawn(&mut self, game: &mut ActionHost<'_, impl Host>) -> Result<Phase> {
        let m = game.level().respawn;
        game.scene
            .borrow_mut()
            .set_matrix(game.active_ball()?, m, true)?;
        let pivot = game.required_object(b"Cam_MF", 33)?;
        {
            let mut s = game.scene.borrow_mut();
            s.restore_initial_hierarchy(pivot, true)?;
            s.set_matrix(pivot, m, true)?;
        }
        let tutorial = game.level().level_id == 1
            && game
                .table_cell(game.required_object(b"GameSettings", 52)?, 0, 12)?
                .as_word()?
                != 0
            && game.level().tutorial_active
            && game.level().sector == 1;
        self.loss_check.restart();
        if tutorial {
            game.start_controller(Controller::Tutorial)?;
            Ok(Phase::Tutorial)
        } else {
            self.lightning(game)
        }
    }
    fn lightning(&self, game: &mut ActionHost<'_, impl Host>) -> Result<Phase> {
        game.notify(Role::Gameplay, Signal::CamNavActivate);
        game.notify(Role::Sound, Signal::BallLightning);
        game.start_controller(Controller::Lightning)?;
        Ok(Phase::Lightning(0.))
    }
    fn install(&self, game: &mut ActionHost<'_, impl Host>) -> Result<BallControls> {
        let ball = game.active_ball()?;
        let table = game.required_object(b"Physicalize_GameBall", 52)?;
        let name = game.scene.borrow().object(ball)?.name.clone();
        let row = game.scene.borrow().tables[&table]
            .find_row(0, 1, &Value::text(&name), 0, game.parameters)?
            .ok_or_else(|| Error("missing player ball material".into()))? as i32;
        let value = |i| game.table_cell(table, row, i);
        let mass = value(3)?.float()?;
        let force = value(7)?;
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
            .mechanism_body(ball, Some(&body), &game.context())?;
        game.scene.borrow_mut().set_visibility(ball, true, false)?;
        Ok(BallControls { mass, force })
    }
    fn wake(&self, d: &LevelGameplay, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = game.context();
        game.host.movement(
            Movement::Wake {
                handle: r.global(d.ingame.movement.wake_handle)?,
                target: MovementTarget::Player,
            },
            game.scene,
            game.parameters,
        )
    }
    fn loss(&mut self, game: &mut ActionHost<'_, impl Host>) {
        game.notify(Role::Gameplay, Signal::CounterInactive);
        game.notify(Role::Gameplay, Signal::BallNavDeactivate);
        game.notify(Role::Sound, Signal::BallNavDeactivate);
        game.notify(Role::Gameplay, Signal::CamNavDeactivate);
        game.notify(Role::Gameplay, Signal::BallOff);
        game.notify(Role::Sound, Signal::BallOff);
    }
    fn depth(&mut self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        if let Some(id) = self.fall_check.below_depth(self.fall_limit, game)? {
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
        self.phase = match self.phase {
            Phase::Initialize => {
                self.initialize(d, p, game)?;
                Phase::Prepare(2)
            }
            Phase::Prepare(1) => Phase::Sector(self.prepare(d, p, game)?),
            Phase::Prepare(n) => Phase::Prepare(n - 1),
            Phase::Sector(actor) if !game.is_scheduled(actor) => self.begin(d, p, game)?,
            Phase::Tutorial if std::mem::take(&mut self.tutorial_ready) => {
                game.update_level(|level| level.rolling_sound = true);
                self.lightning(game)?
            }
            Phase::Wake => {
                p.write(d.events.disable_pause, Value::truth(false))?;
                self.wake(d, game)?;
                game.start_controller(Controller::Shadow)?;
                game.notify(Role::Gameplay, Signal::CounterActive);
                game.notify(Role::Gameplay, Signal::BallNavActivate);
                game.notify(Role::Sound, Signal::BallNavActivate);
                Phase::Playing
            }
            Phase::BallOff(1) => {
                let lives = game.level().lives;
                if lives <= 0 {
                    game.notify(Role::Gameplay, Signal::GameOver);
                    Phase::GameOver
                } else {
                    game.reset_pieces()?;
                    Phase::Remove(dt)
                }
            }
            Phase::BallOff(n) => Phase::BallOff(n - 1),
            Phase::Remove(time) if time + dt >= 1000. => {
                game.host
                    .mechanism_body(game.active_ball()?, None, &game.context())?;
                game.scene
                    .borrow_mut()
                    .set_visibility(game.active_ball()?, false, false)?;
                game.update_level(|level| {
                    level.lose_life();
                    level.previous_sector = level.sector;
                });
                let id = game.context().global(d.sectors.controller)?;
                game.request(id, true, true, true)?;
                Phase::Reset(id)
            }
            Phase::Remove(time) => Phase::Remove(time + dt),
            Phase::Reset(id) if !game.is_scheduled(id) => Phase::Respawn,
            Phase::Respawn => {
                // The follow controllers remember the last falling position
                // up to the frame where the scene hierarchy is restored.
                let phase = self.spawn(game)?;
                self.camera.reset_follow(&game.scene.borrow())?;
                phase
            }
            other => other,
        };
        if let Phase::Lightning(time) = &mut self.phase {
            *time += dt;
            if *time >= 3000. {
                self.install(game)?.apply(d, p)?;
                self.phase = Phase::Wake;
            }
        } else if matches!(self.phase, Phase::Playing)
            && self
                .loss_check
                .touches_ball(d.ingame.ball_loss, game.active_ball()?, game)?
        {
            // Escape is disabled until the replacement ball wakes.
            p.write(d.events.disable_pause, Value::truth(true))?;
            self.loss(game);
            self.phase = Phase::BallOff(2);
        }
        Ok(())
    }

    fn transform(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        dt: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Option<BallControls>> {
        let mut deferred = None;
        let ball = game.active_ball()?;
        self.transformation = match self.transformation {
            Transformation::Ready => {
                let scene = game.scene.borrow();
                let pos = scene.world_position(ball)?;
                let Some(pad) = nearby_pad(&scene, &self.pads, pos) else {
                    return Ok(None);
                };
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
                // In the tower, the script marks Ball_Stone as wood
                // until the first Trafo sound, including a stone-to-stone gate.
                let change =
                    if self.flight.refresh_stone && scene.object(ball)?.name == b"Ball_Stone" {
                        material(pad)? != Some(Value::text(b"wood"))
                    } else {
                        material(pad)? != material(ball)?
                    };
                drop(scene);
                if change {
                    p.write(d.events.disable_pause, Value::truth(true))?;
                    game.notify(Role::Gameplay, Signal::BallNavDeactivate);
                    game.notify(Role::Sound, Signal::BallNavDeactivate);
                    self.flight.refresh_stone = false;
                    game.notify(Role::Sound, Signal::Trafo);
                    Transformation::Start(2, pad)
                } else {
                    Transformation::Ready
                }
            }
            Transformation::Start(1, pad) => {
                game.update_level(|level| level.transform_pad = Some(pad));
                request(game, b"AnimTrafo_MF Script")?;
                if let Some(movement) = self.movement.as_mut() {
                    movement.detach_ball(game.replay_fixes().release_held_forces);
                }
                game.host.mechanism_body(ball, None, &game.context())?;
                self.pull_position = None;
                follow(
                    &mut game.scene.borrow_mut(),
                    ball,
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
                    ball,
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
                        ball,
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
                let name = game.scene.borrow().object(ball)?.name.clone();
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
                let m = game.scene.borrow().matrix(ball)?;
                let material = game.scene.borrow().object(pad)?.attributes[b"TrafoType".as_slice()]
                    .ok_or_else(|| Error("missing transformer type".into()))?;
                let v = game.parameters.read(material)?;
                let name = match v.string()? {
                    b"paper" => b"Ball_Paper".as_slice(),
                    b"stone" => b"Ball_Stone",
                    _ => b"Ball_Wood",
                };
                let new = game.required_object(name, 41)?;
                game.scene.borrow_mut().set_visibility(ball, false, true)?;
                named_visibility(game, b"Ball_Particle_Frame", false)?;
                let frame = game.ball_frame()?;
                game.update_level(|level| level.active_ball = Some(new));
                {
                    let mut s = game.scene.borrow_mut();
                    s.set_matrix(new, m, true)?;
                    s.set_matrix(frame, m, true)?;
                    s.set_parent(frame, Some(new))?;
                }
                game.start_controller(Controller::Controls)?;
                Transformation::Install(1)
            }
            Transformation::Replace { pad, elapsed } => Transformation::Replace {
                pad,
                elapsed: elapsed + dt,
            },
            Transformation::Install(1) => {
                let controls = self.install(game)?;
                // A listener already running after unpause samples the old
                // force on this tick. Queued pushes read the new value in
                // postprocess, as do newly activated controls.
                if self.navigation {
                    deferred = Some(controls);
                } else {
                    controls.apply(d, p)?;
                }
                self.wake(d, game)?;
                game.notify(Role::Gameplay, Signal::BallNavActivate);
                game.notify(Role::Sound, Signal::BallNavActivate);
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
        Ok(deferred)
    }
    pub fn advance(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let old_boost = self.flight.boosted;
        self.flight.enter(game.level().sector as i32);
        if self.flight.boosted != old_boost {
            let table = game.required_object(b"Physicalize_GameBall", 52)?;
            game.set_table_cell(table, 1, 7, &Value::real(FLOAT, self.flight.stone_force()))?;
        }
        let dt = input.delta_millis();
        let tutorial_closing = matches!(self.phase, Phase::Tutorial) && self.tutorial_ready;
        let restoring = self.camera_running && matches!(self.phase, Phase::Respawn);
        if !restoring {
            self.run_ball(d, dt, p, game)?;
        }
        if !self.camera_running {
            return Ok(true);
        }
        self.depth(game)?;
        let deferred = self.transform(d, p, dt, game)?;
        // On a CamNav transition the old input listeners run for one last
        // frame. The new listeners take effect on the following tick.
        let camera_message = self.camera_message.take();
        let delayed = std::mem::take(&mut self.camera_delayed);
        let (modifier, changed, finished_turn) = if delayed {
            (false, false, false)
        } else {
            self.camera.update(
                &mut game.scene.borrow_mut(),
                input,
                p,
                d,
                game.ball_frame()?,
                !game.skip_view_motion(),
                !restoring && matches!(self.phase, Phase::Respawn),
                tutorial_closing,
                camera_message.is_some() && camera_message != Some(self.camera.enabled),
            )?
        };
        if let Some(enabled) = camera_message {
            self.camera.set_navigation(enabled);
        }
        if restoring {
            // A running turn still consumes this tick. The scene restore
            // replaces the pose it wrote, but leaves the timer running.
            self.run_ball(d, dt, p, game)?;
        }
        // New navigation listeners and turn completion both write a
        // heading before the loader's end-of-frame correction.
        let defer_snap = self.nav_message == Some(true) || finished_turn;
        let (start, stop) = self.navigation_edges(modifier, changed, finished_turn);
        if !defer_snap {
            self.camera.snap_axes(&mut game.scene.borrow_mut())?;
        }
        self.movement
            .as_mut()
            .expect("initialized ball controls")
            .sample(start, stop, input, p, game)?;
        if let Some(controls) = deferred {
            controls.apply(d, p)?;
        }
        if defer_snap {
            self.camera.snap_axes(&mut game.scene.borrow_mut())?;
        }
        Ok(true)
    }

    fn navigation_edges(
        &mut self,
        modifier: bool,
        changed: bool,
        finished_turn: bool,
    ) -> (bool, bool) {
        let was_navigating = self.navigation;
        let signal = self.nav_message.take();
        if let Some(value) = signal {
            self.navigation = value;
        }
        // A completion pulse goes to the listener active on entry, using
        // the previous Shift state. A fresh activation after a transform
        // therefore starts immediately, even on a turn handoff.
        let previous_modifier = modifier != changed;
        let restart = was_navigating && finished_turn && !previous_modifier;
        let resume = std::mem::replace(&mut self.start_navigation, restart) && self.navigation;
        let start = self.navigation
            && !restart
            && (resume || (!modifier && (signal == Some(true) || changed)));
        let stop = signal == Some(false) || (changed && modifier && !resume) || restart;
        (start, stop)
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::PlayState;

    #[test]
    fn a_new_turn_can_coincide_with_the_pending_restart() {
        let mut play = PlayState {
            navigation: true,
            ..Default::default()
        };
        assert_eq!(play.navigation_edges(true, true, false), (false, true));
        assert_eq!(play.navigation_edges(false, true, false), (true, false));
        assert_eq!(play.navigation_edges(false, false, true), (false, true));
        assert_eq!(play.navigation_edges(true, true, false), (true, false));
        assert_eq!(play.navigation_edges(true, false, false), (false, false));
        assert_eq!(play.navigation_edges(false, true, false), (true, false));
        assert_eq!(play.navigation_edges(true, true, false), (false, true));
    }

    #[test]
    fn pressing_shift_on_the_completion_frame_does_not_cancel_the_restart() {
        let mut play = PlayState {
            navigation: true,
            ..Default::default()
        };
        assert_eq!(play.navigation_edges(true, true, true), (false, true));
        assert_eq!(play.navigation_edges(true, false, false), (true, false));
        assert_eq!(play.navigation_edges(true, false, true), (false, false));
        assert_eq!(play.navigation_edges(true, false, false), (false, false));
    }

    #[test]
    fn releasing_shift_on_completion_starts_navigation_immediately() {
        let mut play = PlayState {
            navigation: true,
            ..Default::default()
        };
        assert_eq!(play.navigation_edges(false, true, true), (true, false));
        assert_eq!(play.navigation_edges(true, true, false), (false, true));
    }

    #[test]
    fn enabling_navigation_on_turn_completion_does_not_skip_a_tick() {
        let mut play = PlayState {
            nav_message: Some(true),
            ..Default::default()
        };
        assert_eq!(play.navigation_edges(false, false, true), (true, false));
        assert_eq!(play.navigation_edges(false, false, false), (false, false));
    }

    #[test]
    fn disabling_navigation_cancels_the_pending_restart() {
        let mut play = PlayState {
            navigation: true,
            ..Default::default()
        };
        assert_eq!(play.navigation_edges(false, false, true), (false, true));
        play.nav_message = Some(false);
        assert_eq!(play.navigation_edges(true, true, false), (false, true));
        assert_eq!(play.navigation_edges(false, true, false), (false, false));
    }
}

#[cfg(test)]
#[test]
fn nearest_pad_uses_live_poses_group_order_and_strict_rounded_radius() {
    let mut scene = SceneContext::default();
    let mut pad = |x: f32, y: f32| {
        let id = scene.create(33, vec![], "pads", true).unwrap();
        let mut matrix = ballance_host::scene::identity();
        matrix[3] = [x, y, 0., 1.];
        scene.set_matrix(id, matrix, true).unwrap();
        id
    };
    let a = pad(3., 3.);
    let b = pad(-3., 3.);
    let edge = pad(4.3, 0.);
    let outside = pad(3., 3.1);
    let origin = [0.; 3];
    scene.object_mut(b).unwrap().hidden = true;
    assert_eq!(nearby_pad(&scene, &[a, b], origin), Some(a));
    assert_eq!(nearby_pad(&scene, &[u32::MAX, b, a], origin), Some(b));
    assert_eq!(nearby_pad(&scene, &[edge, outside], origin), None);
    let mut matrix = scene.matrix(edge).unwrap();
    matrix[3][0] = 4.3f32.next_down();
    scene.set_matrix(edge, matrix, true).unwrap();
    assert_eq!(nearby_pad(&scene, &[edge, outside], origin), Some(edge));
    assert_eq!(nearby_pad(&scene, &[edge, b], origin), Some(b));
}

#[cfg(test)]
#[test]
fn stone_refresh_is_armed_once_per_cloudfall_tower_entry() {
    let mut scene = SceneContext::default();
    scene
        .create(41, b"HT_Observatory".to_vec(), "test", true)
        .unwrap();
    let mut other = CloudfallFlight::detect(&scene);
    for sector in [2, 4] {
        other.enter(sector);
        assert!(!other.refresh_stone);
        assert_eq!(other.stone_force(), 0.92);
    }

    scene
        .create(41, b"HT_IV_NeedleLaunch".to_vec(), "test", true)
        .unwrap();
    for sector in [2, 4] {
        if sector == 4 {
            scene
                .create(41, b"HT_Launch".to_vec(), "test", true)
                .unwrap();
        }
        let mut flight = CloudfallFlight::detect(&scene);
        flight.enter(sector - 1);
        assert!(!flight.boosted);
        flight.enter(sector);
        assert!(flight.refresh_stone);
        assert_eq!(flight.stone_force(), 1.84);
        flight.refresh_stone = false;
        flight.enter(sector);
        assert!(!flight.refresh_stone);
        flight.enter(sector + 1);
        assert_eq!(flight.stone_force(), 0.92);
        flight.enter(sector);
        assert!(flight.refresh_stone);
    }
}
