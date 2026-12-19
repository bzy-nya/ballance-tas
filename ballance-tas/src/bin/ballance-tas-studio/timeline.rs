use super::{egui, widgets};
use ballance_tas::{
    player::{Player, Step},
    replay::startup_inputs,
    tas::{Buttons, Recording, TasFrame},
};
use ballance_core::{
    SimulationConfig,
    observation::{GameEvent, LevelPhase, Observation},
    resources::ResourcePack,
    runtime::GameplayRuntime,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const INPUT_BAR: egui::Color32 = egui::Color32::from_rgb(63, 156, 141);
const CHECKPOINT: egui::Color32 = egui::Color32::from_rgb(255, 200, 92);
const PAUSED: egui::Color32 = egui::Color32::from_rgb(184, 151, 249);
const FINISH: egui::Color32 = egui::Color32::from_rgb(86, 227, 159);
const DEATH: egui::Color32 = egui::Color32::from_rgb(245, 114, 108);
const EXTRA_POINT: egui::Color32 = egui::Color32::from_rgb(198, 232, 92);
const EXTRA_LIFE: egui::Color32 = egui::Color32::from_rgb(255, 138, 194);
const TRAFO: egui::Color32 = egui::Color32::from_rgb(104, 186, 255);
const RESET: egui::Color32 = egui::Color32::from_rgb(242, 152, 86);
const FPS_SWITCH: egui::Color32 = egui::Color32::from_rgb(156, 182, 206);

/// Coalesce shattered Extra Point crystal pieces onto the crystal's initial hit frame,
/// while keeping distinct crystal hits (`>= 95` pts) separate unless simultaneous (`<= 50 ms`).
const PIECE_BURST_GAP_MS: f64 = 1_200.0;
const INSTANT_SCORE_COALESCE_MS: f64 = 50.0;
const CRYSTAL_HIT_THRESHOLD: i32 = 95;
const MAX_DISPLAYED_FPS_SWITCHES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BallKind {
    Wood,
    Stone,
    Paper,
}

impl BallKind {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "Ball_Wood" => Some(Self::Wood),
            "Ball_Stone" => Some(Self::Stone),
            "Ball_Paper" => Some(Self::Paper),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Wood => "Wood",
            Self::Stone => "Stone",
            Self::Paper => "Paper",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BallChange {
    from: BallKind,
    to: BallKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeathEvent {
    game_over: bool,
    lives_left: Option<i32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marker {
    checkpoint: bool,
    paused: Option<bool>,
    finish: bool,
    reset: bool,
    death: Option<DeathEvent>,
    score_gain: i32,
    life_gain: i32,
    ball_change: Option<BallChange>,
}

impl Marker {
    fn from_events(events: &[GameEvent]) -> Self {
        Self {
            checkpoint: events.iter().any(|e| e.name == "OnPostCheckpointReached"),
            paused: pause_change(events),
            finish: events.iter().any(|e| e.name == "OnLevelFinish"),
            reset: events.iter().any(|e| e.name == "OnPostResetLevel"),
            death: events.iter().any(|e| e.name == "OnGameOver").then_some(
                DeathEvent {
                    game_over: true,
                    lives_left: Some(0),
                },
            ),
            score_gain: 0,
            life_gain: 0,
            ball_change: None,
        }
    }

    fn is_empty(self) -> bool {
        !self.checkpoint
            && self.paused.is_none()
            && !self.finish
            && !self.reset
            && self.death.is_none()
            && self.score_gain <= 0
            && self.life_gain <= 0
            && self.ball_change.is_none()
    }

    fn merge(&mut self, other: Self) {
        self.checkpoint |= other.checkpoint;
        if other.paused.is_some() {
            self.paused = other.paused;
        }
        self.finish |= other.finish;
        self.reset |= other.reset;
        if let Some(death) = other.death {
            self.death = Some(match self.death {
                Some(existing) => DeathEvent {
                    game_over: existing.game_over || death.game_over,
                    lives_left: death.lives_left.or(existing.lives_left),
                },
                None => death,
            });
        }
        self.score_gain = self.score_gain.max(other.score_gain);
        self.life_gain = self.life_gain.max(other.life_gain);
        if other.ball_change.is_some() {
            self.ball_change = other.ball_change;
        }
    }
}

/// Stateful per-scan detector turning frame-by-frame observations into discrete gameplay markers.
#[derive(Default)]
struct EventTracker {
    in_play: bool,
    finished: bool,
    respawning: bool,
    game_over_marked: bool,
    pending_fall: Option<usize>,
    /// Active Extra Point crystal burst `(anchor_cursor, last_active_ms, total_gain)`.
    score_burst: Option<(usize, f64, i32)>,
    prev_score: Option<i32>,
    prev_lives: Option<i32>,
    prev_ball: Option<BallKind>,
}

impl EventTracker {
    fn step(&mut self, cursor: usize, active_ms: f64, obs: &Observation) -> Vec<(usize, Marker)> {
        let mut emitted: Vec<(usize, Marker)> = Vec::new();
        let push = |out: &mut Vec<(usize, Marker)>, frame: usize, marker: Marker| {
            if marker.is_empty() {
                return;
            }
            if let Some((_, existing)) = out.iter_mut().find(|(f, _)| *f == frame) {
                existing.merge(marker);
            } else {
                out.push((frame, marker));
            }
        };

        let events = &obs.events;
        let level = obs.world.as_ref().and_then(|w| w.level.as_ref());
        let cur_ball = level
            .and_then(|l| l.ball_kind.as_deref())
            .and_then(BallKind::from_name);

        let has_checkpoint = events.iter().any(|e| e.name == "OnPostCheckpointReached");
        let paused = pause_change(events);
        let has_start = events.iter().any(|e| e.name == "OnStartLevel");
        let has_pre_reset = events.iter().any(|e| e.name == "OnPreResetLevel");
        let has_post_reset = events.iter().any(|e| e.name == "OnPostResetLevel");
        let has_exit = events.iter().any(|e| {
            matches!(
                e.name.as_str(),
                "OnPreExitLevel" | "OnPostExitLevel" | "OnPreNextLevel" | "OnPostNextLevel"
            )
        });
        let has_counter_active = events.iter().any(|e| e.name == "OnCounterActive");
        let has_counter_inactive = events.iter().any(|e| e.name == "OnCounterInactive");
        let has_finish = events.iter().any(|e| e.name == "OnLevelFinish")
            || (!self.finished && level.is_some_and(|l| l.phase == Some(LevelPhase::Finished)));
        let has_game_over = events.iter().any(|e| e.name == "OnGameOver");
        let has_dead = events.iter().any(|e| e.name == "OnDead")
            || level.is_some_and(|l| l.phase == Some(LevelPhase::Dead));

        let mut current = Marker {
            checkpoint: has_checkpoint,
            paused,
            finish: has_finish && !self.finished,
            reset: has_post_reset,
            ..Marker::default()
        };

        if has_pre_reset || has_post_reset || has_exit {
            self.in_play = false;
            self.finished = false;
            self.respawning = false;
            self.game_over_marked = false;
            self.pending_fall = None;
            self.score_burst = None;
            if let Some(level) = level {
                self.prev_score = Some(level.score);
                self.prev_lives = Some(level.lives);
                if cur_ball.is_some() {
                    self.prev_ball = cur_ball;
                }
            }
            push(&mut emitted, cursor, current);
            return emitted;
        }

        if has_start {
            self.finished = false;
            self.respawning = false;
            self.game_over_marked = false;
            self.pending_fall = None;
            self.score_burst = None;
        }

        if has_finish && !self.finished {
            self.finished = true;
            self.pending_fall = None;
        }

        if has_counter_active {
            self.in_play = true;
            self.respawning = false;
            self.pending_fall = None;
            self.game_over_marked = false;
            if cur_ball.is_some() {
                self.prev_ball = cur_ball;
            }
        }

        if has_counter_inactive
            && self.in_play
            && !self.finished
            && !self.respawning
            && !self.game_over_marked
        {
            self.pending_fall.get_or_insert(cursor);
        }

        if (has_game_over || has_dead) && !self.game_over_marked && !self.finished {
            self.game_over_marked = true;
            let fall_cursor = self.pending_fall.take().unwrap_or(cursor);
            let death = DeathEvent {
                game_over: true,
                lives_left: Some(0),
            };
            if fall_cursor == cursor {
                current.death = Some(death);
            } else {
                push(
                    &mut emitted,
                    fall_cursor,
                    Marker {
                        death: Some(death),
                        ..Marker::default()
                    },
                );
            }
        }

        if let Some(level) = level {
            if !self.in_play {
                let had_baseline = self.prev_score.is_some() && self.prev_lives.is_some();
                self.prev_score = Some(level.score);
                self.prev_lives = Some(level.lives);
                if cur_ball.is_some() {
                    self.prev_ball = cur_ball;
                }
                // Fallback for custom levels that do not emit `OnCounterActive`.
                if had_baseline
                    && !self.finished
                    && obs.ball.is_some()
                    && level.phase == Some(LevelPhase::Playing)
                {
                    self.in_play = true;
                }
            } else if !self.finished {
                if let Some(prev_lives) = self.prev_lives {
                    if level.lives > prev_lives {
                        current.life_gain = level.lives - prev_lives;
                    } else if level.lives < prev_lives {
                        self.respawning = true;
                        let fall_cursor = self.pending_fall.take().unwrap_or(cursor);
                        let death = DeathEvent {
                            game_over: false,
                            lives_left: Some(level.lives.max(0)),
                        };
                        if fall_cursor == cursor {
                            current.death = Some(death);
                        } else {
                            push(
                                &mut emitted,
                                fall_cursor,
                                Marker {
                                    death: Some(death),
                                    ..Marker::default()
                                },
                            );
                        }
                    }
                }
                self.prev_lives = Some(level.lives);

                if let Some(prev_score) = self.prev_score
                    && level.score > prev_score
                {
                    let delta = level.score - prev_score;
                    let coalesce = self.score_burst.is_some_and(|(_, last_ms, _)| {
                        let gap = active_ms - last_ms;
                        gap <= INSTANT_SCORE_COALESCE_MS
                            || (delta < CRYSTAL_HIT_THRESHOLD && gap <= PIECE_BURST_GAP_MS)
                    });
                    if coalesce && let Some((anchor, _, total)) = self.score_burst {
                        let next_total = total.saturating_add(delta);
                        self.score_burst = Some((anchor, active_ms, next_total));
                        push(
                            &mut emitted,
                            anchor,
                            Marker {
                                score_gain: next_total,
                                ..Marker::default()
                            },
                        );
                    } else {
                        self.score_burst = Some((cursor, active_ms, delta));
                        current.score_gain = delta;
                    }
                }
                self.prev_score = Some(level.score);

                if let Some(next_ball) = cur_ball {
                    if !self.respawning
                        && let Some(prev_ball) = self.prev_ball
                        && prev_ball != next_ball
                    {
                        current.ball_change = Some(BallChange {
                            from: prev_ball,
                            to: next_ball,
                        });
                    }
                    self.prev_ball = Some(next_ball);
                }
            } else {
                self.prev_score = Some(level.score);
                self.prev_lives = Some(level.lives);
                if cur_ball.is_some() {
                    self.prev_ball = cur_ball;
                }
            }
        }

        push(&mut emitted, cursor, current);
        emitted
    }
}

fn pause_change(events: &[GameEvent]) -> Option<bool> {
    events
        .iter()
        .rev()
        .find_map(|event| match event.name.as_str() {
            "OnPauseLevel" => Some(true),
            "OnUnpauseLevel" => Some(false),
            _ => None,
        })
}

/// Each recording has its own comparison clock. Pause events take effect
/// before the current input's duration, including on the resume frame.
#[derive(Default)]
pub(super) struct ActiveClock {
    elapsed_ms: f64,
    paused: bool,
}

impl ActiveClock {
    /// Return a timestamp only when this input contributes a new reference sample.
    pub(super) fn advance(&mut self, delta_ms: f32, events: &[GameEvent]) -> Option<f64> {
        if let Some(paused) = pause_change(events) {
            self.paused = paused;
        }
        if self.paused {
            return None;
        }
        self.elapsed_ms += f64::from(delta_ms);
        Some(self.elapsed_ms)
    }
}

struct SpeedSample {
    active_ms: f64,
    speed: f32,
}

pub(super) struct MarkerScanner {
    epoch: u64,
    cancel: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<ScanMessage>>,
    active: bool,
}

impl Default for MarkerScanner {
    fn default() -> Self {
        Self {
            epoch: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            active: false,
        }
    }
}

enum ScanMessage {
    Marker {
        epoch: u64,
        cursor: usize,
        marker: Marker,
    },
    Progress {
        epoch: u64,
        scanned_to: usize,
        speed_start: usize,
        speeds: Vec<SpeedSample>,
    },
    Done {
        epoch: u64,
        scanned_to: usize,
        speed_start: usize,
        speeds: Vec<SpeedSample>,
    },
}

impl MarkerScanner {
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    pub(super) fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch = self.epoch.wrapping_add(1);
        self.rx = None;
        self.active = false;
    }

    pub(super) fn start(
        &mut self,
        pack: ResourcePack,
        config: SimulationConfig,
        runtime: GameplayRuntime,
        level: u8,
        movie: Recording,
    ) {
        self.cancel();
        let epoch = self.epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.active = true;

        std::thread::Builder::new()
            .name("tas-timeline-scan".into())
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
                    let _ = tx.send(ScanMessage::Done {
                        epoch,
                        scanned_to: 0,
                        speed_start: 0,
                        speeds: Vec::new(),
                    });
                    return;
                }
                let mut startup = startup_inputs();
                let mut clock = ActiveClock::default();
                let mut tracker = EventTracker::default();
                let mut last_reported = 0usize;
                let mut batch_start = 1usize;
                let mut batch_speeds = Vec::with_capacity(512);
                while player.needs_update() && !cancel.load(Ordering::Relaxed) {
                    player.advance(
                        0.,
                        Duration::from_millis(8),
                        || startup.next().map(|input| input.delta),
                        Some(|step: Step<'_>| {
                            if let Some(cursor) = step.completed_input
                                && let Some(o) = step.simulation.observation()
                            {
                                clock.advance(step.delta_ms, &o.events);
                                let speed = o.ball.as_ref().map_or(0.0, |b| {
                                    let [x, y, z] = b.velocity;
                                    (x * x + y * y + z * z).sqrt()
                                });
                                if batch_speeds.is_empty() {
                                    batch_start = cursor;
                                }
                                let expected = batch_start + batch_speeds.len();
                                if cursor == expected {
                                    batch_speeds.push(SpeedSample {
                                        active_ms: clock.elapsed_ms,
                                        speed,
                                    });
                                }
                                for (marker_cursor, marker) in
                                    tracker.step(cursor, clock.elapsed_ms, o)
                                {
                                    let _ = tx.send(ScanMessage::Marker {
                                        epoch,
                                        cursor: marker_cursor,
                                        marker,
                                    });
                                }
                            }
                        }),
                    );
                    if player.cursor > last_reported {
                        last_reported = player.cursor;
                        let speeds = std::mem::take(&mut batch_speeds);
                        if tx
                            .send(ScanMessage::Progress {
                                epoch,
                                scanned_to: last_reported,
                                speed_start: batch_start,
                                speeds,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(ScanMessage::Done {
                        epoch,
                        scanned_to: player.cursor,
                        speed_start: batch_start,
                        speeds: batch_speeds,
                    });
                }
            })
            .ok();
    }

    pub(super) fn poll(&mut self, timeline: &mut Timeline) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };
        let mut updated = false;
        loop {
            match rx.try_recv() {
                Ok(ScanMessage::Marker {
                    epoch,
                    cursor,
                    marker,
                }) if epoch == self.epoch => {
                    timeline.merge_marker(cursor, marker);
                    updated = true;
                }
                Ok(ScanMessage::Progress {
                    epoch,
                    scanned_to,
                    speed_start,
                    speeds,
                }) if epoch == self.epoch => {
                    timeline.observe(scanned_to, &[]);
                    timeline.record_speeds(speed_start, &speeds);
                    updated = true;
                }
                Ok(ScanMessage::Done {
                    epoch,
                    scanned_to,
                    speed_start,
                    speeds,
                }) if epoch == self.epoch => {
                    timeline.observe(scanned_to, &[]);
                    timeline.record_speeds(speed_start, &speeds);
                    self.active = false;
                    self.rx = None;
                    return true;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.active = false;
                    self.rx = None;
                    break;
                }
            }
        }
        updated
    }
}

impl Drop for MarkerScanner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    markers: BTreeMap<usize, Marker>,
    /// Intentional recording frame-rate switches (`1-based frame -> (prev_hz, next_hz)`).
    fps_changes: BTreeMap<usize, (f32, f32)>,
    scanned_to: usize,
    scrub: Option<usize>,
    frame_text: String,
    cumulative_ms: Vec<f64>,
    /// Like `cumulative_ms`, but frozen during in-game pauses. Only scanned inputs are known.
    active_ms: Vec<f64>,
    /// Ball speed `|v|` indexed by 1-based completed input cursor (`speeds[cursor]`).
    speeds: Vec<f32>,
}

impl Timeline {
    pub(super) fn sync_frames(&mut self, frames: &[TasFrame]) {
        self.cumulative_ms.clear();
        self.cumulative_ms.reserve(frames.len() + 1);
        self.fps_changes.clear();
        let mut total = 0.0_f64;
        self.cumulative_ms.push(0.0);
        let mut prev_ms: Option<f32> = None;
        for (idx, frame) in frames.iter().enumerate() {
            let ms = frame.delta.millis();
            total += f64::from(ms);
            self.cumulative_ms.push(total);
            if let Some(prev) = prev_ms
                && prev > 0.0
                && ms > 0.0
            {
                let diff = (ms - prev).abs();
                if diff > 0.05 && diff / prev.max(ms) > 0.05 {
                    self.fps_changes
                        .insert(idx + 1, (1000.0 / prev, 1000.0 / ms));
                }
            }
            prev_ms = Some(ms);
        }
    }

    fn show_fps_changes(&self) -> bool {
        let count = self.cumulative_ms.len().saturating_sub(1);
        !self.fps_changes.is_empty()
            && self.fps_changes.len() <= MAX_DISPLAYED_FPS_SWITCHES
            && self.fps_changes.len() * 20 < count.max(1)
    }

    pub(super) fn reset_markers(&mut self) {
        self.markers.clear();
        self.scanned_to = 0;
        self.scrub = None;
        self.active_ms.clear();
        self.speeds.clear();
    }

    fn merge_marker(&mut self, cursor: usize, marker: Marker) {
        self.scanned_to = self.scanned_to.max(cursor);
        if !marker.is_empty() {
            self.markers.entry(cursor).or_default().merge(marker);
        }
    }

    fn record_speeds(&mut self, start_cursor: usize, chunk: &[SpeedSample]) {
        if chunk.is_empty() {
            return;
        }
        let end = start_cursor + chunk.len();
        if self.speeds.len() < end {
            self.active_ms.resize(end, f64::NAN);
            self.speeds.resize(end, f32::NAN);
        }
        for (cursor, sample) in (start_cursor..end).zip(chunk) {
            self.active_ms[cursor] = sample.active_ms;
            self.speeds[cursor] = sample.speed;
        }
    }

    pub(super) fn active_ms_at(&self, cursor: usize) -> Option<f64> {
        if cursor == 0 {
            return Some(0.0);
        }
        self.active_ms
            .get(cursor)
            .copied()
            .filter(|v| v.is_finite())
    }

    /// Like `active_ms_at`, but extrapolates from the latest scanned prefix using
    /// exact input durations while a background scan is catching up after an edit.
    pub(super) fn active_ms_or_estimate(&self, cursor: usize) -> Option<f64> {
        if let Some(exact) = self.active_ms_at(cursor) {
            return Some(exact);
        }
        if self.cumulative_ms.is_empty() {
            return None;
        }
        let clamped = cursor.min(self.cumulative_ms.len() - 1);
        let scan_end = clamped.min(self.active_ms.len().saturating_sub(1));
        let mut anchor_frame = 0usize;
        let mut anchor_active_ms = 0.0_f64;
        for idx in (1..=scan_end).rev() {
            let value = self.active_ms[idx];
            if value.is_finite() {
                anchor_frame = idx;
                anchor_active_ms = value;
                break;
            }
        }
        let delta_ms = (self.cumulative_ms[clamped] - self.cumulative_ms[anchor_frame]).max(0.0);
        Some(anchor_active_ms + delta_ms)
    }

    pub(super) fn speed_at(&self, cursor: usize) -> Option<f32> {
        self.speeds.get(cursor).copied().filter(|v| v.is_finite())
    }

    pub(super) fn speed_window(
        &self,
        cursor: usize,
        half_window: usize,
    ) -> Option<(&[f32], &[f64], usize)> {
        if self.speeds.len() <= 2 {
            return None;
        }
        let len = self.speeds.len().min(self.cumulative_ms.len());
        if len <= 2 {
            return None;
        }
        let center = cursor.min(len - 1);
        let start = center.saturating_sub(half_window).max(1);
        let end = (center + half_window + 1).min(len);
        if end <= start + 1 {
            return None;
        }
        let slice = &self.speeds[start..end];
        if !slice.iter().any(|v| v.is_finite()) {
            return None;
        }
        Some((
            slice,
            &self.active_ms[start..end],
            center.saturating_sub(start),
        ))
    }

    pub(super) fn time_ms_at(&self, cursor: usize) -> f64 {
        self.cumulative_ms
            .get(cursor)
            .copied()
            .or_else(|| self.cumulative_ms.last().copied())
            .unwrap_or(0.0)
    }

    pub(super) fn total_ms(&self) -> f64 {
        self.cumulative_ms.last().copied().unwrap_or(0.0)
    }

    pub(super) fn observe(&mut self, cursor: usize, events: &[GameEvent]) {
        self.merge_marker(cursor, Marker::from_events(events));
    }

    pub(super) fn invalidate_after(&mut self, cursor: usize) {
        self.markers.split_off(&(cursor + 1));
        self.scanned_to = self.scanned_to.min(cursor);
        self.active_ms.truncate(cursor + 1);
        self.speeds.truncate(cursor + 1);
    }

    pub(super) fn prev_checkpoint(&self, cursor: usize) -> Option<usize> {
        self.markers
            .range(..cursor)
            .rev()
            .find_map(|(&frame, marker)| marker.checkpoint.then_some(frame))
    }

    pub(super) fn next_checkpoint(&self, cursor: usize) -> Option<usize> {
        self.markers
            .range(cursor.saturating_add(1)..)
            .find_map(|(&frame, marker)| marker.checkpoint.then_some(frame))
    }

    fn is_paused_at(&self, cursor: usize) -> bool {
        if cursor > self.scanned_to {
            return false;
        }
        let mut paused = false;
        for (&frame, marker) in self.markers.range(..=cursor) {
            if frame > cursor {
                break;
            }
            if let Some(state) = marker.paused {
                paused = state;
            }
        }
        paused
    }

    pub(super) fn displayed_frame(&self, cursor: usize) -> usize {
        self.scrub.unwrap_or(cursor)
    }

    pub(super) fn frame_field(
        &mut self,
        ui: &mut egui::Ui,
        cursor: usize,
        count: usize,
    ) -> Option<usize> {
        let id = ui.make_persistent_id("input-frame");
        let has_focus = ui.memory(|memory| memory.has_focus(id));
        if !has_focus {
            self.frame_text = self.displayed_frame(cursor).to_string();
        }
        ui.label(egui::RichText::new("Frame").color(widgets::MUTED));
        let response = ui.add_enabled(
            count != 0,
            egui::TextEdit::singleline(&mut self.frame_text)
                .id(id)
                .font(egui::TextStyle::Monospace)
                .desired_width(64.)
                .char_limit(10),
        );
        if count != 0 {
            ui.label(
                egui::RichText::new(format!("/ {count}"))
                    .monospace()
                    .color(widgets::MUTED),
            );
        }
        if response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.frame_text = self.displayed_frame(cursor).to_string();
            response.surrender_focus();
            return None;
        }
        let commit = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        response.on_hover_text(
            "Type a frame number and press Enter to seek (Esc to cancel). 0 is before the first input.",
        );
        if commit {
            return self
                .frame_text
                .trim()
                .parse::<usize>()
                .ok()
                .map(|frame| frame.min(count));
        }
        None
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        frames: &[TasFrame],
        cursor: usize,
    ) -> Option<usize> {
        let count = frames.len();
        if self.cumulative_ms.len() != count + 1 {
            self.sync_frames(frames);
        }
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 42.),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let rect = rect.shrink2(egui::vec2(6.0_f32.min(rect.width() * 0.25), 0.));
        let x = |frame: usize| egui::lerp(rect.x_range(), frame as f32 / count.max(1) as f32);
        let frame_at = |point: egui::Pos2| {
            egui::remap_clamp(point.x, rect.x_range(), 0.0..=count as f32).round() as usize
        };
        let pointer_frame = response.interact_pointer_pos().map(frame_at);
        let hover_frame = response.hover_pos().map(frame_at);
        if response.dragged() {
            self.scrub = pointer_frame;
        }
        let seek = if response.clicked() || response.drag_stopped() {
            pointer_frame.or(self.scrub.take())
        } else {
            None
        };
        let frame = seek.unwrap_or_else(|| self.displayed_frame(cursor));
        if !response.dragged() {
            self.scrub = None;
        }
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

        let plot = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 16.),
            rect.right_bottom(),
        );
        let painter = ui.painter().with_clip_rect(plot);
        // Unscanned background vs scanned region so users know where markers have been discovered.
        painter.rect_filled(plot, 3., egui::Color32::from_rgb(19, 25, 35));
        let scanned_x = x(self.scanned_to.min(count));
        if scanned_x > plot.left() {
            let scanned_rect = egui::Rect::from_min_max(
                plot.min,
                egui::pos2(scanned_x.min(plot.right()), plot.bottom()),
            );
            painter.rect_filled(scanned_rect, 2., egui::Color32::from_rgb(27, 36, 49));
        }

        let mut paused_at = None;
        for (&marker_frame, marker) in &self.markers {
            match marker.paused {
                Some(true) => {
                    paused_at.get_or_insert(marker_frame);
                }
                Some(false) => {
                    if let Some(start) = paused_at.take() {
                        paint_pause(&painter, plot, x(start), x(marker_frame));
                    }
                }
                None => {}
            }
        }
        if let Some(start) = paused_at {
            paint_pause(&painter, plot, x(start), x(self.scanned_to.min(count)));
        }

        // Aggregate all frames within each horizontal bin so short taps remain visible.
        let bins = (plot.width().max(1.) as usize).min(count);
        let bin_width = (plot.width() / bins.max(1) as f32).max(1.5);
        for i in 0..bins {
            let start = i * count / bins;
            let end = ((i + 1) * count / bins).max(start + 1).min(count);
            let max_keys = frames[start..end]
                .iter()
                .map(|f| f.keys.0.count_ones())
                .max()
                .unwrap_or(0);
            if max_keys != 0 {
                let left = egui::lerp(plot.x_range(), i as f32 / bins as f32);
                let height = (4. + max_keys as f32 * 3.5).min(plot.height() - 1.);
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(left, plot.bottom() - height),
                        egui::vec2(bin_width.min(2.5), height),
                    ),
                    0.,
                    INPUT_BAR,
                );
            }
        }

        let show_fps = self.show_fps_changes();
        if show_fps {
            for &fps_frame in self.fps_changes.keys() {
                let marker_x = x(fps_frame.min(count));
                paint_dashed_vline(&painter, marker_x, plot.y_range(), FPS_SWITCH.gamma_multiply(0.75), 1.);
                painter.vline(
                    marker_x,
                    plot.top()..=(plot.top() + 4.),
                    egui::Stroke::new(2., FPS_SWITCH),
                );
            }
        }

        // Layer 1 in plot: mid-run events (pause edge, trafo, extra points, extra lives, reset).
        let top_badge_y = plot.top() + 4.;
        for (&marker_frame, marker) in &self.markers {
            let marker_x = x(marker_frame.min(count));
            if marker.paused == Some(true) {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., PAUSED));
            }
            if marker.ball_change.is_some() {
                painter.vline(
                    marker_x,
                    plot.y_range(),
                    egui::Stroke::new(1.4, TRAFO.gamma_multiply(0.8)),
                );
                paint_diamond(&painter, egui::pos2(marker_x, top_badge_y), 3.0, TRAFO);
            }
            if marker.score_gain > 0 {
                painter.vline(
                    marker_x,
                    plot.y_range(),
                    egui::Stroke::new(1.4, EXTRA_POINT.gamma_multiply(0.8)),
                );
                paint_diamond(&painter, egui::pos2(marker_x, top_badge_y), 2.8, EXTRA_POINT);
            }
            if marker.life_gain > 0 {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(1.7, EXTRA_LIFE));
                paint_diamond(&painter, egui::pos2(marker_x, top_badge_y), 3.3, EXTRA_LIFE);
            }
            if marker.reset {
                paint_dashed_vline(&painter, marker_x, plot.y_range(), RESET, 1.6);
            }
        }

        // Layer 2 in plot: high-priority milestones (checkpoint, death, finish).
        for (&marker_frame, marker) in &self.markers {
            let marker_x = x(marker_frame.min(count));
            if marker.checkpoint {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., CHECKPOINT));
            }
            if marker.death.is_some() {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2., DEATH));
            }
            if marker.finish {
                painter.vline(marker_x, plot.y_range(), egui::Stroke::new(2.2, FINISH));
            }
        }

        if let Some(hover) = hover_frame {
            let hover_x = x(hover);
            painter.vline(
                hover_x,
                plot.y_range(),
                egui::Stroke::new(1., egui::Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
            );
        }

        let y = rect.top() + 7.;
        ui.painter().hline(
            rect.x_range(),
            y,
            egui::Stroke::new(3., egui::Color32::from_rgb(52, 66, 82)),
        );
        let playhead_x = x(frame);
        if playhead_x > rect.left() {
            ui.painter().hline(
                rect.left()..=playhead_x,
                y,
                egui::Stroke::new(2., widgets::ACCENT.gamma_multiply(0.75)),
            );
        }

        // Draw milestone pins above the scrubber track line so they stay crisp and legible.
        for (&marker_frame, marker) in &self.markers {
            let marker_x = x(marker_frame.min(count));
            if marker.reset {
                ui.painter()
                    .circle_filled(egui::pos2(marker_x, y), 2.5, RESET);
            }
            if marker.checkpoint {
                ui.painter()
                    .circle_filled(egui::pos2(marker_x, y), 3.0, CHECKPOINT);
            }
            if marker.death.is_some() {
                paint_cross(ui.painter(), egui::pos2(marker_x, y), 3.1, DEATH);
            }
            if marker.finish {
                paint_diamond(ui.painter(), egui::pos2(marker_x, y), 3.8, FINISH);
            }
        }

        ui.painter()
            .circle_filled(egui::pos2(playhead_x, y), 5., egui::Color32::WHITE);
        painter.vline(
            playhead_x,
            plot.y_range(),
            egui::Stroke::new(1.2, egui::Color32::WHITE),
        );

        if let Some(inspect_frame) = self.scrub.or(hover_frame) {
            let time_label = format_time_ms(self.time_ms_at(inspect_frame));
            let frame_sample = inspect_frame
                .checked_sub(1)
                .and_then(|idx| frames.get(idx))
                .or_else(|| frames.first());
            let (keys_label, dt_label) = match frame_sample {
                Some(sample) => {
                    let ms = sample.delta.millis();
                    let hz = if ms > 0. { 1000.0 / ms } else { 0.0 };
                    (
                        widgets::format_buttons(sample.keys),
                        format!("{ms:.2} ms ({hz:.0} Hz)"),
                    )
                }
                None => (widgets::format_buttons(Buttons::default()), "—".into()),
            };
            let hit_radius = ((6.0 / rect.width().max(1.0)) * count as f32).ceil() as usize;
            let nearby = self.nearby_event_lines(inspect_frame, hit_radius, show_fps);
            let is_paused = self.is_paused_at(inspect_frame);
            let scrubbing = self.scrub.is_some();
            response.on_hover_ui_at_pointer(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Frame {inspect_frame} / {count}"))
                            .monospace()
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new(time_label)
                            .monospace()
                            .color(widgets::ACCENT),
                    );
                });
                ui.label(
                    egui::RichText::new(format!("Keys: {keys_label}   ·   {dt_label}"))
                        .small()
                        .color(widgets::MUTED),
                );
                const MAX_TOOLTIP_EVENTS: usize = 6;
                for event in nearby.iter().take(MAX_TOOLTIP_EVENTS) {
                    paint_tooltip_event(ui, event);
                }
                if nearby.len() > MAX_TOOLTIP_EVENTS {
                    let extra = nearby.len() - MAX_TOOLTIP_EVENTS;
                    ui.label(
                        egui::RichText::new(format!("+{extra} more events nearby"))
                            .small()
                            .color(widgets::MUTED),
                    );
                }
                if is_paused {
                    paint_tooltip_event(
                        ui,
                        &TooltipEvent {
                            frame: inspect_frame,
                            color: PAUSED,
                            shape: SwatchShape::Square,
                            label: "Game paused".into(),
                        },
                    );
                }
                if scrubbing {
                    ui.label(
                        egui::RichText::new("Release to seek")
                            .small()
                            .color(widgets::AMBER),
                    );
                } else if inspect_frame > self.scanned_to {
                    ui.label(
                        egui::RichText::new("Scanning timeline markers…")
                            .small()
                            .weak(),
                    );
                }
            });
        }
        seek
    }

    fn nearby_event_lines(
        &self,
        inspect_frame: usize,
        hit_radius: usize,
        include_fps: bool,
    ) -> Vec<TooltipEvent> {
        let lo = inspect_frame.saturating_sub(hit_radius);
        let hi = inspect_frame.saturating_add(hit_radius);
        let mut out = Vec::new();
        let suffix = |frame: usize| {
            if frame == inspect_frame {
                String::new()
            } else {
                format!(" (F{frame})")
            }
        };

        for (&frame, marker) in self.markers.range(lo..=hi) {
            let tag = suffix(frame);
            if marker.finish {
                out.push(TooltipEvent {
                    frame,
                    color: FINISH,
                    shape: SwatchShape::Diamond,
                    label: format!("Level finished{tag}"),
                });
            }
            if let Some(death) = marker.death {
                let text = if death.game_over {
                    format!("Game over (0 lives){tag}")
                } else if let Some(lives) = death.lives_left {
                    let unit = if lives == 1 { "life" } else { "lives" };
                    format!("Ball lost ({lives} {unit} left){tag}")
                } else {
                    format!("Ball lost{tag}")
                };
                out.push(TooltipEvent {
                    frame,
                    color: DEATH,
                    shape: SwatchShape::Cross,
                    label: text,
                });
            }
            if marker.checkpoint {
                out.push(TooltipEvent {
                    frame,
                    color: CHECKPOINT,
                    shape: SwatchShape::Circle,
                    label: format!("Checkpoint reached{tag}"),
                });
            }
            if marker.reset {
                out.push(TooltipEvent {
                    frame,
                    color: RESET,
                    shape: SwatchShape::Circle,
                    label: format!("Level reset{tag}"),
                });
            }
            if marker.life_gain > 0 {
                out.push(TooltipEvent {
                    frame,
                    color: EXTRA_LIFE,
                    shape: SwatchShape::Diamond,
                    label: format!("Extra life (+{}){tag}", marker.life_gain),
                });
            }
            if marker.score_gain > 0 {
                out.push(TooltipEvent {
                    frame,
                    color: EXTRA_POINT,
                    shape: SwatchShape::Diamond,
                    label: format!("Extra point (+{} pts){tag}", marker.score_gain),
                });
            }
            if let Some(change) = marker.ball_change {
                out.push(TooltipEvent {
                    frame,
                    color: TRAFO,
                    shape: SwatchShape::Diamond,
                    label: format!(
                        "Trafo: {} → {}{tag}",
                        change.from.label(),
                        change.to.label()
                    ),
                });
            }
        }

        if include_fps {
            for (&frame, &(prev_hz, next_hz)) in self.fps_changes.range(lo..=hi) {
                let tag = suffix(frame);
                out.push(TooltipEvent {
                    frame,
                    color: FPS_SWITCH,
                    shape: SwatchShape::Bar,
                    label: format!("Rate: {prev_hz:.0} → {next_hz:.0} Hz{tag}"),
                });
            }
        }

        out.sort_by_key(|e| (e.frame.abs_diff(inspect_frame), e.frame));
        out
    }

    pub(super) fn legend(&self, ui: &mut egui::Ui) {
        let mut checkpoints = 0usize;
        let mut pauses = 0usize;
        let mut finishes = 0usize;
        let mut deaths = 0usize;
        let mut points = 0usize;
        let mut lives = 0usize;
        let mut trafos = 0usize;
        let mut resets = 0usize;
        for marker in self.markers.values() {
            checkpoints += usize::from(marker.checkpoint);
            pauses += usize::from(marker.paused == Some(true));
            finishes += usize::from(marker.finish);
            deaths += usize::from(marker.death.is_some());
            points += usize::from(marker.score_gain > 0);
            lives += usize::from(marker.life_gain > 0);
            trafos += usize::from(marker.ball_change.is_some());
            resets += usize::from(marker.reset);
        }
        let fps_count = if self.show_fps_changes() {
            self.fps_changes.len()
        } else {
            0
        };

        // Emitted into a right-to-left row: label first, swatch second, in reverse visual order.
        ui.spacing_mut().item_spacing.x = 5.;
        if fps_count > 0 {
            legend_item_rtl(
                ui,
                FPS_SWITCH,
                SwatchShape::Bar,
                "FPS",
                &format!("Frame-rate switches ({fps_count})"),
            );
            ui.add_space(5.);
        }
        legend_item_rtl(
            ui,
            PAUSED,
            SwatchShape::Square,
            "Pause",
            &format!("Game paused ({pauses})"),
        );
        ui.add_space(5.);
        if finishes > 0 {
            legend_item_rtl(
                ui,
                FINISH,
                SwatchShape::Diamond,
                "Finish",
                &format!("Level finished ({finishes})"),
            );
            ui.add_space(5.);
        }
        if resets > 0 {
            legend_item_rtl(
                ui,
                RESET,
                SwatchShape::Circle,
                "Reset",
                &format!("Level resets ({resets})"),
            );
            ui.add_space(5.);
        }
        if deaths > 0 {
            legend_item_rtl(
                ui,
                DEATH,
                SwatchShape::Cross,
                "Death",
                &format!("Ball lost / Game over ({deaths})"),
            );
            ui.add_space(5.);
        }
        if lives > 0 {
            legend_item_rtl(
                ui,
                EXTRA_LIFE,
                SwatchShape::Diamond,
                "Life",
                &format!("Extra Life pickups ({lives})"),
            );
            ui.add_space(5.);
        }
        if points > 0 {
            legend_item_rtl(
                ui,
                EXTRA_POINT,
                SwatchShape::Diamond,
                "Points",
                &format!("Extra Point pickups ({points})"),
            );
            ui.add_space(5.);
        }
        if trafos > 0 {
            legend_item_rtl(
                ui,
                TRAFO,
                SwatchShape::Diamond,
                "Trafo",
                &format!("Ball transformations ({trafos})"),
            );
            ui.add_space(5.);
        }
        legend_item_rtl(
            ui,
            CHECKPOINT,
            SwatchShape::Circle,
            "Checkpoint",
            &format!("Checkpoints reached ({checkpoints}) · [ / ] to jump"),
        );
        ui.add_space(5.);
        legend_item_rtl(
            ui,
            INPUT_BAR,
            SwatchShape::Square,
            "Input",
            "Active key presses per timeline bin",
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwatchShape {
    Square,
    Circle,
    Diamond,
    Cross,
    Bar,
}

struct TooltipEvent {
    frame: usize,
    color: egui::Color32,
    shape: SwatchShape,
    label: String,
}

fn paint_diamond(painter: &egui::Painter, center: egui::Pos2, r: f32, color: egui::Color32) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(center.x, center.y - r),
            egui::pos2(center.x + r, center.y),
            egui::pos2(center.x, center.y + r),
            egui::pos2(center.x - r, center.y),
        ],
        color,
        egui::Stroke::NONE,
    ));
}

fn paint_cross(painter: &egui::Painter, center: egui::Pos2, r: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.8, color);
    painter.line_segment(
        [
            egui::pos2(center.x - r, center.y - r),
            egui::pos2(center.x + r, center.y + r),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(center.x - r, center.y + r),
            egui::pos2(center.x + r, center.y - r),
        ],
        stroke,
    );
}

fn paint_dashed_vline(
    painter: &egui::Painter,
    x: f32,
    y_range: egui::Rangef,
    color: egui::Color32,
    width: f32,
) {
    let dash = 4.0;
    let gap = 3.0;
    let mut y = y_range.min;
    let stroke = egui::Stroke::new(width, color);
    while y < y_range.max {
        let end = (y + dash).min(y_range.max);
        painter.vline(x, y..=end, stroke);
        y += dash + gap;
    }
}

fn paint_swatch(painter: &egui::Painter, rect: egui::Rect, shape: SwatchShape, color: egui::Color32) {
    let c = rect.center();
    match shape {
        SwatchShape::Square => {
            painter.rect_filled(rect, 2., color);
        }
        SwatchShape::Circle => {
            painter.circle_filled(c, 3.5, color);
        }
        SwatchShape::Diamond => paint_diamond(painter, c, 4.0, color),
        SwatchShape::Cross => paint_cross(painter, c, 3.2, color),
        SwatchShape::Bar => {
            painter.vline(c.x, rect.y_range(), egui::Stroke::new(2., color));
        }
    }
}

fn paint_tooltip_event(ui: &mut egui::Ui, event: &TooltipEvent) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(9., 9.), egui::Sense::hover());
        paint_swatch(ui.painter(), rect, event.shape, event.color);
        ui.colored_label(event.color, &event.label);
    });
}

pub(super) fn format_time_ms(ms: f64) -> String {
    let total_ms = ms.max(0.).round() as u64;
    let millis = total_ms % 1000;
    let total_secs = total_ms / 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{mins:02}:{secs:02}.{millis:03}")
    }
}

fn paint_pause(painter: &egui::Painter, plot: egui::Rect, start: f32, end: f32) {
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(start, plot.top()),
            egui::pos2(end, plot.bottom()),
        ),
        0.,
        PAUSED.gamma_multiply(0.32),
    );
}

fn legend_item_rtl(
    ui: &mut egui::Ui,
    color: egui::Color32,
    shape: SwatchShape,
    label: &str,
    tooltip: &str,
) {
    ui.label(egui::RichText::new(label).small().color(widgets::MUTED))
        .on_hover_text(tooltip);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(8., 8.), egui::Sense::hover());
    paint_swatch(ui.painter(), rect, shape, color);
    resp.on_hover_text(tooltip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_core::physics::DeltaTime;

    #[test]
    fn comparison_and_speed_trace_ignore_paused_inputs_but_keep_movie_time() {
        let inputs = [
            (4., None),
            (25., Some("OnPauseLevel")),
            (7.5, None),
            (6., Some("OnUnpauseLevel")),
            (2., None),
        ];
        let frames = inputs.map(|(ms, _)| TasFrame {
            delta: DeltaTime::from_millis(ms).unwrap(),
            keys: Buttons::default(),
        });
        let mut timeline = Timeline::default();
        timeline.sync_frames(&frames);
        let mut clock = ActiveClock::default();
        let samples = inputs.map(|(ms, event)| {
            let event = event.map(|name| GameEvent {
                name: name.into(),
                data: String::new(),
            });
            clock.advance(ms, event.as_slice());
            SpeedSample {
                active_ms: clock.elapsed_ms,
                speed: 1.,
            }
        });
        timeline.record_speeds(1, &samples);
        assert_eq!(timeline.active_ms_at(0), Some(0.));
        assert_eq!(timeline.time_ms_at(4), 42.5);
        assert_eq!(timeline.active_ms_at(4), Some(10.));
        assert_eq!(timeline.active_ms_at(2), Some(4.));
        let (_, times, _) = timeline.speed_window(3, 120).unwrap();
        assert_eq!(times, [4., 4., 4., 10., 12.]);

        timeline.invalidate_after(2);
        assert_eq!(timeline.active_ms_at(2), Some(4.));
        assert_eq!(timeline.active_ms_at(3), None);
        timeline.record_speeds(
            3,
            &[SpeedSample {
                active_ms: 11.5,
                speed: 1.,
            }],
        );
        assert_eq!(timeline.active_ms_at(3), Some(11.5));
        timeline.reset_markers();
        assert_eq!(timeline.active_ms_at(2), None);
    }

    #[test]
    fn rewinding_keeps_markers_and_editing_keeps_only_the_unchanged_prefix() {
        let mut timeline = Timeline::default();
        for (cursor, name) in [
            (2, "OnPostCheckpointReached"),
            (4, "OnPauseLevel"),
            (7, "OnUnpauseLevel"),
        ] {
            timeline.observe(
                cursor,
                &[GameEvent {
                    name: name.into(),
                    data: String::new(),
                }],
            );
        }
        timeline.observe(9, &[]);
        timeline.observe(1, &[]);
        assert_eq!(timeline.scanned_to, 9);
        assert!(timeline.markers[&2].checkpoint);
        assert_eq!(timeline.markers[&4].paused, Some(true));
        assert_eq!(timeline.markers[&7].paused, Some(false));

        timeline.invalidate_after(4);
        assert_eq!(timeline.scanned_to, 4);
        assert_eq!(timeline.markers.keys().copied().collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn checkpoint_navigation_and_cumulative_timestamps_track_recording() {
        let mut timeline = Timeline::default();
        let frames = vec![
            TasFrame {
                delta: DeltaTime::from_millis(10.).unwrap(),
                keys: Buttons::default(),
            },
            TasFrame {
                delta: DeltaTime::from_millis(25.).unwrap(),
                keys: Buttons::default(),
            },
            TasFrame {
                delta: DeltaTime::from_millis(15.).unwrap(),
                keys: Buttons::default(),
            },
        ];
        timeline.sync_frames(&frames);
        assert_eq!(timeline.time_ms_at(0), 0.0);
        assert_eq!(timeline.time_ms_at(1), 10.0);
        assert_eq!(timeline.time_ms_at(2), 35.0);
        assert_eq!(timeline.total_ms(), 50.0);
        assert_eq!(format_time_ms(79_167.0), "01:19.167");

        for cursor in [2, 8] {
            timeline.observe(
                cursor,
                &[GameEvent {
                    name: "OnPostCheckpointReached".into(),
                    data: String::new(),
                }],
            );
        }
        assert_eq!(timeline.next_checkpoint(0), Some(2));
        assert_eq!(timeline.next_checkpoint(2), Some(8));
        assert_eq!(timeline.next_checkpoint(8), None);
        assert_eq!(timeline.prev_checkpoint(8), Some(2));
        assert_eq!(timeline.prev_checkpoint(2), None);
    }

    #[test]
    fn active_ms_or_estimate_bridges_rescan_gaps_after_edit() {
        let mut timeline = Timeline::default();
        let frames = vec![
            TasFrame {
                delta: DeltaTime::from_millis(10.).unwrap(),
                keys: Buttons::default(),
            };
            5
        ];
        timeline.sync_frames(&frames);
        // Simulate a 10ms pause on frame 2 (active_ms stays at 10ms across frame 2 -> 3).
        timeline.record_speeds(
            1,
            &[
                SpeedSample {
                    active_ms: 10.0,
                    speed: 1.0,
                },
                SpeedSample {
                    active_ms: 10.0,
                    speed: 0.0,
                },
                SpeedSample {
                    active_ms: 20.0,
                    speed: 2.0,
                },
                SpeedSample {
                    active_ms: 30.0,
                    speed: 3.0,
                },
            ],
        );
        // Editing frame 3 truncates scanned active_ms after frame 3.
        timeline.invalidate_after(3);
        assert_eq!(timeline.active_ms_at(3), Some(20.0));
        assert_eq!(timeline.active_ms_at(4), None);
        assert_eq!(timeline.active_ms_at(5), None);
        // Estimate continues seamlessly from frame 3's active_ms (20ms) + frame deltas.
        assert_eq!(timeline.active_ms_or_estimate(4), Some(30.0));
        assert_eq!(timeline.active_ms_or_estimate(5), Some(40.0));
    }

    fn synthetic_obs(
        score: i32,
        lives: i32,
        ball_kind: Option<&str>,
        phase: Option<LevelPhase>,
        has_ball: bool,
        event_names: &[&str],
    ) -> Observation {
        use ballance_core::observation::{BallState, LevelState, SamplePhase, WorldState};
        Observation {
            frame: 0,
            phase: SamplePhase::PostLogic,
            delta: DeltaTime::from_millis(10.).unwrap(),
            ball: has_ball.then_some(BallState {
                position: [0.; 3],
                velocity: [0.; 3],
                angular_velocity: None,
            }),
            world: Some(WorldState {
                level: Some(LevelState {
                    name: "Level_01".into(),
                    phase,
                    sector: 1,
                    score,
                    lives,
                    ball_entity: has_ball.then_some(1),
                    ball_kind: ball_kind.map(str::to_owned),
                }),
                bodies: Vec::new(),
                camera: None,
                ball_contacts: Vec::new(),
                ball_impacts: Vec::new(),
            }),
            input: None,
            events: event_names
                .iter()
                .map(|name| GameEvent {
                    name: (*name).into(),
                    data: String::new(),
                })
                .collect(),
        }
    }

    fn feed(
        tracker: &mut EventTracker,
        timeline: &mut Timeline,
        cursor: usize,
        active_ms: f64,
        obs: Observation,
    ) {
        for (frame, marker) in tracker.step(cursor, active_ms, &obs) {
            timeline.merge_marker(frame, marker);
        }
    }

    #[test]
    fn event_tracker_detects_key_gameplay_events_and_ignores_setup_and_settlement() {
        let mut tracker = EventTracker::default();
        let mut timeline = Timeline::default();

        // Startup initialization: 0 -> 1000 score and 0 -> 2 lives before OnCounterActive must NOT emit rewards.
        feed(&mut tracker, &mut timeline, 1, 10., synthetic_obs(0, 0, None, Some(LevelPhase::Loading), false, &[]));
        feed(
            &mut tracker,
            &mut timeline,
            2,
            20.,
            synthetic_obs(1000, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), false, &["OnStartLevel"]),
        );
        feed(
            &mut tracker,
            &mut timeline,
            3,
            30.,
            synthetic_obs(1000, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &["OnCounterActive"]),
        );
        assert!(timeline.markers.is_empty(), "setup should emit no markers: {:?}", timeline.markers);

        // Extra Point crystal burst: +100 initial hit, then +20/+60/+40 pieces within 1.2s -> coalesced to +220 on F10.
        feed(&mut tracker, &mut timeline, 10, 1000., synthetic_obs(1100, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        feed(&mut tracker, &mut timeline, 15, 1800., synthetic_obs(1160, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        feed(&mut tracker, &mut timeline, 18, 2100., synthetic_obs(1220, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        assert_eq!(timeline.markers[&10].score_gain, 220);
        assert!(!timeline.markers.contains_key(&15));
        assert!(!timeline.markers.contains_key(&18));

        // Adjacent Extra Point crystal hit (+100) 400ms later must stay a separate marker on F30.
        feed(&mut tracker, &mut timeline, 30, 2500., synthetic_obs(1320, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        assert_eq!(timeline.markers[&30].score_gain, 100);

        // Second Extra Point crystal > 1.2s later -> separate marker on F50.
        feed(&mut tracker, &mut timeline, 50, 4000., synthetic_obs(1420, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        assert_eq!(timeline.markers[&50].score_gain, 100);

        // Extra Life pickup on F60.
        feed(&mut tracker, &mut timeline, 60, 4200., synthetic_obs(1400, 3, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &[]));
        assert_eq!(timeline.markers[&60].life_gain, 1);

        // Ball transformation Wood -> Paper on F70.
        feed(&mut tracker, &mut timeline, 70, 4500., synthetic_obs(1400, 3, Some("Ball_Paper"), Some(LevelPhase::Playing), true, &[]));
        assert_eq!(
            timeline.markers[&70].ball_change,
            Some(BallChange {
                from: BallKind::Wood,
                to: BallKind::Paper,
            })
        );

        // Ball falls off at F80 (OnCounterInactive), life deducted at F140, respawns as Wood at F145, wakes at F200.
        // Death marker must anchor on F80, and checkpoint respawn Paper -> Wood must NOT emit a Trafo.
        feed(&mut tracker, &mut timeline, 80, 5000., synthetic_obs(1400, 3, Some("Ball_Paper"), Some(LevelPhase::Playing), true, &["OnCounterInactive"]));
        feed(&mut tracker, &mut timeline, 140, 6000., synthetic_obs(1400, 2, Some("Ball_Paper"), Some(LevelPhase::Playing), false, &[]));
        feed(&mut tracker, &mut timeline, 145, 6050., synthetic_obs(1400, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), false, &[]));
        feed(&mut tracker, &mut timeline, 200, 9000., synthetic_obs(1400, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &["OnCounterActive"]));
        assert_eq!(
            timeline.markers[&80].death,
            Some(DeathEvent {
                game_over: false,
                lives_left: Some(2),
            })
        );
        assert!(!timeline.markers.contains_key(&140));
        assert!(!timeline.markers.contains_key(&145));

        // Level reset restores score/lives without false rewards.
        feed(&mut tracker, &mut timeline, 220, 9200., synthetic_obs(1000, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), false, &["OnPostResetLevel"]));
        assert!(timeline.markers[&220].reset);
        assert_eq!(timeline.markers[&220].score_gain, 0);
        assert_eq!(timeline.markers[&220].life_gain, 0);
        feed(&mut tracker, &mut timeline, 230, 9300., synthetic_obs(1000, 2, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &["OnCounterActive"]));

        // Level finish + subsequent OnCounterInactive + post-finish score changes must NOT emit death or extra points.
        feed(&mut tracker, &mut timeline, 300, 12000., synthetic_obs(950, 2, Some("Ball_Wood"), Some(LevelPhase::Finished), true, &["OnLevelFinish"]));
        feed(&mut tracker, &mut timeline, 302, 12020., synthetic_obs(950, 2, Some("Ball_Wood"), Some(LevelPhase::Finished), true, &["OnCounterInactive"]));
        feed(&mut tracker, &mut timeline, 320, 12200., synthetic_obs(1950, 2, Some("Ball_Wood"), Some(LevelPhase::Finished), false, &[]));
        assert!(timeline.markers[&300].finish);
        assert!(!timeline.markers.contains_key(&302));
        assert!(!timeline.markers.contains_key(&320));
    }

    #[test]
    fn event_tracker_deduplicates_game_over_and_dead_at_fall_frame() {
        let mut tracker = EventTracker::default();
        let mut timeline = Timeline::default();

        feed(&mut tracker, &mut timeline, 1, 10., synthetic_obs(1000, 0, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &["OnCounterActive"]));
        feed(&mut tracker, &mut timeline, 50, 500., synthetic_obs(1000, 0, Some("Ball_Wood"), Some(LevelPhase::Playing), true, &["OnCounterInactive"]));
        feed(&mut tracker, &mut timeline, 52, 520., synthetic_obs(1000, 0, Some("Ball_Wood"), Some(LevelPhase::Dead), true, &["OnGameOver"]));
        feed(&mut tracker, &mut timeline, 120, 1200., synthetic_obs(1000, 0, Some("Ball_Wood"), Some(LevelPhase::Dead), false, &["OnDead"]));

        assert_eq!(
            timeline.markers[&50].death,
            Some(DeathEvent {
                game_over: true,
                lives_left: Some(0),
            })
        );
        assert!(!timeline.markers.contains_key(&52));
        assert!(!timeline.markers.contains_key(&120));
    }

    #[test]
    fn fps_switch_detection_marks_intentional_changes_and_suppresses_noisy_recordings() {
        let mut timeline = Timeline::default();
        let mut frames = Vec::new();
        for _ in 0..100 {
            frames.push(TasFrame {
                delta: DeltaTime::from_hz(60.).unwrap(),
                keys: Buttons::default(),
            });
        }
        for _ in 0..100 {
            frames.push(TasFrame {
                delta: DeltaTime::from_hz(264.).unwrap(),
                keys: Buttons::default(),
            });
        }
        for _ in 0..100 {
            frames.push(TasFrame {
                delta: DeltaTime::from_hz(120.).unwrap(),
                keys: Buttons::default(),
            });
        }
        timeline.sync_frames(&frames);
        assert!(timeline.show_fps_changes());
        assert_eq!(
            timeline.fps_changes.keys().copied().collect::<Vec<_>>(),
            [101, 201]
        );

        // Noisy recording alternating every frame must be suppressed from cluttering the bar.
        let noisy: Vec<TasFrame> = (0..100)
            .map(|i| TasFrame {
                delta: DeltaTime::from_hz(if i % 2 == 0 { 60. } else { 120. }).unwrap(),
                keys: Buttons::default(),
            })
            .collect();
        timeline.sync_frames(&noisy);
        assert!(!timeline.show_fps_changes());
    }

    #[test]
    fn nearby_event_lines_and_marker_merging_preserve_events_within_radius() {
        let mut timeline = Timeline::default();
        timeline.merge_marker(
            100,
            Marker {
                score_gain: 200,
                ..Marker::default()
            },
        );
        // Live observe on same frame must merge instead of clobbering score_gain.
        timeline.observe(
            100,
            &[GameEvent {
                name: "OnPostCheckpointReached".into(),
                data: String::new(),
            }],
        );
        assert!(timeline.markers[&100].checkpoint);
        assert_eq!(timeline.markers[&100].score_gain, 200);

        timeline.merge_marker(
            104,
            Marker {
                ball_change: Some(BallChange {
                    from: BallKind::Wood,
                    to: BallKind::Stone,
                }),
                ..Marker::default()
            },
        );
        let nearby = timeline.nearby_event_lines(102, 5, false);
        let labels: Vec<&str> = nearby.iter().map(|e| e.label.as_str()).collect();
        assert!(labels.contains(&"Checkpoint reached (F100)"), "{labels:?}");
        assert!(labels.contains(&"Extra point (+200 pts) (F100)"), "{labels:?}");
        assert!(labels.contains(&"Trafo: Wood → Stone (F104)"), "{labels:?}");
    }

    #[test]
    fn real_hs01_scan_finds_checkpoints_rewards_trafos_and_finish_cleanly() {
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        if !root.join("runtime").exists() {
            return;
        }
        let movie =
            Recording::decode(include_bytes!("../../../../fixtures/tas/HS01_37c3b04d633b.tas"))
                .unwrap();
        let (pack, config) = ballance_tas::environment::load_for_runtime(
            &root,
            b"..",
            1,
            GameplayRuntime::Rules,
        )
        .unwrap();
        let pack = Player::prepare_replay_pack(pack).unwrap();
        let mut scanner = MarkerScanner::default();
        let mut timeline = Timeline::default();
        timeline.sync_frames(movie.frames());
        scanner.start(pack, config, GameplayRuntime::Rules, 1, movie);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while scanner.is_active() && std::time::Instant::now() < deadline {
            scanner.poll(&mut timeline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!scanner.is_active(), "scan timed out");

        let checkpoints: Vec<_> = timeline
            .markers
            .iter()
            .filter(|(_, m)| m.checkpoint)
            .map(|(&f, _)| f)
            .collect();
        let points: Vec<_> = timeline
            .markers
            .iter()
            .filter(|(_, m)| m.score_gain > 0)
            .map(|(&f, m)| (f, m.score_gain))
            .collect();
        let lives: Vec<_> = timeline
            .markers
            .iter()
            .filter(|(_, m)| m.life_gain > 0)
            .map(|(&f, m)| (f, m.life_gain))
            .collect();
        let trafos: Vec<_> = timeline
            .markers
            .iter()
            .filter_map(|(&f, m)| m.ball_change.map(|c| (f, c)))
            .collect();
        let finishes: Vec<_> = timeline
            .markers
            .iter()
            .filter(|(_, m)| m.finish)
            .map(|(&f, _)| f)
            .collect();
        let deaths: Vec<_> = timeline
            .markers
            .iter()
            .filter(|(_, m)| m.death.is_some())
            .map(|(&f, m)| (f, m.death))
            .collect();

        assert_eq!(checkpoints.len(), 3, "expected 3 checkpoints in HS01");
        assert!(points.len() >= 11, "expected distinct Extra Point markers in HS01: {points:?}");
        assert_eq!(lives.len(), 4, "expected 4 Extra Life pickups in HS01");
        assert!(trafos.is_empty(), "Level 01 has no ball trafos: {trafos:?}");
        assert_eq!(finishes.len(), 1, "expected exactly 1 level finish");
        assert!(deaths.is_empty(), "clean HS01 run should have no deaths: {deaths:?}");

        // Also scan Level 02 (SR02) to verify Ball Trafo detection on a real recording.
        let sr02 =
            Recording::decode(include_bytes!("../../../../fixtures/tas/SR02_51b3166b235d.tas"))
                .unwrap();
        let (pack2, config2) = ballance_tas::environment::load_for_runtime(
            &root,
            b"..",
            2,
            GameplayRuntime::Rules,
        )
        .unwrap();
        let pack2 = Player::prepare_replay_pack(pack2).unwrap();
        let mut scanner2 = MarkerScanner::default();
        let mut timeline2 = Timeline::default();
        timeline2.sync_frames(sr02.frames());
        scanner2.start(pack2, config2, GameplayRuntime::Rules, 2, sr02);
        let deadline2 = std::time::Instant::now() + Duration::from_secs(30);
        while scanner2.is_active() && std::time::Instant::now() < deadline2 {
            scanner2.poll(&mut timeline2);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!scanner2.is_active(), "SR02 scan timed out");
        let trafos2: Vec<_> = timeline2
            .markers
            .iter()
            .filter_map(|(&f, m)| m.ball_change.map(|c| (f, c)))
            .collect();
        let finishes2: Vec<_> = timeline2
            .markers
            .iter()
            .filter(|(_, m)| m.finish)
            .map(|(&f, _)| f)
            .collect();
        assert!(!trafos2.is_empty(), "expected ball trafos in Level 02");
        assert_eq!(finishes2.len(), 1, "expected 1 finish in Level 02");
    }

    #[test]
    fn draw_and_legend_render_all_event_marker_kinds_without_panic() {
        let mut frames = Vec::new();
        for i in 0..120 {
            frames.push(TasFrame {
                delta: DeltaTime::from_hz(if i < 60 { 60. } else { 264. }).unwrap(),
                keys: if i % 10 == 0 {
                    Buttons(1)
                } else {
                    Buttons::default()
                },
            });
        }
        let mut timeline = Timeline::default();
        timeline.sync_frames(&frames);
        timeline.merge_marker(
            15,
            Marker {
                score_gain: 220,
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            30,
            Marker {
                life_gain: 1,
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            45,
            Marker {
                ball_change: Some(BallChange {
                    from: BallKind::Wood,
                    to: BallKind::Paper,
                }),
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            60,
            Marker {
                checkpoint: true,
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            75,
            Marker {
                paused: Some(true),
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            85,
            Marker {
                paused: Some(false),
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            95,
            Marker {
                death: Some(DeathEvent {
                    game_over: false,
                    lives_left: Some(2),
                }),
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            105,
            Marker {
                reset: true,
                ..Marker::default()
            },
        );
        timeline.merge_marker(
            118,
            Marker {
                finish: true,
                ..Marker::default()
            },
        );

        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 120.),
                )),
                ..Default::default()
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    timeline.legend(ui);
                });
                let seek = timeline.draw(ui, &frames, 50);
                assert_eq!(seek, None);
            },
        );
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }
}
