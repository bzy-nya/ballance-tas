#!/usr/bin/env python3
"""Dual-Guide Upper-Envelope + Multi-Policy RL + Bounded-Patch Pareto Beam Search for Ballance Level 01.

Combines ALL winning ingredients simultaneously:
  1. Multi-Guide Upper-Envelope Lanes: spatially aligns `seed_tas` (`rl_new_wr_4741.tas`) with
     `guide_tas` (`HS01-4741.tas`, stripping pauses & camera turns into pure world-frame actions!)
     so the beam automatically inherits EVERY winning segment of BOTH trajectories (-45f free composite!).
  2. `bounded.py`-style surgical 264 Hz / 132 Hz micro-patches on BOTH `seed_tas` and `guide_tas`
     (overwriting only 2..16f slices or shifting phase +-1..6f -> works even on razor-thin rails!).
  3. 3-Policy RL Ensemble:
       - `ppo_wr_v2` (99.2% survival Reference-Aware Speed PPO trained directly on latest WR)
       - `ppo_rf384_speed_r2` (384-dim 100% Reference-Free Speed PPO for off-reference macro cuts!)
       - `ppo_r1_wr` (264 Hz fine-control specialist!)
  4. 1-Phase & 2-Phase Macro Corner-Swing bursts + Tangent straightening cuts.
  5. Full 768-frame (2.91s) 132 Hz survival-verified lookahead using `ppo_wr_v2` + abyss-fall guard
     + Pareto velocity/spatial diversity selection + exact pinned incumbent floor!
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import time
import zlib
from pathlib import Path

import numpy as np
import torch

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from segment_beam import (  # noqa: E402
    diagonal_sprint_action_from_obs,
    popcount_u32,
    select_pareto_topk,
    tangent_action_from_obs,
)
from train_ppo import load_model  # noqa: E402


def extract_active_pos_and_world_actions(tas_path: str) -> tuple[np.ndarray, np.ndarray]:
    """Replay `tas_path` (including any pauses / camera rotations via raw keys) and return
    `(active_positions (N, 3), active_world_actions (N,))` with paused frames cleanly stripped!"""
    raw = Path(tas_path).read_bytes()
    dec = zlib.decompress(raw[4:])
    frames = [struct.unpack_from("<fI", dec, i * 8) for i in range(len(dec) // 8)]

    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=tas_path,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    w_acts = env.ref_world_actions().copy()
    c_act = env.ref_counter_active_frame
    env.reset(np.array([0], dtype=np.int64))

    pos_list: list[list[float]] = []
    act_list: list[int] = []
    prev_sr = None
    ref_i = 0
    for mf in range(c_act + 1, len(frames)):
        k = frames[mf][1]
        fin, _, _ = env.step_raw_one_frame(np.array([k], dtype=np.uint32))
        st = env.env_states()[0]
        sr = st["sr_ms"]
        if prev_sr is None:
            prev_sr = sr
        is_active = sr > prev_sr + 1e-6
        prev_sr = sr
        if is_active and st["pos"] is not None:
            pos_list.append(st["pos"])
            act_list.append(int(w_acts[min(ref_i, len(w_acts) - 1)]))
        ref_i += 1
        if fin[0]:
            break
    return np.asarray(pos_list, dtype=np.float32), np.asarray(act_list, dtype=np.uint8)


def build_spatial_guide_map(seed_tas: str, guide_tas: str) -> tuple[np.ndarray, np.ndarray]:
    """Align `guide_tas` world-frame actions spatially onto every frame of `seed_tas`."""
    t0 = time.perf_counter()
    env_s = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=seed_tas,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    s_acts = env_s.ref_world_actions().copy()
    obs_s, _ = env_s.reset(np.array([0], dtype=np.int64))
    pos_s = np.zeros((len(s_acts), 3), dtype=np.float32)
    for t in range(len(s_acts)):
        st = env_s.env_states()[0]
        if st["pos"] is not None:
            pos_s[t] = st["pos"]
        obs_s, _, _, _, info = env_s.step(np.array([s_acts[t]], dtype=np.uint8))
        if info["finished"][0]:
            pos_s = pos_s[: t + 1]
            break
    del env_s

    pos_g, g_acts = extract_active_pos_and_world_actions(guide_tas)
    ns, ng = len(pos_s), len(pos_g)
    mapping = np.zeros(ns, dtype=np.int32)
    # Monotonic local window alignment (fast O(N * 240))
    hint = 0
    for i in range(ns):
        lo = max(0, hint - 40)
        hi = min(ng, hint + 220)
        sub = pos_g[lo:hi]
        d2 = np.sum((sub - pos_s[i]) ** 2, axis=1)
        j = lo + int(np.argmin(d2))
        mapping[i] = j
        hint = j
    print(
        f"[dual-guide] aligned {Path(guide_tas).name} ({ng}f) -> {Path(seed_tas).name} ({ns}f) in {time.perf_counter()-t0:.2f}s",
        flush=True,
    )
    return g_acts, mapping


def run_dual_guide_beam(args: argparse.Namespace) -> None:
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

    guide_acts, seed_to_guide = build_spatial_guide_map(args.seed_tas, args.guide_tas)
    g_len = len(guide_acts)

    B = args.num_envs
    K = args.beam_width
    assert B % K == 0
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
    ref_actions = env.ref_world_actions().copy()
    ref_len = len(ref_actions)
    total_active = env.total_active_frames
    total_arc = env.total_arc_len
    all_pk_bitmask = (1 << env.num_pickups) - 1

    print(
        f"[dual-beam] seed={args.seed_tas} ({total_active}f) + guide={Path(args.guide_tas).name}\n"
        f"            m1={Path(args.ckpt).parent.name}/{Path(args.ckpt).name} "
        f"m2={Path(args.ckpt2).parent.name if args.ckpt2 else '-'} "
        f"m3={Path(args.ckpt3).parent.name if args.ckpt3 else '-'} | "
        f"B={B} K={K} M={M} rep={rep} ({264/rep:.0f}Hz) commit={commit_steps*rep}f la={la_steps*la_rep}f(@rep={la_rep})",
        flush=True,
    )

    rng = np.random.default_rng(args.seed)
    torch.manual_seed(args.seed)

    obs, _ = env.reset(np.zeros(B, dtype=np.int64))
    histories: list[list[np.ndarray]] = [[] for _ in range(B)]

    pf = 0
    prefix_acts_arr: np.ndarray | None = None
    if args.prefix_frames > 0:
        pf = (min(int(args.prefix_frames), len(ref_actions)) // rep) * rep
        prefix_acts_arr = ref_actions[:pf].copy()
        env.set_action_repeat(1)
        env.set_episode_max_steps(32000)
        for t in range(pf):
            obs, _, _, _, info_p = env.step(np.full(B, prefix_acts_arr[t], dtype=np.uint8))
        cur_ref = info_p["ref_idx"].copy()
        cm_p = env.slot_beam_metrics()
        last_pct = 100.0 * float(cm_p["arc_len"][0]) / max(total_arc, 1.0)
        print(f"[dual-beam] replayed prefix[:{pf}] -> active={cm_p['active_idx'][0]}/{total_active} prog={last_pct:.1f}%", flush=True)
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)
    else:
        cur_ref = np.zeros(B, dtype=np.int32)
        last_pct = 0.0

    is_incumbent = np.zeros(B, dtype=bool)
    is_incumbent[0] = True
    cur_elapsed = np.full(B, pf, dtype=np.int32)

    out_path = Path(args.out_tas)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    def save_best(acts: np.ndarray) -> None:
        tail_r1 = np.repeat(acts, rep) if rep > 1 else acts
        if prefix_acts_arr is not None:
            full_r1 = np.ascontiguousarray(np.concatenate([prefix_acts_arr, tail_r1]), dtype=np.uint8)
        else:
            full_r1 = np.ascontiguousarray(tail_r1, dtype=np.uint8)
        env.export_tas(0, full_r1, str(out_path), action_repeat=1)

    best_finished_frames = 10**9
    best_finished_actions: np.ndarray | None = None

    # M=16 role layout:
    #   0: m1 greedy (ppo_wr_v2!)
    #   1: m2 greedy (ppo_rf384_speed_r2 Ref-Free!)
    #   2: m1 temp=0.22
    #   3: m1 temp=0.50
    #   4: m2 temp=0.30 (Ref-Free)
    #   5: m2 temp=0.70 (Ref-Free)
    #   6: m3 greedy/low-temp (ppo_r1_wr 264Hz!)
    #   7: EXACT seed_tas / position-matched seed_tas (PINNED INCUMBENT FLOOR!)
    #   8: GUIDE_TAS (`HS01-4741.tas`) exact position-matched world action!!
    #   9: `bounded.py` surgical patch on SEED_TAS (2..14f slice overwrite)
    #  10: `bounded.py` surgical patch on GUIDE_TAS (`HS01-4741.tas` + 2..14f slice overwrite!)
    #  11: Shifted-phase SEED_TAS / GUIDE_TAS (+-1..8f edge timing shift)
    #  12: 1-phase Macro-Cut burst (top-4 RL or free dir 1..8 for 10..44f, then m1 greedy)
    #  13: 2-phase Corner-Swing maneuver (dir1 -> dir2 -> m1 greedy)
    #  14: Lookahead-Tangent straightening cut (+30u)
    #  15: Diagonal momentum sprint
    child_role = np.tile(np.arange(M, dtype=np.int32), K)
    temp_map = np.array(
        [0.0, 0.0, 0.22, 0.50, 0.30, 0.70, 0.15, 0.0, 0.0, 0.0, 0.0, 0.0, 0.30, 0.30, 0.20, 0.25],
        dtype=np.float32,
    )
    temps_np = temp_map[child_role % len(temp_map)]
    temps_t = torch.from_numpy(temps_np).to(device).unsqueeze(1).clamp(min=1e-4)

    use_m2 = ((child_role == 1) | (child_role == 4) | (child_role == 5)) if model2 is not None else np.zeros(B, dtype=bool)
    use_m3 = (child_role == 6) if model3 is not None else np.zeros(B, dtype=bool)
    greedy_roles = (child_role == 0) | ((child_role == 1) & (model2 is not None))
    greedy_roles_t = torch.from_numpy(greedy_roles).to(device)
    m1_idx = torch.from_numpy(np.where(~use_m2 & ~use_m3)[0]).to(device)
    m2_idx = torch.from_numpy(np.where(use_m2)[0]).to(device)
    m3_idx = torch.from_numpy(np.where(use_m3)[0]).to(device)

    rem_max_frames = max(2000, args.max_frames - pf)
    max_iters = int(np.ceil(rem_max_frames / (commit_steps * rep)))
    t0 = time.perf_counter()
    total_sim_frames = 0
    it = 0

    while True:
        it += 1
        if it > max_iters + 150:
            break
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)

        in_fine = args.fine_zones and (
            last_pct >= 84.0
            or (58.0 <= last_pct <= 68.0)
            or (45.0 <= last_pct <= 53.0)
            or (12.0 <= last_pct <= 18.0)
            or (23.0 <= last_pct <= 31.0)
        )
        cs = max(1, (min(32, args.commit_frames) // rep)) if in_fine else commit_steps

        b_start = rng.integers(0, max(1, cs - 1), size=B)
        b_len = rng.integers(max(1, 8 // rep), max(2, min(cs, 44 // rep + 1)), size=B)
        b_end = np.minimum(cs, b_start + b_len)

        p1_start = rng.integers(0, max(1, cs // 3 + 1), size=B)
        p1_len = rng.integers(max(1, 10 // rep), max(2, min(cs // 2 + 1, 36 // rep + 1)), size=B)
        p1_end = np.minimum(cs, p1_start + p1_len)
        p2_end = np.minimum(cs, p1_end + rng.integers(max(1, 10 // rep), max(2, min(cs, 36 // rep + 1)), size=B))

        inc_pert_start = rng.integers(0, max(1, cs - 1), size=B)
        inc_pert_end = np.minimum(cs, inc_pert_start + rng.integers(1, max(2, 16 // rep + 1), size=B))
        inc_pert_act = rng.integers(1, 9, size=B, dtype=np.uint8)
        ref_shift = rng.integers(-8, 9, size=B)
        shift_use_guide = rng.random(B) < 0.5
        burst_free1 = rng.integers(1, 9, size=B, dtype=np.uint8)
        burst_free2 = rng.integers(1, 9, size=B, dtype=np.uint8)
        burst_choice = rng.integers(1, 4, size=B)
        burst_act_cached = np.full(B, -1, dtype=np.int32)

        chunk_acts = np.zeros((cs, B), dtype=np.uint8)
        alive = np.ones(B, dtype=bool)
        inc_slot = -1
        if args.pin_incumbent:
            inc_p = np.where(is_incumbent)[0]
            if len(inc_p) > 0:
                inc_slot = (int(inc_p[0]) // M) * M + 7

        # ---- 1. Commit Expansion ----
        for s in range(cs):
            with torch.inference_mode():
                obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
                logits = torch.empty((B, 9), dtype=torch.float32, device=device)
                if len(m1_idx) > 0:
                    logits[m1_idx] = model1.actor_logits(obs_t[m1_idx])
                if len(m2_idx) > 0:
                    logits[m2_idx] = model2.actor_logits(obs_t[m2_idx])
                if len(m3_idx) > 0:
                    logits[m3_idx] = model3.actor_logits(obs_t[m3_idx])
                greedy = logits.argmax(dim=-1)
                top4 = torch.topk(logits, k=4, dim=-1).indices
                sampled = torch.multinomial(torch.softmax(logits / temps_t, dim=-1), 1).squeeze(-1)
                sampled[greedy_roles_t] = greedy[greedy_roles_t]
                act_np = sampled.to(torch.uint8).cpu().numpy()
                top4_np = top4.cpu().numpy()
                greedy_np = greedy.cpu().numpy()

            # Role 7: Position-matched SEED_TAS (exact time-indexed on pinned slot!)
            if M > 7:
                r7 = child_role == 7
                act_np[r7] = ref_actions[np.clip(cur_ref[r7], 0, ref_len - 1)]
            if inc_slot >= 0:
                te = int(cur_elapsed[inc_slot]) + s * rep
                if te < ref_len:
                    act_np[inc_slot] = ref_actions[te]

            # Role 8: Position-matched GUIDE_TAS (`HS01-4741.tas` pure world-frame actions!)
            if M > 8:
                r8 = child_role == 8
                gi = seed_to_guide[np.clip(cur_ref[r8], 0, len(seed_to_guide) - 1)]
                act_np[r8] = guide_acts[np.clip(gi, 0, g_len - 1)]

            # Role 9: Surgical micro-patch on SEED_TAS
            if M > 9:
                r9 = child_role == 9
                act_np[r9] = ref_actions[np.clip(cur_ref[r9], 0, ref_len - 1)]
                in9 = r9 & (s >= inc_pert_start) & (s < inc_pert_end)
                if np.any(in9):
                    act_np[in9] = inc_pert_act[in9]

            # Role 10: Surgical micro-patch on GUIDE_TAS (`HS01-4741.tas`)!
            if M > 10:
                r10 = child_role == 10
                gi10 = seed_to_guide[np.clip(cur_ref[r10], 0, len(seed_to_guide) - 1)]
                act_np[r10] = guide_acts[np.clip(gi10, 0, g_len - 1)]
                in10 = r10 & (s >= inc_pert_start) & (s < inc_pert_end)
                if np.any(in10):
                    act_np[in10] = inc_pert_act[in10]

            # Role 11: Phase-shifted SEED_TAS or GUIDE_TAS (+-1..8f edge timing shift!)
            if M > 11:
                r11 = child_role == 11
                r11_s = r11 & (~shift_use_guide)
                r11_g = r11 & shift_use_guide
                if np.any(r11_s):
                    act_np[r11_s] = ref_actions[np.clip(cur_ref[r11_s] + ref_shift[r11_s], 0, ref_len - 1)]
                if np.any(r11_g):
                    gi11 = seed_to_guide[np.clip(cur_ref[r11_g], 0, len(seed_to_guide) - 1)] + ref_shift[r11_g]
                    act_np[r11_g] = guide_acts[np.clip(gi11, 0, g_len - 1)]

            # Role 12: 1-phase Macro-Cut burst (RL top-4)
            if M > 12:
                r12 = child_role == 12
                out12 = r12 & ((s < b_start) | (s >= b_end))
                act_np[out12] = greedy_np[out12]
                in12 = r12 & (s >= b_start) & (s < b_end)
                new12 = in12 & (burst_act_cached < 0)
                if np.any(new12):
                    idx_n = np.where(new12)[0]
                    burst_act_cached[idx_n] = top4_np[idx_n, burst_choice[idx_n]]
                if np.any(in12):
                    act_np[in12] = burst_act_cached[in12].astype(np.uint8)

            # Role 13: 2-phase Corner-Swing maneuver
            if M > 13:
                r13 = child_role == 13
                act_np[r13] = greedy_np[r13]
                in13_1 = r13 & (s >= p1_start) & (s < p1_end)
                in13_2 = r13 & (s >= p1_end) & (s < p2_end)
                if np.any(in13_1):
                    act_np[in13_1] = burst_free1[in13_1]
                if np.any(in13_2):
                    act_np[in13_2] = burst_free2[in13_2]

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
                        save_best(best_finished_actions)
                        print(
                            f"  *** [DUAL COMMIT FINISH it={it}] active={tot_f}f "
                            f"(vs 4741: {tot_f-23749:+d}f | vs RL-WR: {tot_f-23745:+d}f) [SAVED] ***",
                            flush=True,
                        )
            alive[alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc)] = False

        commit_obs = obs.copy()
        commit_ref = cur_ref.copy()
        cm = env.slot_beam_metrics()
        commit_active = cm["active_idx"].copy()
        commit_arc = cm["arc_len"].copy()
        commit_frames = cm["frames_elapsed"].copy()
        commit_pk = popcount_u32(cm["collected_mask"])

        if not np.any(alive):
            print(f"[dual-beam] all slots terminated at it={it}.", flush=True)
            break

        alive_ids = np.where(alive)[0].astype(np.int64)
        slot_to_bank = np.full(B, -1, dtype=np.int64)
        slot_to_bank[alive_ids] = np.arange(len(alive_ids), dtype=np.int64)
        env.snapshot_slots(alive_ids)

        # ---- 2. Full 768f Survival-Verified Lookahead (ppo_wr_v2!) ----
        env.set_action_repeat(la_rep)
        env.set_episode_max_steps(40000)
        la_alive = alive.copy()
        la_fin = np.zeros(B, dtype=bool)
        la_fin_frames = np.full(B, 10**9, dtype=np.int32)
        la_dist = np.zeros(B, dtype=np.float64)
        la_acts = np.zeros((la_steps, B), dtype=np.uint8) if la_steps > 0 else None

        for s in range(la_steps):
            if not np.any(la_alive):
                break
            with torch.inference_mode():
                act_la = model1.act_greedy(torch.from_numpy(obs).to(device, non_blocking=True)).to(torch.uint8).cpu().numpy()
            la_acts[s] = act_la
            obs, _, term, trunc, info = env.step(act_la)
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
                        save_best(best_finished_actions)
                        print(
                            f"  *** [DUAL LA FINISH it={it}] active={tot_f}f "
                            f"(vs 4741: {tot_f-23749:+d}f | vs RL-WR: {tot_f-23745:+d}f) [SAVED] ***",
                            flush=True,
                        )
            abyss = (obs[:, 8] < -0.5) & (obs[:, 50] == 0.0) & (obs[:, 1] < -0.3)
            la_alive[la_alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc | abyss)] = False

        la_m = env.slot_beam_metrics()
        la_active = la_m["active_idx"].astype(np.float64)
        la_darc_pk = obs[:, 41].astype(np.float64)
        all_pk_done = la_m["collected_mask"] == all_pk_bitmask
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
                dist_pen = 18.0 * max(0.0, la_dist[i] - 14.0)
                base = la_active[i] - past_pk_pen - dist_pen
                scores[i] = base + args.vel_weight * la_v_along[i]
                vel_scores[i] = base + (args.vel_weight + 3.5) * la_v_along[i]
            else:
                scores[i] = -1e5 + float(commit_active[i]) + 0.5 * la_active[i]
                vel_scores[i] = scores[i]

        winners = select_pareto_topk(
            scores, vel_scores, alive, commit_obs, commit_arc, commit_pk, K, M,
            max_per_parent=args.max_per_parent, pinned_idx=inc_slot,
        )

        new_hist: list[list[np.ndarray]] = []
        new_inc = np.zeros(B, dtype=bool)
        for wp, w in enumerate(winners):
            wi = int(w)
            hw = histories[wi] + [chunk_acts[:, wi].copy()]
            is_i = wi == inc_slot
            for mi in range(M):
                new_hist.append(hw)
                if is_i:
                    new_inc[wp * M + mi] = True
        histories = new_hist
        is_incumbent = new_inc

        bank_idx = np.repeat(slot_to_bank[winners], M).astype(np.int64)
        obs = env.restore_from_bank(bank_idx)
        cur_ref = np.repeat(commit_ref[winners], M).astype(np.int32)
        cur_elapsed = np.repeat(commit_frames[winners], M).astype(np.int32)

        best_w = int(winners[int(np.argmax(scores[winners]))])
        last_pct = 100.0 * float(commit_arc[best_w]) / max(total_arc, 1.0)

        if it == 1 or it % 10 == 0:
            dt = time.perf_counter() - t0
            fps = total_sim_frames / max(dt, 1e-6)
            best_ah = int(commit_active[best_w]) - int(commit_frames[best_w])
            la_ok = la_alive | la_fin
            ok_max = int(np.max(commit_active[la_ok] - commit_frames[la_ok])) if np.any(la_ok) else best_ah
            la_ah = int(la_active[best_w]) - int(la_m["frames_elapsed"][best_w])
            print(
                f"[dual it={it:3d}] t={commit_frames[best_w]:5d}f | prog={last_pct:5.1f}% pk={int(commit_pk[best_w]):2d}/15 "
                f"act={commit_active[best_w]:5d}/{total_active} ah={best_ah:+4d}f (la_ah={la_ah:+4d}f ok_max={ok_max:+4d}f) | "
                f"alive={alive.sum():3d}/{B} la_ok={la_ok.sum():3d} | best_fin={best_finished_frames if best_finished_frames < 10**9 else -1} | "
                f"{fps:,.0f} fps ({dt:.1f}s)",
                flush=True,
            )

        if best_finished_frames < 10**9 and int(commit_frames[best_w]) >= best_finished_frames + 48:
            break

    env.clear_beam_bank()
    elapsed = time.perf_counter() - t0
    print(f"[dual-beam] done in {elapsed:.1f}s ({total_sim_frames:,}f, {total_sim_frames/elapsed:,.0f} fps)", flush=True)
    if best_finished_actions is None:
        print("[dual-beam] ERROR: No finished trajectory found!", flush=True)
        sys.exit(1)

    save_best(best_finished_actions)
    rep_inst = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=True)
    af = int(rep_inst["finish"]) - env.ref_counter_active_frame
    print(
        f"[DUAL-BEAM VERIFIED] {out_path}\n"
        f"  finish={rep_inst['finish']} (active={af}f | vs 4741: {af-23749:+d}f | vs RL-WR: {af-23745:+d}f) | "
        f"score={rep_inst['score']} sr_ms={rep_inst['sr_ms']:.3f} L={rep_inst['lives']} E={rep_inst['energy']} cp={rep_inst['checkpoints']}",
        flush=True,
    )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ckpt", type=str, default="rl/checkpoints/ppo_wr_v2/best.pt")
    ap.add_argument("--ckpt2", type=str, default="rl/checkpoints/ppo_rf384_speed_r2/best.pt")
    ap.add_argument("--ckpt3", type=str, default="rl/checkpoints/ppo_r1_wr/best.pt")
    ap.add_argument("--seed-tas", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    ap.add_argument("--guide-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--out-tas", type=str, default="rl/checkpoints/dual_beam_wr.tas")
    ap.add_argument("--num-envs", type=int, default=512)
    ap.add_argument("--beam-width", type=int, default=32)
    ap.add_argument("--threads", type=int, default=10)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--lookahead-repeat", type=int, default=2)
    ap.add_argument("--commit-frames", type=int, default=64)
    ap.add_argument("--lookahead-frames", type=int, default=768)
    ap.add_argument("--max-frames", type=int, default=25000)
    ap.add_argument("--off-track-limit", type=float, default=26.0)
    ap.add_argument("--vel-weight", type=float, default=0.35)
    ap.add_argument("--max-per-parent", type=int, default=2)
    ap.add_argument("--prefix-frames", type=int, default=0)
    ap.add_argument("--pin-incumbent", action="store_true", default=True)
    ap.add_argument("--fine-zones", action="store_true", default=True)
    ap.add_argument("--seed", type=int, default=8001)
    args = ap.parse_args()
    run_dual_guide_beam(args)


if __name__ == "__main__":
    main()
