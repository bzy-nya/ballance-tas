//! The desktop receives snapshots and ordered events from an application-owned
//! worker. Rendering can poll for updates while the simulation is busy.
use super::PlaybackAction;
use crate::player::{Player, ReplaySource};
pub use crate::{playback_audio::AudioCapture, player::UpdateTimings};
use ballance_core::{
    Error, Result, Simulation,
    observation::{GameEvent, Observation},
    simulation::SimulationHooks,
};
use ballance_host::{
    assets::parameter::Value,
    scene::{
        PresentationSnapshot, SceneContext, SharedScene, media::Sound, parameters::ParameterContext,
    },
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

pub(crate) struct Presentation {
    pub cursor: usize,
    pub scene: SharedScene,
    pub parameters: ParameterContext,
    pub observation: Option<Observation>,
    pub counts: FrameCounts,
}

#[derive(Default)]
pub(crate) struct FrameCounts {
    pub bodies: usize,
    pub awake: usize,
    pub contacts: usize,
    pub particles: usize,
    pub sounds: usize,
}

impl FrameCounts {
    pub(crate) fn capture<H>(sim: &ballance_core::Simulation<H>, scene: &SceneContext) -> Self
    where
        H: ballance_core::simulation::SimulationHooks,
    {
        let physics = sim.physics_world();
        Self {
            bodies: physics.bodies().count(),
            awake: physics
                .bodies()
                .filter(|body| !body.fixed && !body.sleeping)
                .count(),
            contacts: physics.contacts().count(),
            particles: scene
                .emitters
                .values()
                .map(|emitter| emitter.particles.len())
                .sum(),
            sounds: scene.sound_instances.len(),
        }
    }
}

pub enum Action<R> {
    Transport(PlaybackAction),
    Open {
        level: u8,
        movie: Option<R>,
    },
    Edit {
        movie: R,
        first_change: usize,
        target: usize,
    },
    Speed(f64),
}

pub struct Command<R> {
    pub epoch: u64,
    pub movie_epoch: u64,
    pub action: Action<R>,
}

pub type Task<R> = Box<dyn FnOnce(Channel<R>) + Send + 'static>;

pub struct Channel<R> {
    pub commands: Receiver<Command<R>>,
    mail: Arc<Mutex<Mail>>,
}

pub(super) struct Worker<R> {
    commands: Sender<Command<R>>,
    mail: Arc<Mutex<Mail>>,
    alive: Arc<AtomicBool>,
    pub epoch: u64,
    pub movie_epoch: u64,
}

#[derive(Default)]
pub(super) struct Mail {
    pub latest: Option<Status>,
    pub events: Vec<ReplayEvents>,
    pub audio: Audio,
}

pub struct ReplayEvents {
    pub movie_epoch: u64,
    pub cursor: usize,
    pub events: Vec<GameEvent>,
}

#[derive(Default)]
pub(super) struct Audio {
    pub epoch: u64,
    pub starts: BTreeMap<u32, Sound>,
    pub instances: Vec<Sound>,
}

pub struct Progress {
    pub playing: bool,
    pub starting: bool,
    pub stepping: bool,
    pub cursor: usize,
    pub seek_target: Option<usize>,
    pub error: Option<String>,
    pub timings: UpdateTimings,
}

enum SceneUpdate {
    Keep,
    Clear,
    Replace(PresentationSnapshot),
}

pub struct Status {
    pub(super) epoch: u64,
    progress: Progress,
    scene: SceneUpdate,
    parameters: Vec<(u32, Value)>,
    observation: Option<Observation>,
    counts: FrameCounts,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Status>();
};

impl Status {
    pub(super) fn cursor(&self) -> usize {
        self.progress.cursor
    }

    pub(super) fn replaces_scene(&self) -> bool {
        !matches!(self.scene, SceneUpdate::Keep)
    }

    /// Publish progress without replacing the currently rendered presentation
    /// (for example while a rewind/seek or startup replay is still in flight).
    pub fn capture_progress(epoch: u64, progress: Progress) -> Self {
        Self {
            epoch,
            progress,
            scene: SceneUpdate::Keep,
            parameters: Vec::new(),
            observation: None,
            counts: FrameCounts::default(),
        }
    }

    /// Copy the renderer's scene data before acquiring the mailbox.
    pub fn capture<H: SimulationHooks>(
        epoch: u64,
        progress: Progress,
        simulation: Option<&Simulation<H>>,
    ) -> Self {
        let (scene, parameters, counts) = simulation
            .map(|sim| {
                let shared = sim.runtime_state().scene();
                let scene = shared.borrow();
                let parameters = sim.runtime_state().parameters();
                let mut values = BTreeMap::new();
                for &id in scene.emitters.keys() {
                    for slot in [32, 34, 35] {
                        if let Some(id) = crate::render::particles::parameter_id(&scene, id, slot)
                            && let Ok(value) = parameters.read(id)
                        {
                            values.insert(id, value);
                        }
                    }
                }
                (
                    SceneUpdate::Replace(scene.presentation_snapshot()),
                    values.into_iter().collect(),
                    FrameCounts::capture(sim, &scene),
                )
            })
            .unwrap_or_else(|| (SceneUpdate::Clear, Vec::new(), FrameCounts::default()));
        Self {
            epoch,
            progress,
            scene,
            parameters,
            observation: simulation.and_then(Simulation::observation).cloned(),
            counts,
        }
    }

    pub fn apply<R: ReplaySource>(self, player: &mut Player<R>) {
        player.transport_pending = self.progress.stepping;
        player.playing = self.progress.playing;
        player.starting = self.progress.starting;
        player.cursor = self.progress.cursor;
        player.seek_target = self.progress.seek_target;
        player.error = self.progress.error;
        player.timings = self.progress.timings;
        match self.scene {
            SceneUpdate::Keep => {}
            SceneUpdate::Clear => player.presentation = None,
            SceneUpdate::Replace(scene) => {
                let parameters = ParameterContext::default();
                for (id, value) in self.parameters {
                    let _ = parameters.insert(id, value);
                }
                player.presentation = Some(Presentation {
                    cursor: self.progress.cursor,
                    scene: Rc::new(RefCell::new(scene.into_scene())),
                    parameters,
                    observation: self.observation,
                    counts: self.counts,
                });
            }
        }
    }

    #[cfg(test)]
    fn into_scene(self) -> Option<PresentationSnapshot> {
        match self.scene {
            SceneUpdate::Replace(scene) => Some(scene),
            SceneUpdate::Keep | SceneUpdate::Clear => None,
        }
    }
}

impl<R: ReplaySource> Worker<R> {
    pub fn spawn(task: Task<R>) -> Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let mail = Arc::new(Mutex::new(Mail::default()));
        let alive = Arc::new(AtomicBool::new(true));
        let worker_mail = mail.clone();
        let worker_alive = alive.clone();
        std::thread::Builder::new()
            .name("ballance-tas-replay".into())
            .spawn(move || {
                struct Running(Arc<AtomicBool>);
                impl Drop for Running {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _running = Running(worker_alive);
                task(Channel {
                    commands: receiver,
                    mail: worker_mail,
                });
            })
            .map_err(|error| Error(format!("Could not start TAS replay: {error}")))?;
        Ok(Self {
            commands,
            mail,
            alive,
            epoch: 0,
            movie_epoch: 0,
        })
    }

    pub fn send(&mut self, action: Action<R>) -> Result<()> {
        let epoch = self.epoch + u64::from(!matches!(action, Action::Speed(_)));
        let movie_epoch = self.movie_epoch
            + u64::from(matches!(
                action,
                Action::Open { .. }
                    | Action::Edit { .. }
                    | Action::Transport(PlaybackAction::Level(_))
            ));
        self.commands
            .send(Command {
                epoch,
                movie_epoch,
                action,
            })
            .map_err(|_| Error("TAS replay worker stopped".into()))?;
        self.epoch = epoch;
        self.movie_epoch = movie_epoch;
        Ok(())
    }

    pub fn poll(&self) -> Option<Mail> {
        let mut mail = self.mail.try_lock().ok()?;
        Some(std::mem::take(&mut *mail))
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl<R> Channel<R> {
    /// Keep the newest snapshot while retaining every event and audio start.
    pub fn publish(
        &self,
        epoch: u64,
        status: Option<Status>,
        mut events: Vec<ReplayEvents>,
        audio: &mut AudioCapture,
    ) {
        if status.is_none() && events.is_empty() {
            return;
        }
        let starts = audio.take_starts();
        let instances = audio.take_instances();
        let mut mailbox = self.mail.lock().unwrap();
        let old = match status {
            Some(mut next) => {
                if matches!(next.scene, SceneUpdate::Keep)
                    && let Some(prev) = mailbox.latest.as_mut()
                    && prev.epoch == next.epoch
                    && !matches!(prev.scene, SceneUpdate::Keep)
                {
                    next.scene = std::mem::replace(&mut prev.scene, SceneUpdate::Keep);
                    next.parameters = std::mem::take(&mut prev.parameters);
                    next.observation = prev.observation.take();
                    next.counts = std::mem::take(&mut prev.counts);
                }
                mailbox.latest.replace(next)
            }
            None => None,
        };
        mailbox.events.append(&mut events);
        if mailbox.audio.epoch != epoch {
            mailbox.audio = Audio {
                epoch,
                ..Audio::default()
            };
        }
        mailbox.audio.starts.extend(starts);
        mailbox.audio.instances.extend(instances);
        // Drop a superseded scene outside the mailbox.
        drop(mailbox);
        drop(old);
    }
}

#[cfg(test)]
impl<R: ReplaySource> Worker<R> {
    pub fn spawn_fixture(factory: impl FnOnce() -> Player<R> + Send + 'static) -> Result<Self> {
        Self::spawn(Box::new(|channel| run_fixture(factory(), channel)))
    }
}

#[cfg(test)]
fn transport<R: ReplaySource>(player: &mut Player<R>, action: Action<R>) -> Result<()> {
    match action {
        Action::Open { level, movie } => {
            player.stop();
            player.level = level;
            player.movie = movie;
        }
        Action::Edit {
            movie,
            first_change,
            target,
        } => {
            player.movie = Some(movie);
            if first_change < player.cursor {
                player.restart(false)?;
            }
            player.pause();
            if target != player.cursor {
                player.seek(target)?;
            }
        }
        Action::Speed(speed) => player.speed = speed,
        Action::Transport(action) => match action {
            PlaybackAction::Level(level) => {
                player.stop();
                player.level = level;
            }
            PlaybackAction::Start
                if !player.has_simulation() || player.ended() || player.error.is_some() =>
            {
                player.restart(true)?;
            }
            PlaybackAction::Start => player.playing = true,
            PlaybackAction::Pause => player.pause(),
            PlaybackAction::Step => player.queue_step()?,
            PlaybackAction::Restart => player.restart(false)?,
            PlaybackAction::Seek(target) => player.seek(target)?,
            PlaybackAction::Home => {}
        },
    }
    Ok(())
}

#[cfg(test)]
fn run_fixture<R: ReplaySource>(mut player: Player<R>, channel: Channel<R>) {
    use std::{
        sync::mpsc::RecvTimeoutError,
        time::{Duration, Instant},
    };
    let commands = &channel.commands;
    let mut last_update = Instant::now();
    let mut last_snapshot = last_update;
    let mut epoch = 0;
    let mut movie_epoch = 0;
    loop {
        let command = match player.replay_wait() {
            Some(wait) => match commands.recv_timeout(wait.saturating_sub(last_update.elapsed())) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => break,
            },
        };
        let mut publish = false;
        let mut transport_changed = false;
        for command in command.into_iter().chain(commands.try_iter()) {
            publish = true;
            transport_changed |= !matches!(command.action, Action::Speed(_));
            epoch = command.epoch;
            movie_epoch = command.movie_epoch;
            if let Err(error) = transport(&mut player, command.action) {
                player.fail(error.to_string());
            }
        }

        let now = Instant::now();
        let host_ms = if transport_changed {
            0.
        } else {
            (now - last_update).as_secs_f64() * 1000.
        };
        last_update = now;
        let mut events = Vec::new();
        player.update_observed(
            host_ms,
            &Default::default(),
            Duration::from_millis(4),
            |cursor, o| {
                if !o.events.is_empty() {
                    events.push(ReplayEvents {
                        movie_epoch,
                        cursor,
                        events: o.events.clone(),
                    });
                }
            },
        );

        // Snapshots are bounded independently of the input rate. An idle or
        // completed seek publishes the exact last input, even between intervals.
        let status = if publish
            || !player.needs_update()
            || last_snapshot.elapsed() >= Duration::from_secs_f64(1. / 120.)
        {
            last_snapshot = Instant::now();
            Some(Status::capture(
                epoch,
                Progress {
                    playing: player.playing,
                    starting: player.starting,
                    stepping: player.stepping(),
                    cursor: player.cursor,
                    seek_target: player.seek_target,
                    error: player.error.clone(),
                    timings: player.timings.clone(),
                },
                player.fixture_simulation(),
            ))
        } else {
            None
        };
        channel.publish(epoch, status, events, &mut player.audio);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording;
    use ballance_core::{input::InputFrame, physics::DeltaTime};
    use std::time::{Duration, Instant};

    #[test]
    fn coalesced_level_snapshots_preserve_checkpoint_and_pause_events() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let (pack, config) = ballance_core::resources::load(&root, b"..").unwrap();
        let mut movie = TestRecording::decode(include_bytes!(
            "../../../fixtures/tas/HS01_37c3b04d633b.tas"
        ))
        .unwrap();
        movie.0.truncate(11330);
        let tail_start = movie.0.len();
        for frame in 0..400 {
            let mut input = InputFrame {
                delta: DeltaTime::from_hz(240.).unwrap(),
                state: Default::default(),
            };
            input.state.keyboard.set(1, matches!(frame, 1 | 190), false);
            movie.0.push(input);
        }
        let target = movie.frame_count();
        let expected = movie.input_at(target - 1).unwrap();
        let mut worker = Worker::spawn_fixture(move || {
            Player::new(pack, config)
                .with_replay_skip_opening()
                .unwrap()
        })
        .unwrap();
        worker
            .send(Action::Open {
                level: 1,
                movie: Some(movie),
            })
            .unwrap();
        worker
            .send(Action::Transport(PlaybackAction::Seek(target)))
            .unwrap();

        let timeout = if cfg!(debug_assertions) {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(60)
        };
        let deadline = Instant::now() + timeout;
        let mut last_cursor = 0;
        loop {
            if let Ok(mail) = worker.mail.try_lock()
                && let Some(status) = &mail.latest
            {
                assert!(
                    status.progress.error.is_none(),
                    "{:?}",
                    status.progress.error
                );
                last_cursor = status.progress.cursor;
                if status.progress.cursor == target && status.progress.seek_target.is_none() {
                    break;
                }
            }
            assert!(worker.alive(), "TAS worker exited");
            assert!(
                Instant::now() < deadline,
                "worker did not reach requested frame {target} within {timeout:?} (last cursor: {last_cursor})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let mail = worker.poll().unwrap();
        let mut last = 0;
        let mut checkpoint = None;
        let mut pause = None;
        let mut resume = None;
        for row in mail.events {
            assert_eq!(row.movie_epoch, worker.movie_epoch);
            assert!(row.cursor >= last);
            last = row.cursor;
            for event in row.events {
                match event.name.as_str() {
                    "OnPostCheckpointReached" => checkpoint = Some(row.cursor),
                    "OnPauseLevel" => pause = Some(row.cursor),
                    "OnUnpauseLevel" => resume = Some(row.cursor),
                    _ => {}
                }
            }
        }
        assert!(checkpoint.is_some_and(|at| at <= tail_start));
        let pause = pause.expect("missing game pause event");
        let resume = resume.expect("missing game resume event");
        assert!(tail_start < pause && pause < resume && resume <= target);
        let status = mail.latest.unwrap();
        let observation = status.observation.clone().unwrap();
        let scene = status.into_scene().unwrap();
        let camera = scene.environment["active_camera"]
            .object_id()
            .unwrap()
            .unwrap();
        assert!(scene.object(camera).unwrap().matrix.is_some());
        assert!(scene.resources.contains_key("Level_01"));
        assert_eq!(observation.delta, expected.delta);
        assert_eq!(observation.input, Some(expected.state));
    }

    #[test]
    fn progress_status_preserves_presentation_and_coalescing_keeps_scene_update() {
        let pack = ballance_core::resources::ResourcePack::empty_native(["test"]);
        let config = ballance_core::SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        };
        let sim = ballance_core::Simulation::new(pack.clone(), config.clone()).unwrap();
        let mut player = Player::<TestRecording>::new(pack, config);

        let initial = Status::capture(
            1,
            Progress {
                playing: false,
                starting: false,
                stepping: false,
                cursor: 100,
                seek_target: None,
                error: None,
                timings: UpdateTimings::default(),
            },
            Some(&sim),
        );
        assert!(initial.replaces_scene());
        initial.apply(&mut player);
        let original_scene = player.presentation_scene().expect("initial scene");

        // Progress-only update during rewind must NOT clear or replace presentation.
        let seeking = Status::capture_progress(
            2,
            Progress {
                playing: false,
                starting: false,
                stepping: false,
                cursor: 64,
                seek_target: Some(90),
                error: None,
                timings: UpdateTimings::default(),
            },
        );
        assert!(!seeking.replaces_scene());
        seeking.apply(&mut player);
        assert_eq!(player.cursor, 64);
        assert_eq!(player.presented_cursor(), 100);
        assert_eq!(player.seek_target, Some(90));
        let kept_scene = player.presentation_scene().expect("kept scene");
        assert!(std::rc::Rc::ptr_eq(&original_scene, &kept_scene));

        // Coalescing a same-epoch progress status after a full scene capture preserves the scene.
        let (_tx, rx) = mpsc::channel::<Command<TestRecording>>();
        let channel = Channel {
            commands: rx,
            mail: Arc::new(Mutex::new(Mail::default())),
        };
        let mut audio = AudioCapture::default();
        channel.publish(
            3,
            Some(Status::capture(
                3,
                Progress {
                    playing: false,
                    starting: false,
                    stepping: false,
                    cursor: 90,
                    seek_target: None,
                    error: None,
                    timings: UpdateTimings::default(),
                },
                Some(&sim),
            )),
            Vec::new(),
            &mut audio,
        );
        channel.publish(
            3,
            Some(Status::capture_progress(
                3,
                Progress {
                    playing: false,
                    starting: false,
                    stepping: false,
                    cursor: 90,
                    seek_target: None,
                    error: None,
                    timings: UpdateTimings::default(),
                },
            )),
            Vec::new(),
            &mut audio,
        );
        let latest = channel.mail.lock().unwrap().latest.take().unwrap();
        assert!(latest.replaces_scene());
        assert!(latest.into_scene().is_some());
    }
}
