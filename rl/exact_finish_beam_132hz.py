#!/usr/bin/env python3
"""Pure-Rust 300k-FPS Zero-Lag 132 Hz Exact-Finish Beam Search (Zero Neural Lag!).

Eliminates the -7f..-11f neural lookahead lag on S4 (`Life03 -> Crest -> Stone Bridge ->
PE_Balloon -> Airship Finish`) by evaluating EVERY beam child all the way to actual
`OnLevelFinish` using spatially-aligned `wr_m90` `ref_actions[ridx]` + Lateral-Only PD
(mathematically zero longitudinal braking, 100% pure Rust, ~30x faster than GPU beam!).

Directly targets:
  - PE_Balloon discrete 10..60f proximity polling tick (`x ~ 650..675`, `22,500..23,100`)
  - Airship bow collision `vx` preservation (`23,500..23,659`)
  - `Life03 -> Crest -> Stone Ball` (`20,800..22,400`) where `wr_m90` trails `HS01-4741` by -7f
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path

import numpy as np

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from multi_zone_beam import build_guide_with_dist, canonicalize_132hz  # noqa: E402

_WACT_FX = np.array([0, 0, 0, -1, 1, -1, 1, -1, 1], dtype=np.int8)
_WACT_FZ = np.array([0, 1, -1, 0, 0, 1, 1, -1, -1], dtype=np.int8)
_FXFZ_TO_WACT = np.array([7, 3, 5, 2, 0, 1, 8, 4, 6], dtype=np.uint8)


def select_diverse_topk(
    scores: np.ndarray,
    fin_t: np.ndarray,
    alive: np.ndarray,
    commit_obs: np.ndarray,
    K: int,
    M: int,
    max_per_parent: int = 2,
    pinned_idx: int = -1,
) -> list[int]:
    """Select K diverse winners balancing exact finish time, speed/progress, and lateral spread."""
    B = len(scores)
    winners: list[int] = []
    used = np.zeros(B, dtype=bool)
    p_cnt: dict[int, int] = {}

    if pinned_idx >= 0 and alive[pinned_idx]:
        winners.append(pinned_idx)
        used[pinned_idx] = True
        p_cnt[pinned_idx // M] = 1

    # Primary axis: best exact finish time / lookahead progress (top 60% of K)
    order = np.argsort(-scores)
    k_main = max(4, int(K * 0.65))
    for idx in order:
        if len(winners) >= k_main:
            break
        i = int(idx)
        if used[i] or not alive[i] or scores[i] <= -1e11:
            continue
        p = i // M
        if p_cnt.get(p, 0) >= max_per_parent:
            continue
        winners.append(i)
        used[i] = True
        p_cnt[p] = p_cnt.get(p, 0) + 1

    # Secondary axis: lateral/kinematic diversity among strong finishers (crucial for PE_Balloon tick!)
    # Score = primary score + diversity distance from already chosen winners in (d0_x, d0_z, vx, vz)
    feat = np.column_stack([
        commit_obs[:, 16] * 10.0,
        commit_obs[:, 18] * 10.0,
        commit_obs[:, 0] * 2.0,
        commit_obs[:, 2] * 2.0,
    ])
    while len(winners) < K:
        best_i = -1
        best_v = -1e18
        w_feat = feat[winners] if winners else np.zeros((1, 4), dtype=np.float32)
        for idx in order[: min(B, K * 8)]:
            i = int(idx)
            if used[i] or not alive[i] or scores[i] <= -1e11:
                continue
            p = i // M
            if p_cnt.get(p, 0) >= max_per_parent + 1:
                continue
            dmin = float(np.min(np.linalg.norm(w_feat - feat[i], axis=1)))
            val = float(scores[i]) + 2.5 * min(dmin, 4.0)
            if val > best_v:
                best_v = val
                best_i = i
        if best_i < 0:
            break
        winners.append(best_i)
        used[best_i] = True
        p_cnt[best_i // M] = p_cnt.get(best_i // M, 0) + 1

    # Fill remaining if needed
    for idx in order:
        if len(winners) >= K:
            break
        i = int(idx)
        if not used[i] and alive[i]:
            winners.append(i)
            used[i] = True
    return winners


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--seed-tas", type=str, required=True)
    ap.add_argument("--guide-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--sr-tas", type=str, default="results/tas-search/level01/SR01.tas")
    ap.add_argument("--out-tas", type=str, required=True)
    ap.add_argument("--start-frame", type=int, default=22000)
    ap.add_argument("--prefix-npy", type=str, default="", help="Optional 264 Hz prefix .npy (overrides --start-frame)")
    ap.add_argument("--commit-frames", type=int, default=12)
    ap.add_argument("--num-envs", type=int, default=512)
    ap.add_argument("--beam-width", type=int, default=32)
    ap.add_argument("--threads", type=int, default=3)
    ap.add_argument("--pd-kp", type=float, default=1.2)
    ap.add_argument("--pd-kd", type=float, default=0.25)
    ap.add_argument("--pd-th", type=float, default=0.07)
    ap.add_argument("--seed", type=int, default=29501)
    args = ap.parse_args()

    t0 = time.perf_counter()
    env0 = ballance_rl.BallanceVecEnv(
        num_envs=1, threads=1, seed_tas=args.seed_tas,
        instant_extra_rewards=True, action_repeat=1, anchor_stride=50000, off_track_limit=120.0,
    )
    live_par = int(env0.ref_counter_active_frame) % 2
    c0 = int(env0.ref_counter_active_frame)
    base_264 = canonicalize_132hz(np.array(env0.ref_world_actions(), dtype=np.uint8), live_par)
    n_base = len(base_264)
    del env0

    # Align HS01-4741 and SR01 (uses existing disk cache instantaneously!)
    g_acts, s2g, _ = build_guide_with_dist(args.seed_tas, args.guide_tas)
    sr_acts, s2sr, sr_d = build_guide_with_dist(args.seed_tas, args.sr_tas)
    g_len = len(g_acts)
    sr_len = len(sr_acts)

    prefix_264: np.ndarray | None = None
    if args.prefix_npy:
        prefix_264 = canonicalize_132hz(np.load(args.prefix_npy).astype(np.uint8), live_par)
        t_start = (len(prefix_264) // 2) * 2
        prefix_264 = prefix_264[:t_start]
    else:
        t_start = (args.start_frame // 2) * 2
    commit_s = max(2, args.commit_frames // 2)
    commit_f = commit_s * 2
    B = args.num_envs
    K = args.beam_width
    M = B // K
    assert B == K * M

    print(
        f"[exact132] seed={Path(args.seed_tas).name} ({n_base}f, live_par={live_par}) "
        f"start={t_start}f{' (prefix_npy)' if prefix_264 is not None else ''} commit={commit_f}f ({commit_s}s) B={B} K={K} M={M} threads={args.threads}",
        flush=True,
    )

    env = ballance_rl.BallanceVecEnv(
        num_envs=B, threads=args.threads, seed_tas=args.seed_tas,
        instant_extra_rewards=True, action_repeat=1, anchor_stride=200, off_track_limit=45.0,
    )
    env.set_auto_reset(False)
    env.set_episode_max_steps(30000)
    all_pk = (1 << env.num_pickups) - 1

    # Fast anchor reset (or RLE-batched exact replay of --prefix-npy from anchor 0)
    if prefix_264 is not None:
        a_id = 0
        a_frame = 0
        obs = env.reset(np.zeros(B, dtype=np.int64))
        if isinstance(obs, tuple):
            obs = obs[0]
        info = {"ref_idx": np.zeros(B, dtype=np.int32)}
        t_pos = 0
        while t_pos < t_start:
            a_val = int(prefix_264[t_pos])
            run_end = t_pos + 1
            max_end = min(t_start, t_pos + 16)
            while run_end < max_end and int(prefix_264[run_end]) == a_val:
                run_end += 1
            env.set_action_repeat(run_end - t_pos)
            obs, _, _, _, info = env.step(np.full(B, a_val, dtype=np.uint8))
            t_pos = run_end
    else:
        a_id = min(env.num_anchors - 1, max(0, t_start // 200))
        a_frame = a_id * 200
        obs = env.reset(np.full(B, a_id, dtype=np.int64))
        if isinstance(obs, tuple):
            obs = obs[0]
        info = {"ref_idx": np.full(B, a_frame, dtype=np.int32)}
        for t in range(a_frame, t_start):
            obs, _, _, _, info = env.step(np.full(B, base_264[t], dtype=np.uint8))
    env.set_action_repeat(2)
    # K-only parent snapshot bank: only K=16..32 clones per iter instead of B=256..512 (16x-32x faster!)
    env.snapshot_slots(np.zeros(K, dtype=np.int64))
    print(f"[exact132] Ready at t={t_start}f (anchor {a_id}, f={a_frame}, ref={int(info['ref_idx'][0])}) in {time.perf_counter()-t0:.2f}s", flush=True)

    rng = np.random.default_rng(args.seed)
    out_path = Path(args.out_tas)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    histories: list[list[np.ndarray]] = [[] for _ in range(B)]
    is_inc = np.zeros(B, dtype=bool)
    if prefix_264 is None:
        is_inc[0] = True
    best_fin = n_base  # Only export if strictly better than n_base (or first match)
    best_verified_fin = 999999
    total_sim_frames = 0

    def try_export(seq_132: np.ndarray, est_fin: int, tag: str) -> None:
        nonlocal best_verified_fin
        if est_fin >= best_verified_fin:
            return
        head = prefix_264 if prefix_264 is not None else base_264[:t_start]
        full = np.concatenate([head, np.repeat(seq_132, 2)]).astype(np.uint8)
        tmp_tas = str(out_path) + ".tmp.tas"
        env.export_tas(0, full, tmp_tas, action_repeat=1)
        rep = ballance_rl.replay_tas(tmp_tas, level=1, assets_dir="assets", instant_extra_rewards=True)
        actual_af = (int(rep["finish"]) - c0) if rep["finish"] is not None else 999999
        if rep["lives"] == 7 and rep["energy"] >= 3241 and rep["score"] >= 4741 and actual_af < best_verified_fin:
            best_verified_fin = actual_af
            os.replace(tmp_tas, str(out_path))
            print(
                f"  *** [EXACT132 {tag}] VERIFIED active={actual_af}f "
                f"(vs seed: {actual_af - (n_base - 1):+d}f | vs 4741: {actual_af - 23749:+d}f) "
                f"sr_ms={rep['sr_ms']:.3f} [SAVED] ***",
                flush=True,
            )
        else:
            if os.path.exists(tmp_tas):
                os.remove(tmp_tas)

    cur_t = t_start
    it = 0
    while cur_t < n_base + 40:
        it += 1
        inc_slots = np.where(is_inc)[0]
        inc_slot = int(inc_slots[0]) if len(inc_slots) > 0 else -1

        # Build M=16 diverse child action plans for the commit_s steps
        chunk_acts = np.zeros((commit_s, B), dtype=np.uint8)
        child_role = np.arange(B) % M
        # Random mutation specs per child
        mut_s0 = rng.integers(0, commit_s, size=B)
        mut_dur = rng.integers(1, commit_s + 1, size=B)
        mut_act1 = rng.integers(0, 9, size=B, dtype=np.uint8)
        mut_act2 = rng.integers(0, 9, size=B, dtype=np.uint8)
        mut_split = rng.integers(1, max(2, commit_s), size=B)
        # Forward-biased directional pool on S4C (+X=4, +X+Z=6, +X-Z=8, +Z=1, -Z=2, neutral=0)
        fwd_pool = np.array([4, 6, 8, 1, 2, 0, 3, 5, 7], dtype=np.uint8)
        mut_fwd = fwd_pool[rng.integers(0, 6, size=B)]
        shifts = rng.choice(np.array([-6, -4, -2, 2, 4, 6], dtype=np.int32), size=B)

        alive = np.ones(B, dtype=bool)
        cur_ref = info["ref_idx"].copy()

        for s in range(commit_s):
            base_a = base_264[np.clip(cur_ref, 0, n_base - 1)].copy()
            act = base_a.copy()

            # Role 0: exact spatially-aligned wr_m90 (+ lateral PD if off-track; inc_slot uses exact time-indexed)
            r0 = child_role == 0
            # Role 1: HS01-4741 guide
            r1 = child_role == 1
            act[r1] = g_acts[np.clip(s2g[np.clip(cur_ref[r1], 0, len(s2g) - 1)], 0, g_len - 1)]
            # Role 2: SR01 guide where close (<12u), else shifted wr_m90
            r2 = child_role == 2
            cr2 = np.clip(cur_ref[r2], 0, len(s2sr) - 1)
            use_sr = sr_d[cr2] < 12.0
            a2 = base_264[np.clip(cur_ref[r2] + shifts[r2], 0, n_base - 1)].copy()
            if np.any(use_sr):
                a2[use_sr] = sr_acts[np.clip(s2sr[cr2[use_sr]], 0, sr_len - 1)]
            act[r2] = a2
            # Role 3, 4: phase-shifted wr_m90 (±2, ±4, ±6f edge shift!)
            r34 = (child_role == 3) | (child_role == 4)
            act[r34] = base_264[np.clip(cur_ref[r34] + shifts[r34], 0, n_base - 1)]
            # Role 5..9: single-block 132 Hz directional mutation on top of wr_m90
            r59 = (child_role >= 5) & (child_role <= 9)
            in59 = r59 & (s >= mut_s0) & (s < mut_s0 + mut_dur)
            act[in59] = mut_act1[in59]
            # Role 10..12: forward/lateral-biased block mutation (great for Stone Bridge / PE_Balloon / Bow vx!)
            r1012 = (child_role >= 10) & (child_role <= 12)
            in1012 = r1012 & (s >= mut_s0) & (s < mut_s0 + mut_dur)
            act[in1012] = mut_fwd[in1012]
            # Role 13..14: 2-phase steering swing (act1 then act2)
            r1314 = (child_role == 13) | (child_role == 14)
            act[r1314 & (s < mut_split)] = mut_act1[r1314 & (s < mut_split)]
            act[r1314 & (s >= mut_split)] = mut_act2[r1314 & (s >= mut_split)]
            # Role 15: Lateral-only PD re-lock onto wr_m90
            r15 = child_role == 15
            if np.any(r15):
                idx15 = np.where(r15)[0]
                dx = obs[idx15, 16] * 10.0; dz = obs[idx15, 18] * 10.0
                vex = obs[idx15, 34] * 20.0; vez = obs[idx15, 36] * 20.0
                tx = obs[idx15, 0] * 20.0; tz = obs[idx15, 2] * 20.0
                tn = np.hypot(tx, tz) + 1e-6; tx /= tn; tz /= tn
                nx = -tz; nz = tx
                u_lat = args.pd_kp * (dx * nx + dz * nz) - args.pd_kd * (vex * nx + vez * nz)
                ux = u_lat * nx; uz = u_lat * nz
                fx = _WACT_FX[act[idx15]].copy(); fz = _WACT_FZ[act[idx15]].copy()
                ox = np.abs(ux) > args.pd_th; oz = np.abs(uz) > args.pd_th
                fx[ox] = np.where(ux[ox] > 0, 1, -1)
                fz[oz] = np.where(uz[oz] > 0, 1, -1)
                act[idx15] = _FXFZ_TO_WACT[(fx + 1) * 3 + (fz + 1)]

            if inc_slot >= 0:
                te = cur_t + s * 2
                if te < n_base:
                    act[inc_slot] = base_264[te]

            chunk_acts[s] = act
            obs, _, term, trunc, info = env.step(act)
            total_sim_frames += int(info["frames_executed"].sum())
            cur_ref = info["ref_idx"]

            fin_now = alive & info["finished"]
            if np.any(fin_now):
                cm = env.slot_beam_metrics()
                ok = fin_now & ((cm["collected_mask"] & all_pk) == all_pk)
                for i in np.where(ok)[0]:
                    f_el = a_frame + int(cm["frames_elapsed"][i])
                    seq = np.concatenate(histories[i] + [chunk_acts[: s + 1, i]])
                    try_export(seq, f_el, f"COMMIT it={it}")
                alive[fin_now] = False
            alive &= ~(info["dead"] | info["missed_pickup"] | info["off_track"] | trunc)

        cur_t += commit_f
        if not np.any(alive):
            break

        # Post-commit summaries (NO B-wide snapshot_slots here! Parent bank 0..K-1 stays intact -> 16x-32x faster!)
        commit_obs = obs.copy()
        commit_ref = cur_ref.copy()
        commit_alive = alive.copy()

        # EXACT ZERO-LAG ROLLOUT ALL THE WAY TO FINISH!
        # Horizon covers remaining frames to n_base + 40!
        rem_steps = max(4, (n_base + 50 - cur_t) // 2)
        la_alive = alive.copy()
        la_fin = np.full(B, 999999, dtype=np.int32)
        la_vx_fin = np.zeros(B, dtype=np.float32)
        la_max_r = commit_ref.copy()
        la_acts = np.zeros((rem_steps, B), dtype=np.uint8)
        la_obs = obs
        la_ref = cur_ref.copy()

        for s in range(rem_steps):
            if not np.any(la_alive):
                break
            act_la = base_264[np.clip(la_ref, 0, n_base - 1)].copy()
            # Apply Lateral-Only PD to all alive non-incumbent slots (zero longitudinal braking!)
            # Note: on inc_slot, d_lat == 0 so it stays exact wr_m90 anyway, and we explicitly preserve inc_slot!
            idx_a = np.where(la_alive)[0]
            if len(idx_a) > 0:
                dx = la_obs[idx_a, 16] * 10.0; dz = la_obs[idx_a, 18] * 10.0
                vex = la_obs[idx_a, 34] * 20.0; vez = la_obs[idx_a, 36] * 20.0
                tx = la_obs[idx_a, 0] * 20.0; tz = la_obs[idx_a, 2] * 20.0
                tn = np.hypot(tx, tz) + 1e-6; tx /= tn; tz /= tn
                nx = -tz; nz = tx
                u_lat = args.pd_kp * (dx * nx + dz * nz) - args.pd_kd * (vex * nx + vez * nz)
                ux = u_lat * nx; uz = u_lat * nz
                fx = _WACT_FX[act_la[idx_a]].copy(); fz = _WACT_FZ[act_la[idx_a]].copy()
                ox = np.abs(ux) > args.pd_th; oz = np.abs(uz) > args.pd_th
                fx[ox] = np.where(ux[ox] > 0, 1, -1)
                fz[oz] = np.where(uz[oz] > 0, 1, -1)
                act_la[idx_a] = _FXFZ_TO_WACT[(fx + 1) * 3 + (fz + 1)]
            if inc_slot >= 0 and la_alive[inc_slot]:
                te = cur_t + s * 2
                if te < n_base:
                    act_la[inc_slot] = base_264[te]

            la_acts[s] = act_la
            la_obs, _, _, la_trunc, la_info = env.step(act_la)
            total_sim_frames += int(la_info["frames_executed"].sum())
            la_ref = la_info["ref_idx"]
            la_max_r = np.where(la_alive, np.maximum(la_max_r, la_ref), la_max_r)

            fin_now = la_alive & la_info["finished"]
            if np.any(fin_now):
                cm = env.slot_beam_metrics()
                ok = fin_now & ((cm["collected_mask"] & all_pk) == all_pk)
                for i in np.where(ok)[0]:
                    f_el = a_frame + int(cm["frames_elapsed"][i])
                    la_fin[i] = f_el
                    la_vx_fin[i] = float(la_obs[i, 0] * 20.0)
                    if f_el < best_verified_fin:
                        seq = np.concatenate(histories[i] + [chunk_acts[:, i], la_acts[: s + 1, i]])
                        try_export(seq, f_el, f"LA it={it}")
                la_alive[fin_now] = False
            la_alive &= ~(la_info["dead"] | la_info["missed_pickup"] | la_info["off_track"] | la_trunc)

        # Score every child purely on EXACT FINISH FRAME (plus vx_fin tiebreak)!
        scores = np.full(B, -1e12, dtype=np.float64)
        for i in range(B):
            if not commit_alive[i]:
                continue
            if la_fin[i] < 999999:
                scores[i] = 1e7 - float(la_fin[i]) * 10.0 + 0.15 * float(la_vx_fin[i])
            else:
                scores[i] = float(la_max_r[i]) - 10.0 * float(commit_obs[i, 51] * 10.0)

        winners = select_diverse_topk(
            scores, la_fin, commit_alive, commit_obs, K, M, max_per_parent=2, pinned_idx=inc_slot
        )
        if not winners:
            break

        n_fin_ok = int((la_fin < 999999).sum())
        best_it_fin = int(la_fin.min()) if n_fin_ok > 0 else -1
        if it == 1 or it % 10 == 0 or (best_it_fin > 0 and best_it_fin < n_base - 1):
            w0 = winners[0]
            fps = total_sim_frames / max(1e-6, time.perf_counter() - t0)
            print(
                f"[exact132 it={it:3d}] t={cur_t:5d}f | best_it_fin={best_it_fin:5d} "
                f"best_ver={best_verified_fin if best_verified_fin < 999999 else -1:5d} | "
                f"fin_ok={n_fin_ok:3d}/{B} | w0_ah={int(commit_ref[w0])-cur_t:+3d}f | "
                f"{fps:,.0f} fps ({time.perf_counter()-t0:.1f}s)",
                flush=True,
            )

        # Pad winners to K if fewer than K survived
        w_arr = np.array(winners, dtype=np.int64)
        if len(w_arr) < K:
            w_arr = np.resize(w_arr, K)

        # Reconstruct exact post-commit states of K winners x M copies from parent bank (0..K-1) + re-step commit_s!
        parent_bank_ids = np.repeat(w_arr // M, M)
        env.restore_from_bank(parent_bank_ids)
        win_chunk = np.ascontiguousarray(np.repeat(chunk_acts[:, w_arr], M, axis=1))
        for s in range(commit_s):
            obs, _, _, _, info = env.step(win_chunk[s])
            total_sim_frames += int(info["frames_executed"].sum())
        # Snapshot ONLY the K unique post-commit winner slots (0, M, 2M, ..., (K-1)*M)!
        env.snapshot_slots(np.arange(0, K * M, M, dtype=np.int64))

        new_hist: list[list[np.ndarray]] = []
        new_inc = np.zeros(B, dtype=bool)
        for wp, wi_raw in enumerate(w_arr):
            wi = int(wi_raw)
            hw = histories[wi] + [chunk_acts[:, wi].copy()]
            for mi in range(M):
                new_hist.append(hw)
                if wi == inc_slot and mi == 0:
                    new_inc[wp * M + mi] = True
        histories = new_hist
        is_inc = new_inc

    print(
        f"[exact132] DONE in {time.perf_counter()-t0:.1f}s ({total_sim_frames:,}f) | "
        f"best_verified={best_verified_fin}f (vs 4741: {best_verified_fin - 23749:+d}f)",
        flush=True,
    )


if __name__ == "__main__":
    main()
