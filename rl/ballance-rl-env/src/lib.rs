//! PyO3 native Python extension exposing `BallanceVecEnv` (v1) and `BallanceZeroEnv` (v2 zero-prior
//! double-buffered Go-Explore + Tree Search engine, zero-copy NumPy I/O, GIL-free Rayon stepping).
mod archive;
mod geometry;
mod reference;
mod tas;
mod vec_env;
mod zero_env;

use numpy::{PyArray1, PyArray2, PyArrayMethods, PyReadonlyArray1, PyUntypedArrayMethods};
use pyo3::{exceptions::PyRuntimeError, prelude::*, types::{PyDict, PyList}};
use reference::{OBS_DIM, extract_bc_dataset, replay_tas_exact};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, atomic::Ordering},
};
use vec_env::{StepInfo, VecEnvCore};
use zero_env::{NUM_ACTIONS_ZERO, OBS_ZERO_DIM, ZeroEnvCore, ZeroStepInfo};

struct Inner {
    core: VecEnvCore,
    info_scratch: Vec<StepInfo>,
}

#[pyclass(name = "BallanceVecEnv")]
pub struct PyBallanceVecEnv {
    inner: Mutex<Inner>,
    assets_dir: PathBuf,
}

#[pymethods]
impl PyBallanceVecEnv {
    #[new]
    #[pyo3(signature = (
        assets_dir = "assets",
        seed_tas = "results/tas-search/level01/HS01-4741.tas",
        num_envs = 64,
        threads = 16,
        action_repeat = 4,
        anchor_stride = 192,
        episode_max_steps = 512,
        off_track_limit = 30.0,
        enforce_pickups = true,
        auto_reset = true,
        instant_extra_rewards = true,
        seed = 42,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        assets_dir: &str,
        seed_tas: &str,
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
    ) -> PyResult<Self> {
        let assets_path = PathBuf::from(assets_dir);
        let tas_path = PathBuf::from(seed_tas);
        let core = py
            .allow_threads(|| {
                VecEnvCore::new(
                    &assets_path,
                    &tas_path,
                    num_envs,
                    threads,
                    action_repeat,
                    anchor_stride,
                    episode_max_steps,
                    off_track_limit,
                    enforce_pickups,
                    auto_reset,
                    instant_extra_rewards,
                    seed,
                )
            })
            .map_err(PyRuntimeError::new_err)?;
        let info_scratch = vec![StepInfo::default(); num_envs];
        Ok(Self {
            inner: Mutex::new(Inner { core, info_scratch }),
            assets_dir: assets_path,
        })
    }

    #[getter]
    fn num_envs(&self) -> usize {
        self.inner.lock().unwrap().core.num_envs
    }

    #[getter]
    fn obs_dim(&self) -> usize {
        OBS_DIM
    }

    #[getter]
    fn num_actions(&self) -> usize {
        9
    }

    #[getter]
    fn num_anchors(&self) -> usize {
        self.inner.lock().unwrap().core.anchors.len()
    }

    #[getter]
    fn num_pickups(&self) -> usize {
        self.inner.lock().unwrap().core.traj.pickups.len()
    }

    #[getter]
    fn total_arc_len(&self) -> f32 {
        self.inner.lock().unwrap().core.traj.total_arc_len
    }

    #[getter]
    fn ref_finish_frame(&self) -> usize {
        self.inner.lock().unwrap().core.traj.finish_frame
    }

    #[getter]
    fn ref_counter_active_frame(&self) -> usize {
        self.inner.lock().unwrap().core.traj.counter_active_frame
    }

    #[getter]
    fn total_active_frames(&self) -> usize {
        self.inner.lock().unwrap().core.traj.total_active_frames
    }

    #[getter]
    fn action_repeat(&self) -> usize {
        self.inner.lock().unwrap().core.action_repeat
    }

    fn set_reward_weights(
        &self,
        progress_coef: f32,
        time_penalty_coef: f32,
        lateral_penalty_coef: f32,
    ) {
        let mut guard = self.inner.lock().unwrap();
        guard.core.progress_coef = progress_coef;
        guard.core.time_penalty_coef = time_penalty_coef;
        guard.core.lateral_penalty_coef = lateral_penalty_coef;
    }

    fn set_action_repeat(&self, repeat: usize) -> PyResult<()> {
        if repeat == 0 {
            return Err(PyRuntimeError::new_err("action_repeat must be >= 1"));
        }
        self.inner.lock().unwrap().core.action_repeat = repeat;
        Ok(())
    }

    fn set_auto_reset(&self, enabled: bool) {
        self.inner.lock().unwrap().core.auto_reset = enabled;
    }

    fn set_episode_max_steps(&self, steps: usize) {
        self.inner.lock().unwrap().core.episode_max_steps = steps;
    }

    fn set_off_track_limit(&self, limit: f32) {
        self.inner.lock().unwrap().core.off_track_limit = limit;
    }

    fn set_enforce_pickups(&self, enabled: bool) {
        self.inner.lock().unwrap().core.enforce_pickups = enabled;
    }

    fn set_macro_skip_mode(&self, macro_forward_win: usize, pickup_slack: f32, max_drop_y: f32) {
        let mut guard = self.inner.lock().unwrap();
        guard.core.macro_forward_win = macro_forward_win;
        guard.core.pickup_slack = pickup_slack;
        guard.core.max_drop_y = max_drop_y;
    }

    fn set_anchor_range(&self, min_anchor: usize, max_anchor: usize) -> PyResult<()> {
        self.inner
            .lock()
            .unwrap()
            .core
            .set_anchor_range(min_anchor, max_anchor)
            .map_err(PyRuntimeError::new_err)
    }

    /// Return metadata for all RSI anchors as a dict of 1D NumPy arrays.
    fn anchor_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let guard = self.inner.lock().unwrap();
        let d = PyDict::new(py);
        let frames: Vec<i32> = guard
            .core
            .anchors
            .iter()
            .map(|a| a.movie_frame as i32)
            .collect();
        let ref_idxs: Vec<i32> = guard
            .core
            .anchors
            .iter()
            .map(|a| a.ref_idx as i32)
            .collect();
        let arcs: Vec<f32> = guard.core.anchors.iter().map(|a| a.arc_len).collect();
        let sectors: Vec<i32> = guard.core.anchors.iter().map(|a| a.sector).collect();
        let pickups: Vec<i32> = guard
            .core
            .anchors
            .iter()
            .map(|a| a.pickup_idx as i32)
            .collect();
        d.set_item("movie_frame", PyArray1::from_vec(py, frames))?;
        d.set_item("ref_idx", PyArray1::from_vec(py, ref_idxs))?;
        d.set_item("arc_len", PyArray1::from_vec(py, arcs))?;
        d.set_item("sector", PyArray1::from_vec(py, sectors))?;
        d.set_item("pickup_idx", PyArray1::from_vec(py, pickups))?;
        Ok(d)
    }

    /// Reset all environments. If `anchor_ids` (int64 array of length `num_envs`) is given,
    /// negative entries sample uniformly from `[min_anchor, max_anchor]`.
    #[pyo3(signature = (anchor_ids = None))]
    fn reset<'py>(
        &self,
        py: Python<'py>,
        anchor_ids: Option<PyReadonlyArray1<'py, i64>>,
    ) -> PyResult<(Bound<'py, PyArray2<f32>>, Bound<'py, PyArray1<i32>>)> {
        let n = self.inner.lock().unwrap().core.num_envs;
        let anchor_vec: Option<Vec<i64>> = match anchor_ids {
            Some(arr) => {
                if arr.len() != n {
                    return Err(PyRuntimeError::new_err(
                        "anchor_ids length must match num_envs",
                    ));
                }
                Some(arr.as_slice()?.to_vec())
            }
            None => None,
        };
        let mut obs_flat = vec![0.0f32; n * OBS_DIM];
        let chosen = py
            .allow_threads(|| {
                let mut guard = self.inner.lock().unwrap();
                guard.core.reset_into(anchor_vec.as_deref(), &mut obs_flat)
            })
            .map_err(PyRuntimeError::new_err)?;
        let obs_arr = PyArray1::from_vec(py, obs_flat).reshape([n, OBS_DIM])?;
        let ids_arr = PyArray1::from_vec(py, chosen);
        Ok((obs_arr, ids_arr))
    }

    /// Step all environments in parallel (releases the Python GIL during Rayon simulation).
    /// `actions`: uint8 NumPy array of shape `(num_envs,)` with values in `0..9`.
    /// Returns `(obs, rewards, terminated, truncated, info_dict)`.
    fn step<'py>(
        &self,
        py: Python<'py>,
        actions: PyReadonlyArray1<'py, u8>,
    ) -> PyResult<(
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<f32>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyDict>,
    )> {
        let act_slice = actions.as_slice()?;
        let n = act_slice.len();
        let mut obs_flat = vec![0.0f32; n * OBS_DIM];

        let (
            rewards,
            terminated,
            truncated,
            progress_arc,
            frames_ahead,
            pickups_delta,
            finished,
            dead,
            missed_pickup,
            off_track,
            ref_idx,
            anchor_id,
            dist_to_ref,
            frames_executed,
        ) = py
            .allow_threads(|| -> Result<_, String> {
                let mut guard = self.inner.lock().unwrap();
                let Inner { core, info_scratch } = &mut *guard;
                if n != core.num_envs {
                    return Err("actions length must match num_envs".into());
                }
                core.step_into(act_slice, &mut obs_flat, info_scratch)?;

                let mut rewards = Vec::with_capacity(n);
                let mut terminated = Vec::with_capacity(n);
                let mut truncated = Vec::with_capacity(n);
                let mut progress_arc = Vec::with_capacity(n);
                let mut frames_ahead = Vec::with_capacity(n);
                let mut pickups_delta = Vec::with_capacity(n);
                let mut finished = Vec::with_capacity(n);
                let mut dead = Vec::with_capacity(n);
                let mut missed_pickup = Vec::with_capacity(n);
                let mut off_track = Vec::with_capacity(n);
                let mut ref_idx = Vec::with_capacity(n);
                let mut anchor_id = Vec::with_capacity(n);
                let mut dist_to_ref = Vec::with_capacity(n);
                let mut frames_executed = Vec::with_capacity(n);

                for inf in info_scratch.iter() {
                    rewards.push(inf.reward);
                    terminated.push(inf.terminated);
                    truncated.push(inf.truncated);
                    progress_arc.push(inf.progress_arc);
                    frames_ahead.push(inf.frames_ahead);
                    pickups_delta.push(inf.pickups_delta);
                    finished.push(inf.finished);
                    dead.push(inf.dead);
                    missed_pickup.push(inf.missed_pickup);
                    off_track.push(inf.off_track);
                    ref_idx.push(inf.ref_idx);
                    anchor_id.push(inf.anchor_id);
                    dist_to_ref.push(inf.dist_to_ref);
                    frames_executed.push(inf.frames_executed);
                }
                Ok((
                    rewards,
                    terminated,
                    truncated,
                    progress_arc,
                    frames_ahead,
                    pickups_delta,
                    finished,
                    dead,
                    missed_pickup,
                    off_track,
                    ref_idx,
                    anchor_id,
                    dist_to_ref,
                    frames_executed,
                ))
            })
            .map_err(PyRuntimeError::new_err)?;

        let obs_arr = PyArray1::from_vec(py, obs_flat).reshape([n, OBS_DIM])?;
        let rew_arr = PyArray1::from_vec(py, rewards);
        let term_arr = PyArray1::from_vec(py, terminated);
        let trunc_arr = PyArray1::from_vec(py, truncated);

        let info_dict = PyDict::new(py);
        info_dict.set_item("progress_arc", PyArray1::from_vec(py, progress_arc))?;
        info_dict.set_item("frames_ahead", PyArray1::from_vec(py, frames_ahead))?;
        info_dict.set_item("pickups_delta", PyArray1::from_vec(py, pickups_delta))?;
        info_dict.set_item("finished", PyArray1::from_vec(py, finished))?;
        info_dict.set_item("dead", PyArray1::from_vec(py, dead))?;
        info_dict.set_item("missed_pickup", PyArray1::from_vec(py, missed_pickup))?;
        info_dict.set_item("off_track", PyArray1::from_vec(py, off_track))?;
        info_dict.set_item("ref_idx", PyArray1::from_vec(py, ref_idx))?;
        info_dict.set_item("anchor_id", PyArray1::from_vec(py, anchor_id))?;
        info_dict.set_item("dist_to_ref", PyArray1::from_vec(py, dist_to_ref))?;
        info_dict.set_item("frames_executed", PyArray1::from_vec(py, frames_executed))?;

        Ok((obs_arr, rew_arr, term_arr, trunc_arr, info_dict))
    }

    /// Extract Behavioral Cloning `(obs, actions, movie_frames, weights)` from one or more
    /// expert `.tas` recordings using the EXACT same 52-dim observation function as `step()`.
    #[pyo3(signature = (tas_paths, stride = 1, transition_weight = 2.0))]
    fn extract_bc_dataset<'py>(
        &self,
        py: Python<'py>,
        tas_paths: Vec<String>,
        stride: usize,
        transition_weight: f32,
    ) -> PyResult<(
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<u8>>,
        Bound<'py, PyArray1<i32>>,
        Bound<'py, PyArray1<f32>>,
    )> {
        let assets = self.assets_dir.clone();
        let (traj, instant) = {
            let guard = self.inner.lock().unwrap();
            (guard.core.traj.clone(), guard.core.instant_extra_rewards)
        };
        let (obs_flat, actions, frames, weights) = py
            .allow_threads(|| {
                extract_bc_dataset(&assets, &tas_paths, &traj, stride, instant, transition_weight)
            })
            .map_err(PyRuntimeError::new_err)?;
        let n = actions.len();
        let obs_arr = PyArray1::from_vec(py, obs_flat).reshape([n, OBS_DIM])?;
        Ok((
            obs_arr,
            PyArray1::from_vec(py, actions),
            PyArray1::from_vec(py, frames),
            PyArray1::from_vec(py, weights),
        ))
    }

    #[getter]
    fn delta_ms(&self) -> f32 {
        self.inner.lock().unwrap().core.traj.delta_ms
    }

    #[getter]
    fn control_hz(&self) -> f64 {
        1000.0 / f64::from(self.inner.lock().unwrap().core.traj.delta_ms)
    }

    /// Return the exact raw key bitmasks of the loaded seed `.tas` recording from frame 0.
    fn seed_movie_keys<'py>(&self, py: Python<'py>) -> Bound<'py, PyArray1<u32>> {
        let keys: Vec<u32> = self
            .inner
            .lock()
            .unwrap()
            .core
            .traj
            .seed_movie
            .iter()
            .map(|f| f.keys)
            .collect();
        PyArray1::from_vec(py, keys)
    }

    /// Step all environments by 1 exact 264 Hz frame using raw TAS key bitmasks (no auto-reset).
    fn step_raw_one_frame<'py>(
        &self,
        py: Python<'py>,
        raw_keys: PyReadonlyArray1<'py, u32>,
    ) -> PyResult<(
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
    )> {
        let slice = raw_keys.as_slice()?;
        let (fin, cp, cstop) = py
            .allow_threads(|| self.inner.lock().unwrap().core.step_raw_one_frame(slice))
            .map_err(PyRuntimeError::new_err)?;
        Ok((
            PyArray1::from_vec(py, fin),
            PyArray1::from_vec(py, cp),
            PyArray1::from_vec(py, cstop),
        ))
    }

    /// Return bit-exact physics/gameplay state snapshots (pos, vel, psi_steps, score, lives, sr_ms, state_sha256).
    fn env_states<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let rows = self.inner.lock().unwrap().core.env_states_snapshot();
        let list = PyList::empty(py);
        for (pos, vel, psi, score, lives, sr_ms, sha) in rows {
            let d = PyDict::new(py);
            d.set_item("pos", pos.map(|p| p.to_vec()))?;
            d.set_item("vel", vel.map(|v| v.to_vec()))?;
            d.set_item("psi_steps", psi)?;
            d.set_item("score", score)?;
            d.set_item("lives", lives)?;
            d.set_item("sr_ms", sr_ms)?;
            d.set_item("state_sha256", sha)?;
            list.append(d)?;
        }
        Ok(list)
    }

    /// Capture in-memory checkpoints of the requested slot indices in parallel into `beam_bank`.
    fn snapshot_slots(&self, py: Python<'_>, slot_indices: PyReadonlyArray1<'_, i64>) -> PyResult<()> {
        let idxs: Vec<usize> = slot_indices
            .as_slice()?
            .iter()
            .map(|&v| v.max(0) as usize)
            .collect();
        py.allow_threads(|| self.inner.lock().unwrap().core.snapshot_slots(&idxs))
            .map_err(PyRuntimeError::new_err)
    }

    /// Restore all environments in parallel from `beam_bank[bank_indices[i]]` and return fresh obs.
    fn restore_from_bank<'py>(
        &self,
        py: Python<'py>,
        bank_indices: PyReadonlyArray1<'py, i64>,
    ) -> PyResult<Bound<'py, PyArray2<f32>>> {
        let idxs: Vec<usize> = bank_indices
            .as_slice()?
            .iter()
            .map(|&v| v.max(0) as usize)
            .collect();
        let n = self.inner.lock().unwrap().core.num_envs;
        let mut obs_flat = vec![0.0f32; n * OBS_DIM];
        py.allow_threads(|| {
            self.inner
                .lock()
                .unwrap()
                .core
                .restore_from_bank(&idxs, &mut obs_flat)
        })
        .map_err(PyRuntimeError::new_err)?;
        Ok(PyArray1::from_vec(py, obs_flat).reshape([n, OBS_DIM])?)
    }

    /// Release any snapshots stored in `beam_bank`.
    fn clear_beam_bank(&self) {
        self.inner.lock().unwrap().core.clear_beam_bank();
    }

    /// Reference trajectory canonical world-frame action (`0..9`) indexed by `ref_idx`.
    fn ref_world_actions<'py>(&self, py: Python<'py>) -> Bound<'py, PyArray1<u8>> {
        let acts = self.inner.lock().unwrap().core.ref_world_actions();
        PyArray1::from_vec(py, acts)
    }

    /// Fast per-slot Beam Search metrics dict: `active_idx`, `collected_mask`, `frames_elapsed`, `arc_len`.
    fn slot_beam_metrics<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let (active_idx, collected_mask, frames_elapsed, arc_len) =
            self.inner.lock().unwrap().core.slot_beam_metrics();
        let d = PyDict::new(py);
        d.set_item("active_idx", PyArray1::from_vec(py, active_idx))?;
        d.set_item("collected_mask", PyArray1::from_vec(py, collected_mask))?;
        d.set_item("frames_elapsed", PyArray1::from_vec(py, frames_elapsed))?;
        d.set_item("arc_len", PyArray1::from_vec(py, arc_len))?;
        Ok(d)
    }

    /// Export a `.tas` file starting from `start_anchor` followed by discrete `actions`
    /// each held for `action_repeat` frames at 264 FPS.
    #[pyo3(signature = (start_anchor, actions, out_path, action_repeat = None))]
    fn export_tas(
        &self,
        start_anchor: usize,
        actions: PyReadonlyArray1<'_, u8>,
        out_path: &str,
        action_repeat: Option<usize>,
    ) -> PyResult<()> {
        let guard = self.inner.lock().unwrap();
        let rep = action_repeat.unwrap_or(guard.core.action_repeat);
        let bytes = guard
            .core
            .export_tas_bytes(start_anchor, actions.as_slice()?, rep)
            .map_err(PyRuntimeError::new_err)?;
        if let Some(parent) = Path::new(out_path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        }
        std::fs::write(out_path, bytes).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        Ok(())
    }
}

/// Replay any `.tas` recording on any level (1..=13) through the exact same Rust `ballance-runtime`
/// engine used by `BallanceVecEnv`, returning finish/checkpoint/score/SR-time/ball-pose/world-SHA256.
#[pyfunction]
#[pyo3(signature = (
    tas_path,
    level = 1,
    assets_dir = "assets",
    instant_extra_rewards = false,
    limit = None,
))]
fn replay_tas<'py>(
    py: Python<'py>,
    tas_path: &str,
    level: u8,
    assets_dir: &str,
    instant_extra_rewards: bool,
    limit: Option<usize>,
) -> PyResult<Bound<'py, PyDict>> {
    let assets = PathBuf::from(assets_dir);
    let tas = PathBuf::from(tas_path);
    let rep = py
        .allow_threads(|| replay_tas_exact(&assets, &tas, level, instant_extra_rewards, limit))
        .map_err(PyRuntimeError::new_err)?;
    let d = PyDict::new(py);
    d.set_item("level", rep.level)?;
    d.set_item("frames_played", rep.frames_played)?;
    d.set_item("tas_frames", rep.tas_frames)?;
    d.set_item("finish", rep.finish)?;
    d.set_item("counter_stop", rep.counter_stop)?;
    d.set_item("settled", rep.settled)?;
    d.set_item("game_over", rep.game_over)?;
    d.set_item("checkpoints", rep.checkpoints)?;
    d.set_item("energy", rep.energy)?;
    d.set_item("lives", rep.lives)?;
    d.set_item("score", rep.score)?;
    d.set_item("sr_ms", rep.sr_ms)?;
    d.set_item("psi_steps", rep.psi_steps)?;
    d.set_item("delta_ms", rep.delta_ms)?;
    d.set_item("final_pos", rep.final_pos.map(|p| p.to_vec()))?;
    d.set_item("final_vel", rep.final_vel.map(|v| v.to_vec()))?;
    d.set_item("state_sha256", rep.state_sha256)?;
    Ok(d)
}

#[pyclass(name = "BallanceZeroEnv")]
pub struct PyBallanceZeroEnv {
    core: ZeroEnvCore,
    info_scratch: [Mutex<Vec<ZeroStepInfo>>; 2],
}

#[pymethods]
impl PyBallanceZeroEnv {
    #[new]
    #[pyo3(signature = (
        assets_dir = "assets",
        seed_tas = "rl/checkpoints/rl_new_wr_4741.tas",
        num_envs = 512,
        search_pool_size = 768,
        threads = 20,
        action_repeat = 2,
        max_steps = 1536,
        max_archive_entries = 10000,
        instant_extra_rewards = true,
        seed = 42,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        assets_dir: &str,
        seed_tas: &str,
        num_envs: usize,
        search_pool_size: usize,
        threads: usize,
        action_repeat: usize,
        max_steps: usize,
        max_archive_entries: usize,
        instant_extra_rewards: bool,
        seed: u64,
    ) -> PyResult<Self> {
        let assets_path = PathBuf::from(assets_dir);
        let tas_path = PathBuf::from(seed_tas);
        let core = py
            .allow_threads(|| {
                ZeroEnvCore::new(
                    &assets_path,
                    &tas_path,
                    num_envs,
                    search_pool_size,
                    threads,
                    action_repeat,
                    max_steps,
                    max_archive_entries,
                    instant_extra_rewards,
                    seed,
                )
            })
            .map_err(PyRuntimeError::new_err)?;
        let gs = core.group_size;
        Ok(Self {
            core,
            info_scratch: [
                Mutex::new(vec![ZeroStepInfo::default(); gs]),
                Mutex::new(vec![ZeroStepInfo::default(); gs]),
            ],
        })
    }

    #[getter]
    fn num_envs(&self) -> usize {
        self.core.num_envs
    }

    #[getter]
    fn group_size(&self) -> usize {
        self.core.group_size
    }

    #[getter]
    fn obs_dim(&self) -> usize {
        OBS_ZERO_DIM
    }

    #[getter]
    fn num_actions(&self) -> usize {
        NUM_ACTIONS_ZERO
    }

    #[getter]
    fn action_repeat(&self) -> usize {
        self.core.get_action_repeat()
    }

    #[pyo3(signature = (
        action_repeat = None,
        max_steps = None,
        stall_frames = None,
        archive_check_stride = None,
        start_prob = None,
        auto_reset = None,
        finish_bonus = None,
        death_penalty = None,
        reward_scale = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn set_config(
        &self,
        action_repeat: Option<usize>,
        max_steps: Option<usize>,
        stall_frames: Option<usize>,
        archive_check_stride: Option<usize>,
        start_prob: Option<f32>,
        auto_reset: Option<bool>,
        finish_bonus: Option<f32>,
        death_penalty: Option<f32>,
        reward_scale: Option<f32>,
    ) {
        if let Some(v) = action_repeat {
            self.core.action_repeat.store(v.max(1), Ordering::Relaxed);
        }
        if let Some(v) = max_steps {
            self.core.max_steps.store(v.max(1), Ordering::Relaxed);
        }
        if let Some(v) = stall_frames {
            self.core.stall_frames.store(v, Ordering::Relaxed);
        }
        if let Some(v) = archive_check_stride {
            self.core.archive_check_stride.store(v, Ordering::Relaxed);
        }
        if let Some(v) = start_prob {
            self.core
                .start_prob_bits
                .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
        if let Some(v) = auto_reset {
            self.core.auto_reset.store(v, Ordering::Relaxed);
        }
        if let Some(v) = finish_bonus {
            self.core
                .finish_bonus_bits
                .store(v.to_bits(), Ordering::Relaxed);
        }
        if let Some(v) = death_penalty {
            self.core
                .death_penalty_bits
                .store(v.to_bits(), Ordering::Relaxed);
        }
        if let Some(v) = reward_scale {
            self.core
                .reward_scale_bits
                .store(v.to_bits(), Ordering::Relaxed);
        }
    }

    fn archive_stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let arch = self.core.archive.lock().unwrap();
        let d = PyDict::new(py);
        d.set_item("live_entries", arch.num_live_entries())?;
        d.set_item("num_cells", arch.num_cells())?;
        d.set_item("total_insertions", arch.total_insertions)?;
        d.set_item("total_improvements", arch.total_improvements)?;
        d.set_item("total_evictions", arch.total_evictions)?;
        d.set_item("static_tris", self.core.geom.total_tris)?;
        d.set_item("static_cells", self.core.geom.total_cells)?;
        d.set_item("num_pickups", self.core.landmarks.pickups.len())?;
        d.set_item("num_checkpoints", self.core.landmarks.checkpoints.len())?;
        Ok(d)
    }

    /// Inject any `.tas` into the Archive and return its 160-dim objective offline transition batch
    /// for Phase 1 Replay pre-fill (zero BC-KL lock!).
    #[pyo3(signature = (tas_path, stride_frames = 192, instant_extra_rewards = true))]
    fn inject_seed_tas<'py>(
        &self,
        py: Python<'py>,
        tas_path: &str,
        stride_frames: usize,
        instant_extra_rewards: bool,
    ) -> PyResult<Bound<'py, PyDict>> {
        let p = PathBuf::from(tas_path);
        let batch = py
            .allow_threads(|| self.core.inject_seed_tas(&p, stride_frames, instant_extra_rewards))
            .map_err(PyRuntimeError::new_err)?;
        let t = batch.num_steps;
        let d = PyDict::new(py);
        d.set_item(
            "obs",
            PyArray1::from_vec(py, batch.obs).reshape([t, OBS_ZERO_DIM])?,
        )?;
        d.set_item("actions", PyArray1::from_vec(py, batch.actions))?;
        d.set_item("rewards", PyArray1::from_vec(py, batch.rewards))?;
        d.set_item("dones", PyArray1::from_vec(py, batch.dones))?;
        d.set_item("rem_score", PyArray1::from_vec(py, batch.rem_score))?;
        d.set_item("rem_time_sec", PyArray1::from_vec(py, batch.rem_time_sec))?;
        Ok(d)
    }

    #[pyo3(signature = (group_id, archive_slots = None))]
    fn reset_group<'py>(
        &self,
        py: Python<'py>,
        group_id: usize,
        archive_slots: Option<PyReadonlyArray1<'py, i64>>,
    ) -> PyResult<(Bound<'py, PyArray2<f32>>, Bound<'py, PyArray1<i32>>)> {
        let n = self.core.group_size;
        let explicit: Option<Vec<i64>> = match archive_slots {
            Some(arr) => {
                if arr.len() != n {
                    return Err(PyRuntimeError::new_err("archive_slots len != group_size"));
                }
                Some(arr.as_slice()?.to_vec())
            }
            None => None,
        };
        let mut obs_flat = vec![0.0f32; n * OBS_ZERO_DIM];
        let chosen = py
            .allow_threads(|| {
                self.core
                    .reset_group_into(group_id, explicit.as_deref(), &mut obs_flat)
            })
            .map_err(PyRuntimeError::new_err)?;
        let obs_arr = PyArray1::from_vec(py, obs_flat).reshape([n, OBS_ZERO_DIM])?;
        Ok((obs_arr, PyArray1::from_vec(py, chosen)))
    }

    /// Step group 0 or 1 in parallel (releases GIL; independent lock per group!).
    fn step_group<'py>(
        &self,
        py: Python<'py>,
        group_id: usize,
        actions: PyReadonlyArray1<'py, u8>,
    ) -> PyResult<(
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<f32>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyDict>,
    )> {
        let g = group_id.min(1);
        let act_vec = actions.as_slice()?.to_vec();
        let n = self.core.group_size;
        if act_vec.len() != n {
            return Err(PyRuntimeError::new_err("actions len != group_size"));
        }
        let mut obs_flat = vec![0.0f32; n * OBS_ZERO_DIM];

        let (
            rewards,
            terminated,
            truncated,
            finished,
            dead,
            stalled,
            pickup_delta,
            score,
            lives,
            sector,
            pickup_count,
            sr_ms,
            active_frames,
            frames_executed,
            archive_admitted,
            archive_slot,
        ) = py
            .allow_threads(|| -> Result<_, String> {
                let mut scratch = self.info_scratch[g].lock().unwrap();
                self.core
                    .step_group_into(g, &act_vec, &mut obs_flat, &mut scratch)?;
                let mut rewards = Vec::with_capacity(n);
                let mut terminated = Vec::with_capacity(n);
                let mut truncated = Vec::with_capacity(n);
                let mut finished = Vec::with_capacity(n);
                let mut dead = Vec::with_capacity(n);
                let mut stalled = Vec::with_capacity(n);
                let mut pickup_delta = Vec::with_capacity(n);
                let mut score = Vec::with_capacity(n);
                let mut lives = Vec::with_capacity(n);
                let mut sector = Vec::with_capacity(n);
                let mut pickup_count = Vec::with_capacity(n);
                let mut sr_ms = Vec::with_capacity(n);
                let mut active_frames = Vec::with_capacity(n);
                let mut frames_executed = Vec::with_capacity(n);
                let mut archive_admitted = Vec::with_capacity(n);
                let mut archive_slot = Vec::with_capacity(n);
                for inf in scratch.iter() {
                    rewards.push(inf.reward);
                    terminated.push(inf.terminated);
                    truncated.push(inf.truncated);
                    finished.push(inf.finished);
                    dead.push(inf.dead);
                    stalled.push(inf.stalled);
                    pickup_delta.push(inf.pickup_delta);
                    score.push(inf.score);
                    lives.push(inf.lives);
                    sector.push(inf.sector);
                    pickup_count.push(inf.pickup_count);
                    sr_ms.push(inf.sr_ms);
                    active_frames.push(inf.active_frames);
                    frames_executed.push(inf.frames_executed);
                    archive_admitted.push(inf.archive_admitted);
                    archive_slot.push(inf.archive_slot);
                }
                Ok((
                    rewards,
                    terminated,
                    truncated,
                    finished,
                    dead,
                    stalled,
                    pickup_delta,
                    score,
                    lives,
                    sector,
                    pickup_count,
                    sr_ms,
                    active_frames,
                    frames_executed,
                    archive_admitted,
                    archive_slot,
                ))
            })
            .map_err(PyRuntimeError::new_err)?;

        let obs_arr = PyArray1::from_vec(py, obs_flat).reshape([n, OBS_ZERO_DIM])?;
        let d = PyDict::new(py);
        d.set_item("finished", PyArray1::from_vec(py, finished))?;
        d.set_item("dead", PyArray1::from_vec(py, dead))?;
        d.set_item("stalled", PyArray1::from_vec(py, stalled))?;
        d.set_item("pickup_delta", PyArray1::from_vec(py, pickup_delta))?;
        d.set_item("score", PyArray1::from_vec(py, score))?;
        d.set_item("lives", PyArray1::from_vec(py, lives))?;
        d.set_item("sector", PyArray1::from_vec(py, sector))?;
        d.set_item("pickup_count", PyArray1::from_vec(py, pickup_count))?;
        d.set_item("sr_ms", PyArray1::from_vec(py, sr_ms))?;
        d.set_item("active_frames", PyArray1::from_vec(py, active_frames))?;
        d.set_item("frames_executed", PyArray1::from_vec(py, frames_executed))?;
        d.set_item("archive_admitted", PyArray1::from_vec(py, archive_admitted))?;
        d.set_item("archive_slot", PyArray1::from_vec(py, archive_slot))?;
        Ok((
            obs_arr,
            PyArray1::from_vec(py, rewards),
            PyArray1::from_vec(py, terminated),
            PyArray1::from_vec(py, truncated),
            d,
        ))
    }

    #[pyo3(signature = (count, start_prob = 0.0))]
    fn sample_archive_roots<'py>(
        &self,
        py: Python<'py>,
        count: usize,
        start_prob: f32,
    ) -> PyResult<(
        Bound<'py, PyArray1<i64>>,
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<f32>>,
        Bound<'py, PyArray1<f32>>,
    )> {
        let (ids, obs, paces, sr_ms) = py
            .allow_threads(|| self.core.sample_archive_roots(count, start_prob))
            .map_err(PyRuntimeError::new_err)?;
        Ok((
            PyArray1::from_vec(py, ids),
            PyArray1::from_vec(py, obs).reshape([count, OBS_ZERO_DIM])?,
            PyArray1::from_vec(py, paces),
            PyArray1::from_vec(py, sr_ms),
        ))
    }

    fn update_archive_priorities(
        &self,
        slots: PyReadonlyArray1<'_, i64>,
        priorities: PyReadonlyArray1<'_, f32>,
    ) -> PyResult<()> {
        let s: Vec<usize> = slots.as_slice()?.iter().map(|&v| v.max(0) as usize).collect();
        let p = priorities.as_slice()?;
        self.core.archive.lock().unwrap().update_priorities(&s, p);
        Ok(())
    }

    #[pyo3(signature = (root_slots, branch_actions, branches_per_root, macro_frames, admit_to_archive = true))]
    fn expand_archive_branches<'py>(
        &self,
        py: Python<'py>,
        root_slots: PyReadonlyArray1<'py, i64>,
        branch_actions: PyReadonlyArray1<'py, u8>,
        branches_per_root: usize,
        macro_frames: usize,
        admit_to_archive: bool,
    ) -> PyResult<(
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<f32>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
    )> {
        let roots = root_slots.as_slice()?.to_vec();
        let acts = branch_actions.as_slice()?.to_vec();
        let total = acts.len();
        let (obs, rew, done, fin, dead) = py
            .allow_threads(|| {
                self.core.expand_archive_branches(
                    &roots,
                    &acts,
                    branches_per_root,
                    macro_frames,
                    admit_to_archive,
                )
            })
            .map_err(PyRuntimeError::new_err)?;
        Ok((
            PyArray1::from_vec(py, obs).reshape([total, OBS_ZERO_DIM])?,
            PyArray1::from_vec(py, rew),
            PyArray1::from_vec(py, done),
            PyArray1::from_vec(py, fin),
            PyArray1::from_vec(py, dead),
        ))
    }

    #[pyo3(signature = (actions, alive_mask, macro_frames, admit_to_archive = true))]
    fn step_search_pool<'py>(
        &self,
        py: Python<'py>,
        actions: PyReadonlyArray1<'py, u8>,
        alive_mask: PyReadonlyArray1<'py, bool>,
        macro_frames: usize,
        admit_to_archive: bool,
    ) -> PyResult<(
        Bound<'py, PyArray2<f32>>,
        Bound<'py, PyArray1<f32>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
    )> {
        let acts = actions.as_slice()?.to_vec();
        let alive = alive_mask.as_slice()?.to_vec();
        let total = acts.len();
        let (obs, rew, done, fin, dead) = py
            .allow_threads(|| {
                self.core
                    .step_search_pool(&acts, &alive, macro_frames, admit_to_archive)
            })
            .map_err(PyRuntimeError::new_err)?;
        Ok((
            PyArray1::from_vec(py, obs).reshape([total, OBS_ZERO_DIM])?,
            PyArray1::from_vec(py, rew),
            PyArray1::from_vec(py, done),
            PyArray1::from_vec(py, fin),
            PyArray1::from_vec(py, dead),
        ))
    }

    /// Pop all newly completed full-level runs since last call; optionally auto-export any run
    /// with `score >= min_export_score` to `export_dir` as a frame-0-to-finish `.tas`!
    #[pyo3(signature = (export_dir = None, min_export_score = 4000))]
    fn pop_finished_records<'py>(
        &self,
        py: Python<'py>,
        export_dir: Option<&str>,
        min_export_score: i32,
    ) -> PyResult<Bound<'py, PyList>> {
        let records = {
            let mut g = self.core.finished_records.lock().unwrap();
            std::mem::take(&mut *g)
        };
        let list = PyList::empty(py);
        for (idx, rec) in records.into_iter().enumerate() {
            let mut tas_path_str: Option<String> = None;
            if let Some(dir) = export_dir
                && rec.score >= min_export_score
            {
                let fname = format!(
                    "hs01_s{}_f{}_p{}_{}.tas",
                    rec.score, rec.active_frames, rec.pickup_count, idx
                );
                let out_path = Path::new(dir).join(fname);
                self.core
                    .write_keys_to_tas(&rec.full_keys, &out_path)
                    .map_err(PyRuntimeError::new_err)?;
                tas_path_str = Some(out_path.to_string_lossy().into_owned());
            }
            let d = PyDict::new(py);
            d.set_item("score", rec.score)?;
            d.set_item("lives", rec.lives)?;
            d.set_item("energy", rec.energy)?;
            d.set_item("sr_ms", rec.sr_ms)?;
            d.set_item("active_frames", rec.active_frames)?;
            d.set_item("pickup_count", rec.pickup_count)?;
            d.set_item("tas_path", tas_path_str)?;
            list.append(d)?;
        }
        Ok(list)
    }
}

#[pymodule]
fn ballance_rl(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("OBS_DIM", OBS_DIM)?;
    m.add("NUM_ACTIONS", 9usize)?;
    m.add("OBS_ZERO_DIM", OBS_ZERO_DIM)?;
    m.add("NUM_ACTIONS_ZERO", NUM_ACTIONS_ZERO)?;
    m.add_class::<PyBallanceVecEnv>()?;
    m.add_class::<PyBallanceZeroEnv>()?;
    m.add_function(wrap_pyfunction!(replay_tas, m)?)?;
    Ok(())
}
