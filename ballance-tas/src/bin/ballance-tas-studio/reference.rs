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

pub(super) const MAX_OFFSET_SECS: f64 = 3600.0;
const OFFSET_EPSILON_MS: f64 = 0.05;

pub(super) fn format_offset_secs(offset_secs: f64) -> String {
    if !offset_secs.is_finite() || offset_secs.abs() < 0.0005 {
        "+0.000s".into()
    } else {
        format!("{offset_secs:+.3}s")
    }
}

pub(super) fn parse_offset_secs(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let secs = if let Some(ms) = lower.strip_suffix("ms") {
        ms.trim().parse::<f64>().ok()? * 0.001
    } else if let Some(s) = lower.strip_suffix('s') {
        s.trim().parse::<f64>().ok()?
    } else {
        lower.parse::<f64>().ok()?
    };
    if !secs.is_finite() {
        return None;
    }
    Some(secs.clamp(-MAX_OFFSET_SECS, MAX_OFFSET_SECS))
}

fn dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

pub(super) struct ReferenceTrack {
    pub(super) path: Option<PathBuf>,
    pub(super) canonical: Option<PathBuf>,
    pub(super) name: String,
    pub(super) movie: Option<Recording>,
    pub(super) alpha: f32,
    pub(super) offset_ms: f64,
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
            offset_ms: 0.0,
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

    pub(super) fn has_samples(&self) -> bool {
        !self.samples.is_empty()
    }

    pub(super) fn offset_secs(&self) -> f64 {
        self.offset_ms * 0.001
    }

    pub(super) fn has_offset(&self) -> bool {
        self.offset_ms.abs() >= OFFSET_EPSILON_MS
    }

    pub(super) fn set_offset_ms(&mut self, offset_ms: f64) {
        if !offset_ms.is_finite() {
            return;
        }
        let max_ms = MAX_OFFSET_SECS * 1000.0;
        let clamped = offset_ms.clamp(-max_ms, max_ms);
        self.offset_ms = if clamped.abs() < OFFSET_EPSILON_MS {
            0.0
        } else {
            clamped
        };
    }

    pub(super) fn align_offset_to_position(
        &self,
        active_ms: f64,
        position: [f32; 3],
    ) -> Option<f64> {
        if !active_ms.is_finite() || self.samples.is_empty() {
            return None;
        }
        let min_dist_sq = self
            .samples
            .iter()
            .map(|s| dist_sq(s.position, position))
            .fold(f32::INFINITY, f32::min);
        if !min_dist_sq.is_finite() {
            return None;
        }
        // When a track passes through the same 3D spot multiple times, prefer the pass
        // closest in time to the currently displayed reference timestamp.
        let threshold = min_dist_sq.sqrt() + 0.15;
        let threshold_sq = threshold * threshold;
        let current_ref_ms = active_ms + self.offset_ms;
        let best = self
            .samples
            .iter()
            .filter(|s| dist_sq(s.position, position) <= threshold_sq)
            .min_by(|a, b| {
                let dt_a = (a.time_ms - current_ref_ms).abs();
                let dt_b = (b.time_ms - current_ref_ms).abs();
                dt_a.total_cmp(&dt_b)
                    .then_with(|| dist_sq(a.position, position).total_cmp(&dist_sq(b.position, position)))
            })?;
        let offset = (best.time_ms - active_ms).round();
        let max_ms = MAX_OFFSET_SECS * 1000.0;
        Some(offset.clamp(-max_ms, max_ms))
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
        self.offset_ms = 0.0;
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
        self.offset_ms = 0.0;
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
                let mut player = Player::new(pack, config)
                    .with_gameplay_runtime(runtime)
                    .without_keyframe_cache();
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
                let mut last_kind_id = 0u8;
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
                                    let mut kind_id = encode_kind(
                                        level_state.and_then(|l| l.ball_kind.as_deref()),
                                    );
                                    if kind_id != 0 {
                                        last_kind_id = kind_id;
                                    } else {
                                        kind_id = last_kind_id;
                                    }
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
        let time_ms = time_ms + self.offset_ms;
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
        let world_matrix =
            interpolate_world_matrix(prev.world_matrix, next.world_matrix, position, t);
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

fn interpolate_world_matrix(
    a: [[f32; 4]; 4],
    b: [[f32; 4]; 4],
    position: [f32; 3],
    t: f32,
) -> [[f32; 4]; 4] {
    use ballance_client::gui::bevy::math::{Mat3, Mat4, Quat, Vec3};
    let decompose = |m: [[f32; 4]; 4]| -> Option<(Vec3, Quat)> {
        let mat = Mat4::from_cols_array_2d(&m);
        let x = mat.x_axis.truncate();
        let y = mat.y_axis.truncate();
        let z = mat.z_axis.truncate();
        let sx = x.length();
        let sy = y.length();
        let sz = z.length();
        if sx < 1e-6 || sy < 1e-6 || sz < 1e-6 {
            return None;
        }
        let basis = Mat3::from_cols(x / sx, y / sy, z / sz);
        if basis.determinant() <= 0.0 {
            return None;
        }
        Some((Vec3::new(sx, sy, sz), Quat::from_mat3(&basis).normalize()))
    };
    if let (Some((sa, qa)), Some((sb, qb))) = (decompose(a), decompose(b)) {
        let s = sa.lerp(sb, t);
        let q = qa.slerp(qb, t);
        let rot = Mat3::from_quat(q);
        let mut out = Mat4::from_cols(
            (rot.x_axis * s.x).extend(0.),
            (rot.y_axis * s.y).extend(0.),
            (rot.z_axis * s.z).extend(0.),
            Vec3::from_array(position).extend(1.),
        )
        .to_cols_array_2d();
        out[3] = [position[0], position[1], position[2], 1.];
        return out;
    }
    let mut out = if t < 0.5 { a } else { b };
    out[3][0] = position[0];
    out[3][1] = position[1];
    out[3][2] = position[2];
    out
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

    #[test]
    fn reference_offset_shifts_samples_speeds_and_aligns_to_position() {
        let mut reference = ReferenceTrack::default();
        for (time_ms, x, speed) in [
            (10.0, 0.0_f32, 1.0_f32),
            (20.0, 10.0, 3.0),
            (30.0, 20.0, 5.0),
            // Loop back over x=10.0 later in the recording to test tie-breaking.
            (100.0, 10.0, 9.0),
        ] {
            reference.samples.push(RefSample {
                time_ms,
                world_matrix: [[0.; 4]; 4],
                position: [x, 0., 0.],
                speed,
                kind_id: 1,
            });
        }

        // Positive offset advances reference sampling forward.
        reference.set_offset_ms(10.0);
        assert_eq!(reference.sample_at_time(10.0).unwrap().position, [10., 0., 0.]);
        assert_eq!(reference.speeds_for_times(&[10.0, 20.0]), [3.0, 5.0]);

        // Negative offset shifts backward and clamps at start.
        reference.set_offset_ms(-15.0);
        assert_eq!(reference.sample_at_time(10.0).unwrap().position, [0., 0., 0.]);
        assert_eq!(reference.sample_at_time(35.0).unwrap().position, [10., 0., 0.]);

        // Align chooses the pass closest to current shifted time when positions tie.
        reference.set_offset_ms(0.0);
        assert_eq!(reference.align_offset_to_position(15.0, [10.0, 0., 0.]), Some(5.0));
        reference.set_offset_ms(80.0);
        assert_eq!(reference.align_offset_to_position(15.0, [10.0, 0., 0.]), Some(85.0));

        // Parsing & formatting edge cases.
        assert_eq!(parse_offset_secs("+1.25"), Some(1.25));
        assert_eq!(parse_offset_secs("-0.5s"), Some(-0.5));
        assert_eq!(parse_offset_secs("250ms"), Some(0.25));
        assert_eq!(parse_offset_secs(" -40 MS "), Some(-0.04));
        assert_eq!(parse_offset_secs("nope"), None);
        assert_eq!(format_offset_secs(-0.0001), "+0.000s");
        assert_eq!(format_offset_secs(1.25), "+1.250s");
        assert_eq!(format_offset_secs(-0.05), "-0.050s");

        reference.clear();
        assert_eq!(reference.offset_ms, 0.0);
    }

    #[test]
    fn sample_at_time_slerps_rotation_smoothly_without_snapping() {
        use ballance_client::gui::bevy::math::{Mat4, Quat, Vec3};

        let mut reference = ReferenceTrack::default();
        let m0 = Mat4::from_rotation_translation(Quat::IDENTITY, Vec3::new(0., 0., 0.))
            .to_cols_array_2d();
        let m1 = Mat4::from_rotation_translation(
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::new(10., 0., 0.),
        )
        .to_cols_array_2d();
        reference.samples.push(RefSample {
            time_ms: 0.0,
            world_matrix: m0,
            position: [0., 0., 0.],
            speed: 1.0,
            kind_id: 1,
        });
        reference.samples.push(RefSample {
            time_ms: 10.0,
            world_matrix: m1,
            position: [10., 0., 0.],
            speed: 1.0,
            kind_id: 1,
        });

        for (time_ms, expected_angle, expected_x) in [
            (2.5, std::f32::consts::FRAC_PI_8, 2.5),
            (5.0, std::f32::consts::FRAC_PI_4, 5.0),
            (7.5, 3.0 * std::f32::consts::FRAC_PI_8, 7.5),
        ] {
            let sample = reference.sample_at_time(time_ms).unwrap();
            assert!((sample.position[0] - expected_x).abs() < 1e-4);
            let mat = Mat4::from_cols_array_2d(&sample.world_matrix);
            let (_, rot, _) = mat.to_scale_rotation_translation();
            let expected = Quat::from_rotation_y(expected_angle);
            assert!(
                rot.angle_between(expected) < 1e-3,
                "angle mismatch at {time_ms}ms: got {:?}, expected {:?}",
                rot,
                expected
            );
        }
    }
}
