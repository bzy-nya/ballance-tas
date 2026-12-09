//! In-process multi-threaded Rust Vectorized Environment (`BallanceVecEnv`)
//! with P-core-first CPU pinning, dynamic Rayon work-stealing over `Send`
//! `Simulation<SearchTracker>` slots, and microsecond RSI anchor resets.
use crate::{
    reference::{
        Anchor, Cp, OBS_DIM, RefTrajectory, Sim, build_reference_and_anchors, fill_observation,
        hash_physics_world, read_camera_axes, read_live_ball,
    },
    tas::{
        DIR_KEYS, TasFrame, build_action_palette, encode_tas, expand_input,
        world_action_to_cam_action,
    },
};
use ballance_core::{
    input::InputFrame,
    observation::LevelPhase,
    tas_support::FrameEventFlags,
};
use rayon::prelude::*;
use std::{path::Path, sync::Arc};

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
    }
    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    #[inline]
    fn usize_range(&mut self, lo: usize, hi_inclusive: usize) -> usize {
        if hi_inclusive <= lo {
            return lo;
        }
        lo + (self.next_u64() as usize) % (hi_inclusive - lo + 1)
    }
}

#[cfg(target_os = "linux")]
fn ordered_cpus() -> Vec<usize> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<(i64, usize, usize), Vec<usize>> = BTreeMap::new();
    for cpu in 0..256usize {
        let base = format!("/sys/devices/system/cpu/cpu{cpu}");
        if !Path::new(&base).exists() {
            continue;
        }
        let pkg = std::fs::read_to_string(format!("{base}/topology/physical_package_id"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let core = std::fs::read_to_string(format!("{base}/topology/core_id"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(cpu);
        let freq = std::fs::read_to_string(format!("{base}/cpufreq/cpuinfo_max_freq"))
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        groups.entry((-freq, pkg, core)).or_default().push(cpu);
    }
    let cols: Vec<Vec<usize>> = groups.into_values().collect();
    let max_depth = cols.iter().map(|v| v.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..max_depth {
        for c in &cols {
            if let Some(&cpu) = c.get(i) {
                out.push(cpu);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn pin_current_thread(cpu: usize) {
    #[repr(C)]
    struct CpuSet {
        bits: [u64; 16],
    }
    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const CpuSet) -> i32;
    }
    let mut set = CpuSet { bits: [0; 16] };
    if cpu < 1024 {
        set.bits[cpu / 64] |= 1u64 << (cpu % 64);
        unsafe {
            let _ = sched_setaffinity(0, std::mem::size_of::<CpuSet>(), &set);
        }
    }
}

pub(crate) fn build_pinned_pool_pub(threads: usize) -> Result<rayon::ThreadPool, String> {
    build_pinned_pool(threads)
}

fn build_pinned_pool(threads: usize) -> Result<rayon::ThreadPool, String> {
    #[cfg(target_os = "linux")]
    let cpus = ordered_cpus();
    #[cfg(not(target_os = "linux"))]
    let cpus: Vec<usize> = Vec::new();

    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .start_handler(move |idx| {
            #[cfg(target_os = "linux")]
            if let Some(&cpu) = cpus.get(idx) {
                pin_current_thread(cpu);
            }
            let _ = idx;
        })
        .build()
        .map_err(|e| format!("rayon thread pool: {e}"))
}

pub struct EnvSlot {
    sim: Sim,
    cam_ref_id: Option<u32>,
    cam_right: [f32; 2],
    cam_fwd: [f32; 2],
    anchor_id: usize,
    start_active_idx: usize,
    max_active_idx: usize,
    ref_idx: usize,
    prev_arc_len: f32,
    collected_mask: u32,
    point_cooldown: u8,
    prev_action: u8,
    lives: i32,
    score: i32,
    steps_taken: usize,
    frames_elapsed: usize,
    frames_since_progress: usize,
    rng: Rng,
}

pub struct SlotSnapshot {
    cp: Cp,
    cam_ref_id: Option<u32>,
    cam_right: [f32; 2],
    cam_fwd: [f32; 2],
    anchor_id: usize,
    start_active_idx: usize,
    max_active_idx: usize,
    ref_idx: usize,
    prev_arc_len: f32,
    collected_mask: u32,
    point_cooldown: u8,
    prev_action: u8,
    lives: i32,
    score: i32,
    steps_taken: usize,
    frames_elapsed: usize,
    frames_since_progress: usize,
}

impl EnvSlot {
    fn capture_snapshot(&self) -> Result<SlotSnapshot, String> {
        let cp = self
            .sim
            .checkpoint()
            .map_err(|e| format!("slot checkpoint: {e}"))?;
        Ok(SlotSnapshot {
            cp,
            cam_ref_id: self.cam_ref_id,
            cam_right: self.cam_right,
            cam_fwd: self.cam_fwd,
            anchor_id: self.anchor_id,
            start_active_idx: self.start_active_idx,
            max_active_idx: self.max_active_idx,
            ref_idx: self.ref_idx,
            prev_arc_len: self.prev_arc_len,
            collected_mask: self.collected_mask,
            point_cooldown: self.point_cooldown,
            prev_action: self.prev_action,
            lives: self.lives,
            score: self.score,
            steps_taken: self.steps_taken,
            frames_elapsed: self.frames_elapsed,
            frames_since_progress: self.frames_since_progress,
        })
    }

    fn restore_snapshot(
        &mut self,
        snap: &SlotSnapshot,
        traj: &RefTrajectory,
        obs_out: &mut [f32; OBS_DIM],
    ) -> Result<(), String> {
        // Use `clone_simulation()` instead of in-place `restore_checkpoint()` to avoid the upstream
        // `mindist.rs:510` stale-slice panic when restoring across multi-body collision states.
        self.sim = snap
            .cp
            .clone_simulation()
            .map_err(|e| format!("clone_simulation: {e}"))?;
        self.cam_ref_id = snap.cam_ref_id;
        self.cam_right = snap.cam_right;
        self.cam_fwd = snap.cam_fwd;
        self.anchor_id = snap.anchor_id;
        self.start_active_idx = snap.start_active_idx;
        self.max_active_idx = snap.max_active_idx;
        self.ref_idx = snap.ref_idx;
        self.prev_arc_len = snap.prev_arc_len;
        self.collected_mask = snap.collected_mask;
        self.point_cooldown = snap.point_cooldown;
        self.prev_action = snap.prev_action;
        self.lives = snap.lives;
        self.score = snap.score;
        self.steps_taken = snap.steps_taken;
        self.frames_elapsed = snap.frames_elapsed;
        self.frames_since_progress = snap.frames_since_progress;

        let next_pk = traj
            .next_uncollected_pickup(self.collected_mask)
            .unwrap_or(traj.pickups.len());
        if let Some(ball) = read_live_ball(&self.sim) {
            let rf = &traj.frames[self.ref_idx];
            let dx = rf.pos[0] - ball.pos[0];
            let dy = rf.pos[1] - ball.pos[1];
            let dz = rf.pos[2] - ball.pos[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            fill_observation(
                &self.sim,
                self.cam_ref_id,
                &ball,
                traj,
                self.ref_idx,
                dist,
                next_pk,
                self.prev_action,
                obs_out,
            );
        } else {
            obs_out.fill(0.0);
        }
        Ok(())
    }

    fn reset_to_anchor(
        &mut self,
        anchor: &Anchor,
        traj: &RefTrajectory,
        obs_out: &mut [f32; OBS_DIM],
    ) -> Result<(), String> {
        self.sim
            .restore_checkpoint(&anchor.checkpoint)
            .map_err(|e| format!("restore_checkpoint: {e}"))?;
        self.cam_ref_id = anchor.cam_ref_id;
        self.cam_right = anchor.cam_right;
        self.cam_fwd = anchor.cam_fwd;
        self.anchor_id = anchor.id;
        self.start_active_idx = anchor.active_idx;
        self.max_active_idx = anchor.active_idx;
        self.ref_idx = anchor.ref_idx;
        self.prev_arc_len = anchor.arc_len;
        self.collected_mask = anchor.collected_mask;
        self.point_cooldown = 0;
        self.prev_action = anchor.prev_action;
        self.lives = anchor.lives;
        self.score = anchor.score;
        self.steps_taken = 0;
        self.frames_elapsed = 0;
        self.frames_since_progress = 0;

        let next_pk = traj
            .next_uncollected_pickup(self.collected_mask)
            .unwrap_or(traj.pickups.len());
        if let Some(ball) = read_live_ball(&self.sim) {
            fill_observation(
                &self.sim,
                self.cam_ref_id,
                &ball,
                traj,
                self.ref_idx,
                0.0,
                next_pk,
                self.prev_action,
                obs_out,
            );
        } else {
            obs_out.fill(0.0);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub struct StepInfo {
    pub reward: f32,
    pub terminated: bool,
    pub truncated: bool,
    pub progress_arc: f32,
    pub frames_ahead: f32,
    pub pickups_delta: i32,
    pub finished: bool,
    pub dead: bool,
    pub missed_pickup: bool,
    pub off_track: bool,
    pub ref_idx: i32,
    pub anchor_id: i32,
    pub dist_to_ref: f32,
    pub frames_executed: i32,
}

pub struct VecEnvCore {
    pub num_envs: usize,
    #[allow(dead_code)]
    pub threads: usize,
    pub action_repeat: usize,
    pub episode_max_steps: usize,
    pub off_track_limit: f32,
    pub enforce_pickups: bool,
    pub auto_reset: bool,
    pub instant_extra_rewards: bool,
    pub progress_coef: f32,
    pub time_penalty_coef: f32,
    pub lateral_penalty_coef: f32,
    pub macro_forward_win: usize,
    pub pickup_slack: f32,
    pub max_drop_y: f32,
    pub min_anchor: usize,
    pub max_anchor: usize,
    pub traj: Arc<RefTrajectory>,
    pub anchors: Arc<Vec<Anchor>>,
    pub palette: [InputFrame; 9],
    pub pool: rayon::ThreadPool,
    pub envs: Vec<EnvSlot>,
    pub beam_bank: Vec<SlotSnapshot>,
}

impl VecEnvCore {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        assets_dir: &Path,
        seed_tas_path: &Path,
        num_envs: usize,
        threads: usize,
        action_repeat: usize,
        anchor_stride: usize,
        episode_max_steps: usize,
        off_track_limit: f32,
        enforce_pickups: bool,
        auto_reset: bool,
        instant_extra_rewards: bool,
        seed: u64,
    ) -> Result<Self, String> {
        if num_envs == 0 || threads == 0 || action_repeat == 0 {
            return Err("num_envs, threads, and action_repeat must be positive".into());
        }
        let (traj, anchors) = build_reference_and_anchors(
            assets_dir,
            seed_tas_path,
            anchor_stride.max(1),
            instant_extra_rewards,
        )?;
        if anchors.is_empty() {
            return Err("no RSI anchors were captured from seed TAS".into());
        }
        let palette = build_action_palette(traj.delta_ms)?;
        let pool = build_pinned_pool(threads)?;

        let traj = Arc::new(traj);
        let anchors = Arc::new(anchors);
        let max_anchor = anchors.len() - 1;

        // Materialize `num_envs` independent `Send` Simulation slots in parallel!
        let envs: Result<Vec<EnvSlot>, String> = pool.install(|| {
            (0..num_envs)
                .into_par_iter()
                .map(|i| {
                    let mut rng = Rng::new(seed.wrapping_add((i as u64 + 1) * 0x9E37_79B9));
                    let aid = rng.usize_range(0, max_anchor);
                    let a = &anchors[aid];
                    let sim = a
                        .checkpoint
                        .clone_simulation()
                        .map_err(|e| format!("clone_simulation env {i}: {e}"))?;
                    Ok(EnvSlot {
                        sim,
                        cam_ref_id: a.cam_ref_id,
                        cam_right: a.cam_right,
                        cam_fwd: a.cam_fwd,
                        anchor_id: a.id,
                        start_active_idx: a.active_idx,
                        max_active_idx: a.active_idx,
                        ref_idx: a.ref_idx,
                        prev_arc_len: a.arc_len,
                        collected_mask: a.collected_mask,
                        point_cooldown: 0,
                        prev_action: a.prev_action,
                        lives: a.lives,
                        score: a.score,
                        steps_taken: 0,
                        frames_elapsed: 0,
                        frames_since_progress: 0,
                        rng,
                    })
                })
                .collect()
        });

        Ok(Self {
            num_envs,
            threads,
            action_repeat,
            episode_max_steps,
            off_track_limit,
            enforce_pickups,
            auto_reset,
            instant_extra_rewards,
            progress_coef: 0.015,
            time_penalty_coef: 0.012,
            lateral_penalty_coef: 0.0,
            macro_forward_win: 0,
            pickup_slack: 22.0,
            max_drop_y: 999.0,
            min_anchor: 0,
            max_anchor,
            traj,
            anchors,
            palette,
            pool,
            envs: envs?,
            beam_bank: Vec::new(),
        })
    }

    pub fn set_anchor_range(&mut self, min_anchor: usize, max_anchor: usize) -> Result<(), String> {
        let last = self.anchors.len() - 1;
        if min_anchor > max_anchor || max_anchor > last {
            return Err(format!(
                "invalid anchor range [{min_anchor}, {max_anchor}] (valid 0..={last})"
            ));
        }
        self.min_anchor = min_anchor;
        self.max_anchor = max_anchor;
        Ok(())
    }

    /// Reset all environments (or specific anchors if `anchor_ids` is provided) into `obs_out`.
    pub fn reset_into(
        &mut self,
        anchor_ids: Option<&[i64]>,
        obs_out: &mut [f32],
    ) -> Result<Vec<i32>, String> {
        if obs_out.len() != self.num_envs * OBS_DIM {
            return Err("obs_out length mismatch".into());
        }
        let traj = &self.traj;
        let anchors = &self.anchors;
        let min_a = self.min_anchor;
        let max_a = self.max_anchor;
        let last_a = anchors.len() - 1;

        let chosen_ids: Result<Vec<i32>, String> = self.pool.install(|| {
            self.envs
                .par_iter_mut()
                .zip(obs_out.par_chunks_exact_mut(OBS_DIM))
                .enumerate()
                .map(|(i, (env, obs_slice))| {
                    let aid = match anchor_ids {
                        Some(ids) => {
                            let v = ids[i];
                            if v < 0 {
                                env.rng.usize_range(min_a, max_a)
                            } else {
                                (v as usize).min(last_a)
                            }
                        }
                        None => env.rng.usize_range(min_a, max_a),
                    };
                    let obs_arr: &mut [f32; OBS_DIM] = obs_slice.try_into().unwrap();
                    env.reset_to_anchor(&anchors[aid], traj, obs_arr)?;
                    Ok(aid as i32)
                })
                .collect()
        });
        chosen_ids
    }

    /// Step all `num_envs` environments in parallel for `action_repeat` engine frames,
    /// writing observations directly into `obs_out` and per-env metrics into `infos_out`.
    pub fn step_into(
        &mut self,
        actions: &[u8],
        obs_out: &mut [f32],
        infos_out: &mut [StepInfo],
    ) -> Result<(), String> {
        if actions.len() != self.num_envs
            || obs_out.len() != self.num_envs * OBS_DIM
            || infos_out.len() != self.num_envs
        {
            return Err("buffer length mismatch in step_into".into());
        }

        let traj = &self.traj;
        let anchors = &self.anchors;
        let palette = &self.palette;
        let repeat = self.action_repeat;
        let max_steps = self.episode_max_steps;
        let off_track_limit = self.off_track_limit;
        let enforce_pickups = self.enforce_pickups;
        let auto_reset = self.auto_reset;
        let progress_coef = self.progress_coef;
        let time_penalty_coef = self.time_penalty_coef;
        let lateral_penalty_coef = self.lateral_penalty_coef;
        let macro_forward_win = self.macro_forward_win;
        let pickup_slack = self.pickup_slack;
        let max_drop_y = self.max_drop_y;
        let min_a = self.min_anchor;
        let max_a = self.max_anchor;

        self.pool.install(|| {
            self.envs
                .par_iter_mut()
                .zip(actions.par_iter())
                .zip(obs_out.par_chunks_exact_mut(OBS_DIM))
                .zip(infos_out.par_iter_mut())
                .try_for_each(|(((env, &action), obs_slice), info)| -> Result<(), String> {
                    let world_act = action.min(8);
                    let cam_act =
                        world_action_to_cam_action(world_act, env.cam_right, env.cam_fwd) as usize;
                    let input = &palette[cam_act];

                    let mut finished = false;
                    let mut dead = false;
                    let mut frames_exec = 0usize;
                    let mut pickups_delta = 0i32;
                    let mut last_ball = None;

                    for _ in 0..repeat {
                        if let Err(_e) = env.sim.step_headless(input) {
                            // Recoverable solver guard (e.g., ball wedged causing "collision event work limit exceeded"):
                            // treat as terminal death; restore_checkpoint resets `sim.valid = true`.
                            dead = true;
                            last_ball = None;
                            break;
                        }
                        frames_exec += 1;
                        if env.point_cooldown > 0 {
                            env.point_cooldown -= 1;
                        }
                        let events = env.sim.hooks().frame_events();
                        let phase = env.sim.hooks().phase();
                        let ball = read_live_ball(&env.sim);

                        if events.contains(FrameEventFlags::FINISH_REACHED)
                            || phase == Some(LevelPhase::Finished)
                        {
                            finished = true;
                            last_ball = ball;
                            break;
                        }
                        if ball.is_none()
                            || phase == Some(LevelPhase::Dead)
                            || events.intersects(
                                FrameEventFlags::DEAD.union(FrameEventFlags::GAME_OVER),
                            )
                        {
                            dead = true;
                            last_ball = ball;
                            break;
                        }
                        if let Some(ref b) = ball {
                            if b.lives < env.lives {
                                dead = true;
                                last_ball = ball;
                                break;
                            }
                            if b.lives > env.lives {
                                let gained = b.lives - env.lives;
                                for _ in 0..gained {
                                    if traj.mark_collected_pickup(
                                        &mut env.collected_mask,
                                        b.pos,
                                        env.prev_arc_len,
                                        true,
                                    ) {
                                        pickups_delta += 1;
                                    }
                                }
                                env.lives = b.lives;
                            }
                            if b.score - env.score >= 40 && env.point_cooldown == 0 {
                                if traj.mark_collected_pickup(
                                    &mut env.collected_mask,
                                    b.pos,
                                    env.prev_arc_len,
                                    false,
                                ) {
                                    pickups_delta += 1;
                                    env.point_cooldown = 4;
                                }
                            }
                            env.score = b.score;
                        }
                        last_ball = ball;
                    }

                    env.steps_taken += 1;
                    env.frames_elapsed += frames_exec;

                    let mut dist_to_ref = 0.0f32;
                    let mut new_arc_len = env.prev_arc_len;
                    let mut missed_pickup = false;
                    let mut off_track = false;

                    let mut jumped = false;
                    if let Some(ref b) = last_ball {
                        // Allow skipping over paused reference frames (up to 300 if next frame is paused)
                        // while strictly preventing jumping across multi-layer tracks!
                        let mut forward_win = (frames_exec * 4).max(48);
                        if traj.frames.get(env.ref_idx + 1).is_some_and(|f| f.paused)
                            || traj
                                .frames
                                .get((env.ref_idx + 16).min(traj.frames.len() - 1))
                                .is_some_and(|f| f.paused)
                        {
                            forward_win = 320;
                        }
                        let (mut matched, mut d) = traj.match_index(b.pos, env.ref_idx, forward_win);

                        // Optional macro gap-jump landing detector: when off the normal corridor,
                        // scan forward up to `macro_forward_win` frames ONLY over surfaces at or below
                        // the ball (`b.pos[1] >= f.pos[1] - 4.0`) so real gap-jumps snap cleanly while
                        // cliff falls NEVER match lower track layers!
                        if macro_forward_win > 0 && d > 6.5 {
                            let j_lo = (env.ref_idx + 24).min(traj.frames.len().saturating_sub(1));
                            let j_hi = (env.ref_idx + macro_forward_win).min(traj.frames.len().saturating_sub(1));
                            let mut best_j = matched;
                            let mut best_d2 = d * d;
                            for j in j_lo..=j_hi {
                                let f = &traj.frames[j];
                                if f.paused || b.pos[1] < f.pos[1] - 4.0 {
                                    continue;
                                }
                                let dx = b.pos[0] - f.pos[0];
                                let dy = b.pos[1] - f.pos[1];
                                let dz = b.pos[2] - f.pos[2];
                                let d2 = dx * dx + dy * dy + dz * dz;
                                if d2 < best_d2 {
                                    best_d2 = d2;
                                    best_j = j;
                                }
                            }
                            let best_d = best_d2.sqrt();
                            if best_j != matched && best_d < 6.5 {
                                matched = best_j;
                                d = best_d;
                                jumped = true;
                            }
                        }

                        env.ref_idx = matched;
                        dist_to_ref = d;
                        new_arc_len = traj.frames[matched].arc_len;

                        // Check if ball bypassed any required uncollected pickup without collecting it
                        if enforce_pickups
                            && let Some(next_pk_idx) = traj.next_uncollected_pickup(env.collected_mask)
                            && new_arc_len > traj.pickups[next_pk_idx].arc_len + pickup_slack
                        {
                            missed_pickup = true;
                        }

                        if !finished && (d > off_track_limit || b.pos[1] < traj.frames[matched].pos[1] - max_drop_y) {
                            off_track = true;
                        }
                    }

                    env.prev_action = world_act;
                    env.prev_arc_len = new_arc_len;

                    // Honest non-paused active driving frame progress (excludes 592 paused frames!)
                    let cur_active_idx = traj.frames[env.ref_idx].active_idx;
                    let raw_delta = cur_active_idx.saturating_sub(env.max_active_idx) as f32;
                    let hwm_cap = if jumped && !off_track && !missed_pickup {
                        (frames_exec * 45) as f32
                    } else {
                        (frames_exec * 3) as f32
                    };
                    let delta_active_hwm = raw_delta.min(hwm_cap);
                    if cur_active_idx > env.max_active_idx {
                        env.max_active_idx = cur_active_idx;
                        env.frames_since_progress = 0;
                    } else {
                        env.frames_since_progress += frames_exec;
                        // Prevent unrecoverable stall/groove-trapping loophole (~1.82s without new HWM progress)
                        if !finished && off_track_limit < 500.0 && env.frames_since_progress >= 480 {
                            off_track = true;
                        }
                    }
                    let active_frames_gained =
                        (cur_active_idx as i64 - env.start_active_idx as i64) as f32;
                    let frames_ahead = active_frames_gained - env.frames_elapsed as f32;

                    // High-Water-Mark speed-aligned reward (no lateral penalty by default, so RL
                    // is free to discover straighter/faster lines than HS01-4741!)
                    let mut reward = progress_coef * delta_active_hwm
                        - time_penalty_coef * (frames_exec as f32);
                    if pickups_delta > 0 {
                        reward += 3.0 * (pickups_delta as f32);
                    }
                    if lateral_penalty_coef > 0.0 && dist_to_ref > 2.5 {
                        reward -= lateral_penalty_coef * (dist_to_ref - 2.5);
                    }
                    if finished {
                        reward += 25.0 + 0.05 * frames_ahead.clamp(-300.0, 600.0);
                    } else if dead || missed_pickup || off_track {
                        reward -= 15.0;
                    }

                    let terminated = finished || dead || missed_pickup || off_track;
                    let truncated = !terminated && env.steps_taken >= max_steps;

                    *info = StepInfo {
                        reward,
                        terminated,
                        truncated,
                        progress_arc: new_arc_len,
                        frames_ahead,
                        pickups_delta,
                        finished,
                        dead,
                        missed_pickup,
                        off_track,
                        ref_idx: env.ref_idx as i32,
                        anchor_id: env.anchor_id as i32,
                        dist_to_ref,
                        frames_executed: frames_exec as i32,
                    };

                    let obs_arr: &mut [f32; OBS_DIM] = obs_slice.try_into().unwrap();
                    if (terminated || truncated) && auto_reset {
                        let next_aid = env.rng.usize_range(min_a, max_a);
                        env.reset_to_anchor(&anchors[next_aid], traj, obs_arr)?;
                    } else if let Some(ref b) = last_ball {
                        let next_pk = traj
                            .next_uncollected_pickup(env.collected_mask)
                            .unwrap_or(traj.pickups.len());
                        fill_observation(
                            &env.sim,
                            env.cam_ref_id,
                            b,
                            traj,
                            env.ref_idx,
                            dist_to_ref,
                            next_pk,
                            env.prev_action,
                            obs_arr,
                        );
                    } else {
                        obs_arr.fill(0.0);
                    }
                    Ok(())
                })
        })
    }

    /// Step all environments by 1 exact 264 Hz frame using raw full TAS key bitmasks
    /// (including Shift/Space/Q/Esc). Does NOT auto-reset; intended for exact TAS replay
    /// parity verification and pause-window replay inside `BallanceVecEnv`.
    pub fn step_raw_one_frame(
        &mut self,
        raw_keys: &[u32],
    ) -> Result<(Vec<bool>, Vec<bool>, Vec<bool>), String> {
        if raw_keys.len() != self.num_envs {
            return Err("raw_keys length must match num_envs".into());
        }
        let delta_ms = self.traj.delta_ms;
        let res: Result<Vec<(bool, bool, bool)>, String> = self.pool.install(|| {
            self.envs
                .par_iter_mut()
                .zip(raw_keys.par_iter())
                .map(|(env, &keys)| {
                    let inp = expand_input(delta_ms, keys)?;
                    env.sim
                        .step_headless(&inp)
                        .map_err(|e| format!("step_raw: {e}"))?;
                    env.frames_elapsed += 1;
                    let (cr, cf) = read_camera_axes(&env.sim, env.cam_ref_id);
                    env.cam_right = cr;
                    env.cam_fwd = cf;
                    let ev = env.sim.hooks().frame_events();
                    Ok((
                        ev.contains(FrameEventFlags::FINISH_REACHED),
                        ev.contains(FrameEventFlags::POST_CHECKPOINT),
                        ev.contains(FrameEventFlags::COUNTER_INACTIVE),
                    ))
                })
                .collect()
        });
        let rows = res?;
        let mut fin = Vec::with_capacity(self.num_envs);
        let mut cp = Vec::with_capacity(self.num_envs);
        let mut cstop = Vec::with_capacity(self.num_envs);
        for (a, b, c) in rows {
            fin.push(a);
            cp.push(b);
            cstop.push(c);
        }
        Ok((fin, cp, cstop))
    }

    /// Return exact bit-level physics & gameplay state snapshot for each env slot.
    pub fn env_states_snapshot(&self) -> Vec<(Option<[f32; 3]>, Option<[f32; 3]>, u64, i32, i32, f32, String)> {
        self.envs
            .iter()
            .map(|env| {
                let b = read_live_ball(&env.sim);
                let psi = env.sim.physics_world().progress().psi_steps;
                let (score, lives) = env
                    .sim
                    .runtime_state()
                    .level_progress()
                    .map_or((0, 0), |p| (p.score, p.lives));
                let sr_ms = env.sim.hooks().timer_state().sr_api_ms;
                let sha = hash_physics_world(&env.sim);
                (
                    b.as_ref().map(|x| x.pos),
                    b.as_ref().map(|x| x.vel),
                    psi,
                    score,
                    lives,
                    sr_ms,
                    sha,
                )
            })
            .collect()
    }

    /// Capture in-memory checkpoints of the requested `slot_indices` in parallel into `beam_bank`.
    pub fn snapshot_slots(&mut self, slot_indices: &[usize]) -> Result<(), String> {
        let mut wanted = vec![false; self.envs.len()];
        for &idx in slot_indices {
            if idx >= self.envs.len() {
                return Err(format!("slot index {idx} out of range"));
            }
            wanted[idx] = true;
        }
        let captured: Result<Vec<Option<SlotSnapshot>>, String> = self.pool.install(|| {
            self.envs
                .par_iter_mut()
                .zip(wanted.par_iter())
                .map(|(slot, &w)| {
                    if w {
                        Ok(Some(slot.capture_snapshot()?))
                    } else {
                        Ok(None)
                    }
                })
                .collect()
        });
        let mut captured = captured?;
        let mut bank = Vec::with_capacity(slot_indices.len());
        for &idx in slot_indices {
            if let Some(s) = captured[idx].take() {
                bank.push(s);
            } else {
                bank.push(self.envs[idx].capture_snapshot()?);
            }
        }
        self.beam_bank = bank;
        Ok(())
    }

    /// Restore all `num_envs` slots in parallel from `beam_bank[bank_indices[i]]` and fill `obs_out`.
    pub fn restore_from_bank(
        &mut self,
        bank_indices: &[usize],
        obs_out: &mut [f32],
    ) -> Result<(), String> {
        if bank_indices.len() != self.num_envs || obs_out.len() != self.num_envs * OBS_DIM {
            return Err("restore_from_bank buffer length mismatch".into());
        }
        let traj = &self.traj;
        let bank = &self.beam_bank;
        self.pool.install(|| {
            self.envs
                .par_iter_mut()
                .zip(bank_indices.par_iter())
                .zip(obs_out.par_chunks_exact_mut(OBS_DIM))
                .try_for_each(|((env, &bi), obs_slice)| -> Result<(), String> {
                    let snap = bank
                        .get(bi)
                        .ok_or_else(|| format!("bank index {bi} out of range ({})", bank.len()))?;
                    let obs_arr: &mut [f32; OBS_DIM] = obs_slice.try_into().unwrap();
                    env.restore_snapshot(snap, traj, obs_arr)
                })
        })
    }

    pub fn clear_beam_bank(&mut self) {
        self.beam_bank.clear();
        self.beam_bank.shrink_to_fit();
    }

    /// Return the reference trajectory's canonical world-frame action (`0..9`) for every `ref_idx`.
    pub fn ref_world_actions(&self) -> Vec<u8> {
        self.traj.frames.iter().map(|f| f.action).collect()
    }

    /// Fast per-slot metrics for Beam Search ranking & diversity binning.
    pub fn slot_beam_metrics(&self) -> (Vec<i32>, Vec<u32>, Vec<i32>, Vec<f32>) {
        let n = self.envs.len();
        let mut active_idx = Vec::with_capacity(n);
        let mut collected_mask = Vec::with_capacity(n);
        let mut frames_elapsed = Vec::with_capacity(n);
        let mut arc_len = Vec::with_capacity(n);
        for e in &self.envs {
            active_idx.push(self.traj.frames[e.ref_idx].active_idx as i32);
            collected_mask.push(e.collected_mask);
            frames_elapsed.push(e.frames_elapsed as i32);
            arc_len.push(e.prev_arc_len);
        }
        (active_idx, collected_mask, frames_elapsed, arc_len)
    }

    /// Export a `.tas` recording starting from `seed_movie[..=anchor.movie_frame]` followed by
    /// the given discrete action sequence (each action held for `action_repeat` frames at 264 FPS).
    pub fn export_tas_bytes(
        &self,
        start_anchor: usize,
        actions: &[u8],
        action_repeat: usize,
    ) -> Result<Vec<u8>, String> {
        let anchor = self
            .anchors
            .get(start_anchor)
            .ok_or("start_anchor out of range")?;
        let mut frames = Vec::with_capacity(anchor.movie_frame + actions.len() * action_repeat + 64);
        // Exact prefix from seed movie up to and including `anchor.movie_frame`
        let prefix_end = (anchor.movie_frame + 1).min(self.traj.seed_movie.len());
        frames.extend_from_slice(&self.traj.seed_movie[..prefix_end]);
        for &act in actions {
            let cam_act =
                world_action_to_cam_action(act.min(8), anchor.cam_right, anchor.cam_fwd) as usize;
            let bits = u32::from(DIR_KEYS[cam_act]);
            for _ in 0..action_repeat {
                frames.push(TasFrame {
                    delta_ms: self.traj.delta_ms,
                    keys: bits,
                });
            }
        }
        // Pad a few neutral tail frames for finish settlement
        for _ in 0..64 {
            frames.push(TasFrame {
                delta_ms: self.traj.delta_ms,
                keys: 0,
            });
        }
        encode_tas(&frames)
    }
}
