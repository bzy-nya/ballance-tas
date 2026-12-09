//! Reference trajectory analysis, RSI anchor checkpoints, pickup tracking,
//! 96-dim camera-invariant world-frame observation extraction, and BC dataset generation.
use crate::tas::{TasFrame, cam_bits_to_world_action, decode_tas, expand_input};
use ballance_core::{
    Simulation,
    observation::LevelPhase,
    resources::{load_for_runtime, player_hotfix},
    runtime::GameplayRuntime,
    simulation::{ExtraRewardMode, SimulationCheckpoint},
    tas_support::{BmlCompatibility, FrameEventFlags, SearchTracker, sr_timer::SrTimerVersion, startup_input},
};
use std::{path::Path, time::Duration};
use sha2::{Digest, Sha256};

pub const OBS_DIM: usize = 96;
pub type Sim = Simulation<SearchTracker>;
pub type Cp = SimulationCheckpoint<SearchTracker>;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct RefFrame {
    pub movie_frame: usize,
    /// Cumulative count of non-paused gameplay frames up to this frame (honest driving time).
    pub active_idx: usize,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub ang_vel: [f32; 3],
    pub cam_right: [f32; 2],
    pub cam_fwd: [f32; 2],
    pub ball_kind: u8,
    pub sector: i32,
    pub score: i32,
    pub lives: i32,
    pub arc_len: f32,
    pub action: u8,
    pub raw_keys: u32,
    pub paused: bool,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct PickupEvent {
    pub ref_idx: usize,
    pub movie_frame: usize,
    pub arc_len: f32,
    pub pos: [f32; 3],
    pub is_life: bool,
}

pub struct Anchor {
    pub id: usize,
    pub ref_idx: usize,
    pub active_idx: usize,
    pub movie_frame: usize,
    pub arc_len: f32,
    pub pickup_idx: usize,
    pub collected_mask: u32,
    pub prev_action: u8,
    pub score: i32,
    pub lives: i32,
    pub sector: i32,
    pub cam_ref_id: Option<u32>,
    pub cam_right: [f32; 2],
    pub cam_fwd: [f32; 2],
    pub checkpoint: Cp,
}

pub struct RefTrajectory {
    pub delta_ms: f32,
    pub counter_active_frame: usize,
    pub finish_frame: usize,
    pub total_active_frames: usize,
    pub total_arc_len: f32,
    pub frames: Vec<RefFrame>,
    pub pickups: Vec<PickupEvent>,
    /// Full recorded movie frames from index 0 (useful for exporting full `.tas` replays).
    pub seed_movie: Vec<TasFrame>,
}

pub struct LiveBall {
    pub id: u32,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub ang_vel: [f32; 3],
    pub kind: u8,
    pub sector: i32,
    pub score: i32,
    pub lives: i32,
    pub contacts: usize,
    /// Weighted average contact normal oriented toward the ball center (world space).
    pub contact_normal: [f32; 3],
    /// Weighted average contact point minus ball center (world space).
    pub contact_offset: [f32; 3],
    /// Sum of absolute normal impulses across ball contacts.
    pub contact_impulse: f32,
}

pub fn bootstrap_level(
    assets_dir: &Path,
    level: u8,
    instant_extra_rewards: bool,
) -> Result<Sim, String> {
    let (mut pack, config) = load_for_runtime(assets_dir, b"..", level, GameplayRuntime::Rules)
        .map_err(|e| format!("load_for_runtime(level={level}): {e}"))?;
    let mut config = config.with_headless_search();
    if instant_extra_rewards {
        config.extra_rewards = ExtraRewardMode::Instant;
    }
    player_hotfix::skip_opening(&mut pack).map_err(|e| format!("skip_opening: {e}"))?;
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)
        .map_err(|e| format!("with_tas_startup: {e}"))?
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .map_err(|e| format!("with_gameplay_runtime: {e}"))?;
    let mut bootstrap =
        Simulation::with_hooks(pack, config, hooks).map_err(|e| format!("with_hooks: {e}"))?;
    let dt = Duration::from_secs_f64(1.0 / 60.0);
    let mut first = true;
    for _ in 0..20_000 {
        if bootstrap.hooks().ready() {
            break;
        }
        let inp = startup_input(if first {
            first = false;
            Duration::ZERO
        } else {
            dt
        });
        bootstrap
            .step_headless(&inp)
            .map_err(|e| format!("startup step: {e}"))?;
    }
    if !bootstrap.hooks().ready() {
        return Err(format!("Level {level:02} startup timed out"));
    }
    bootstrap
        .into_search()
        .map_err(|e| format!("into_search: {e}"))
}

pub fn bootstrap_level01(
    assets_dir: &Path,
    instant_extra_rewards: bool,
) -> Result<Sim, String> {
    bootstrap_level(assets_dir, 1, instant_extra_rewards)
}

/// Bit-exact SHA-256 over all physics bodies (positions, orientations, velocities, sleep flags).
pub fn hash_physics_world(sim: &Sim) -> String {
    let mut hash = Sha256::new();
    for body in sim.physics_world().bodies() {
        hash.update(body.id.to_le_bytes());
        for x in body.position.into_iter().chain(body.orientation) {
            hash.update(x.to_bits().to_le_bytes());
        }
        for x in body.velocity.into_iter().chain(body.angular_velocity) {
            hash.update(x.to_bits().to_le_bytes());
        }
        hash.update([u8::from(body.sleeping)]);
    }
    format!("{:x}", hash.finalize())
}

pub struct ReplayReport {
    pub level: u8,
    pub frames_played: usize,
    pub tas_frames: usize,
    pub finish: Option<usize>,
    pub counter_stop: Option<usize>,
    pub settled: bool,
    pub game_over: bool,
    pub checkpoints: Vec<usize>,
    pub energy: i32,
    pub lives: i32,
    pub score: Option<i32>,
    pub sr_ms: f32,
    pub psi_steps: u64,
    pub delta_ms: f32,
    pub final_pos: Option<[f32; 3]>,
    pub final_vel: Option<[f32; 3]>,
    pub state_sha256: String,
}

/// Exact full replay of any `.tas` recording on any level (1..=13) using the exact same
/// `ballance-runtime` + `SearchTracker` + `step_headless` code path as `BallanceVecEnv`.
pub fn replay_tas_exact(
    assets_dir: &Path,
    tas_path: &Path,
    level: u8,
    instant_extra_rewards: bool,
    limit: Option<usize>,
) -> Result<ReplayReport, String> {
    let bytes = std::fs::read(tas_path)
        .map_err(|e| format!("read {}: {e}", tas_path.display()))?;
    let movie = decode_tas(&bytes)?;
    let delta_ms = movie.first().ok_or("empty TAS")?.delta_ms;
    let mut sim = bootstrap_level(assets_dir, level, instant_extra_rewards)?;

    let max_frames = limit.unwrap_or(movie.len()).min(movie.len());
    let mut finish: Option<usize> = None;
    let mut counter_stop: Option<usize> = None;
    let mut settled = false;
    let mut game_over = false;
    let mut checkpoints: Vec<usize> = Vec::new();
    let mut frames_played = 0usize;

    for (index, tf) in movie.iter().take(max_frames).enumerate() {
        let inp = expand_input(tf.delta_ms, tf.keys)?;
        sim.step_headless(&inp)
            .map_err(|e| format!("frame {index}: {e}"))?;
        frames_played = index + 1;
        let events = sim.hooks().frame_events();
        if events.contains(FrameEventFlags::POST_CHECKPOINT) {
            checkpoints.push(index);
        }
        if events.contains(FrameEventFlags::FINISH_REACHED) {
            finish.get_or_insert(index);
        }
        if events.contains(FrameEventFlags::COUNTER_INACTIVE) && finish.is_some() {
            counter_stop.get_or_insert(index);
            if instant_extra_rewards {
                settled = true;
            }
        }
        if events.contains(FrameEventFlags::PRE_END) && counter_stop.is_some() {
            settled = true;
        }
        if events.contains(FrameEventFlags::GAME_OVER) {
            game_over = true;
            break;
        }
        if settled {
            break;
        }
    }

    let progress = sim.runtime_state().level_progress();
    let (energy, lives) = progress.map_or((0, 0), |p| (p.score, p.lives));
    let level_bonus = i32::from(level) * 100;
    let score = settled.then_some(energy + 200 * lives + level_bonus);
    let ball = read_live_ball(&sim);
    let psi_steps = sim.physics_world().progress().psi_steps;
    let sr_ms = sim.hooks().timer_state().sr_api_ms;
    let state_sha256 = hash_physics_world(&sim);

    Ok(ReplayReport {
        level,
        frames_played,
        tas_frames: movie.len(),
        finish,
        counter_stop,
        settled,
        game_over,
        checkpoints,
        energy,
        lives,
        score,
        sr_ms,
        psi_steps,
        delta_ms,
        final_pos: ball.as_ref().map(|b| b.pos),
        final_vel: ball.as_ref().map(|b| b.vel),
        state_sha256,
    })
}

#[inline]
pub fn find_cam_orient_ref(sim: &Sim) -> Option<u32> {
    sim.runtime_state()
        .scene()
        .borrow()
        .find_global(b"Cam_OrientRef", 33)
}

#[inline]
pub fn read_camera_axes(sim: &Sim, cam_ref_id: Option<u32>) -> ([f32; 2], [f32; 2]) {
    if let Some(id) = cam_ref_id
        && let Ok(m) = sim.runtime_state().scene().borrow().matrix(id)
    {
        let mut rx = m[0][0];
        let mut rz = m[0][2];
        let rlen = rx.hypot(rz);
        if rlen > 1e-4 {
            rx /= rlen;
            rz /= rlen;
        } else {
            rx = 1.0;
            rz = 0.0;
        }
        let mut fx = m[2][0];
        let mut fz = m[2][2];
        let flen = fx.hypot(fz);
        if flen > 1e-4 {
            fx /= flen;
            fz /= flen;
        } else {
            fx = 0.0;
            fz = 1.0;
        }
        return ([rx, rz], [fx, fz]);
    }
    ([1.0, 0.0], [0.0, 1.0])
}

#[inline]
pub fn read_live_ball(sim: &Sim) -> Option<LiveBall> {
    let progress = sim.runtime_state().level_progress()?;
    let id = progress.active_ball?;
    let world = sim.physics_world();
    let body = world.body(id).ok()?;
    let origin = body.origin();
    let vel = body.observed_velocity();
    let kind = sim
        .runtime_state()
        .scene()
        .borrow()
        .object(id)
        .ok()
        .map(|o| {
            let name = o.name.as_slice();
            if name.windows(5).any(|w| w == b"Stone") {
                1u8
            } else if name.windows(5).any(|w| w == b"Paper") {
                2u8
            } else {
                0u8
            }
        })
        .unwrap_or(0);
    let pos = [origin[0] as f32, origin[1] as f32, origin[2] as f32];
    let mut contacts = 0usize;
    let mut w_sum = 0.0f32;
    let mut n_acc = [0.0f32; 3];
    let mut off_acc = [0.0f32; 3];
    let mut imp_sum = 0.0f32;
    for c in world.contacts() {
        if c.key.a != id && c.key.b != id {
            continue;
        }
        contacts += 1;
        let cp = [c.point[0] as f32, c.point[1] as f32, c.point[2] as f32];
        let mut n = [c.normal[0] as f32, c.normal[1] as f32, c.normal[2] as f32];
        let to_ball = [pos[0] - cp[0], pos[1] - cp[1], pos[2] - cp[2]];
        // Always orient contact normal from contact point toward ball center (invariant to body a/b order).
        if n[0] * to_ball[0] + n[1] * to_ball[1] + n[2] * to_ball[2] < 0.0 {
            n[0] = -n[0];
            n[1] = -n[1];
            n[2] = -n[2];
        }
        let imp = (c.normal_impulse as f32).abs();
        imp_sum += imp;
        let w = imp.max(1e-3);
        w_sum += w;
        n_acc[0] += n[0] * w;
        n_acc[1] += n[1] * w;
        n_acc[2] += n[2] * w;
        off_acc[0] += (cp[0] - pos[0]) * w;
        off_acc[1] += (cp[1] - pos[1]) * w;
        off_acc[2] += (cp[2] - pos[2]) * w;
    }
    let (contact_normal, contact_offset) = if w_sum > 0.0 {
        let mut cn = [n_acc[0] / w_sum, n_acc[1] / w_sum, n_acc[2] / w_sum];
        let nlen = (cn[0] * cn[0] + cn[1] * cn[1] + cn[2] * cn[2]).sqrt();
        if nlen > 1e-4 {
            cn[0] /= nlen;
            cn[1] /= nlen;
            cn[2] /= nlen;
        }
        (
            cn,
            [off_acc[0] / w_sum, off_acc[1] / w_sum, off_acc[2] / w_sum],
        )
    } else {
        ([0.0; 3], [0.0; 3])
    };
    Some(LiveBall {
        id,
        pos,
        vel,
        ang_vel: body.angular_velocity,
        kind,
        sector: progress.sector,
        score: progress.score,
        lives: progress.lives,
        contacts,
        contact_normal,
        contact_offset,
        contact_impulse: imp_sum,
    })
}

#[inline]
fn dist_sq3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

impl RefTrajectory {
    /// Return the index of the first pickup not yet marked in `collected_mask`.
    #[inline]
    pub fn next_uncollected_pickup(&self, collected_mask: u32) -> Option<usize> {
        for idx in 0..self.pickups.len() {
            if (collected_mask & (1u32 << idx)) == 0 {
                return Some(idx);
            }
        }
        None
    }

    /// Mark the single closest uncollected pickup matching `is_life` near `pos` (or `arc_len`).
    /// Returns `true` if a new pickup bit was newly marked.
    #[inline]
    pub fn mark_collected_pickup(
        &self,
        collected_mask: &mut u32,
        pos: [f32; 3],
        cur_arc_len: f32,
        is_life: bool,
    ) -> bool {
        let mut best_idx: Option<usize> = None;
        let mut best_d2 = f32::INFINITY;
        for (idx, pk) in self.pickups.iter().enumerate() {
            if pk.is_life != is_life || (*collected_mask & (1u32 << idx)) != 0 {
                continue;
            }
            let d2 = dist_sq3(pos, pk.pos);
            if d2 < best_d2 && d2 < 225.0 {
                // within 15 units 3D radius
                best_d2 = d2;
                best_idx = Some(idx);
            }
        }
        // Fallback: closest uncollected matching-type pickup within ±35 arc units
        if best_idx.is_none() {
            let mut best_arc = 35.0f32;
            for (idx, pk) in self.pickups.iter().enumerate() {
                if pk.is_life != is_life || (*collected_mask & (1u32 << idx)) != 0 {
                    continue;
                }
                let da = (pk.arc_len - cur_arc_len).abs();
                if da < best_arc {
                    best_arc = da;
                    best_idx = Some(idx);
                }
            }
        }
        if let Some(idx) = best_idx {
            *collected_mask |= 1u32 << idx;
            true
        } else {
            false
        }
    }

    /// Strictly local monotonic search around `hint` to find the nearest active reference frame.
    /// Deliberately forbids global jumps so falling onto a lower track loop can NEVER exploit
    /// progress reward by snapping `ref_idx` forward by hundreds of frames.
    pub fn match_index(&self, pos: [f32; 3], hint: usize, max_forward: usize) -> (usize, f32) {
        let n = self.frames.len();
        if n == 0 {
            return (0, 0.0);
        }
        let lo = hint.saturating_sub(40);
        let hi = (hint + max_forward.max(48)).min(n - 1);
        let mut best_idx = hint.min(n - 1);
        let mut best_d2 = dist_sq3(pos, self.frames[best_idx].pos);
        for i in lo..=hi {
            if self.frames[i].paused {
                continue;
            }
            let d2 = dist_sq3(pos, self.frames[i].pos);
            if d2 < best_d2 {
                best_d2 = d2;
                best_idx = i;
            }
        }
        (best_idx, best_d2.sqrt())
    }

    /// Look ahead by equal arc-length distance `delta_arc` (world units) from `ref_idx`,
    /// using binary search on monotonic `arc_len` (O(log N) ~15 ns, geometry-consistent!).
    #[inline]
    pub fn lookahead_arc(&self, ref_idx: usize, delta_arc: f32) -> &RefFrame {
        let target_arc = self.frames[ref_idx].arc_len + delta_arc;
        let sub = &self.frames[ref_idx..];
        let rel = sub.partition_point(|f| f.arc_len < target_arc);
        let idx = (ref_idx + rel).min(self.frames.len() - 1);
        &self.frames[idx]
    }
}

/// Fill a 96-dimensional camera-invariant canonical world-frame observation vector with
/// track-tangent kinematics, tactile contact geometry, equal-arc-length lookaheads,
/// previous world-frame action, and multi-frequency Level 01 Fourier position encoding.
#[allow(clippy::too_many_arguments)]
pub fn fill_observation(
    sim: &Sim,
    _cam_ref_id: Option<u32>,
    ball: &LiveBall,
    traj: &RefTrajectory,
    ref_idx: usize,
    dist_to_ref: f32,
    pickup_idx: usize,
    prev_action: u8,
    out: &mut [f32; OBS_DIM],
) {
    let rf = &traj.frames[ref_idx];

    // [0..3] ball velocity in canonical world frame
    out[0] = (ball.vel[0] / 20.0).clamp(-5.0, 5.0);
    out[1] = (ball.vel[1] / 20.0).clamp(-5.0, 5.0);
    out[2] = (ball.vel[2] / 20.0).clamp(-5.0, 5.0);

    // [3..6] ball angular velocity in canonical world frame
    out[3] = (ball.ang_vel[0] / 20.0).clamp(-5.0, 5.0);
    out[4] = (ball.ang_vel[1] / 20.0).clamp(-5.0, 5.0);
    out[5] = (ball.ang_vel[2] / 20.0).clamp(-5.0, 5.0);

    // [6..9] speeds and vertical delta vs ref
    let hspeed = ball.vel[0].hypot(ball.vel[2]);
    let speed = hspeed.hypot(ball.vel[1]);
    out[6] = (speed / 20.0).clamp(0.0, 5.0);
    out[7] = (hspeed / 20.0).clamp(0.0, 5.0);
    out[8] = ((ball.pos[1] - rf.pos[1]) / 10.0).clamp(-5.0, 5.0);

    // [9..12] ball kind one-hot (Wood, Stone, Paper)
    out[9] = if ball.kind == 0 { 1.0 } else { 0.0 };
    out[10] = if ball.kind == 1 { 1.0 } else { 0.0 };
    out[11] = if ball.kind == 2 { 1.0 } else { 0.0 };

    // [12..16] camera-invariant track-tangent kinematics & upcoming turn curvature
    let la4 = traj.lookahead_arc(ref_idx, 4.0);
    let la12 = traj.lookahead_arc(ref_idx, 12.0);
    let la30 = traj.lookahead_arc(ref_idx, 30.0);
    let mut tx = la4.pos[0] - rf.pos[0];
    let mut tz = la4.pos[2] - rf.pos[2];
    let tlen = tx.hypot(tz);
    if tlen > 1e-3 {
        tx /= tlen;
        tz /= tlen;
    } else {
        let rlen = rf.vel[0].hypot(rf.vel[2]);
        if rlen > 1e-3 {
            tx = rf.vel[0] / rlen;
            tz = rf.vel[2] / rlen;
        } else {
            tx = 1.0;
            tz = 0.0;
        }
    }
    let mut t2x = la30.pos[0] - la12.pos[0];
    let mut t2z = la30.pos[2] - la12.pos[2];
    let t2len = t2x.hypot(t2z);
    if t2len > 1e-3 {
        t2x /= t2len;
        t2z /= t2len;
    } else {
        t2x = tx;
        t2z = tz;
    }
    let v_along = ball.vel[0] * tx + ball.vel[2] * tz;
    let v_perp = -ball.vel[0] * tz + ball.vel[2] * tx;
    out[12] = (v_along / 20.0).clamp(-5.0, 5.0);
    out[13] = (v_perp / 20.0).clamp(-5.0, 5.0);
    out[14] = (tx * t2x + tz * t2z).clamp(-1.0, 1.0);
    out[15] = (tx * t2z - tz * t2x).clamp(-1.0, 1.0);

    // [16..19] immediate offset to reference line (ref - ball) in canonical world frame
    out[16] = ((rf.pos[0] - ball.pos[0]) / 10.0).clamp(-5.0, 5.0);
    out[17] = ((rf.pos[1] - ball.pos[1]) / 10.0).clamp(-5.0, 5.0);
    out[18] = ((rf.pos[2] - ball.pos[2]) / 10.0).clamp(-5.0, 5.0);

    // [19..31] equal-arc-length lookaheads (+4, +12, +30, +65 world units ahead)
    let la65 = traj.lookahead_arc(ref_idx, 65.0);
    let targets = [(la4, 10.0f32), (la12, 20.0), (la30, 45.0), (la65, 85.0)];
    for (k, &(target, scale)) in targets.iter().enumerate() {
        let base = 19 + k * 3;
        out[base] = ((target.pos[0] - ball.pos[0]) / scale).clamp(-5.0, 5.0);
        out[base + 1] = ((target.pos[1] - ball.pos[1]) / scale).clamp(-5.0, 5.0);
        out[base + 2] = ((target.pos[2] - ball.pos[2]) / scale).clamp(-5.0, 5.0);
    }

    // [31..34] reference velocity in canonical world frame
    out[31] = (rf.vel[0] / 20.0).clamp(-5.0, 5.0);
    out[32] = (rf.vel[1] / 20.0).clamp(-5.0, 5.0);
    out[33] = (rf.vel[2] / 20.0).clamp(-5.0, 5.0);

    // [34..37] velocity error (ball - ref) in canonical world frame
    out[34] = ((ball.vel[0] - rf.vel[0]) / 20.0).clamp(-5.0, 5.0);
    out[35] = ((ball.vel[1] - rf.vel[1]) / 20.0).clamp(-5.0, 5.0);
    out[36] = ((ball.vel[2] - rf.vel[2]) / 20.0).clamp(-5.0, 5.0);

    // [37..42] next uncollected pickup relative pos + type + arc distance
    if let Some(pk) = traj.pickups.get(pickup_idx) {
        out[37] = ((pk.pos[0] - ball.pos[0]) / 40.0).clamp(-5.0, 5.0);
        out[38] = ((pk.pos[1] - ball.pos[1]) / 40.0).clamp(-5.0, 5.0);
        out[39] = ((pk.pos[2] - ball.pos[2]) / 40.0).clamp(-5.0, 5.0);
        out[40] = if pk.is_life { 1.0 } else { 0.0 };
        out[41] = ((pk.arc_len - rf.arc_len) / 100.0).clamp(-1.0, 3.0);
    } else {
        out[37] = 0.0;
        out[38] = 0.0;
        out[39] = 0.0;
        out[40] = 0.0;
        out[41] = 0.0;
    }

    // [42..48] nearest other dynamic body (wood/paper/stone ball, box, pusher, balloon deck)
    let mut best_d2 = 3600.0f32; // 60^2 max sensing radius
    let mut best_dp = [0.0f32; 3];
    let mut best_dv = [0.0f32; 3];
    for body in sim.physics_world().bodies() {
        if body.fixed || body.id == ball.id {
            continue;
        }
        let o = body.origin();
        let dp = [
            o[0] as f32 - ball.pos[0],
            o[1] as f32 - ball.pos[1],
            o[2] as f32 - ball.pos[2],
        ];
        let d2 = dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2];
        if d2 < best_d2 {
            best_d2 = d2;
            best_dp = dp;
            let bv = body.observed_velocity();
            best_dv = [
                bv[0] - ball.vel[0],
                bv[1] - ball.vel[1],
                bv[2] - ball.vel[2],
            ];
        }
    }
    if best_d2 < 3600.0 {
        out[42] = (best_dp[0] / 30.0).clamp(-2.0, 2.0);
        out[43] = (best_dp[1] / 30.0).clamp(-2.0, 2.0);
        out[44] = (best_dp[2] / 30.0).clamp(-2.0, 2.0);
        out[45] = (best_dv[0] / 20.0).clamp(-5.0, 5.0);
        out[46] = (best_dv[1] / 20.0).clamp(-5.0, 5.0);
        out[47] = (best_dv[2] / 20.0).clamp(-5.0, 5.0);
    } else {
        out[42..48].fill(0.0);
    }

    // [48..52] global progress, sector, ball contact count, distance to reference
    out[48] = if traj.total_arc_len > 0.0 {
        (rf.arc_len / traj.total_arc_len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    out[49] = (ball.sector as f32 / 4.0).clamp(0.0, 2.0);
    out[50] = (ball.contacts as f32 / 10.0).clamp(0.0, 1.0);
    out[51] = (dist_to_ref / 10.0).clamp(0.0, 5.0);

    // [52..59] tactile physics contact geometry in canonical world frame
    out[52] = ball.contact_normal[0].clamp(-1.0, 1.0);
    out[53] = ball.contact_normal[1].clamp(-1.0, 1.0);
    out[54] = ball.contact_normal[2].clamp(-1.0, 1.0);
    out[55] = (ball.contact_offset[0] / 2.0).clamp(-2.0, 2.0);
    out[56] = (ball.contact_offset[1] / 2.0).clamp(-2.0, 2.0);
    out[57] = (ball.contact_offset[2] / 2.0).clamp(-2.0, 2.0);
    out[58] = ((1.0 + ball.contact_impulse).ln() / 5.0).clamp(0.0, 3.0);

    // [59..68] previous canonical world-frame action one-hot (9 dims)
    out[59..68].fill(0.0);
    out[59 + (prev_action as usize).min(8)] = 1.0;

    // [68..71] normalized absolute world coordinates (single-level spatial grounding)
    out[68] = (ball.pos[0] / 400.0).clamp(-3.0, 3.0);
    out[69] = (ball.pos[1] / 100.0).clamp(-3.0, 3.0);
    out[70] = (ball.pos[2] / 500.0).clamp(-3.0, 3.0);

    // [71..95] 4-frequency Fourier position encoding (wavelengths ~419, 140, 47, 15.5 units)
    const FREQS: [f32; 4] = [0.015, 0.045, 0.135, 0.405];
    let mut cursor = 71;
    for &freq in &FREQS {
        for &coord in &ball.pos {
            let phase = coord * freq;
            let (s, c) = phase.sin_cos();
            out[cursor] = s;
            out[cursor + 1] = c;
            cursor += 2;
        }
    }

    // [95] honest non-paused active time progress fraction along HS01-4741
    out[95] = if traj.total_active_frames > 0 {
        (rf.active_idx as f32 / traj.total_active_frames as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
}

/// Replay `seed_tas_path` once to build the dense reference trajectory, pickup events,
/// and RSI `SimulationCheckpoint<SearchTracker>` anchor table.
pub fn build_reference_and_anchors(
    assets_dir: &Path,
    seed_tas_path: &Path,
    anchor_stride: usize,
    instant_extra_rewards: bool,
) -> Result<(RefTrajectory, Vec<Anchor>), String> {
    let bytes = std::fs::read(seed_tas_path)
        .map_err(|e| format!("read {}: {e}", seed_tas_path.display()))?;
    let movie = decode_tas(&bytes)?;
    let delta_ms = movie.first().ok_or("empty TAS")?.delta_ms;
    // Enforce exact constant 264 Hz frame duration matching HS01-4741.tas (never altered during RL).
    let hz = 1000.0 / f64::from(delta_ms);
    if (hz - 264.0).abs() > 1e-2
        || movie.iter().any(|f| f.delta_ms.to_bits() != delta_ms.to_bits())
    {
        return Err(format!(
            "seed TAS must have constant 264 Hz frame dt (got first dt={delta_ms} ms, {hz:.3} Hz)"
        ));
    }

    // First replay with `ExtraRewardMode::Instant` if requested, so checkpoints match training mode.
    // Note: HS01-4741.tas has 3 pause windows; we track `paused` via LevelPhase::Paused and
    // never place an RSI anchor inside a paused frame!
    let mut sim = bootstrap_level01(assets_dir, instant_extra_rewards)?;

    let mut counter_active_frame: Option<usize> = None;
    let mut finish_frame: Option<usize> = None;
    let mut frames: Vec<RefFrame> = Vec::with_capacity(26_000);
    let mut pickups: Vec<PickupEvent> = Vec::new();
    let mut anchors: Vec<Anchor> = Vec::new();

    let mut prev_pos: Option<[f32; 3]> = None;
    let mut arc_len = 0.0f32;
    let mut prev_score = 0i32;
    let mut prev_lives = 0i32;
    let mut active_idx = 0usize;
    let mut active_frames_since_anchor = anchor_stride; // force anchor at frame 0 of gameplay
    let mut cam_ref_id: Option<u32> = None;

    for (i, tf) in movie.iter().enumerate() {
        let inp = expand_input(tf.delta_ms, tf.keys)?;
        sim.step_headless(&inp)
            .map_err(|e| format!("ref replay frame {i}: {e}"))?;
        let events = sim.hooks().frame_events();
        let phase = sim.hooks().phase();

        if events.contains(FrameEventFlags::COUNTER_ACTIVE) && counter_active_frame.is_none() {
            counter_active_frame = Some(i);
            cam_ref_id = find_cam_orient_ref(&sim);
            if let Some(b) = read_live_ball(&sim) {
                prev_pos = Some(b.pos);
                prev_score = b.score;
                prev_lives = b.lives;
            }
        }

        if counter_active_frame.is_some() {
            if cam_ref_id.is_none() {
                cam_ref_id = find_cam_orient_ref(&sim);
            }
            let paused = phase == Some(LevelPhase::Paused);
            if let Some(ball) = read_live_ball(&sim) {
                if let Some(pp) = prev_pos {
                    let step_d = ((ball.pos[0] - pp[0]).powi(2)
                        + (ball.pos[1] - pp[1]).powi(2)
                        + (ball.pos[2] - pp[2]).powi(2))
                    .sqrt();
                    if !paused && step_d < 10.0 {
                        arc_len += step_d;
                    }
                }
                prev_pos = Some(ball.pos);

                let ref_idx = frames.len();
                // Detect Extra Life (+1 life) or Extra Point (+100 on contact frame; in Instant mode
                // the +120 mini-balls arrive on the very next frame i+1, so dedup only within <= 4 frames!).
                if ball.lives > prev_lives && prev_lives > 0 {
                    pickups.push(PickupEvent {
                        ref_idx,
                        movie_frame: i,
                        arc_len,
                        pos: ball.pos,
                        is_life: true,
                    });
                }
                if ball.score - prev_score >= 40 && prev_score > 0 {
                    let is_dup = pickups
                        .last()
                        .is_some_and(|p| !p.is_life && i.saturating_sub(p.movie_frame) <= 4);
                    if !is_dup {
                        pickups.push(PickupEvent {
                            ref_idx,
                            movie_frame: i,
                            arc_len,
                            pos: ball.pos,
                            is_life: false,
                        });
                    }
                }
                prev_score = ball.score;
                prev_lives = ball.lives;

                let (cam_right, cam_fwd) = read_camera_axes(&sim, cam_ref_id);
                // Look at the NEXT frame's key as the action taken FROM this state (in canonical world frame!).
                let next_keys = movie.get(i + 1).map_or(0, |nf| nf.keys);
                let executed_act = cam_bits_to_world_action(tf.keys, cam_right, cam_fwd);
                let next_world_act = cam_bits_to_world_action(next_keys, cam_right, cam_fwd);
                let cur_active_idx = active_idx;
                if !paused {
                    active_idx += 1;
                }
                frames.push(RefFrame {
                    movie_frame: i,
                    active_idx: cur_active_idx,
                    pos: ball.pos,
                    vel: ball.vel,
                    ang_vel: ball.ang_vel,
                    cam_right,
                    cam_fwd,
                    ball_kind: ball.kind,
                    sector: ball.sector,
                    score: ball.score,
                    lives: ball.lives,
                    arc_len,
                    action: next_world_act,
                    raw_keys: next_keys,
                    paused,
                });

                // Capture RSI anchor on active, non-paused frames (avoiding very last 120 frames
                // and avoiding frames right before a pause edge if normal mode).
                let near_pause = (1..=8).any(|k| {
                    movie
                        .get(i + k)
                        .is_some_and(|nf| (nf.keys & 0x80) != 0)
                });
                if !paused && !near_pause {
                    active_frames_since_anchor += 1;
                    if active_frames_since_anchor >= anchor_stride
                        && !events.contains(FrameEventFlags::FINISH_REACHED)
                    {
                        let cp = sim
                            .checkpoint()
                            .map_err(|e| format!("anchor checkpoint at frame {i}: {e}"))?;
                        let mask = if pickups.len() >= 32 {
                            u32::MAX
                        } else {
                            (1u32 << pickups.len()) - 1
                        };
                        anchors.push(Anchor {
                            id: anchors.len(),
                            ref_idx,
                            active_idx: cur_active_idx,
                            movie_frame: i,
                            arc_len,
                            pickup_idx: pickups.len(),
                            collected_mask: mask,
                            prev_action: executed_act,
                            score: ball.score,
                            lives: ball.lives,
                            sector: ball.sector,
                            cam_ref_id,
                            cam_right,
                            cam_fwd,
                            checkpoint: cp,
                        });
                        active_frames_since_anchor = 0;
                    }
                }
            }
        }

        if events.contains(FrameEventFlags::FINISH_REACHED) {
            finish_frame = Some(i);
            break;
        }
    }

    let counter_active_frame = counter_active_frame.ok_or("OnCounterActive never fired")?;
    let finish_frame = finish_frame.ok_or("OnLevelFinish never fired on seed TAS")?;
    // Trim any anchors within the last 100 frames of finish so every anchor has room to roll out.
    let cutoff = finish_frame.saturating_sub(100);
    anchors.retain(|a| a.movie_frame <= cutoff);
    for (idx, a) in anchors.iter_mut().enumerate() {
        a.id = idx;
    }

    Ok((
        RefTrajectory {
            delta_ms,
            counter_active_frame,
            finish_frame,
            total_active_frames: active_idx,
            total_arc_len: arc_len,
            frames,
            pickups,
            seed_movie: movie,
        },
        anchors,
    ))
}

/// Replay a list of expert `.tas` recordings against the shared reference trajectory `traj`,
/// extracting aligned `(obs[OBS_DIM], action, movie_frame, weight)` samples for Behavioral Cloning.
/// Frames where the action changes get slightly higher weight (`transition_weight`) to sharpen timing!
pub fn extract_bc_dataset(
    assets_dir: &Path,
    tas_paths: &[String],
    traj: &RefTrajectory,
    stride: usize,
    instant_extra_rewards: bool,
    transition_weight: f32,
) -> Result<(Vec<f32>, Vec<u8>, Vec<i32>, Vec<f32>), String> {
    let stride = stride.max(1);
    let mut obs_flat: Vec<f32> = Vec::new();
    let mut actions: Vec<u8> = Vec::new();
    let mut frame_ids: Vec<i32> = Vec::new();
    let mut weights: Vec<f32> = Vec::new();

    for path_str in tas_paths {
        let bytes =
            std::fs::read(path_str).map_err(|e| format!("read BC tas {path_str}: {e}"))?;
        let movie = decode_tas(&bytes)?;
        let mut sim = bootstrap_level01(assets_dir, instant_extra_rewards)?;

        let mut started = false;
        let mut cam_ref_id: Option<u32> = None;
        let mut ref_idx = 0usize;
        let mut collected_mask = 0u32;
        let mut point_cooldown = 0u8;
        let mut prev_score = 0i32;
        let mut prev_lives = 0i32;
        let mut prev_action = 0u8;
        let mut obs_buf = [0.0f32; OBS_DIM];

        for (i, tf) in movie.iter().enumerate() {
            let inp = expand_input(tf.delta_ms, tf.keys)?;
            sim.step_headless(&inp)
                .map_err(|e| format!("BC replay {path_str} frame {i}: {e}"))?;
            let events = sim.hooks().frame_events();
            let phase = sim.hooks().phase();

            if events.contains(FrameEventFlags::COUNTER_ACTIVE) && !started {
                started = true;
                cam_ref_id = find_cam_orient_ref(&sim);
                if let Some(b) = read_live_ball(&sim) {
                    prev_score = b.score;
                    prev_lives = b.lives;
                }
            }
            if !started {
                continue;
            }
            if events.contains(FrameEventFlags::FINISH_REACHED) {
                break;
            }
            if phase == Some(LevelPhase::Paused) {
                continue;
            }
            let Some(ball) = read_live_ball(&sim) else {
                continue;
            };
            let (matched, dist) = traj.match_index(ball.pos, ref_idx, 360);
            ref_idx = matched;
            let cur_arc = traj.frames[ref_idx].arc_len;

            if point_cooldown > 0 {
                point_cooldown -= 1;
            }
            if ball.lives > prev_lives && prev_lives > 0 {
                traj.mark_collected_pickup(&mut collected_mask, ball.pos, cur_arc, true);
            }
            if ball.score - prev_score >= 40 && prev_score > 0 && point_cooldown == 0 {
                if traj.mark_collected_pickup(&mut collected_mask, ball.pos, cur_arc, false) {
                    point_cooldown = 4;
                }
            }
            prev_score = ball.score;
            prev_lives = ball.lives;

            let next_pickup_idx = traj
                .next_uncollected_pickup(collected_mask)
                .unwrap_or(traj.pickups.len());

            let (cam_right, cam_fwd) = read_camera_axes(&sim, cam_ref_id);
            let executed_act = cam_bits_to_world_action(tf.keys, cam_right, cam_fwd);
            let next_keys = movie.get(i + 1).map_or(0, |nf| nf.keys);
            // Skip frames that press Escape (pause toggle)
            if (next_keys & 0x80) != 0 {
                continue;
            }
            let act = cam_bits_to_world_action(next_keys, cam_right, cam_fwd);
            let is_transition = act != prev_action;
            prev_action = act;

            if i % stride == 0 || is_transition {
                fill_observation(
                    &sim,
                    cam_ref_id,
                    &ball,
                    traj,
                    ref_idx,
                    dist,
                    next_pickup_idx,
                    executed_act,
                    &mut obs_buf,
                );
                obs_flat.extend_from_slice(&obs_buf);
                actions.push(act);
                frame_ids.push(i as i32);
                weights.push(if is_transition {
                    transition_weight
                } else {
                    1.0
                });
            }
        }
    }

    Ok((obs_flat, actions, frame_ids, weights))
}
