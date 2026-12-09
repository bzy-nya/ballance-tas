//! V2 Zero-Prior Rust Engine (`BallanceZeroEnv`):
//! - 160-dim 100% objective observations (Rust BVH 3D static geometry probes + nearby dynamic bodies
//!   + independent 15-pickup state + checkpoints/finish + exact 500ms timer phase; ZERO reference line).
//! - Full legal 12-action space at strict 264 Hz (9 world-frame dirs + Shift+Left + Shift+Right + Space).
//! - Pure objective High-Score reward (exact continuous `-delta_ms/500` + real pickup/life points + finish).
//! - Double-buffered independent EnvGroups for CPU/GPU overlap + dedicated parallel SearchPool
//!   for AlphaZero-style Foreground & Background Tree Search + native Rust Go-Explore `PhysicsArchive`.
use crate::{
    archive::{CellKey, PhysicsArchive},
    geometry::{LevelLandmarks, StaticLevelMap},
    reference::{
        LiveBall, Sim, bootstrap_level01, find_cam_orient_ref, read_camera_axes, read_live_ball,
    },
    tas::{
        DIR_KEYS, TasFrame, cam_bits_to_world_action, decode_tas, encode_tas, expand_input,
        world_action_to_cam_action,
    },
};
use ballance_core::{
    input::InputFrame,
    observation::LevelPhase,
    tas_support::FrameEventFlags,
};
use rayon::prelude::*;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
};

pub const OBS_ZERO_DIM: usize = 160;
pub const NUM_ACTIONS_ZERO: usize = 12;

/// Extra legal non-directional action key bitmasks:
/// 9: Shift + Left (0x10 | 0x04 = 0x14, 90-deg camera CCW)
/// 10: Shift + Right (0x10 | 0x08 = 0x18, 90-deg camera CW)
/// 11: Space (0x20, camera raise)
const EXTRA_LEGAL_KEYS: [u32; 3] = [0x14, 0x18, 0x20];

/// 8 canonical world XZ unit vectors matching actions 1..9.
const RAY_DIRS_8: [(f32, f32); 8] = [
    (0.0, 1.0),
    (0.0, -1.0),
    (-1.0, 0.0),
    (1.0, 0.0),
    (-0.707_106_77, 0.707_106_77),
    (0.707_106_77, 0.707_106_77),
    (-0.707_106_77, -0.707_106_77),
    (0.707_106_77, -0.707_106_77),
];

const CARDINAL_DIRS_4: [(f32, f32); 4] = [(0.0, 1.0), (0.0, -1.0), (-1.0, 0.0), (1.0, 0.0)];

pub struct LegalPalette {
    /// Indices 0..9: camera-relative directional frames; 9..12: Shift+Left, Shift+Right, Space.
    frames: [InputFrame; NUM_ACTIONS_ZERO],
    raw_keys: [u32; NUM_ACTIONS_ZERO],
}

impl LegalPalette {
    pub fn build(delta_ms: f32) -> Result<Self, String> {
        let mut frames = Vec::with_capacity(NUM_ACTIONS_ZERO);
        let mut raw_keys = [0u32; NUM_ACTIONS_ZERO];
        for (i, &bits) in DIR_KEYS.iter().enumerate() {
            raw_keys[i] = u32::from(bits);
            frames.push(expand_input(delta_ms, raw_keys[i])?);
        }
        for (j, &bits) in EXTRA_LEGAL_KEYS.iter().enumerate() {
            raw_keys[9 + j] = bits;
            frames.push(expand_input(delta_ms, bits)?);
        }
        Ok(Self {
            frames: frames.try_into().map_err(|_| "palette len mismatch")?,
            raw_keys,
        })
    }

    #[inline]
    pub fn resolve(&self, action: u8, cam_right: [f32; 2], cam_fwd: [f32; 2]) -> (&InputFrame, u32) {
        let a = (action as usize).min(NUM_ACTIONS_ZERO - 1);
        let idx = if a < 9 {
            world_action_to_cam_action(a as u8, cam_right, cam_fwd) as usize
        } else {
            a
        };
        (&self.frames[idx], self.raw_keys[idx])
    }
}

/// Map raw TAS DirectInput bits to our 12-action space.
#[inline]
pub fn raw_keys_to_zero_action(keys: u32, cam_right: [f32; 2], cam_fwd: [f32; 2]) -> u8 {
    if (keys & 0x10) != 0 {
        if (keys & 0x04) != 0 {
            return 9; // Shift+Left
        }
        if (keys & 0x08) != 0 {
            return 10; // Shift+Right
        }
    }
    if (keys & 0x20) != 0 && (keys & 0x0f) == 0 {
        return 11; // Space
    }
    cam_bits_to_world_action(keys, cam_right, cam_fwd)
}

/// Build the 160-dim 100% objective, zero-human-prior observation vector.
#[allow(clippy::too_many_arguments)]
pub fn fill_zero_observation(
    sim: &Sim,
    ball: &LiveBall,
    geom: &StaticLevelMap,
    landmarks: &LevelLandmarks,
    cam_right: [f32; 2],
    cam_fwd: [f32; 2],
    collected_mask: u32,
    prev_action: u8,
    sr_ms: f32,
    out: &mut [f32; OBS_ZERO_DIM],
) {
    // [0..12] Ball full dynamics
    out[0] = (ball.vel[0] / 20.0).clamp(-5.0, 5.0);
    out[1] = (ball.vel[1] / 20.0).clamp(-5.0, 5.0);
    out[2] = (ball.vel[2] / 20.0).clamp(-5.0, 5.0);
    out[3] = (ball.ang_vel[0] / 20.0).clamp(-5.0, 5.0);
    out[4] = (ball.ang_vel[1] / 20.0).clamp(-5.0, 5.0);
    out[5] = (ball.ang_vel[2] / 20.0).clamp(-5.0, 5.0);
    let horz_speed = ball.vel[0].hypot(ball.vel[2]);
    let speed = (horz_speed * horz_speed + ball.vel[1] * ball.vel[1]).sqrt();
    out[6] = (speed / 20.0).clamp(0.0, 5.0);
    out[7] = (horz_speed / 20.0).clamp(0.0, 5.0);
    let (vdx, vdz) = if horz_speed > 0.25 {
        (ball.vel[0] / horz_speed, ball.vel[2] / horz_speed)
    } else {
        (cam_fwd[0], cam_fwd[1])
    };
    out[8] = vdx;
    out[9] = vdz;
    out[10] = (ball.vel[1] / 10.0).clamp(-3.0, 3.0);
    out[11] = if ball.contacts == 0 { 1.0 } else { 0.0 };

    // [12..16] Ball material one-hot (Wood/Stone/Paper) + sector
    out[12] = if ball.kind == 0 { 1.0 } else { 0.0 };
    out[13] = if ball.kind == 1 { 1.0 } else { 0.0 };
    out[14] = if ball.kind == 2 { 1.0 } else { 0.0 };
    out[15] = (ball.sector as f32 / 4.0).clamp(0.0, 2.0);

    // [16..24] Tactile physics contact geometry
    out[16] = (ball.contacts as f32 / 10.0).clamp(0.0, 1.0);
    out[17] = ball.contact_normal[0].clamp(-1.0, 1.0);
    out[18] = ball.contact_normal[1].clamp(-1.0, 1.0);
    out[19] = ball.contact_normal[2].clamp(-1.0, 1.0);
    out[20] = (ball.contact_offset[0] / 2.0).clamp(-2.0, 2.0);
    out[21] = (ball.contact_offset[1] / 2.0).clamp(-2.0, 2.0);
    out[22] = (ball.contact_offset[2] / 2.0).clamp(-2.0, 2.0);
    out[23] = ((1.0 + ball.contact_impulse).ln() / 5.0).clamp(0.0, 3.0);

    // [24..28] Camera horizontal basis (explicitly observable since Shift rotation is legal)
    out[24] = cam_right[0];
    out[25] = cam_right[1];
    out[26] = cam_fwd[0];
    out[27] = cam_fwd[1];

    // [28..40] Previous action one-hot (12 dims)
    out[28..40].fill(0.0);
    out[28 + (prev_action as usize).min(NUM_ACTIONS_ZERO - 1)] = 1.0;

    // [40..43] Normalized world coordinates
    out[40] = (ball.pos[0] / 400.0).clamp(-3.0, 3.0);
    out[41] = (ball.pos[1] / 100.0).clamp(-3.0, 3.0);
    out[42] = (ball.pos[2] / 500.0).clamp(-3.0, 3.0);

    // [43..67] 4-frequency Fourier position encoding (24 dims)
    const FREQS: [f32; 4] = [0.015, 0.045, 0.135, 0.405];
    let mut cursor = 43;
    for &freq in &FREQS {
        for &coord in &ball.pos {
            let (s, c) = (coord * freq).sin_cos();
            out[cursor] = s;
            out[cursor + 1] = c;
            cursor += 2;
        }
    }

    // [67..81] Top-2 nearest dynamic movable bodies (wooden boxes, bridge, seesaw, airship)
    let mut best1 = (f32::INFINITY, [0.0f32; 3], [0.0f32; 3], 0.0f32);
    let mut best2 = (f32::INFINITY, [0.0f32; 3], [0.0f32; 3], 0.0f32);
    for body in sim.physics_world().movable_bodies() {
        if body.id == ball.id {
            continue;
        }
        let o = body.origin();
        let dp = [
            o[0] as f32 - ball.pos[0],
            o[1] as f32 - ball.pos[1],
            o[2] as f32 - ball.pos[2],
        ];
        let d2 = dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2];
        if d2 < best2.0 {
            let bv = body.observed_velocity();
            let dv = [bv[0] - ball.vel[0], bv[1] - ball.vel[1], bv[2] - ball.vel[2]];
            let awake = if body.sleeping { 0.5 } else { 1.0 };
            if d2 < best1.0 {
                best2 = best1;
                best1 = (d2, dp, dv, awake);
            } else {
                best2 = (d2, dp, dv, awake);
            }
        }
    }
    for (k, entry) in [best1, best2].iter().enumerate() {
        let base = 67 + k * 7;
        if entry.0 < 3600.0 {
            out[base] = (entry.1[0] / 30.0).clamp(-2.0, 2.0);
            out[base + 1] = (entry.1[1] / 30.0).clamp(-2.0, 2.0);
            out[base + 2] = (entry.1[2] / 30.0).clamp(-2.0, 2.0);
            out[base + 3] = (entry.2[0] / 20.0).clamp(-5.0, 5.0);
            out[base + 4] = (entry.2[1] / 20.0).clamp(-5.0, 5.0);
            out[base + 5] = (entry.2[2] / 20.0).clamp(-5.0, 5.0);
            out[base + 6] = entry.3;
        } else {
            out[base..base + 7].fill(0.0);
        }
    }

    // [81..96] 15-bit independent pickup collected mask
    let n_pickups = landmarks.pickups.len().min(15);
    for i in 0..15 {
        out[81 + i] = if i < n_pickups && ((collected_mask >> i) & 1) != 0 {
            1.0
        } else {
            0.0
        };
    }

    // [96..108] 3 nearest UNCOLLECTED pickups (completely order-independent!)
    let mut near = [(f32::INFINITY, [0.0f32; 3], 0.0f32); 3];
    let mut remaining = 0usize;
    for (i, p) in landmarks.pickups.iter().take(15).enumerate() {
        if ((collected_mask >> i) & 1) != 0 {
            continue;
        }
        remaining += 1;
        let dp = [
            p.pos[0] - ball.pos[0],
            p.pos[1] - ball.pos[1],
            p.pos[2] - ball.pos[2],
        ];
        let d2 = dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2];
        if d2 < near[2].0 {
            let is_life = if p.is_life { 1.0 } else { -1.0 };
            if d2 < near[0].0 {
                near[2] = near[1];
                near[1] = near[0];
                near[0] = (d2, dp, is_life);
            } else if d2 < near[1].0 {
                near[2] = near[1];
                near[1] = (d2, dp, is_life);
            } else {
                near[2] = (d2, dp, is_life);
            }
        }
    }
    for (k, entry) in near.iter().enumerate() {
        let base = 96 + k * 4;
        if entry.0.is_finite() {
            out[base] = (entry.1[0] / 40.0).clamp(-3.0, 3.0);
            out[base + 1] = (entry.1[1] / 40.0).clamp(-3.0, 3.0);
            out[base + 2] = (entry.1[2] / 40.0).clamp(-3.0, 3.0);
            out[base + 3] = entry.2;
        } else {
            out[base..base + 4].fill(0.0);
        }
    }

    // [108..116] Next Checkpoint vector (3), Finish vector (3), remaining pickups (1), lives (1)
    let cp_idx = (ball.sector.max(0) as usize).min(landmarks.checkpoints.len().saturating_sub(1));
    if let Some(cp) = landmarks.checkpoints.get(cp_idx) {
        out[108] = ((cp[0] - ball.pos[0]) / 80.0).clamp(-3.0, 3.0);
        out[109] = ((cp[1] - ball.pos[1]) / 80.0).clamp(-3.0, 3.0);
        out[110] = ((cp[2] - ball.pos[2]) / 80.0).clamp(-3.0, 3.0);
    } else {
        out[108..111].fill(0.0);
    }
    out[111] = ((landmarks.finish_pos[0] - ball.pos[0]) / 250.0).clamp(-3.0, 3.0);
    out[112] = ((landmarks.finish_pos[1] - ball.pos[1]) / 100.0).clamp(-3.0, 3.0);
    out[113] = ((landmarks.finish_pos[2] - ball.pos[2]) / 250.0).clamp(-3.0, 3.0);
    out[114] = remaining as f32 / 15.0;
    out[115] = (ball.lives as f32 / 8.0).clamp(0.0, 2.0);

    // [116..120] Exact timer, 500ms scoring-tick phase, score, continuous pace
    out[116] = (sr_ms / 100_000.0).clamp(0.0, 3.0);
    out[117] = (sr_ms.rem_euclid(500.0)) / 500.0;
    out[118] = (ball.score as f32 / 3500.0).clamp(-1.0, 2.0);
    let continuous_hs =
        (ball.score + 200 * ball.lives + 100) as f32 - (sr_ms.rem_euclid(500.0)) / 500.0;
    out[119] = (continuous_hs / 5000.0).clamp(-1.0, 2.0);

    // [120..152] 16-point Multi-Ring + Velocity-Ahead Local 3D Floor/Void Probes (32 dims)
    // 8 inner ring probes (r = 2.5)
    let bx = ball.pos[0];
    let by = ball.pos[1];
    let bz = ball.pos[2];
    let mut gcur = 120;
    for &(dx, dz) in &RAY_DIRS_8 {
        let (dy, has) = geom.probe_floor(bx + dx * 2.5, bz + dz * 2.5, by);
        out[gcur] = dy;
        out[gcur + 1] = has;
        gcur += 2;
    }
    // 4 outer cardinal probes (r = 6.5)
    for &(dx, dz) in &CARDINAL_DIRS_4 {
        let (dy, has) = geom.probe_floor(bx + dx * 6.5, bz + dz * 6.5, by);
        out[gcur] = dy;
        out[gcur + 1] = has;
        gcur += 2;
    }
    // 4 velocity-aligned lookahead probes (+2.5, +5.5, +10.0, +16.0)
    for &dist in &[2.5f32, 5.5, 10.0, 16.0] {
        let (dy, has) = geom.probe_floor(bx + vdx * dist, bz + vdz * dist, by);
        out[gcur] = dy;
        out[gcur + 1] = has;
        gcur += 2;
    }

    // [152..160] 8-direction horizontal wall/railing distance probes at y + 0.4, max_dist = 10.0
    for (k, &(dx, dz)) in RAY_DIRS_8.iter().enumerate() {
        out[152 + k] = geom.raycast_wall_xz(bx, by + 0.4, bz, dx, dz, 10.0);
    }
}

/// Exact continuous High Score estimate at any instant (100% aligned with final Level 01 score).
#[inline]
pub fn continuous_high_score(score: i32, lives: i32, sr_ms: f32) -> f32 {
    (score + 200 * lives + 100) as f32 - (sr_ms.rem_euclid(500.0)) / 500.0
}

#[derive(Clone, Copy, Default)]
pub struct ZeroStepInfo {
    pub reward: f32,
    pub pure_points_delta: f32,
    pub terminated: bool,
    pub truncated: bool,
    pub finished: bool,
    pub dead: bool,
    pub stalled: bool,
    pub pickup_delta: i32,
    pub score: i32,
    pub lives: i32,
    pub sector: i32,
    pub pickup_count: i32,
    pub sr_ms: f32,
    pub active_frames: u32,
    pub frames_executed: u16,
    pub archive_admitted: bool,
    pub archive_slot: i32,
}

#[derive(Clone)]
pub struct FinishedRecord {
    pub score: i32,
    pub lives: i32,
    pub energy: i32,
    pub sr_ms: f32,
    pub active_frames: u32,
    pub pickup_count: u8,
    pub full_keys: Vec<u32>,
}

struct ZeroSlot {
    sim: Sim,
    cam_ref_id: Option<u32>,
    cam_right: [f32; 2],
    cam_fwd: [f32; 2],
    archive_slot: usize,
    parent_history_id: u32,
    delta_keys: Vec<u32>,
    collected_mask: u32,
    point_cooldown: u8,
    prev_action: u8,
    lives: i32,
    score: i32,
    sector: i32,
    sr_ms: f32,
    active_frames: u32,
    steps_taken: usize,
    last_move_pos: [f32; 3],
    frames_stalled: usize,
    frames_missing_ball: usize,
    frames_since_archive_check: usize,
    visited_voxels: std::collections::HashSet<(i16, i16, i16)>,
    frames_no_new_voxel: usize,
    voxel_prev_pk: u32,
    voxel_prev_sec: i32,
}

impl ZeroSlot {
    fn new(sim: Sim) -> Self {
        Self {
            sim,
            cam_ref_id: None,
            cam_right: [1.0, 0.0],
            cam_fwd: [0.0, 1.0],
            archive_slot: 0,
            parent_history_id: 0,
            delta_keys: Vec::with_capacity(4096),
            collected_mask: 0,
            point_cooldown: 0,
            prev_action: 0,
            lives: 3,
            score: 1000,
            sector: 0,
            sr_ms: 0.0,
            active_frames: 0,
            steps_taken: 0,
            last_move_pos: [0.0; 3],
            frames_stalled: 0,
            frames_missing_ball: 0,
            frames_since_archive_check: 0,
            visited_voxels: std::collections::HashSet::with_capacity(256),
            frames_no_new_voxel: 0,
            voxel_prev_pk: 0,
            voxel_prev_sec: 0,
        }
    }

    fn reset_to_archive_entry(
        &mut self,
        slot_idx: usize,
        entry: &crate::archive::ArchiveEntry,
        geom: &StaticLevelMap,
        landmarks: &LevelLandmarks,
        obs_out: &mut [f32; OBS_ZERO_DIM],
    ) -> Result<(), String> {
        self.sim
            .restore_checkpoint(&entry.checkpoint)
            .map_err(|e| format!("restore archive slot {slot_idx}: {e}"))?;
        self.cam_ref_id = entry.cam_ref_id;
        self.cam_right = entry.cam_right;
        self.cam_fwd = entry.cam_fwd;
        self.archive_slot = slot_idx;
        self.parent_history_id = entry.history_id;
        self.delta_keys.clear();
        self.collected_mask = entry.collected_mask;
        self.point_cooldown = 0;
        self.prev_action = entry.prev_action;
        self.lives = entry.lives;
        self.score = entry.score;
        self.sector = entry.sector;
        self.sr_ms = entry.sr_ms;
        self.active_frames = entry.active_frames;
        self.steps_taken = 0;
        self.last_move_pos = entry.pos;
        self.frames_stalled = 0;
        self.frames_missing_ball = 0;
        self.frames_since_archive_check = 0;
        self.visited_voxels.clear();
        self.frames_no_new_voxel = 0;
        self.voxel_prev_pk = entry.collected_mask.count_ones();
        self.voxel_prev_sec = entry.sector;

        if let Some(ball) = read_live_ball(&self.sim) {
            self.last_move_pos = ball.pos;
            fill_zero_observation(
                &self.sim,
                &ball,
                geom,
                landmarks,
                self.cam_right,
                self.cam_fwd,
                self.collected_mask,
                self.prev_action,
                self.sr_ms,
                obs_out,
            );
        } else {
            obs_out.fill(0.0);
        }
        Ok(())
    }
}

/// Lightweight pre-checkpoint candidate info: we only allocate the ~0.64 MB `SimulationCheckpoint`
/// AFTER verifying `archive.should_admit(cell, score_pace, sr_ms)`!
struct PendingCandidate {
    cell: CellKey,
    score_pace: f32,
    sr_ms: f32,
    pos: [f32; 3],
    local_idx: usize,
}

/// Pure step logic shared by `EnvGroup` and `SearchPool`.
/// Never allocates a `SimulationCheckpoint` during stepping — returns a lightweight
/// `PendingCandidate` so the caller only checkpoints states that actually beat the Archive!
#[allow(clippy::too_many_arguments)]
fn step_slot_once(
    slot: &mut ZeroSlot,
    action: u8,
    repeat: usize,
    delta_ms: f32,
    palette: &LegalPalette,
    geom: &StaticLevelMap,
    landmarks: &LevelLandmarks,
    max_steps: usize,
    stall_frames: usize,
    finish_bonus: f32,
    death_penalty: f32,
    reward_scale: f32,
    archive_check_stride: usize,
    obs_out: &mut [f32; OBS_ZERO_DIM],
) -> Result<(ZeroStepInfo, Option<PendingCandidate>, Option<FinishedRecord>), String> {
    let mut finished = false;
    let mut dead = false;
    let mut frames_executed = 0u16;
    let mut pickups_delta = 0i32;
    let mut pickup_pts = 0.0f32;
    let mut latest_ball: Option<LiveBall> = None;

    for _ in 0..repeat {
        let (input, raw_key) = palette.resolve(action, slot.cam_right, slot.cam_fwd);
        if slot.sim.step_headless(input).is_err() {
            // Extreme off-track physics jam (e.g. collision event work limit exceeded):
            // treat this single slot as dead so training/search NEVER aborts over 48h!
            dead = true;
            frames_executed += 1;
            break;
        }
        slot.delta_keys.push(raw_key);
        frames_executed += 1;

        let events = slot.sim.hooks().frame_events();
        let phase = slot.sim.hooks().phase();
        let paused = phase == Some(LevelPhase::Paused);
        if !paused {
            slot.active_frames += 1;
        }
        slot.sr_ms = slot.sim.hooks().timer_state().sr_api_ms;

        // Refresh camera axes when Shift rotation/Space was triggered or periodically
        if action >= 9 || (slot.active_frames & 7) == 0 {
            let (cr, cf) = read_camera_axes(&slot.sim, slot.cam_ref_id);
            slot.cam_right = cr;
            slot.cam_fwd = cf;
        }

        if let Some(b) = read_live_ball(&slot.sim) {
            slot.frames_missing_ball = 0;
            if slot.point_cooldown > 0 {
                slot.point_cooldown -= 1;
            }
            // Independent order-free pickup detection
            if b.lives > slot.lives && slot.lives > 0 {
                pickups_delta += 1;
                pickup_pts += 200.0 * (b.lives - slot.lives) as f32;
                mark_nearest_pickup(&mut slot.collected_mask, &landmarks.pickups, b.pos, true);
            }
            if b.score - slot.score >= 40 && slot.score > 0 {
                if slot.point_cooldown == 0 {
                    pickups_delta += 1;
                    pickup_pts += 220.0;
                    slot.point_cooldown = 4;
                    mark_nearest_pickup(&mut slot.collected_mask, &landmarks.pickups, b.pos, false);
                }
            }
            if b.lives < slot.lives {
                dead = true;
            }
            // Purely physical void-fall detection (ZERO human prior, ZERO false positives on jumps/rails!):
            // Terminates immediately if ball falls strictly below the lowest static floor in the level,
            // OR is in fast freefall (`vel_y < -14.5`) with NO walkable surface in a 12x12 footprint
            // beneath either current or forward-projected position.
            if b.pos[1] < geom.min_floor_y - 3.5
                || (b.contacts == 0
                    && b.vel[1] < -14.5
                    && !geom.has_any_floor_in_3x3(b.pos[0], b.pos[2], b.pos[1])
                    && !geom.has_any_floor_in_3x3(
                        b.pos[0] + b.vel[0] * 0.5,
                        b.pos[2] + b.vel[2] * 0.5,
                        b.pos[1],
                    ))
            {
                dead = true;
            }
            slot.lives = b.lives;
            slot.score = b.score;
            slot.sector = b.sector;
            latest_ball = Some(b);
        } else {
            // Ball vanished into respawn animation (never feed 400 all-zero frames into Replay!)
            slot.frames_missing_ball += 1;
            if slot.frames_missing_ball >= 6 {
                dead = true;
            }
        }

        if events.intersects(FrameEventFlags::DEAD.union(FrameEventFlags::GAME_OVER)) {
            dead = true;
        }
        if events.contains(FrameEventFlags::FINISH_REACHED) {
            finished = true;
        }
        if dead || finished {
            break;
        }
    }

    slot.steps_taken += 1;
    slot.prev_action = action.min((NUM_ACTIONS_ZERO - 1) as u8);
    slot.frames_since_archive_check += frames_executed as usize;

    // Purely physical anti-freeze & anti-circling liveness check (ZERO human prior!):
    // 1) Local micro-freeze check (`stall_frames`), AND
    // 2) Episode-local 6x4x6m visited-voxel liveness: terminates any back-and-forth circling
    //    on safe platforms within `stall_frames.max(900)` frames (WR max is only 270f = 1.02s!).
    let mut stalled = false;
    if let Some(ref b) = latest_ball {
        let d2 = (b.pos[0] - slot.last_move_pos[0]).powi(2)
            + (b.pos[1] - slot.last_move_pos[1]).powi(2)
            + (b.pos[2] - slot.last_move_pos[2]).powi(2);
        if d2 > 0.64 {
            slot.last_move_pos = b.pos;
            slot.frames_stalled = 0;
        } else {
            slot.frames_stalled += frames_executed as usize;
            if stall_frames > 0 && slot.frames_stalled >= stall_frames {
                stalled = true;
            }
        }
        if stall_frames > 0 && !stalled {
            let v = (
                (b.pos[0] / 6.0).floor() as i16,
                (b.pos[1] / 4.0).floor() as i16,
                (b.pos[2] / 6.0).floor() as i16,
            );
            let pk_now = slot.collected_mask.count_ones();
            if slot.visited_voxels.insert(v)
                || pk_now > slot.voxel_prev_pk
                || b.sector > slot.voxel_prev_sec
            {
                slot.frames_no_new_voxel = 0;
                slot.voxel_prev_pk = pk_now;
                slot.voxel_prev_sec = b.sector;
            } else {
                slot.frames_no_new_voxel += frames_executed as usize;
                if slot.frames_no_new_voxel >= stall_frames.max(900) {
                    stalled = true;
                }
            }
        }
    }

    // Pure High Score objective reward:
    // Exact continuous time points lost = -(frames_executed * delta_ms) / 500.0
    // + exact pickup points (200 per life, 220 per point) + finish bonus - death/stall penalty
    let time_pts = -(f32::from(frames_executed) * delta_ms) / 500.0;
    let pure_points_delta = pickup_pts + time_pts;
    let mut reward = pure_points_delta * reward_scale;
    // Allow full-level completion when starting from Start Anchor 0 (slot 0)!
    let eff_max_steps = if slot.archive_slot == 0 {
        max_steps.max(13_000)
    } else {
        max_steps
    };
    let mut terminated = finished || dead || stalled;
    let mut truncated = !terminated && slot.steps_taken >= eff_max_steps;
    if finished {
        reward += finish_bonus;
    } else if dead || stalled {
        reward -= death_penalty;
    } else if truncated && slot.archive_slot == 0 {
        // Failing to finish from Start-0 within 98s is a true terminal failure (never bootstrap V>0!)
        reward -= death_penalty;
        terminated = true;
        truncated = false;
    }

    let mut finish_rec: Option<FinishedRecord> = None;
    if finished {
        let energy = slot.score;
        let lives = slot.lives;
        let final_score = energy + 200 * lives + 100;
        finish_rec = Some(FinishedRecord {
            score: final_score,
            lives,
            energy,
            sr_ms: slot.sr_ms,
            active_frames: slot.active_frames,
            pickup_count: slot.collected_mask.count_ones() as u8,
            full_keys: slot.delta_keys.clone(), // parent history will be prepended by caller
        });
    }

    let mut candidate: Option<PendingCandidate> = None;
    if !terminated
        && archive_check_stride > 0
        && slot.frames_since_archive_check >= archive_check_stride
        && let Some(ref b) = latest_ball
    {
        slot.frames_since_archive_check = 0;
        let pickup_count = slot.collected_mask.count_ones() as u8;
        let cell = CellKey::from_state(b.pos, b.vel, b.kind, pickup_count, b.sector);
        let score_pace = continuous_high_score(slot.score, slot.lives, slot.sr_ms);
        candidate = Some(PendingCandidate {
            cell,
            score_pace,
            sr_ms: slot.sr_ms,
            pos: b.pos,
            local_idx: 0,
        });
    }

    if let Some(ref b) = latest_ball {
        fill_zero_observation(
            &slot.sim,
            b,
            geom,
            landmarks,
            slot.cam_right,
            slot.cam_fwd,
            slot.collected_mask,
            slot.prev_action,
            slot.sr_ms,
            obs_out,
        );
    } else {
        obs_out.fill(0.0);
    }

    let info = ZeroStepInfo {
        reward,
        pure_points_delta,
        terminated,
        truncated,
        finished,
        dead,
        stalled,
        pickup_delta: pickups_delta,
        score: slot.score + 200 * slot.lives + 100,
        lives: slot.lives,
        sector: slot.sector,
        pickup_count: slot.collected_mask.count_ones() as i32,
        sr_ms: slot.sr_ms,
        active_frames: slot.active_frames,
        frames_executed,
        archive_admitted: false,
        archive_slot: slot.archive_slot as i32,
    };

    Ok((info, candidate, finish_rec))
}

#[inline]
fn mark_nearest_pickup(
    mask: &mut u32,
    pickups: &[crate::geometry::ObjectivePickup],
    pos: [f32; 3],
    is_life: bool,
) {
    let mut best_i: Option<usize> = None;
    let mut best_d2 = f32::INFINITY;
    for (i, p) in pickups.iter().take(15).enumerate() {
        if p.is_life != is_life || ((*mask >> i) & 1) != 0 {
            continue;
        }
        let d2 = (p.pos[0] - pos[0]).powi(2)
            + (p.pos[1] - pos[1]).powi(2)
            + (p.pos[2] - pos[2]).powi(2);
        if d2 < best_d2 {
            best_d2 = d2;
            best_i = Some(i);
        }
    }
    if let Some(i) = best_i {
        *mask |= 1u32 << i;
    }
}

struct EnvGroup {
    slots: Vec<ZeroSlot>,
}

/// Seed offline transition batch extracted directly in objective 160-dim zero-prior space
/// for Phase 1 Replay pre-fill (NO BC-KL lock!).
pub struct SeedOfflineBatch {
    pub obs: Vec<f32>,          // [T * 160]
    pub actions: Vec<u8>,       // [T]
    pub rewards: Vec<f32>,      // [T]
    pub dones: Vec<bool>,       // [T]
    pub rem_score: Vec<f32>,    // [T] exact remaining High Score points (scaled)
    pub rem_time_sec: Vec<f32>, // [T] exact remaining active seconds to finish
    pub num_steps: usize,
}

pub struct ZeroEnvCore {
    pub num_envs: usize,
    pub group_size: usize,
    pub action_repeat: AtomicUsize,
    pub max_steps: AtomicUsize,
    pub stall_frames: AtomicUsize,
    pub archive_check_stride: AtomicUsize,
    pub start_prob_bits: AtomicU32,
    pub auto_reset: AtomicBool,
    pub finish_bonus_bits: AtomicU32,
    pub death_penalty_bits: AtomicU32,
    pub reward_scale_bits: AtomicU32,
    pub delta_ms: f32,
    pub geom: Arc<StaticLevelMap>,
    pub landmarks: Arc<LevelLandmarks>,
    pub palette: Arc<LegalPalette>,
    pub pool: rayon::ThreadPool,
    /// Two independent groups for double-buffered CPU/GPU overlap!
    groups: [Mutex<EnvGroup>; 2],
    /// Dedicated parallel scratch pool for batched Foreground/Background Tree Search!
    search_slots: Mutex<Vec<ZeroSlot>>,
    pub archive: Mutex<PhysicsArchive>,
    pub finished_records: Mutex<Vec<FinishedRecord>>,
    rng_counter: Mutex<u64>,
}

impl ZeroEnvCore {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        assets_dir: &Path,
        seed_tas_path: &Path,
        num_envs: usize,
        search_pool_size: usize,
        threads: usize,
        action_repeat: usize,
        max_steps: usize,
        max_archive_entries: usize,
        instant_extra_rewards: bool,
        seed: u64,
    ) -> Result<Self, String> {
        if num_envs < 2 || !num_envs.is_multiple_of(2) {
            return Err("num_envs must be even and >= 2 for double-buffered stepping".into());
        }
        let bytes = std::fs::read(seed_tas_path)
            .map_err(|e| format!("read {}: {e}", seed_tas_path.display()))?;
        let movie = decode_tas(&bytes)?;
        let delta_ms = movie.first().ok_or("empty seed TAS")?.delta_ms;
        let hz = 1000.0 / f64::from(delta_ms);
        if (hz - 264.0).abs() > 1e-2
            || movie.iter().any(|f| f.delta_ms.to_bits() != delta_ms.to_bits())
        {
            return Err(format!("seed TAS must be exact 264 Hz (got {hz:.3} Hz)"));
        }

        let palette = Arc::new(LegalPalette::build(delta_ms)?);
        let mut sim = bootstrap_level01(assets_dir, instant_extra_rewards)?;

        // Replay seed TAS once to discover exact start frame (COUNTER_ACTIVE), pickup coords,
        // and build StaticLevelMap directly from the physics world!
        let mut counter_active_frame: Option<usize> = None;
        let mut start_cp: Option<crate::reference::Cp> = None;
        let mut start_ball: Option<LiveBall> = None;
        let mut cam_ref_id: Option<u32> = None;
        let mut start_cam = ([1.0f32, 0.0], [0.0f32, 1.0]);
        let mut start_sr_ms = 0.0f32;
        let mut fallback_pickups: Vec<([f32; 3], bool)> = Vec::new();
        let mut fallback_checkpoints: Vec<[f32; 3]> = Vec::new();
        let mut fallback_finish: Option<[f32; 3]> = None;
        let mut prev_score = 0i32;
        let mut prev_lives = 0i32;
        let mut last_point_frame = 0usize;
        let mut geom_opt: Option<StaticLevelMap> = None;

        for (i, tf) in movie.iter().enumerate() {
            let inp = expand_input(tf.delta_ms, tf.keys)?;
            sim.step_headless(&inp)
                .map_err(|e| format!("zero_env bootstrap frame {i}: {e}"))?;
            let events = sim.hooks().frame_events();
            if events.contains(FrameEventFlags::COUNTER_ACTIVE) && counter_active_frame.is_none() {
                counter_active_frame = Some(i);
                cam_ref_id = find_cam_orient_ref(&sim);
                start_cam = read_camera_axes(&sim, cam_ref_id);
                start_sr_ms = sim.hooks().timer_state().sr_api_ms;
                start_cp = Some(sim.checkpoint().map_err(|e| format!("start cp: {e}"))?);
                geom_opt = Some(StaticLevelMap::build_from_sim(&sim, 4.0));
                if let Some(b) = read_live_ball(&sim) {
                    prev_score = b.score;
                    prev_lives = b.lives;
                    start_ball = Some(b);
                }
            } else if counter_active_frame.is_some()
                && let Some(b) = read_live_ball(&sim)
            {
                if events.contains(FrameEventFlags::POST_CHECKPOINT) {
                    fallback_checkpoints.push(b.pos);
                }
                if events.contains(FrameEventFlags::FINISH_REACHED) {
                    fallback_finish = Some(b.pos);
                }
                if b.lives > prev_lives && prev_lives > 0 {
                    fallback_pickups.push((b.pos, true));
                }
                if b.score - prev_score >= 40 && prev_score > 0 && i.saturating_sub(last_point_frame) > 4 {
                    fallback_pickups.push((b.pos, false));
                    last_point_frame = i;
                }
                prev_score = b.score;
                prev_lives = b.lives;
            }
            if events.contains(FrameEventFlags::FINISH_REACHED) {
                break;
            }
        }

        let start_frame = counter_active_frame.ok_or("seed TAS never reached COUNTER_ACTIVE")?;
        let start_cp = start_cp.ok_or("missing start checkpoint")?;
        let start_ball = start_ball.ok_or("missing start ball")?;
        let geom = Arc::new(geom_opt.ok_or("missing static level map")?);
        let landmarks = Arc::new(LevelLandmarks::extract_from_sim(
            &sim,
            &fallback_pickups,
            &fallback_checkpoints,
            fallback_finish,
        ));

        let startup_keys: Vec<u32> = movie[..=start_frame].iter().map(|f| f.keys).collect();
        let mut archive = PhysicsArchive::new(max_archive_entries, delta_ms, startup_keys);

        let start_cell = CellKey::from_state(
            start_ball.pos,
            start_ball.vel,
            start_ball.kind,
            0,
            start_ball.sector,
        );
        let start_pace = continuous_high_score(start_ball.score, start_ball.lives, start_sr_ms);
        archive.insert_start_entry(
            start_cell,
            start_pace,
            start_sr_ms,
            0,
            start_ball.score,
            start_ball.lives,
            start_ball.sector,
            0,
            0,
            cam_ref_id,
            start_cam.0,
            start_cam.1,
            start_ball.pos,
            start_cp
                .try_clone()
                .map_err(|e| format!("clone start_cp: {e}"))?,
        );

        let pool = crate::vec_env::build_pinned_pool_pub(threads)?;
        let group_size = num_envs / 2;

        // Allocate all live Simulation slots + search scratch slots in parallel from start_cp
        let make_slots = |count: usize| -> Result<Vec<ZeroSlot>, String> {
            pool.install(|| {
                (0..count)
                    .into_par_iter()
                    .map(|_| {
                        let s = start_cp
                            .clone_simulation()
                            .map_err(|e| format!("clone zero sim: {e}"))?;
                        Ok(ZeroSlot::new(s))
                    })
                    .collect()
            })
        };

        let g0 = make_slots(group_size)?;
        let g1 = make_slots(group_size)?;
        let search_vec = make_slots(search_pool_size.max(16))?;

        let core = Self {
            num_envs,
            group_size,
            action_repeat: AtomicUsize::new(action_repeat.max(1)),
            max_steps: AtomicUsize::new(max_steps.max(16)),
            stall_frames: AtomicUsize::new(600),
            archive_check_stride: AtomicUsize::new(128),
            start_prob_bits: AtomicU32::new(0.15f32.to_bits()),
            auto_reset: AtomicBool::new(true),
            finish_bonus_bits: AtomicU32::new(10.0f32.to_bits()),
            death_penalty_bits: AtomicU32::new(12.0f32.to_bits()),
            reward_scale_bits: AtomicU32::new(0.01f32.to_bits()),
            delta_ms,
            geom,
            landmarks,
            palette,
            pool,
            groups: [Mutex::new(EnvGroup { slots: g0 }), Mutex::new(EnvGroup { slots: g1 })],
            search_slots: Mutex::new(search_vec),
            archive: Mutex::new(archive),
            finished_records: Mutex::new(Vec::new()),
            rng_counter: Mutex::new(seed.max(1)),
        };

        // Inject initial seed trajectory into Archive (Phase 1 seed, NOT protected so Go-Explore
        // can overwrite every single cell with faster/better routes!)
        core.inject_seed_tas(seed_tas_path, 192, instant_extra_rewards)?;

        Ok(core)
    }

    #[inline]
    pub fn get_action_repeat(&self) -> usize {
        self.action_repeat.load(Ordering::Relaxed)
    }
    #[inline]
    pub fn get_start_prob(&self) -> f32 {
        f32::from_bits(self.start_prob_bits.load(Ordering::Relaxed))
    }
    #[inline]
    pub fn get_finish_bonus(&self) -> f32 {
        f32::from_bits(self.finish_bonus_bits.load(Ordering::Relaxed))
    }
    #[inline]
    pub fn get_death_penalty(&self) -> f32 {
        f32::from_bits(self.death_penalty_bits.load(Ordering::Relaxed))
    }
    #[inline]
    pub fn get_reward_scale(&self) -> f32 {
        f32::from_bits(self.reward_scale_bits.load(Ordering::Relaxed))
    }

    fn next_rng_seed(&self) -> u64 {
        let mut g = self.rng_counter.lock().unwrap();
        *g = g.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *g
    }

    /// Inject any `.tas` trajectory into the Go-Explore Archive AND return its exact 160-dim
    /// objective offline transition batch for Phase 1 Replay pre-fill (ZERO BC-KL lock!).
    pub fn inject_seed_tas(
        &self,
        tas_path: &Path,
        stride_frames: usize,
        instant_extra_rewards: bool,
    ) -> Result<SeedOfflineBatch, String> {
        let bytes = std::fs::read(tas_path)
            .map_err(|e| format!("read seed {}: {e}", tas_path.display()))?;
        let movie = decode_tas(&bytes)?;
        let mut sim = bootstrap_level01(
            tas_path
                .parent()
                .and_then(|_| Some(Path::new("assets")))
                .unwrap_or(Path::new("assets")),
            instant_extra_rewards,
        )?;

        let mut started = false;
        let mut cam_ref_id: Option<u32> = None;
        let mut collected_mask = 0u32;
        let mut point_cooldown = 0u8;
        let mut prev_score = 0i32;
        let mut prev_lives = 0i32;
        let mut active_frames = 0u32;
        let mut parent_hid = 0u32;
        let mut delta_keys: Vec<u32> = Vec::with_capacity(stride_frames + 16);

        let mut step_obs: Vec<f32> = Vec::with_capacity(14_000 * OBS_ZERO_DIM);
        let mut step_act: Vec<u8> = Vec::with_capacity(14_000);
        let mut step_rew: Vec<f32> = Vec::with_capacity(14_000);
        let mut step_done: Vec<bool> = Vec::with_capacity(14_000);
        let mut step_active_f: Vec<u32> = Vec::with_capacity(14_000);

        let rep = self.get_action_repeat().max(1);
        let reward_scale = self.get_reward_scale();
        let finish_bonus = self.get_finish_bonus();
        let mut pending_obs = [0.0f32; OBS_ZERO_DIM];
        let mut has_pending = false;
        let mut pending_act = 0u8;
        let mut accum_frames = 0usize;
        let mut accum_pickup_pts = 0.0f32;
        let mut frames_since_ckpt = 0usize;
        let mut total_active_at_end = 0u32;

        for (i, tf) in movie.iter().enumerate() {
            let inp = expand_input(tf.delta_ms, tf.keys)?;
            sim.step_headless(&inp)
                .map_err(|e| format!("inject_seed frame {i}: {e}"))?;
            let events = sim.hooks().frame_events();
            let phase = sim.hooks().phase();
            let paused = phase == Some(LevelPhase::Paused);

            if events.contains(FrameEventFlags::COUNTER_ACTIVE) && !started {
                started = true;
                cam_ref_id = find_cam_orient_ref(&sim);
                if let Some(b) = read_live_ball(&sim) {
                    prev_score = b.score;
                    prev_lives = b.lives;
                    let (cr, cf) = read_camera_axes(&sim, cam_ref_id);
                    let sr_ms = sim.hooks().timer_state().sr_api_ms;
                    fill_zero_observation(
                        &sim,
                        &b,
                        &self.geom,
                        &self.landmarks,
                        cr,
                        cf,
                        collected_mask,
                        0,
                        sr_ms,
                        &mut pending_obs,
                    );
                    let next_keys = movie.get(i + 1).map_or(0, |nf| nf.keys);
                    pending_act = raw_keys_to_zero_action(next_keys, cr, cf);
                    has_pending = true;
                }
                continue;
            }
            if !started {
                continue;
            }

            delta_keys.push(tf.keys);
            if !paused {
                active_frames += 1;
                accum_frames += 1;
                frames_since_ckpt += 1;
            }
            let sr_ms = sim.hooks().timer_state().sr_api_ms;

            let finished = events.contains(FrameEventFlags::FINISH_REACHED);
            if let Some(b) = read_live_ball(&sim) {
                if point_cooldown > 0 {
                    point_cooldown -= 1;
                }
                if b.lives > prev_lives && prev_lives > 0 {
                    accum_pickup_pts += 200.0 * (b.lives - prev_lives) as f32;
                    mark_nearest_pickup(&mut collected_mask, &self.landmarks.pickups, b.pos, true);
                }
                if b.score - prev_score >= 40 && prev_score > 0 && point_cooldown == 0 {
                    accum_pickup_pts += 220.0;
                    point_cooldown = 4;
                    mark_nearest_pickup(&mut collected_mask, &self.landmarks.pickups, b.pos, false);
                }
                prev_score = b.score;
                prev_lives = b.lives;

                let (cr, cf) = read_camera_axes(&sim, cam_ref_id);
                let prev_action = raw_keys_to_zero_action(tf.keys, cr, cf);

                // Emit offline transition every `rep` active frames (or on finish)
                if has_pending && (accum_frames >= rep || finished) {
                    let time_pts = -(accum_frames as f32 * self.delta_ms) / 500.0;
                    let mut rew = (accum_pickup_pts + time_pts) * reward_scale;
                    if finished {
                        rew += finish_bonus;
                    }
                    step_obs.extend_from_slice(&pending_obs);
                    step_act.push(pending_act);
                    step_rew.push(rew);
                    step_done.push(finished);
                    step_active_f.push(active_frames.saturating_sub(accum_frames as u32));

                    accum_frames = 0;
                    accum_pickup_pts = 0.0;

                    if !finished {
                        fill_zero_observation(
                            &sim,
                            &b,
                            &self.geom,
                            &self.landmarks,
                            cr,
                            cf,
                            collected_mask,
                            prev_action,
                            sr_ms,
                            &mut pending_obs,
                        );
                        let next_keys = movie.get(i + 1).map_or(0, |nf| nf.keys);
                        pending_act = raw_keys_to_zero_action(next_keys, cr, cf);
                    } else {
                        has_pending = false;
                    }
                }

                // Periodically inject into Go-Explore Archive (NEVER clear delta_keys unless inserted!)
                if !paused && !finished && frames_since_ckpt >= stride_frames {
                    frames_since_ckpt = 0;
                    let pickup_count = collected_mask.count_ones() as u8;
                    let cell = CellKey::from_state(b.pos, b.vel, b.kind, pickup_count, b.sector);
                    let pace = continuous_high_score(b.score, b.lives, sr_ms);
                    let should = self.archive.lock().unwrap().should_admit(cell, pace, sr_ms);
                    if should && let Ok(cp) = sim.checkpoint() {
                        let mut arch = self.archive.lock().unwrap();
                        if let Some(slot_idx) = arch.try_insert(
                            parent_hid,
                            delta_keys.clone(),
                            cell,
                            pace,
                            sr_ms,
                            active_frames,
                            b.score,
                            b.lives,
                            b.sector,
                            collected_mask,
                            prev_action,
                            cam_ref_id,
                            cr,
                            cf,
                            b.pos,
                            false,
                            cp,
                        ) && let Some(e) = arch.get(slot_idx)
                        {
                            delta_keys.clear();
                            parent_hid = e.history_id;
                        }
                    }
                }
            }

            if finished {
                total_active_at_end = active_frames;
                break;
            }
        }

        // Compute exact Monte-Carlo remaining score and remaining active seconds from each step
        let num_steps = step_act.len();
        let mut rem_score = vec![0.0f32; num_steps];
        let mut rem_time_sec = vec![0.0f32; num_steps];
        let mut acc = 0.0f32;
        for t in (0..num_steps).rev() {
            acc += step_rew[t];
            rem_score[t] = acc;
            let rem_f = total_active_at_end.saturating_sub(step_active_f[t]);
            rem_time_sec[t] = (rem_f as f32 * self.delta_ms) / 1000.0;
        }

        Ok(SeedOfflineBatch {
            obs: step_obs,
            actions: step_act,
            rewards: step_rew,
            dones: step_done,
            rem_score,
            rem_time_sec,
            num_steps,
        })
    }

    /// Reset group `group_id` (`0` or `1`) from `PhysicsArchive` (or explicit `archive_slots`).
    pub fn reset_group_into(
        &self,
        group_id: usize,
        explicit_slots: Option<&[i64]>,
        obs_out: &mut [f32],
    ) -> Result<Vec<i32>, String> {
        let g = group_id.min(1);
        let n = self.group_size;
        if obs_out.len() != n * OBS_ZERO_DIM {
            return Err("reset_group obs_out size mismatch".into());
        }
        let chosen_slots: Vec<usize> = {
            let mut arch = self.archive.lock().unwrap();
            let sampled = arch.sample_slots(n, self.get_start_prob(), self.next_rng_seed());
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let s = match explicit_slots {
                    Some(arr) if arr[i] >= 0 && arch.get(arr[i] as usize).is_some() => {
                        arr[i] as usize
                    }
                    _ => sampled[i],
                };
                arch.record_visit(s);
                out.push(s);
            }
            out
        };

        let mut grp = self.groups[g].lock().unwrap();
        let arch = self.archive.lock().unwrap();
        let slots: &mut [ZeroSlot] = &mut grp.slots;
        let arch_ref: &PhysicsArchive = &arch;
        let geom = &self.geom;
        let landmarks = &self.landmarks;

        self.pool.install(|| {
            slots
                .par_iter_mut()
                .zip(obs_out.par_chunks_exact_mut(OBS_ZERO_DIM))
                .zip(chosen_slots.par_iter())
                .try_for_each(|((slot, obs_slice), &aid)| -> Result<(), String> {
                    let entry = arch_ref
                        .get(aid)
                        .or_else(|| arch_ref.get(arch_ref.start_entry_slot.unwrap_or(0)))
                        .ok_or("archive empty")?;
                    let obs_arr: &mut [f32; OBS_ZERO_DIM] = obs_slice.try_into().unwrap();
                    slot.reset_to_archive_entry(aid, entry, geom, landmarks, obs_arr)
                })
        })?;

        Ok(chosen_slots.into_iter().map(|s| s as i32).collect())
    }

    /// Step group `group_id` (`0` or `1`) in parallel across the Rayon thread pool.
    /// Completely independent lock per group so Group 0 CPU physics overlaps with Group 1 GPU inference!
    pub fn step_group_into(
        &self,
        group_id: usize,
        actions: &[u8],
        obs_out: &mut [f32],
        infos_out: &mut [ZeroStepInfo],
    ) -> Result<(), String> {
        let g = group_id.min(1);
        let n = self.group_size;
        if actions.len() != n || obs_out.len() != n * OBS_ZERO_DIM || infos_out.len() != n {
            return Err("step_group buffer length mismatch".into());
        }

        let mut grp = self.groups[g].lock().unwrap();
        let geom = &self.geom;
        let landmarks = &self.landmarks;
        let palette = &self.palette;
        let rep = self.get_action_repeat();
        let delta_ms = self.delta_ms;
        let max_steps = self.max_steps.load(Ordering::Relaxed);
        let stall_frames = self.stall_frames.load(Ordering::Relaxed);
        let finish_bonus = self.get_finish_bonus();
        let death_penalty = self.get_death_penalty();
        let reward_scale = self.get_reward_scale();
        let archive_check_stride = self.archive_check_stride.load(Ordering::Relaxed);
        let auto_reset = self.auto_reset.load(Ordering::Relaxed);
        let start_prob = self.get_start_prob();

        // Parallel physics stepping (zero lock contention on Archive, zero speculative checkpointing!)
        let slots_slice: &mut [ZeroSlot] = &mut grp.slots;
        let results: Result<Vec<(Option<PendingCandidate>, Option<(u32, FinishedRecord)>)>, String> =
            self.pool.install(|| {
                slots_slice
                    .par_iter_mut()
                    .zip(actions.par_iter())
                    .zip(obs_out.par_chunks_exact_mut(OBS_ZERO_DIM))
                    .zip(infos_out.par_iter_mut())
                    .enumerate()
                    .map(|(local_i, (((slot, &act), obs_slice), info_slot))| {
                        let obs_arr: &mut [f32; OBS_ZERO_DIM] = obs_slice.try_into().unwrap();
                        let (info, mut cand, fin) = step_slot_once(
                            slot,
                            act,
                            rep,
                            delta_ms,
                            palette,
                            geom,
                            landmarks,
                            max_steps,
                            stall_frames,
                            finish_bonus,
                            death_penalty,
                            reward_scale,
                            archive_check_stride,
                            obs_arr,
                        )?;
                        *info_slot = info;
                        if let Some(ref mut c) = cand {
                            c.local_idx = local_i;
                        }
                        let fin_tagged = fin.map(|f| (slot.parent_history_id, f));
                        Ok((cand, fin_tagged))
                    })
                    .collect()
            });
        let results = results?;

        // Batch-commit Archive candidates (ONLY checkpointing states that beat `should_admit`!)
        let mut reset_indices: Vec<usize> = Vec::new();
        {
            let mut arch = self.archive.lock().unwrap();
            let mut fins = self.finished_records.lock().unwrap();
            for (local_i, (cand_opt, fin_opt)) in results.into_iter().enumerate() {
                if let Some((parent_hid, mut rec)) = fin_opt {
                    let full = arch.reconstruct_keys(parent_hid, &rec.full_keys);
                    rec.full_keys = full;
                    fins.push(rec);
                }
                if let Some(c) = cand_opt
                    && arch.should_admit(c.cell, c.score_pace, c.sr_ms)
                {
                    let slot = &mut grp.slots[local_i];
                    if let Ok(cp) = slot.sim.checkpoint()
                        && let Some(new_slot) = arch.try_insert(
                            slot.parent_history_id,
                            slot.delta_keys.clone(),
                            c.cell,
                            c.score_pace,
                            c.sr_ms,
                            slot.active_frames,
                            slot.score,
                            slot.lives,
                            slot.sector,
                            slot.collected_mask,
                            slot.prev_action,
                            slot.cam_ref_id,
                            slot.cam_right,
                            slot.cam_fwd,
                            c.pos,
                            false,
                            cp,
                        )
                    {
                        infos_out[local_i].archive_admitted = true;
                        infos_out[local_i].archive_slot = new_slot as i32;
                        if let Some(e) = arch.get(new_slot) {
                            slot.delta_keys.clear();
                            slot.parent_history_id = e.history_id;
                            slot.archive_slot = new_slot;
                        }
                    }
                }
                if auto_reset && (infos_out[local_i].terminated || infos_out[local_i].truncated) {
                    reset_indices.push(local_i);
                }
            }
        }

        // Auto-reset finished/dead slots in parallel from Go-Explore Archive
        if !reset_indices.is_empty() {
            let chosen: Vec<usize> = {
                let mut arch = self.archive.lock().unwrap();
                let s = arch.sample_slots(reset_indices.len(), start_prob, self.next_rng_seed());
                for &aid in &s {
                    arch.record_visit(aid);
                }
                s
            };
            let arch = self.archive.lock().unwrap();
            // Reset sequentially or in parallel over reset_indices
            for (&local_i, &aid) in reset_indices.iter().zip(chosen.iter()) {
                let entry = arch
                    .get(aid)
                    .or_else(|| arch.get(arch.start_entry_slot.unwrap_or(0)))
                    .ok_or("archive empty on auto_reset")?;
                let obs_arr: &mut [f32; OBS_ZERO_DIM] =
                    (&mut obs_out[local_i * OBS_ZERO_DIM..(local_i + 1) * OBS_ZERO_DIM])
                        .try_into()
                        .unwrap();
                grp.slots[local_i].reset_to_archive_entry(aid, entry, geom, landmarks, obs_arr)?;
            }
        }

        Ok(())
    }

    /// Batched In-Rust Lookahead Expansion for AlphaZero-style Foreground & Background Tree Search!
    ///
    /// Given `root_archive_slots` (length `K`) and `branch_actions` (length `K * B`, each action held
    /// for `macro_frames` physics frames), expands ALL `K * B` branches in parallel across all CPU
    /// cores using the dedicated `search_slots` scratch pool.
    ///
    /// Returns flat `(leaf_obs [K*B*160], leaf_rewards [K*B], leaf_dones [K*B], leaf_finished [K*B],
    /// leaf_dead [K*B])`, AND automatically admits any Pareto-improving leaf to `PhysicsArchive`
    /// and captures any `FINISH_REACHED` into `finished_records`!
    pub fn expand_archive_branches(
        &self,
        root_archive_slots: &[i64],
        branch_actions: &[u8],
        branches_per_root: usize,
        macro_frames: usize,
        admit_to_archive: bool,
    ) -> Result<(Vec<f32>, Vec<f32>, Vec<bool>, Vec<bool>, Vec<bool>), String> {
        let k = root_archive_slots.len();
        let total = k * branches_per_root;
        if branch_actions.len() != total || branches_per_root == 0 || macro_frames == 0 {
            return Err("invalid expand_archive_branches shapes".into());
        }
        let mut scratch = self.search_slots.lock().unwrap();
        if total > scratch.len() {
            return Err(format!(
                "requested {total} search branches exceeds search_pool_size {}",
                scratch.len()
            ));
        }

        let geom = &self.geom;
        let landmarks = &self.landmarks;
        let palette = &self.palette;
        let delta_ms = self.delta_ms;
        let finish_bonus = self.get_finish_bonus();
        let death_penalty = self.get_death_penalty();
        let reward_scale = self.get_reward_scale();
        let check_stride = if admit_to_archive { macro_frames } else { 0 };
        let eval_stall = if admit_to_archive {
            0
        } else {
            self.stall_frames.load(Ordering::Relaxed)
        };

        let mut leaf_obs = vec![0.0f32; total * OBS_ZERO_DIM];
        let mut leaf_rew = vec![0.0f32; total];
        let mut leaf_done = vec![false; total];
        let mut leaf_fin = vec![false; total];
        let mut leaf_dead = vec![false; total];

        // Parallel restore + macro_frames expansion while holding read-only borrow of Archive
        let results: Result<Vec<(Option<PendingCandidate>, Option<(u32, FinishedRecord)>)>, String> = {
            let arch = self.archive.lock().unwrap();
            let arch_ref: &PhysicsArchive = &arch;
            let scratch_slice: &mut [ZeroSlot] = &mut scratch[..total];
            let start_fallback = arch_ref.start_entry_slot.unwrap_or(0);
            self.pool.install(|| {
                scratch_slice
                    .par_iter_mut()
                    .zip(branch_actions.par_iter())
                    .zip(leaf_obs.par_chunks_exact_mut(OBS_ZERO_DIM))
                    .zip(leaf_rew.par_iter_mut())
                    .zip(leaf_done.par_iter_mut())
                    .zip(leaf_fin.par_iter_mut())
                    .zip(leaf_dead.par_iter_mut())
                    .enumerate()
                    .map(
                        |(idx, ((((((slot, &act), obs_slice), r_out), d_out), f_out), dead_out))| {
                            let root_idx = idx / branches_per_root;
                            let aid = root_archive_slots[root_idx];
                            let entry = if aid >= 0 {
                                arch_ref.get(aid as usize)
                            } else {
                                None
                            }
                            .or_else(|| arch_ref.get(start_fallback))
                            .ok_or("archive empty in search")?;
                            let mut init_obs = [0.0f32; OBS_ZERO_DIM];
                            slot.reset_to_archive_entry(
                                aid.max(0) as usize,
                                entry,
                                geom,
                                landmarks,
                                &mut init_obs,
                            )?;
                            let obs_arr: &mut [f32; OBS_ZERO_DIM] = obs_slice.try_into().unwrap();
                            let (info, mut cand, fin) = step_slot_once(
                                slot,
                                act,
                                macro_frames,
                                delta_ms,
                                palette,
                                geom,
                                landmarks,
                                15_000,
                                eval_stall,
                                finish_bonus,
                                death_penalty,
                                reward_scale,
                                check_stride,
                                obs_arr,
                            )?;
                            *r_out = info.reward;
                            *d_out = info.terminated;
                            *f_out = info.finished;
                            *dead_out = info.dead;
                            if let Some(ref mut c) = cand {
                                c.local_idx = idx;
                            }
                            Ok((cand, fin.map(|f| (slot.parent_history_id, f))))
                        },
                    )
                    .collect()
            })
        };
        let results = results?;

        // Admit improvements & finishes (ONLY checkpointing states that beat `should_admit`!)
        if admit_to_archive || results.iter().any(|(_, f)| f.is_some()) {
            let mut arch = self.archive.lock().unwrap();
            let mut fins = self.finished_records.lock().unwrap();
            for (idx, (cand_opt, fin_opt)) in results.into_iter().enumerate() {
                if let Some((parent_hid, mut rec)) = fin_opt {
                    rec.full_keys = arch.reconstruct_keys(parent_hid, &rec.full_keys);
                    fins.push(rec);
                }
                if admit_to_archive
                    && let Some(c) = cand_opt
                    && arch.should_admit(c.cell, c.score_pace, c.sr_ms)
                {
                    let slot = &mut scratch[idx];
                    if let Ok(cp) = slot.sim.checkpoint()
                        && let Some(new_slot) = arch.try_insert(
                            slot.parent_history_id,
                            slot.delta_keys.clone(),
                            c.cell,
                            c.score_pace,
                            c.sr_ms,
                            slot.active_frames,
                            slot.score,
                            slot.lives,
                            slot.sector,
                            slot.collected_mask,
                            slot.prev_action,
                            slot.cam_ref_id,
                            slot.cam_right,
                            slot.cam_fwd,
                            c.pos,
                            false,
                            cp,
                        )
                        && let Some(e) = arch.get(new_slot)
                    {
                        slot.delta_keys.clear();
                        slot.parent_history_id = e.history_id;
                        slot.archive_slot = new_slot;
                    }
                }
            }
        }

        Ok((leaf_obs, leaf_rew, leaf_done, leaf_fin, leaf_dead))
    }

    /// Continue stepping the currently live `search_slots[0..total]` for multi-ply lookahead!
    /// Dead/finished branches are left untouched (zero reward, done=true) so multi-step rollouts
    /// accumulate cleanly across depth `D = 2, 3, 4, ...`.
    pub fn step_search_pool(
        &self,
        actions: &[u8],
        alive_mask: &[bool],
        macro_frames: usize,
        admit_to_archive: bool,
    ) -> Result<(Vec<f32>, Vec<f32>, Vec<bool>, Vec<bool>, Vec<bool>), String> {
        let total = actions.len();
        if alive_mask.len() != total || macro_frames == 0 {
            return Err("invalid step_search_pool args".into());
        }
        let mut scratch = self.search_slots.lock().unwrap();
        if total > scratch.len() {
            return Err("step_search_pool exceeds search_pool_size".into());
        }

        let geom = &self.geom;
        let landmarks = &self.landmarks;
        let palette = &self.palette;
        let delta_ms = self.delta_ms;
        let finish_bonus = self.get_finish_bonus();
        let death_penalty = self.get_death_penalty();
        let reward_scale = self.get_reward_scale();
        let check_stride = if admit_to_archive { macro_frames } else { 0 };
        let eval_stall = if admit_to_archive {
            0
        } else {
            self.stall_frames.load(Ordering::Relaxed)
        };

        let mut leaf_obs = vec![0.0f32; total * OBS_ZERO_DIM];
        let mut leaf_rew = vec![0.0f32; total];
        let mut leaf_done = vec![true; total];
        let mut leaf_fin = vec![false; total];
        let mut leaf_dead = vec![false; total];

        let scratch_slice: &mut [ZeroSlot] = &mut scratch[..total];
        let results: Result<Vec<(Option<PendingCandidate>, Option<(u32, FinishedRecord)>)>, String> =
            self.pool.install(|| {
                scratch_slice
                    .par_iter_mut()
                    .zip(actions.par_iter())
                    .zip(alive_mask.par_iter())
                    .zip(leaf_obs.par_chunks_exact_mut(OBS_ZERO_DIM))
                    .zip(leaf_rew.par_iter_mut())
                    .zip(leaf_done.par_iter_mut())
                    .zip(leaf_fin.par_iter_mut())
                    .zip(leaf_dead.par_iter_mut())
                    .enumerate()
                    .map(
                        |(
                            idx,
                            (((((((slot, &act), &alive), obs_slice), r_out), d_out), f_out), dead_out),
                        )| {
                            if !alive {
                                return Ok((None, None));
                            }
                            let obs_arr: &mut [f32; OBS_ZERO_DIM] = obs_slice.try_into().unwrap();
                            let (info, mut cand, fin) = step_slot_once(
                                slot,
                                act,
                                macro_frames,
                                delta_ms,
                                palette,
                                geom,
                                landmarks,
                                15_000,
                                eval_stall,
                                finish_bonus,
                                death_penalty,
                                reward_scale,
                                check_stride,
                                obs_arr,
                            )?;
                            *r_out = info.reward;
                            *d_out = info.terminated;
                            *f_out = info.finished;
                            *dead_out = info.dead;
                            if let Some(ref mut c) = cand {
                                c.local_idx = idx;
                            }
                            Ok((cand, fin.map(|f| (slot.parent_history_id, f))))
                        },
                    )
                    .collect()
            });
        let results = results?;

        if admit_to_archive || results.iter().any(|(_, f)| f.is_some()) {
            let mut arch = self.archive.lock().unwrap();
            let mut fins = self.finished_records.lock().unwrap();
            for (idx, (cand_opt, fin_opt)) in results.into_iter().enumerate() {
                if let Some((parent_hid, mut rec)) = fin_opt {
                    rec.full_keys = arch.reconstruct_keys(parent_hid, &rec.full_keys);
                    fins.push(rec);
                }
                if admit_to_archive
                    && let Some(c) = cand_opt
                    && arch.should_admit(c.cell, c.score_pace, c.sr_ms)
                {
                    let slot = &mut scratch[idx];
                    if let Ok(cp) = slot.sim.checkpoint()
                        && let Some(new_slot) = arch.try_insert(
                            slot.parent_history_id,
                            slot.delta_keys.clone(),
                            c.cell,
                            c.score_pace,
                            c.sr_ms,
                            slot.active_frames,
                            slot.score,
                            slot.lives,
                            slot.sector,
                            slot.collected_mask,
                            slot.prev_action,
                            slot.cam_ref_id,
                            slot.cam_right,
                            slot.cam_fwd,
                            c.pos,
                            false,
                            cp,
                        )
                        && let Some(e) = arch.get(new_slot)
                    {
                        slot.delta_keys.clear();
                        slot.parent_history_id = e.history_id;
                        slot.archive_slot = new_slot;
                    }
                }
            }
        }

        Ok((leaf_obs, leaf_rew, leaf_done, leaf_fin, leaf_dead))
    }

    /// Sample `count` root slots from `PhysicsArchive` and extract their exact 160-dim observations
    /// in parallel (using `search_slots[0..count]`), ready for Background AlphaZero Tree Search!
    pub fn sample_archive_roots(
        &self,
        count: usize,
        start_prob: f32,
    ) -> Result<(Vec<i64>, Vec<f32>, Vec<f32>, Vec<f32>), String> {
        let mut scratch = self.search_slots.lock().unwrap();
        if count > scratch.len() {
            return Err("sample_archive_roots count exceeds search_pool_size".into());
        }
        let chosen: Vec<usize> = {
            let mut arch = self.archive.lock().unwrap();
            let s = arch.sample_slots(count, start_prob, self.next_rng_seed());
            for &aid in &s {
                arch.record_visit(aid);
            }
            s
        };
        let mut root_obs = vec![0.0f32; count * OBS_ZERO_DIM];
        let mut paces = vec![0.0f32; count];
        let mut sr_ms_vec = vec![0.0f32; count];

        let geom = &self.geom;
        let landmarks = &self.landmarks;
        {
            let arch = self.archive.lock().unwrap();
            let arch_ref: &PhysicsArchive = &arch;
            let scratch_slice: &mut [ZeroSlot] = &mut scratch[..count];
            let fallback = arch_ref.start_entry_slot.unwrap_or(0);
            self.pool.install(|| {
                scratch_slice
                    .par_iter_mut()
                    .zip(chosen.par_iter())
                    .zip(root_obs.par_chunks_exact_mut(OBS_ZERO_DIM))
                    .zip(paces.par_iter_mut())
                    .zip(sr_ms_vec.par_iter_mut())
                    .try_for_each(|((((slot, &aid), obs_slice), p_out), sr_out)| -> Result<(), String> {
                        let entry = arch_ref
                            .get(aid)
                            .or_else(|| arch_ref.get(fallback))
                            .ok_or("archive empty")?;
                        *p_out = entry.score_pace;
                        *sr_out = entry.sr_ms;
                        let obs_arr: &mut [f32; OBS_ZERO_DIM] = obs_slice.try_into().unwrap();
                        slot.reset_to_archive_entry(aid, entry, geom, landmarks, obs_arr)
                    })
            })?;
        }
        let ids: Vec<i64> = chosen.into_iter().map(|s| s as i64).collect();
        Ok((ids, root_obs, paces, sr_ms_vec))
    }

    /// Encode a raw 264 Hz key stream into a `.tas` file on disk.
    pub fn write_keys_to_tas(&self, full_keys: &[u32], out_path: &Path) -> Result<(), String> {
        let frames: Vec<TasFrame> = full_keys
            .iter()
            .map(|&keys| TasFrame {
                delta_ms: self.delta_ms,
                keys,
            })
            .collect();
        let encoded = encode_tas(&frames)?;
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir {}: {e}", parent.display()))?;
        }
        std::fs::write(out_path, encoded)
            .map_err(|e| format!("write {}: {e}", out_path.display()))
    }
}
