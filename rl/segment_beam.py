#!/usr/bin/env python3
"""Supercharged Multi-Policy + Macro-Burst + Zero-Regression Pareto Beam Search for Ballance Level 01.

Key upgrades over rl/beam_search.py:
  1. 16 diverse child strategies per beam parent (combining primary RL + Reference-Free RL +
     exact incumbent floor + incumbent edge-shifts + 1-phase & 2-phase macro corner swings +
     tangent straightening + max-momentum diagonal sprints).
  2. Strict zero-regression guarantee: parent 0's incumbent lane replays exact time-indexed
     incumbent actions, and we can splice/chain segments seamlessly at 132 Hz (rep=2) or 264 Hz (rep=1).
  3. Dual-objective Pareto selection: preserves BOTH top lookahead-progress elites AND
     high-exit-velocity / off-reference lateral diversity candidates so wide-entry fast-exit
     lines (like Point11, Point05, Life04, Box ramp, Tower hairpins) survive to pay off.
  4. Segment-mode (`--stop-active` + `--save-prefix-out`) AND full-finish mode, plus
     automatic Virtools-ready fast export whenever a new WR is found.
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path

import numpy as np
import torch

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from train_ppo import load_model  # noqa: E402

WORLD_UNIT_XZ = np.array(
    [
        [0.0, 0.0],
        [0.0, 1.0],
        [0.0, -1.0],
        [-1.0, 0.0],
        [1.0, 0.0],
        [-0.70710678, 0.70710678],
        [0.70710678, 0.70710678],
        [-0.70710678, -0.70710678],
        [0.70710678, -0.70710678],
    ],
    dtype=np.float32,
)


def popcount_u32(arr: np.ndarray) -> np.ndarray:
    return np.array([int(x).bit_count() for x in arr], dtype=np.float64)


def tangent_action_from_obs(obs: np.ndarray, idx_x: int = 25, idx_z: int = 27) -> np.ndarray:
    dx = obs[:, idx_x]
    dz = obs[:, idx_z]
    dots = dx[:, None] * WORLD_UNIT_XZ[1:, 0][None, :] + dz[:, None] * WORLD_UNIT_XZ[1:, 1][None, :]
    return (np.argmax(dots, axis=1) + 1).astype(np.uint8)


def diagonal_sprint_action_from_obs(obs: np.ndarray) -> np.ndarray:
    """Choose the diagonal action (5..8) best aligned with (vel_xz + lookahead_30_xz)."""
    vx = obs[:, 0] + obs[:, 25]
    vz = obs[:, 2] + obs[:, 27]
    dots = vx[:, None] * WORLD_UNIT_XZ[5:, 0][None, :] + vz[:, None] * WORLD_UNIT_XZ[5:, 1][None, :]
    return (np.argmax(dots, axis=1) + 5).astype(np.uint8)


def select_pareto_topk(
    scores: np.ndarray,
    vel_scores: np.ndarray,
    alive: np.ndarray,
    commit_obs: np.ndarray,
    commit_arc: np.ndarray,
    commit_pk: np.ndarray,
    k: int,
    children_per_parent: int,
    max_per_parent: int = 2,
    pinned_idx: int = -1,
    lead_scores: np.ndarray | None = None,
) -> np.ndarray:
    """Select top-k winners balancing:
      - pinned incumbent slot (if alive, guarantees zero regression)
      - top primary-score elites (45%)
      - top exit-velocity Pareto elites (20%)
      - spatially/laterally diverse frontier buckets (35%)
    """
    order = np.argsort(-scores)
    valid = [int(i) for i in order if alive[i]]
    if not valid:
        return order[:k].astype(np.int64)
    if len(valid) <= k:
        return np.array([valid[i % len(valid)] for i in range(k)], dtype=np.int64)

    chosen: list[int] = []
    chosen_set: set[int] = set()
    parent_counts: dict[int, int] = {}

    def can_take(idx: int, cap: int) -> bool:
        p = idx // children_per_parent
        return parent_counts.get(p, 0) < cap

    def take(idx: int) -> None:
        p = idx // children_per_parent
        parent_counts[p] = parent_counts.get(p, 0) + 1
        chosen.append(idx)
        chosen_set.add(idx)

    # 0. Pin incumbent slot if alive & requested (always keep at least 1 pure incumbent lineage)
    if pinned_idx >= 0 and alive[pinned_idx]:
        take(pinned_idx)

    # 1. Pure top score elites (~35% of K when lead_scores active, else 45%)
    n_elite = max(2, int(k * (0.35 if lead_scores is not None else 0.45)))
    for idx in valid:
        if len(chosen) >= n_elite:
            break
        if idx not in chosen_set and can_take(idx, max_per_parent):
            take(idx)

    # 2. High-exit-velocity Pareto elites (~20% of K) — preserves wide-entry fast-exit lines!
    vel_order = np.argsort(-vel_scores)
    n_vel_target = min(k, len(chosen) + max(1, int(k * 0.20)))
    for idx in vel_order:
        ii = int(idx)
        if len(chosen) >= n_vel_target:
            break
        if alive[ii] and ii not in chosen_set and can_take(ii, max_per_parent):
            take(ii)

    # 2b. High-current-lead Sanctuary (~25% of K) — protects surviving positive-lead lineages
    #     from being wiped out by incumbent clones during temporary lookahead dips at hairpins!
    if lead_scores is not None:
        lead_order = np.argsort(-lead_scores)
        n_lead_target = min(k, len(chosen) + max(2, int(k * 0.25)))
        for idx in lead_order:
            ii = int(idx)
            if len(chosen) >= n_lead_target:
                break
            if alive[ii] and lead_scores[ii] > -1e9 and ii not in chosen_set and can_take(ii, max_per_parent):
                take(ii)

    # 3. Diverse frontier buckets (pickup_count, arc, speed, lateral d0_x/d0_z)
    seen_buckets: set[tuple[int, int, int, int, int]] = set()
    for idx in chosen:
        b = (
            int(commit_pk[idx]),
            int(commit_arc[idx] // 3.5),
            int(np.round(commit_obs[idx, 12] * 4.0)),
            int(np.round(commit_obs[idx, 16] * 2.5)),
            int(np.round(commit_obs[idx, 18] * 2.5)),
        )
        seen_buckets.add(b)

    for idx in valid:
        if len(chosen) >= k:
            break
        if idx in chosen_set or not can_take(idx, max_per_parent):
            continue
        b = (
            int(commit_pk[idx]),
            int(commit_arc[idx] // 3.5),
            int(np.round(commit_obs[idx, 12] * 4.0)),
            int(np.round(commit_obs[idx, 16] * 2.5)),
            int(np.round(commit_obs[idx, 18] * 2.5)),
        )
        if b not in seen_buckets:
            seen_buckets.add(b)
            take(idx)

    # 4. Fill remaining slots respecting parent cap, then relaxing cap
    for cap in (max_per_parent, max_per_parent + 2, children_per_parent):
        for idx in valid:
            if len(chosen) >= k:
                break
            if idx not in chosen_set and can_take(idx, cap):
                take(idx)

    return np.array(chosen[:k], dtype=np.int64)


def run_segment_beam(args: argparse.Namespace) -> None:
    os.chdir(ROOT_DIR)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")

    model1 = load_model(args.ckpt, device)
    model1.eval()
    model2 = load_model(args.ckpt2, device) if args.ckpt2 else None
    if model2 is not None:
        model2.eval()
    model3 = load_model(args.ckpt3, device) if args.ckpt3 else None
    if model3 is not None:
        model3.eval()

    B = args.num_envs
    K = args.beam_width
    assert B % K == 0, f"num_envs ({B}) must be divisible by beam_width ({K})"
    M = B // K
    rep = args.action_repeat
    la_rep = args.lookahead_repeat if args.lookahead_repeat > 0 else max(rep, 2)
    commit_steps = max(1, args.commit_frames // rep)
    la_steps = max(0, args.lookahead_frames // la_rep)

    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=B,
        threads=args.threads,
        action_repeat=rep,
        anchor_stride=192,
        episode_max_steps=32000 // rep,
        off_track_limit=args.off_track_limit,
        enforce_pickups=True,
        auto_reset=False,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    ref_actions = env.ref_world_actions()
    ref_len = len(ref_actions)
    total_active = env.total_active_frames
    total_arc = env.total_arc_len

    print(
        f"[seg-beam] ckpt1={Path(args.ckpt).name} ckpt2={Path(args.ckpt2).name if args.ckpt2 else '-'} "
        f"ckpt3={Path(args.ckpt3).name if args.ckpt3 else '-'} | seed={args.seed_tas} (active={total_active}f)\n"
        f"           B={B} K={K} M={M} rep={rep} ({264/rep:.0f}Hz) la_rep={la_rep} "
        f"commit={commit_steps*rep}f la={la_steps*la_rep}f off_lim={args.off_track_limit} "
        f"prefix_f={args.prefix_frames} stop_active={args.stop_active}",
        flush=True,
    )

    rng = np.random.default_rng(args.seed)
    torch.manual_seed(args.seed)

    obs, _ = env.reset(np.zeros(B, dtype=np.int64))
    histories: list[list[np.ndarray]] = [[] for _ in range(B)]

    # Replay exact world-frame prefix up to `prefix_frames` if requested
    prefix_acts_arr: np.ndarray | None = None
    incumbent_acts = ref_actions.copy()
    if args.prefix_tas:
        tmp_env = ballance_rl.BallanceVecEnv(
            assets_dir="assets",
            seed_tas=args.prefix_tas,
            num_envs=1,
            threads=1,
            action_repeat=1,
            anchor_stride=50000,
            auto_reset=False,
            instant_extra_rewards=True,
        )
        incumbent_acts = tmp_env.ref_world_actions().copy()
        del tmp_env

    pf = 0
    if args.prefix_frames > 0:
        pf = min(int(args.prefix_frames), len(incumbent_acts))
        pf = (pf // rep) * rep
        prefix_acts_arr = incumbent_acts[:pf].copy()
        env.set_action_repeat(1)
        env.set_episode_max_steps(32000)
        for t in range(pf):
            obs, _, _, _, info_p = env.step(np.full(B, prefix_acts_arr[t], dtype=np.uint8))
        cm_p = env.slot_beam_metrics()
        pk_p = int(popcount_u32(cm_p["collected_mask"])[0])
        cur_ref = info_p["ref_idx"].copy()
        last_pct = 100.0 * float(cm_p["arc_len"][0]) / max(total_arc, 1.0)
        print(
            f"[seg-beam] replayed prefix[:{pf}] -> active={cm_p['active_idx'][0]}/{total_active} "
            f"(ahead={int(cm_p['active_idx'][0]) - pf:+d}f) pk={pk_p}/15 prog={last_pct:.1f}%",
            flush=True,
        )
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)
    else:
        cur_ref = np.zeros(B, dtype=np.int32)
        last_pct = 0.0

    # Track whether each beam lineage is still the exact untouched incumbent (for zero-regression pinning)
    is_incumbent_lineage = np.zeros(B, dtype=bool)
    is_incumbent_lineage[0] = True
    cur_elapsed = np.full(B, pf, dtype=np.int32)

    out_path = Path(args.out_tas)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    def build_full_r1(acts: np.ndarray) -> np.ndarray:
        tail_r1 = np.repeat(acts, rep) if rep > 1 else acts
        if prefix_acts_arr is not None:
            return np.ascontiguousarray(np.concatenate([prefix_acts_arr, tail_r1]), dtype=np.uint8)
        return np.ascontiguousarray(tail_r1, dtype=np.uint8)

    def save_best_now(acts: np.ndarray, path: Path | None = None) -> None:
        full_r1 = build_full_r1(acts)
        env.export_tas(0, full_r1, str(path or out_path), action_repeat=1)

    best_finished_frames = 10**9
    best_finished_actions: np.ndarray | None = None

    rem_max_frames = max(2000, args.max_frames - pf)
    max_iters = int(np.ceil(rem_max_frames / (commit_steps * rep)))
    child_role = np.tile(np.arange(M, dtype=np.int32), K)

    # Temperature schedule across roles
    # M=16 layout:
    #   0: model1 greedy
    #   1: model2 greedy (Ref-Free!) or model1 temp=0.15
    #   2: model1 temp=0.22
    #   3: model1 temp=0.45
    #   4: model1 temp=0.85
    #   5: model2 temp=0.25 (or model1 temp=0.35)
    #   6: model2 temp=0.55 (or model1 temp=0.65)
    #   7: model3 greedy / temp=0.20 (or model2 temp=0.95)
    #   8: Exact incumbent time-indexed replay (parent 0 -> exact floor; others -> shifted ref_actions)
    #   9: Incumbent + local edge-shift / short block perturbation
    #  10: 1-phase Macro-Cut burst (RL top-4 action for 12..48f)
    #  11: 1-phase Bold Macro-Cut burst (free dir 1..8 for 20..88f)
    #  12: 2-phase Corner-Swing maneuver (dirA for 12..44f, dirB for 12..44f)
    #  13: 2-phase Corner-Swing maneuver (top-3 RL -> top-3 RL, 10..40f each)
    #  14: Lookahead-Tangent straightening cut (+30u target)
    #  15: Diagonal momentum sprint (diagonals 5..8 aligned with vel+tangent)
    temp_map = np.array(
        [0.0, 0.0, 0.22, 0.45, 0.85, 0.25, 0.55, 0.20, 0.0, 0.0, 0.30, 0.35, 0.30, 0.35, 0.20, 0.25],
        dtype=np.float32,
    )
    temps_np = temp_map[child_role % len(temp_map)]
    temps_t = torch.from_numpy(temps_np).to(device).unsqueeze(1).clamp(min=1e-4)

    use_m2_mask = (
        ((child_role == 1) | (child_role == 5) | (child_role == 6))
        if model2 is not None
        else np.zeros(B, dtype=bool)
    )
    use_m3_mask = (child_role == 7) if model3 is not None else np.zeros(B, dtype=bool)
    if model2 is not None and model3 is None:
        use_m2_mask |= child_role == 7
        temps_np[child_role == 7] = 0.90
        temps_t = torch.from_numpy(temps_np).to(device).unsqueeze(1).clamp(min=1e-4)

    greedy_roles = (child_role == 0) | ((child_role == 1) & (model2 is not None))
    greedy_roles_t = torch.from_numpy(greedy_roles).to(device)
    m2_idx = np.where(use_m2_mask)[0]
    m3_idx = np.where(use_m3_mask)[0]
    m1_idx = np.where(~use_m2_mask & ~use_m3_mask)[0]
    m1_idx_t = torch.from_numpy(m1_idx).to(device)
    m2_idx_t = torch.from_numpy(m2_idx).to(device)
    m3_idx_t = torch.from_numpy(m3_idx).to(device)

    t0 = time.perf_counter()
    total_sim_frames = 0
    it = 0

    while True:
        it += 1
        if it > max_iters + 150:
            break
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)

        # Adaptive commit granularity in critical hairpin zones if fine_zones enabled
        in_fine = args.fine_zones and (
            last_pct >= 84.0
            or (58.0 <= last_pct <= 68.0)
            or (45.0 <= last_pct <= 53.0)
            or (12.0 <= last_pct <= 18.0)
            or (23.0 <= last_pct <= 31.0)
        )
        cur_commit_steps = max(1, (min(32, args.commit_frames) // rep)) if in_fine else commit_steps

        # Prepare burst / maneuver schedules for this iteration
        cs = cur_commit_steps
        b_start = rng.integers(0, max(1, cs - 1), size=B)
        b_len = rng.integers(max(1, 8 // rep), max(2, min(cs, 48 // rep + 1)), size=B)
        if M > 11:
            r11 = child_role == 11
            b_start[r11] = rng.integers(0, max(1, cs // 2 + 1), size=r11.sum())
            b_len[r11] = rng.integers(max(2, min(cs - 1, 16 // rep)), max(3, min(cs, 88 // rep + 1)), size=r11.sum())
        b_end = np.minimum(cs, b_start + b_len)

        # 2-phase corner swing (roles 12 & 13)
        p1_start = rng.integers(0, max(1, cs // 3 + 1), size=B)
        p1_len = rng.integers(max(1, 10 // rep), max(2, min(cs // 2 + 1, 44 // rep + 1)), size=B)
        p1_end = np.minimum(cs, p1_start + p1_len)
        p2_len = rng.integers(max(1, 10 // rep), max(2, min(cs, 44 // rep + 1)), size=B)
        p2_end = np.minimum(cs, p1_end + p2_len)

        burst_choice = rng.integers(1, 4, size=B)
        burst_free1 = rng.integers(1, 9, size=B, dtype=np.uint8)
        burst_free2 = rng.integers(1, 9, size=B, dtype=np.uint8)
        burst_act_cached = np.full(B, -1, dtype=np.int32)
        burst_act2_cached = np.full(B, -1, dtype=np.int32)
        ref_shift = rng.integers(-8, 13, size=B)
        inc_pert_start = rng.integers(0, max(1, cs - 1), size=B)
        inc_pert_end = np.minimum(cs, inc_pert_start + rng.integers(1, max(2, 16 // rep + 1), size=B))
        inc_pert_act = rng.integers(1, 9, size=B, dtype=np.uint8)

        chunk_acts = np.zeros((cs, B), dtype=np.uint8)
        alive = np.ones(B, dtype=bool)
        inc_slot_this_iter = -1
        if args.pin_incumbent:
            inc_parents = np.where(is_incumbent_lineage)[0]
            if len(inc_parents) > 0:
                p0 = int(inc_parents[0]) // M
                r_inc = 8 if M > 8 else (3 if M > 3 else 0)
                inc_slot_this_iter = p0 * M + r_inc

        # ---- 1. Commit expansion ----
        for s in range(cs):
            with torch.inference_mode():
                obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
                logits = torch.empty((B, 9), dtype=torch.float32, device=device)
                if len(m1_idx) > 0:
                    logits[m1_idx_t] = model1.actor_logits(obs_t[m1_idx_t])
                if len(m2_idx) > 0:
                    logits[m2_idx_t] = model2.actor_logits(obs_t[m2_idx_t])
                if len(m3_idx) > 0:
                    logits[m3_idx_t] = model3.actor_logits(obs_t[m3_idx_t])

                greedy = logits.argmax(dim=-1)
                top4 = torch.topk(logits, k=4, dim=-1).indices
                sampled = torch.multinomial(torch.softmax(logits / temps_t, dim=-1), 1).squeeze(-1)
                sampled[greedy_roles_t] = greedy[greedy_roles_t]
                act_np = sampled.to(torch.uint8).cpu().numpy()
                top4_np = top4.cpu().numpy()
                greedy_np = greedy.cpu().numpy()

            # Role 8: Incumbent replay (exact time-indexed on pinned incumbent slot, shifted ref on others)
            if M > 8:
                r8 = child_role == 8
                ri = np.clip(cur_ref[r8] + ref_shift[r8], 0, ref_len - 1)
                act_np[r8] = ref_actions[ri]
            if inc_slot_this_iter >= 0:
                t_exact = int(cur_elapsed[inc_slot_this_iter]) + s * rep
                if t_exact < len(incumbent_acts):
                    act_np[inc_slot_this_iter] = incumbent_acts[t_exact]

            # Role 9: `bounded.py`-style surgical micro-patch on position-matched incumbent!
            # Keeps exact 264Hz/132Hz reference steering and overwrites ONLY a 2..16f slice with a new dir 1..8!
            if M > 9:
                r9 = child_role == 9
                ri9 = np.clip(cur_ref[r9], 0, ref_len - 1)
                act_np[r9] = ref_actions[ri9]
                in9 = r9 & (s >= inc_pert_start) & (s < inc_pert_end)
                if np.any(in9):
                    act_np[in9] = inc_pert_act[in9]

            # Role 10: Shifted-phase incumbent (+-1..8f edge timing shift!) + optional RL top-4 macro cut
            if M > 10:
                r10 = child_role == 10
                out10 = r10 & ((s < b_start) | (s >= b_end))
                ri10 = np.clip(cur_ref[out10] + ref_shift[out10], 0, ref_len - 1)
                act_np[out10] = ref_actions[ri10]
                in10 = r10 & (s >= b_start) & (s < b_end)
                new10 = in10 & (burst_act_cached < 0)
                if np.any(new10):
                    idx_n = np.where(new10)[0]
                    burst_act_cached[idx_n] = top4_np[idx_n, burst_choice[idx_n]]
                if np.any(in10):
                    act_np[in10] = burst_act_cached[in10].astype(np.uint8)

            # Role 11: 1-phase Bold Free-Dir macro cut
            if M > 11:
                r11 = child_role == 11
                out11 = r11 & ((s < b_start) | (s >= b_end))
                act_np[out11] = greedy_np[out11]
                in11 = r11 & (s >= b_start) & (s < b_end)
                if np.any(in11):
                    act_np[in11] = burst_free1[in11]

            # Role 12: 2-phase Free Corner-Swing maneuver (dir1 -> dir2 -> RL greedy)
            if M > 12:
                r12 = child_role == 12
                act_np[r12] = greedy_np[r12]
                in12_1 = r12 & (s >= p1_start) & (s < p1_end)
                in12_2 = r12 & (s >= p1_end) & (s < p2_end)
                if np.any(in12_1):
                    act_np[in12_1] = burst_free1[in12_1]
                if np.any(in12_2):
                    act_np[in12_2] = burst_free2[in12_2]

            # Role 13: 2-phase RL Top-k Corner-Swing maneuver
            if M > 13:
                r13 = child_role == 13
                act_np[r13] = greedy_np[r13]
                in13_1 = r13 & (s >= p1_start) & (s < p1_end)
                new13_1 = in13_1 & (burst_act_cached < 0)
                if np.any(new13_1):
                    idx_n = np.where(new13_1)[0]
                    burst_act_cached[idx_n] = top4_np[idx_n, burst_choice[idx_n]]
                if np.any(in13_1):
                    act_np[in13_1] = burst_act_cached[in13_1].astype(np.uint8)
                in13_2 = r13 & (s >= p1_end) & (s < p2_end)
                new13_2 = in13_2 & (burst_act2_cached < 0)
                if np.any(new13_2):
                    idx_n = np.where(new13_2)[0]
                    burst_act2_cached[idx_n] = top4_np[idx_n, (burst_choice[idx_n] % 3) + 1]
                if np.any(in13_2):
                    act_np[in13_2] = burst_act2_cached[in13_2].astype(np.uint8)

            # Role 14: Tangent straightening cut
            if M > 14:
                r14 = child_role == 14
                out14 = r14 & ((s < b_start) | (s >= b_end))
                act_np[out14] = greedy_np[out14]
                in14 = r14 & (s >= b_start) & (s < b_end)
                if np.any(in14):
                    act_np[in14] = tangent_action_from_obs(obs[in14])

            # Role 15: Diagonal momentum sprint
            if M > 15:
                r15 = child_role == 15
                out15 = r15 & ((s < b_start) | (s >= b_end))
                act_np[out15] = greedy_np[out15]
                in15 = r15 & (s >= b_start) & (s < b_end)
                if np.any(in15):
                    act_np[in15] = diagonal_sprint_action_from_obs(obs[in15])

            chunk_acts[s] = act_np
            obs, _, term, trunc, info = env.step(act_np)
            total_sim_frames += int(info["frames_executed"].sum())
            cur_ref = info["ref_idx"]

            newly_fin = alive & info["finished"]
            if np.any(newly_fin):
                cm_fin = env.slot_beam_metrics()["frames_elapsed"]
                for i in np.where(newly_fin)[0]:
                    alive[i] = False
                    full_seq = np.concatenate(histories[i] + [chunk_acts[: s + 1, i]])
                    tot_f = int(cm_fin[i])
                    if tot_f < best_finished_frames:
                        best_finished_frames = tot_f
                        best_finished_actions = full_seq.copy()
                        save_best_now(best_finished_actions)
                        print(
                            f"  *** [COMMIT FINISH iter={it}] active={tot_f}f "
                            f"(vs 4741's 23749f: {tot_f - 23749:+d}f, vs RL-WR 23745f: {tot_f - 23745:+d}f) [SAVED] ***",
                            flush=True,
                        )

            newly_fail = alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc)
            alive[newly_fail] = False

        commit_obs = obs.copy()
        commit_ref = cur_ref.copy()
        cm = env.slot_beam_metrics()
        commit_active = cm["active_idx"].copy()
        commit_arc = cm["arc_len"].copy()
        commit_frames = cm["frames_elapsed"].copy()
        commit_pk = popcount_u32(cm["collected_mask"])

        if not np.any(alive):
            print(f"[seg-beam] all slots terminated/finished at iter {it}.", flush=True)
            break

        # Snapshot ONLY alive slots
        alive_slot_ids = np.where(alive)[0].astype(np.int64)
        slot_to_bank = np.full(B, -1, dtype=np.int64)
        slot_to_bank[alive_slot_ids] = np.arange(len(alive_slot_ids), dtype=np.int64)
        env.snapshot_slots(alive_slot_ids)

        # ---- 2. Long-Horizon RL Greedy Lookahead Evaluation ----
        env.set_action_repeat(la_rep)
        env.set_episode_max_steps(40000)
        la_alive = alive.copy()
        la_fin = np.zeros(B, dtype=bool)
        la_fin_frames = np.full(B, 10**9, dtype=np.int32)
        la_acts = np.zeros((la_steps, B), dtype=np.uint8) if la_steps > 0 else None
        la_dist = np.zeros(B, dtype=np.float64)
        la_model = model2 if (args.la_use_ckpt2 and model2 is not None) else model1

        for s in range(la_steps):
            if not np.any(la_alive):
                break
            with torch.inference_mode():
                obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
                act_np = la_model.act_greedy(obs_t).to(torch.uint8).cpu().numpy()
            la_acts[s] = act_np
            obs, _, term, trunc, info = env.step(act_np)
            total_sim_frames += int(info["frames_executed"].sum())
            la_dist[la_alive] = info["dist_to_ref"][la_alive]

            newly_fin = la_alive & info["finished"]
            if np.any(newly_fin):
                la_f_now = env.slot_beam_metrics()["frames_elapsed"]
                for i in np.where(newly_fin)[0]:
                    la_fin[i] = True
                    la_alive[i] = False
                    la_tail = la_acts[: s + 1, i]
                    if la_rep != rep:
                        la_tail = np.repeat(la_tail, la_rep // rep)
                    full_seq = np.concatenate(histories[i] + [chunk_acts[:, i], la_tail])
                    tot_f = int(la_f_now[i])
                    la_fin_frames[i] = tot_f
                    if tot_f < best_finished_frames:
                        best_finished_frames = tot_f
                        best_finished_actions = full_seq.copy()
                        save_best_now(best_finished_actions)
                        print(
                            f"  *** [LOOKAHEAD FINISH iter={it}] active={tot_f}f "
                            f"(vs 4741's 23749f: {tot_f - 23749:+d}f, vs RL-WR 23745f: {tot_f - 23745:+d}f) [SAVED] ***",
                            flush=True,
                        )
            # Instant abyss-fall guard: >4.5u below ref track, zero contacts, falling (vy < -5)
            abyss_fall = (obs[:, 8] < -0.45) & (obs[:, 50] == 0.0) & (obs[:, 1] < -0.25)
            newly_fail = la_alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc | abyss_fall)
            la_alive[newly_fail] = False

        # Score candidates: non-distorting pickup guard + progress + velocity + critic value
        la_m = env.slot_beam_metrics()
        la_active = la_m["active_idx"].astype(np.float64)
        la_darc_pk = obs[:, 41].astype(np.float64)
        la_pk_mask = la_m["collected_mask"]
        all_pk_done = la_pk_mask == ((1 << env.num_pickups) - 1)
        with torch.inference_mode():
            la_val = model1.critic_value(torch.from_numpy(obs).to(device)).cpu().numpy().astype(np.float64)
        la_v_along = obs[:, 12].astype(np.float64) * 20.0

        scores = np.full(B, -1e12, dtype=np.float64)
        vel_scores = np.full(B, -1e12, dtype=np.float64)
        for i in range(B):
            if not alive[i]:
                continue
            if la_fin[i]:
                scores[i] = 1e7 - float(la_fin_frames[i])
                vel_scores[i] = scores[i]
            elif la_alive[i]:
                past_pk_pen = 800.0 if ((not all_pk_done[i]) and la_darc_pk[i] < -0.04) else 0.0
                dist_pen = 20.0 * max(0.0, la_dist[i] - 14.0)
                base = la_active[i] + args.val_weight * la_val[i] - past_pk_pen - dist_pen
                scores[i] = base + args.vel_weight * la_v_along[i]
                vel_scores[i] = base + (args.vel_weight + 3.5) * la_v_along[i]
            else:
                scores[i] = -1e5 + float(commit_active[i]) + 0.5 * la_active[i]
                vel_scores[i] = scores[i]

        # ---- 3. Pareto Diverse Top-K Selection & Rewind ----
        winners = select_pareto_topk(
            scores,
            vel_scores,
            alive,
            commit_obs,
            commit_arc,
            commit_pk,
            K,
            M,
            max_per_parent=args.max_per_parent,
            pinned_idx=inc_slot_this_iter,
        )

        new_histories: list[list[np.ndarray]] = []
        new_inc_flags = np.zeros(B, dtype=bool)
        for wi_pos, w in enumerate(winners):
            wi = int(w)
            h_w = histories[wi] + [chunk_acts[:, wi].copy()]
            is_inc = wi == inc_slot_this_iter
            for m_i in range(M):
                new_histories.append(h_w)
                if is_inc:
                    new_inc_flags[wi_pos * M + m_i] = True
        histories = new_histories
        is_incumbent_lineage = new_inc_flags

        bank_indices = np.repeat(slot_to_bank[winners], M).astype(np.int64)
        obs = env.restore_from_bank(bank_indices)
        cur_ref = np.repeat(commit_ref[winners], M).astype(np.int32)
        cur_elapsed = np.repeat(commit_frames[winners], M).astype(np.int32)

        # Best non-pinned winner for logging
        best_w = int(winners[int(np.argmax(scores[winners]))])
        last_pct = 100.0 * float(commit_arc[best_w]) / max(total_arc, 1.0)

        if it == 1 or it % 10 == 0 or it == max_iters:
            dt = time.perf_counter() - t0
            fps = total_sim_frames / max(dt, 1e-6)
            best_ahead = int(commit_active[best_w]) - int(commit_frames[best_w])
            la_ok = la_alive | la_fin
            max_ahead_ok = int(np.max(commit_active[la_ok] - commit_frames[la_ok])) if np.any(la_ok) else best_ahead
            la_ahead_best = int(la_active[best_w]) - int(la_m["frames_elapsed"][best_w])
            print(
                f"[iter {it:3d}/{max_iters}] t={commit_frames[best_w]:5d}f | "
                f"prog={last_pct:5.1f}% pk={int(commit_pk[best_w]):2d}/15 active={commit_active[best_w]:5d}/{total_active} "
                f"ahead={best_ahead:+5d}f (la_ah={la_ahead_best:+5d}f ok_max={max_ahead_ok:+5d}f) | "
                f"alive={alive.sum():3d}/{B} la_ok={la_ok.sum():3d} | "
                f"best_fin={best_finished_frames if best_finished_frames < 10**9 else -1} | {fps:,.0f} fps ({dt:.1f}s)",
                flush=True,
            )

        # Segment-mode stop condition!
        if args.stop_active > 0 and int(commit_active[best_w]) >= args.stop_active:
            best_prefix_seq = np.concatenate(histories[int(np.argmax(scores[winners])) * M])
            seg_out = Path(args.save_prefix_out or args.out_tas)
            seg_out.parent.mkdir(parents=True, exist_ok=True)
            full_r1 = build_full_r1(best_prefix_seq)
            np.save(str(seg_out.with_suffix(".npy")), full_r1)
            print(
                f"[seg-beam] reached stop_active={args.stop_active} (best active={commit_active[best_w]} "
                f"@ t={commit_frames[best_w]}f, ahead={int(commit_active[best_w]) - int(commit_frames[best_w]):+d}f, "
                f"la_ahead={int(la_active[best_w]) - int(la_m['frames_elapsed'][best_w]):+d}f)! "
                f"Saved prefix ({len(full_r1)}f) to {seg_out.with_suffix('.npy')}",
                flush=True,
            )
            env.clear_beam_bank()
            return

        if best_finished_frames < 10**9 and int(commit_frames[best_w]) >= best_finished_frames + 48:
            print(
                f"[seg-beam] frontier ({commit_frames[best_w]}f) passed best finish ({best_finished_frames}f); stopping.",
                flush=True,
            )
            break

    env.clear_beam_bank()
    elapsed = time.perf_counter() - t0
    print(f"[seg-beam] done in {elapsed:.1f}s ({total_sim_frames:,} frames, {total_sim_frames/elapsed:,.0f} fps)", flush=True)

    if best_finished_actions is None:
        print("[seg-beam] ERROR: No finished trajectory found!", flush=True)
        sys.exit(1)

    save_best_now(best_finished_actions)
    rep_inst = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=True)
    active_f = int(rep_inst["finish"]) - env.ref_counter_active_frame
    print(
        f"[EXPORT VERIFIED] {out_path}\n"
        f"  finish={rep_inst['finish']} (active={active_f}f | vs 4741: {active_f - 23749:+d}f | vs RL-WR: {active_f - 23745:+d}f) | "
        f"score={rep_inst['score']} sr_ms={rep_inst['sr_ms']:.3f} lives={rep_inst['lives']} E={rep_inst['energy']} cp={rep_inst['checkpoints']}",
        flush=True,
    )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ckpt", type=str, default="rl/checkpoints/ppo_r2_speed/final.pt")
    ap.add_argument("--ckpt2", type=str, default="rl/checkpoints/ppo_reffree_r2/best.pt")
    ap.add_argument("--ckpt3", type=str, default="rl/checkpoints/ppo_r1_wr/best.pt")
    ap.add_argument("--seed-tas", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    ap.add_argument("--prefix-tas", type=str, default="")
    ap.add_argument("--prefix-frames", type=int, default=0)
    ap.add_argument("--stop-active", type=int, default=0)
    ap.add_argument("--save-prefix-out", type=str, default="")
    ap.add_argument("--out-tas", type=str, default="rl/checkpoints/seg_beam_out.tas")
    ap.add_argument("--num-envs", type=int, default=512)
    ap.add_argument("--beam-width", type=int, default=32)
    ap.add_argument("--threads", type=int, default=10)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--lookahead-repeat", type=int, default=2)
    ap.add_argument("--commit-frames", type=int, default=64)
    ap.add_argument("--lookahead-frames", type=int, default=640)
    ap.add_argument("--max-frames", type=int, default=25000)
    ap.add_argument("--off-track-limit", type=float, default=60.0)
    ap.add_argument("--vel-weight", type=float, default=0.8)
    ap.add_argument("--val-weight", type=float, default=0.0)
    ap.add_argument("--max-per-parent", type=int, default=2)
    ap.add_argument("--pin-incumbent", action="store_true", default=True)
    ap.add_argument("--no-pin-incumbent", dest="pin_incumbent", action="store_false")
    ap.add_argument("--la-use-ckpt2", action="store_true", default=False)
    ap.add_argument("--fine-zones", action="store_true", default=True)
    ap.add_argument("--seed", type=int, default=2026)
    args = ap.parse_args()
    run_segment_beam(args)


if __name__ == "__main__":
    main()
