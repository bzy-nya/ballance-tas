# Ballance RL + Beam Search TAS Pipeline (`rl-tas`)

This branch preserves the core Rust PyO3 environment and Python RL / 132 Hz beam-search / 9D state-matching pipeline used to advance the Level 01 (`HS01`) 4741 TAS record to frame `25184` (`89.621133 s`, `-96` active frames vs `HS01-4741.tas`), rebased onto `main` (`6737163`).

> Note: `main` intentionally keeps the workspace pure Rust; this branch isolates the Python RL stack separately.

## Build the PyO3 Extension (`ballance_rl`)

```bash
cd rl/ballance-rl-env
PYO3_PYTHON=$(which python3) cargo build --profile perf
cp target/perf/libballance_rl.so ../ballance_rl$(python3-config --extension-suffix)
```

For faster iterative builds, use `--release` and copy `target/release/libballance_rl.so`.

## Curated Layout

- **`rl/ballance-rl-env/`**: Standalone Rust PyO3 crate wrapping `ballance-core`, `ballance-host`, and `ballance-physics` (`BallanceVecEnv`, `BallanceZeroEnv`, static level geometry grid `StaticLevelMap`, Rayon P-core-pinned worker pool, and bit-exact `replay_tas`).
- **Models & Training**:
  - `model.py`: Separate-trunk Actor-Critic ResMLP for BC / PPO / SIL.
  - `train_bc.py`: Behavior cloning warmstart.
  - `train_ppo.py`: Vectorized PPO + critic warmup + decaying BC-KL + SIL.
  - `train_ppo_segment.py`: Segment-specialist & reference-free PPO trainer.
  - `train_room_time_ppo.py`: Zero-cheat single-room time-optimal PPO v2.
  - `fine_bc_zone.py`: Surgical single-zone BC + perturbation-recovery fine-tuner.
- **Beam Search & 132 Hz 9D Optimization**:
  - `segment_beam.py`, `dual_guide_beam.py`, `multi_zone_beam.py`: Multi-zone specialist Pareto beam search (132 Hz / 264 Hz).
  - `exact_finish_beam_132hz.py`: Pure-Rust 132 Hz exact-finish beam search.
  - `seg_splice_9d_132hz.py`, `cascade_heal_9d.py`, `millimeter_finish_lock.py`, `tail_goal_evo_132hz.py`: 132 Hz IVP-parity-preserving 9D state-matching compression, spin-locked cascade healing, post-rim millimeter lock, and direct-finish tail optimization.
- **Zero-Prior V2 Stack (paired with `zero_env.rs`)**:
  - `zero_model.py`, `zero_replay.py`, `zero_train.py`, `zero_hybrid_train.py`.
- **Verification & Certification**:
  - `verify_parity.py`: Bit-exact parity test suite across archived TAS movies vs `search_replay` / `rust_replay`.
  - `certify_normal.py`: Minimal Esc pause-window insertion before CP1/CP2/CP3 and Normal-mode Virtools certification.
  - `diff_tas.py`: Segment-by-segment & pickup-by-pickup TAS forensic diff.
