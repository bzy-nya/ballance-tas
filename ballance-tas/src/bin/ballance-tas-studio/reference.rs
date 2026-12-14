//! Background simulation and time-synced ghost sampling for a Reference TAS recording.
use super::timeline::ActiveClock;
use ballance_tas::{
    player::{Player, Step},
    replay::startup_inputs,
    tas::Recording,
};
use ballance_client::gui::GhostBall;
use ballance_core::{SimulationConfig, resources::ResourcePack, runtime::GameplayRuntime};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Clone, Copy)]
pub(super) struct RefSample {
    pub(super) time_ms: f64,
    pub(super) world_matrix: [[f32; 4]; 4],
    pub(super) position: [f32; 3],
    pub(super) speed: f32,
    pub(super) kind_id: u8,
}

impl RefSample {
    pub(super) fn kind_name(self) -> Option<&'static str> {
        match self.kind_id {
            1 => Some("Ball_Wood"),
            2 => Some("Ball_Stone"),
            3 => Some("Ball_Paper"),
            _ => None,
        }
    }

    pub(super) fn to_ghost_ball(self, alpha: f32) -> GhostBall {
        GhostBall {
            world_matrix: self.world_matrix,
            kind: self.kind_name().map(str::to_owned),
            alpha,
        }
    }
}

fn encode_kind(kind: Option<&str>) -> u8 {
    let Some(kind) = kind else {
        return 0;
    };
    let lower = kind.to_ascii_lowercase();
    if lower.contains("wood") {
        1
    } else if lower.contains("stone") {
        2
    } else if lower.contains("paper") {
        3
    } else {
        0
    }
}

enum RefMessage {
    Batch { epoch: u64, samples: Vec<RefSample> },
    Done { epoch: u64, samples: Vec<RefSample> },
}

pub(super) struct ReferenceTrack {
    pub(super) path: Option<PathBuf>,
    pub(super) canonical: Option<PathBuf>,
    pub(super) name: String,
    pub(super) movie: Option<Recording>,
    pub(super) alpha: f32,
    samples: Vec<RefSample>,
    epoch: u64,
    cancel: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<RefMessage>>,
    scanning: bool,
}

impl Default for ReferenceTrack {
    fn default() -> Self {
        Self {
            path: None,
            canonical: None,
            name: String::new(),
            movie: None,
            alpha: 0.45,
            samples: Vec::new(),
            epoch: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            scanning: false,
        }
    }
}

impl ReferenceTrack {
    pub(super) fn is_active(&self) -> bool {
        self.movie.is_some()
    }

    pub(super) fn is_scanning(&self) -> bool {
        self.scanning
    }

    pub(super) fn matches_path(&self, path: &Path, canonical: Option<&PathBuf>) -> bool {
        if self.path.as_deref() == Some(path) {
            return true;
        }
        if let (Some(current), Some(candidate)) = (self.canonical.as_ref(), canonical) {
            return current == candidate;
        }
        false
    }

    pub(super) fn clear(&mut self) {
        self.cancel_scan();
        self.path = None;
        self.canonical = None;
        self.name.clear();
        self.movie = None;
        self.samples.clear();
    }

    pub(super) fn cancel_scan(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch = self.epoch.wrapping_add(1);
        self.rx = None;
        self.scanning = false;
    }

    pub(super) fn set_recording(&mut self, path: PathBuf, movie: Recording) {
        self.cancel_scan();
        self.canonical = std::fs::canonicalize(&path).ok();
        self.name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        self.path = Some(path);
        self.movie = Some(movie);
        self.samples.clear();
    }

    pub(super) fn rescan(
        &mut self,
        pack: ResourcePack,
        config: SimulationConfig,
        runtime: GameplayRuntime,
        level: u8,
    ) {
        let Some(movie) = self.movie.clone() else {
            return;
        };
        self.cancel_scan();
        self.samples.clear();
        let epoch = self.epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.scanning = true;

        std::thread::Builder::new()
            .name("tas-ref-scan".into())
            .spawn(move || {
                let config = if runtime == GameplayRuntime::Rules {
                    config.with_headless_search()
                } else {
                    config
                };
                let count = movie.frames().len();
                let mut player = Player::new(pack, config).with_gameplay_runtime(runtime);
                player.level = level;
                player.movie = Some(movie);
                if player.seek(count).is_err() {
                    let _ = tx.send(RefMessage::Done {
                        epoch,
                        samples: Vec::new(),
                    });
                    return;
                }
                let mut startup = startup_inputs();
                let mut clock = ActiveClock::default();
                let mut batch = Vec::with_capacity(512);
                while player.needs_update() && !cancel.load(Ordering::Relaxed) {
                    player.advance(
                        0.,
                        Duration::from_millis(8),
                        || startup.next().map(|input| input.delta),
                        Some(|step: Step<'_>| {
                            if step.completed_input.is_some()
                                && let Some(o) = step.simulation.observation()
                            {
                                if let Some(time_ms) = clock.advance(step.delta_ms, &o.events)
                                    && let Some(ball) = &o.ball
                                {
                                    let level_state =
                                        o.world.as_ref().and_then(|w| w.level.as_ref());
                                    let kind_id = encode_kind(
                                        level_state.and_then(|l| l.ball_kind.as_deref()),
                                    );
                                    let mut world_matrix = level_state
                                        .and_then(|l| l.ball_entity)
                                        .and_then(|id| {
                                            step.simulation
                                                .runtime_state()
                                                .scene()
                                                .borrow()
                                                .matrix(id)
                                                .ok()
                                        })
                                        .unwrap_or_else(|| {
                                            let [x, y, z] = ball.position;
                                            [
                                                [1., 0., 0., 0.],
                                                [0., 1., 0., 0.],
                                                [0., 0., 1., 0.],
                                                [x, y, z, 1.],
                                            ]
                                        });
                                    // Keep position exact from observation.
                                    world_matrix[3][0] = ball.position[0];
                                    world_matrix[3][1] = ball.position[1];
                                    world_matrix[3][2] = ball.position[2];
                                    let [vx, vy, vz] = ball.velocity;
                                    let speed = (vx * vx + vy * vy + vz * vz).sqrt();
                                    batch.push(RefSample {
                                        time_ms,
                                        world_matrix,
                                        position: ball.position,
                                        speed,
                                        kind_id,
                                    });
                                }
                            }
                        }),
                    );
                    if !batch.is_empty() {
                        let samples = std::mem::take(&mut batch);
                        if tx.send(RefMessage::Batch { epoch, samples }).is_err() {
                            return;
                        }
                    }
                }
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(RefMessage::Done {
                        epoch,
                        samples: batch,
                    });
                }
            })
            .ok();
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        let mut updated = false;
        loop {
            match rx.try_recv() {
                Ok(RefMessage::Batch { epoch, samples }) if epoch == self.epoch => {
                    self.samples.extend(samples);
                    updated = true;
                }
                Ok(RefMessage::Done { epoch, samples }) if epoch == self.epoch => {
                    self.samples.extend(samples);
                    self.scanning = false;
                    self.rx = None;
                    return true;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.scanning = false;
                    self.rx = None;
                    break;
                }
            }
        }
        updated
    }

    pub(super) fn sample_at_time(&self, time_ms: f64) -> Option<RefSample> {
        if !time_ms.is_finite() || self.samples.is_empty() {
            return None;
        }
        let idx = self.samples.partition_point(|s| s.time_ms < time_ms);
        let Some(&next) = self.samples.get(idx) else {
            // A partial scan has no reliable position at this time yet.
            return (!self.scanning).then(|| self.samples[idx - 1]);
        };
        if idx == 0 || time_ms == next.time_ms {
            return Some(next);
        }
        let prev = self.samples[idx - 1];
        let span = next.time_ms - prev.time_ms;
        if span <= 1e-6 {
            return Some(next);
        }
        let t = ((time_ms - prev.time_ms) / span).clamp(0., 1.) as f32;
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        let position = [
            lerp(prev.position[0], next.position[0]),
            lerp(prev.position[1], next.position[1]),
            lerp(prev.position[2], next.position[2]),
        ];
        let mut world_matrix = if t < 0.5 {
            prev.world_matrix
        } else {
            next.world_matrix
        };
        world_matrix[3][0] = position[0];
        world_matrix[3][1] = position[1];
        world_matrix[3][2] = position[2];
        Some(RefSample {
            time_ms,
            world_matrix,
            position,
            speed: lerp(prev.speed, next.speed),
            kind_id: if t < 0.5 { prev.kind_id } else { next.kind_id },
        })
    }

    pub(super) fn speeds_for_times(&self, times_ms: &[f64]) -> Vec<f32> {
        // A partial window would draw missing samples as zero speed.
        times_ms
            .iter()
            .map(|&t| self.sample_at_time(t).map(|s| s.speed))
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_skips_its_own_pause_and_holds_during_a_primary_pause() {
        let mut reference = ReferenceTrack::default();
        let mut clock = ActiveClock::default();
        for (ms, event, speed) in [
            (4., None, 2.),
            (20., Some("OnPauseLevel"), 0.),
            (30., None, 0.),
            (8., Some("OnUnpauseLevel"), 6.),
        ] {
            let event = event.map(|name| ballance_core::observation::GameEvent {
                name: name.into(),
                data: String::new(),
            });
            if let Some(time_ms) = clock.advance(ms, event.as_slice()) {
                reference.samples.push(RefSample {
                    time_ms,
                    world_matrix: [[0.; 4]; 4],
                    position: [speed, 0., 0.],
                    speed,
                    kind_id: 1,
                });
            }
        }
        assert_eq!(reference.samples.len(), 2);
        assert_eq!(reference.sample_at_time(8.).unwrap().position, [4., 0., 0.]);
        assert_eq!(
            reference.speeds_for_times(&[4., 8., 8., 8., 12.]),
            [2., 4., 4., 4., 6.]
        );
        reference.scanning = true;
        assert!(reference.sample_at_time(13.).is_none());
    }
}
