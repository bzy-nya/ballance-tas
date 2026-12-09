#!/usr/bin/env python3
"""4-Zone Specialist Dual-Guide + SR01-Injected Pareto Beam Search (132 Hz & 264 Hz).

Builds directly on the WR-breaking `dual_guide_beam.py` (which shattered HS01-4741 by -15f),
upgrading it with THREE proven breakthroughs:
  1. Automatic 4-Zone Specialist Switching (`z1 -> z2 -> z3 -> z4` by `active_idx`):
       - Zone 1 (0..9000f):      ppo_spec_z1_384 (Opening + Point01 + WoodBall)
       - Zone 2 (9000..13500f):  ppo_spec_z2     (100% surv, -4.89f: Box + Point11 + Ramp)
       - Zone 3 (13500..17100f): ppo_spec_z3_384 (100% surv, -6.74f: PaperBall + Rail + Pusher)
       - Zone 4 (17100..24000f): ppo_spec_z4     (97.9% surv, -3.20f: Tower + Slope + Ship)
     Every single frame of Level 01 now gets a razor-sharp 98-100% survival lookahead!
  2. Dual-Guide + SR01 Shared-Track Injection:
       - Spatially aligns BOTH `guide_tas` (e.g. `HS01-4741.tas` / prior WR) AND `sr_tas` (`SR01.tas`)!
       - Whenever `SR01` is within 4.5u of the track (on shared straightaways/ramps like Pusher->CP3
         and Tower Crest where SR01 is +21f..+56f faster!), Lane 10 injects `SR01` world steering!
  3. Native 132 Hz (`rep=2`) AND 264 Hz (`rep=1`) support + `--prefix-frames` fast jump!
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
from dual_guide_beam import extract_active_pos_and_world_actions  # noqa: E402
from segment_beam import (  # noqa: E402
    diagonal_sprint_action_from_obs,
    popcount_u32,
    select_pareto_topk,
    tangent_action_from_obs,
)
from train_ppo import load_model  # noqa: E402


def canonicalize_132hz(acts: np.ndarray, live_par: int) -> np.ndarray:
    """Copy every live IVP force-sampling frame (t % 2 == live_par) onto its paired dead frame.

    Ballance's 264 Hz loop only samples IVP directional input at 132 Hz (`abs_f % 2 == 0`,
    i.e. `active_t % 2 == ref_counter_active_frame % 2`). Canonicalizing dead frames to match
    their paired live frame guarantees 100% bit-exact physics equivalence under `action_repeat=2`.
    """
    out = acts.copy()
    n = len(out)
    if live_par == 1:
        # Pair is (2k [dead], 2k+1 [live]) -> copy odd onto preceding even
        m = (n // 2) * 2
        out[0:m:2] = out[1:m:2]
    else:
        # Pair is (2k [live], 2k+1 [dead]) -> copy even onto following odd
        m = (n // 2) * 2
        out[1:m:2] = out[0:m:2]
    return out


def extract_npy_pos_and_world_actions(seed_tas: str, npy_path: str) -> tuple[np.ndarray, np.ndarray]:
    """Replay a 264 Hz world-action `.npy` prefix and return `(pos, acts)`."""
    acts = np.load(npy_path).astype(np.uint8)
    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=seed_tas,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    env.reset(np.array([0], dtype=np.int64))
    pos = np.zeros((len(acts), 3), dtype=np.float32)
    n_valid = len(acts)
    for t in range(len(acts)):
        st = env.env_states()[0]
        if st["pos"] is not None:
            pos[t] = st["pos"]
        _, _, _, _, info = env.step(np.array([acts[t]], dtype=np.uint8))
        if info["finished"][0] or info["dead"][0]:
            n_valid = t + 1
            break
    del env
    return pos[:n_valid], acts[:n_valid]


def build_guide_with_dist(seed_tas: str, guide_tas: str) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Spatially align `guide_tas` (`.tas` or `.npy`) onto `seed_tas`, returning `(g_acts, mapping, dist)`."""
    import hashlib
    cache_dir = Path("rl/checkpoints/.guide_cache")
    cache_dir.mkdir(parents=True, exist_ok=True)
    ps, pg = Path(seed_tas), Path(guide_tas)
    if ps.is_file() and pg.is_file():
        ss, sg = ps.stat(), pg.stat()
        key_raw = f"{ps.resolve()}:{ss.st_size}:{ss.st_mtime_ns}|{pg.resolve()}:{sg.st_size}:{sg.st_mtime_ns}"
        key = hashlib.md5(key_raw.encode()).hexdigest()[:16]
        cpath = cache_dir / f"{ps.stem}__{pg.stem}__{key}.npz"
        if cpath.is_file():
            d = np.load(cpath)
            print(f"[guide-align CACHE HIT] {pg.name} -> {ps.name} ({cpath.name})", flush=True)
            return d["g_acts"], d["mapping"], d["dists"]
    else:
        cpath = None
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
    env_s.reset(np.array([0], dtype=np.int64))
    pos_s = np.zeros((len(s_acts), 3), dtype=np.float32)
    for t in range(len(s_acts)):
        st = env_s.env_states()[0]
        if st["pos"] is not None:
            pos_s[t] = st["pos"]
        _, _, _, _, info = env_s.step(np.array([s_acts[t]], dtype=np.uint8))
        if info["finished"][0]:
            pos_s = pos_s[: t + 1]
            break
    del env_s

    if guide_tas.endswith(".npy"):
        pos_g, g_acts = extract_npy_pos_and_world_actions(seed_tas, guide_tas)
    else:
        pos_g, g_acts = extract_active_pos_and_world_actions(guide_tas)
    ns, ng = len(pos_s), len(pos_g)
    mapping = np.zeros(ns, dtype=np.int32)
    dists = np.zeros(ns, dtype=np.float32)
    # Global nearest match (constrained loosely monotonic for SR01 which skips huge detours!)
    hint = 0
    for i in range(ns):
        lo = max(0, hint - 60)
        hi = min(ng, hint + 400)
        sub = pos_g[lo:hi]
        d2 = np.sum((sub - pos_s[i]) ** 2, axis=1)
        j = lo + int(np.argmin(d2))
        d = float(np.sqrt(d2[j - lo]))
        if d > 12.0:
            # Fallback full scan in case SR01 jumped past a pickup detour
            d2_all = np.sum((pos_g - pos_s[i]) ** 2, axis=1)
            j_all = int(np.argmin(d2_all))
            if float(np.sqrt(d2_all[j_all])) < d:
                j = j_all
                d = float(np.sqrt(d2_all[j_all]))
        mapping[i] = j
        dists[i] = d
        if d < 10.0:
            hint = j
    print(
        f"[guide-align] {Path(guide_tas).name} ({ng}f) -> {Path(seed_tas).name} ({ns}f) "
        f"(close<4.5u: {100.0*(dists<4.5).mean():.1f}%) in {time.perf_counter()-t0:.2f}s",
        flush=True,
    )
    if cpath is not None:
        try:
            np.savez(cpath, g_acts=g_acts, mapping=mapping, dists=dists)
        except Exception:
            pass
    return g_acts, mapping, dists


def run_multi_zone_beam(args: argparse.Namespace) -> None:
    os.chdir(ROOT_DIR)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")

    # Load zone specialists (any empty path falls back to --ckpt)
    m_default = load_model(args.ckpt, device).eval()
    zone_models = {
        "z1": load_model(args.z1_ckpt, device).eval() if args.z1_ckpt else m_default,
        "z2": load_model(args.z2_ckpt, device).eval() if args.z2_ckpt else m_default,
        "z3": load_model(args.z3_ckpt, device).eval() if args.z3_ckpt else m_default,
        "z4": load_model(args.z4_ckpt, device).eval() if args.z4_ckpt else m_default,
    }
    model2_default = load_model(args.ckpt2, device).eval() if args.ckpt2 else None
    rf_zone_models = {
        "z1": load_model(args.rf_z1_ckpt, device).eval() if args.rf_z1_ckpt else model2_default,
        "z2": load_model(args.rf_z2_ckpt, device).eval() if args.rf_z2_ckpt else model2_default,
        "z3": load_model(args.rf_z3_ckpt, device).eval() if args.rf_z3_ckpt else model2_default,
        "z4": load_model(args.rf_z4_ckpt, device).eval() if args.rf_z4_ckpt else model2_default,
    }
    model2 = model2_default
    model3 = load_model(args.ckpt3, device).eval() if args.ckpt3 else None

    def pick_zone(active_f: int) -> str:
        if active_f < 8250:
            return "z1"
        if active_f < 13350:
            return "z2"
        if active_f < 17050:
            return "z3"
        return "z4"

    # Optional fine-grained laser specialists: list of (lo, hi, name, model)
    laser_zones: list[tuple[int, int, str, torch.nn.Module]] = []
    for spec in (args.laser_zones or []):
        lo_s, hi_s, ckpt_p = spec.split(":", 2)
        laser_zones.append((int(lo_s), int(hi_s), Path(ckpt_p).parent.name, load_model(ckpt_p, device).eval()))

    # Optional fine-grained RF macro specialists: list of (lo, hi, name, model)
    rf_zones: list[tuple[int, int, str, torch.nn.Module]] = []
    for spec in (args.rf_zones or []):
        lo_s, hi_s, ckpt_p = spec.split(":", 2)
        rf_zones.append((int(lo_s), int(hi_s), Path(ckpt_p).parent.name, load_model(ckpt_p, device).eval()))

    # Optional configurable 264 Hz lookahead zones (default: PaperBall & Wood Tower)
    fine_la_zones: list[tuple[int, int]] = []
    if args.fine_la_zones:
        for spec in args.fine_la_zones:
            lo_s, hi_s = spec.split(":", 1)
            fine_la_zones.append((int(lo_s), int(hi_s)))
    else:
        fine_la_zones = [(14300, 15600), (18200, 21400)]

    def pick_primary_model(active_f: int) -> tuple[str, torch.nn.Module]:
        for lo, hi, nm, m in laser_zones:
            if lo <= active_f < hi:
                return nm, m
        zz = pick_zone(active_f)
        return zz, zone_models[zz]

    def pick_rf_model(active_f: int) -> torch.nn.Module | None:
        for lo, hi, _nm, m in rf_zones:
            if lo <= active_f < hi:
                return m
        return rf_zone_models[pick_zone(active_f)]

    guide_acts, seed_to_guide, _ = build_guide_with_dist(args.seed_tas, args.guide_tas)
    g_len = len(guide_acts)

    donor_acts: np.ndarray | None = None
    seed_to_donor: np.ndarray | None = None
    donor_dist: np.ndarray | None = None
    if args.donor_npy and Path(args.donor_npy).is_file():
        donor_acts, seed_to_donor, donor_dist = build_guide_with_dist(args.seed_tas, args.donor_npy)
        d_len = len(donor_acts)
    else:
        d_len = 0

    sr_acts: np.ndarray | None = None
    seed_to_sr: np.ndarray | None = None
    sr_dist: np.ndarray | None = None
    if args.sr_tas and Path(args.sr_tas).is_file():
        sr_acts, seed_to_sr, sr_dist = build_guide_with_dist(args.seed_tas, args.sr_tas)
        sr_len = len(sr_acts)
    else:
        sr_len = 0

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
        episode_max_steps=40000,
        off_track_limit=args.off_track_limit,
        enforce_pickups=True,
        auto_reset=False,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    if args.pickup_slack != 22.0 or args.macro_forward_win > 0:
        env.set_macro_skip_mode(args.macro_forward_win, args.pickup_slack, 999.0)
    live_par = int(env.ref_counter_active_frame) % 2
    ref_actions = canonicalize_132hz(env.ref_world_actions().copy(), live_par)
    ref_len = len(ref_actions)
    guide_acts = canonicalize_132hz(guide_acts, live_par)
    if donor_acts is not None:
        donor_acts = canonicalize_132hz(donor_acts, live_par)
    if sr_acts is not None:
        sr_acts = canonicalize_132hz(sr_acts, live_par)
    total_active = env.total_active_frames
    total_arc = env.total_arc_len
    all_pk_bitmask = (1 << env.num_pickups) - 1

    print(
        f"[mz-beam] seed={Path(args.seed_tas).name} ({total_active}f, ivp_live_par={live_par}) guide={Path(args.guide_tas).name} sr={Path(args.sr_tas).name if sr_acts is not None else '-'}\n"
        f"          B={B} K={K} M={M} rep={rep} ({264/rep:.0f}Hz) commit={commit_steps*rep}f (fine={args.fine_commit}f) la={la_steps*la_rep}f(@rep={la_rep}) prefix={args.prefix_frames}",
        flush=True,
    )

    rng = np.random.default_rng(args.seed)
    torch.manual_seed(args.seed)

    exact_ref_windows: list[tuple[int, int, float]] = []
    if getattr(args, "exact_ref_windows", ""):
        for tok in args.exact_ref_windows.split(","):
            tok = tok.strip()
            if not tok:
                continue
            parts = tok.split(":")
            w_lo, w_hi = int(parts[0]), int(parts[1])
            w_d = float(parts[2]) if len(parts) >= 3 else 0.45
            exact_ref_windows.append((w_lo, w_hi, w_d))
        print(f"[mz-beam] exact_ref_windows={exact_ref_windows}", flush=True)

    milestones: list[tuple[int, str]] = []
    if getattr(args, "save_milestones", ""):
        for tok in args.save_milestones.split(","):
            tok = tok.strip()
            if not tok:
                continue
            a_s, p_s = tok.split(":", 1)
            milestones.append((int(a_s), p_s))
        milestones.sort(key=lambda x: x[0])
        print(f"[mz-beam] milestones={milestones}", flush=True)
    milestones_done: set[int] = set()

    obs, _ = env.reset(np.zeros(B, dtype=np.int64))
    histories: list[list[np.ndarray]] = [[] for _ in range(B)]

    pf = 0
    prefix_acts_arr: np.ndarray | None = None
    if args.prefix_npy and Path(args.prefix_npy).is_file():
        arr_p = np.load(args.prefix_npy).astype(np.uint8)
        pf = min(int(args.prefix_frames), len(arr_p)) if args.prefix_frames > 0 else len(arr_p)
        if rep == 2 and (pf % 2) != 0:
            pf -= 1
            print(f"[mz-beam] aligned odd prefix_npy length -> even pf={pf} for exact 132Hz IVP parity", flush=True)
        prefix_acts_arr = canonicalize_132hz(arr_p[:pf].copy(), live_par)
    elif args.prefix_frames > 0:
        pf = min(int(args.prefix_frames), len(ref_actions))
        if rep == 2 and (pf % 2) != 0:
            pf -= 1
            print(f"[mz-beam] aligned odd prefix_frames -> even pf={pf} for exact 132Hz IVP parity", flush=True)
        prefix_acts_arr = ref_actions[:pf].copy()
    if pf > 0 and prefix_acts_arr is not None:
        env.set_episode_max_steps(40000)
        t_pos = 0
        while t_pos < pf:
            a_val = int(prefix_acts_arr[t_pos])
            run_end = t_pos + 1
            max_end = min(pf, t_pos + 16)
            while run_end < max_end and int(prefix_acts_arr[run_end]) == a_val:
                run_end += 1
            chunk = run_end - t_pos
            env.set_action_repeat(chunk)
            obs, _, _, _, info_p = env.step(np.full(B, a_val, dtype=np.uint8))
            t_pos = run_end
        cur_ref = info_p["ref_idx"].copy()
        cm_p = env.slot_beam_metrics()
        cur_active_best = int(cm_p["active_idx"][0])
        last_pct = 100.0 * float(cm_p["arc_len"][0]) / max(total_arc, 1.0)
        print(
            f"[mz-beam] replayed prefix[:{pf}] -> active={cur_active_best}/{total_active} prog={last_pct:.1f}% pk={int(popcount_u32(cm_p['collected_mask'])[0])}/15",
            flush=True,
        )
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)
    else:
        cur_ref = np.zeros(B, dtype=np.int32)
        cur_active_best = 0
        last_pct = 0.0

    is_incumbent = np.zeros(B, dtype=bool)
    if not args.prefix_npy:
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

    child_role = np.tile(np.arange(M, dtype=np.int32), K)
    _wact_fx = np.array([0, 0, 0, -1, 1, -1, 1, -1, 1], dtype=np.int8)
    _wact_fz = np.array([0, 1, -1, 0, 0, 1, 1, -1, -1], dtype=np.int8)
    _fxfz_to_wact = np.array([7, 3, 5, 2, 0, 1, 8, 4, 6], dtype=np.uint8)
    temp_map = np.array(
        [0.0, 0.0, 0.22, 0.50, 0.30, 0.70, 0.15, 0.0, 0.0, 0.0, 0.0, 0.0, 0.30, 0.30, 0.20, 0.25],
        dtype=np.float32,
    )
    temps_t = torch.from_numpy(temp_map[child_role % len(temp_map)]).to(device).unsqueeze(1).clamp(min=1e-4)

    use_m2 = ((child_role == 1) | (child_role == 4) | (child_role == 5)) if model2 is not None else np.zeros(B, dtype=bool)
    use_m3 = (child_role == 6) if model3 is not None else np.zeros(B, dtype=bool)
    greedy_roles = (child_role == 0) | ((child_role == 1) & (model2 is not None))
    greedy_roles_t = torch.from_numpy(greedy_roles).to(device)
    m1_idx = torch.from_numpy(np.where(~use_m2 & ~use_m3)[0]).to(device)
    m2_idx = torch.from_numpy(np.where(use_m2)[0]).to(device)
    m3_idx = torch.from_numpy(np.where(use_m3)[0]).to(device)

    t0 = time.perf_counter()
    total_sim_frames = 0
    it = 0
    active_zone = ""

    while True:
        it += 1
        if it > 2500:
            break
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)

        # K-only parent snapshot (clones ONLY K unique parents instead of all B=512 children -> 16x less clone time & RAM!)
        env.snapshot_slots(np.arange(0, B, M, dtype=np.int64))

        z = pick_zone(cur_active_best)
        z_name, model1 = pick_primary_model(cur_active_best)
        if z_name != active_zone:
            active_zone = z_name
            print(f"[mz-beam] >>> active={cur_active_best} -> ZONE {z_name.upper()} specialist active <<<", flush=True)
        model2 = pick_rf_model(cur_active_best)

        in_fine = args.fine_zones and (
            last_pct >= 80.0
            or (58.0 <= last_pct <= 74.0)
            or (44.0 <= last_pct <= 56.0)
            or (last_pct <= 36.0)
        )
        cs = max(1, args.fine_commit // rep) if in_fine else commit_steps

        b_start = rng.integers(0, max(1, cs - 1), size=B)
        b_hi = max(2, min(cs, 44 // rep + 1))
        b_len = rng.integers(min(max(1, 6 // rep), b_hi - 1), b_hi, size=B)
        b_end = np.minimum(cs, b_start + b_len)

        p1_start = rng.integers(0, max(1, cs // 3 + 1), size=B)
        p1_hi = max(2, min(cs // 2 + 1, 36 // rep + 1))
        p1_len = rng.integers(min(max(1, 8 // rep), p1_hi - 1), p1_hi, size=B)
        p1_end = np.minimum(cs, p1_start + p1_len)
        p2_hi = max(2, min(cs, 36 // rep + 1))
        p2_end = np.minimum(cs, p1_end + rng.integers(min(max(1, 8 // rep), p2_hi - 1), p2_hi, size=B))

        inc_pert_start = rng.integers(0, max(1, cs - 1), size=B)
        inc_pert_end = np.minimum(cs, inc_pert_start + rng.integers(1, max(2, 14 // rep + 1), size=B))
        inc_pert_act = rng.integers(1, 9, size=B, dtype=np.uint8)
        # Strictly even shifts preserve 132 Hz IVP force-sampling parity!
        ref_shift = rng.integers(-5, 6, size=B) * 2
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

            # Role 7: exact seed_tas (time-indexed on pinned incumbent; closed-loop PD264 tracker on non-incumbent parents!)
            r7 = child_role == 7
            act_np[r7] = ref_actions[np.clip(cur_ref[r7], 0, ref_len - 1)]
            r7_idx = np.where(r7)[0]
            if inc_slot >= 0:
                r7_idx = r7_idx[r7_idx != inc_slot]
            if len(r7_idx) > 0:
                dx7 = obs[r7_idx, 16] * 10.0
                dz7 = obs[r7_idx, 18] * 10.0
                d7 = np.hypot(dx7, dz7)
                need_pd = (d7 > 0.06) & (d7 < 1.8)
                if np.any(need_pd):
                    pi = r7_idx[need_pd]
                    dvx7 = obs[pi, 34] * 20.0
                    dvz7 = obs[pi, 36] * 20.0
                    # Pure Lateral-Only PD (zero longitudinal braking on +f faster relays!)
                    tx7 = obs[pi, 0] * 20.0
                    tz7 = obs[pi, 2] * 20.0
                    tn7 = np.hypot(tx7, tz7) + 1e-6
                    tx7 = tx7 / tn7
                    tz7 = tz7 / tn7
                    nx7 = -tz7
                    nz7 = tx7
                    u_lat7 = 1.0 * (dx7[need_pd] * nx7 + dz7[need_pd] * nz7) - 0.24 * (dvx7 * nx7 + dvz7 * nz7)
                    ux = u_lat7 * nx7
                    uz = u_lat7 * nz7
                    fx = _wact_fx[act_np[pi]].copy()
                    fz = _wact_fz[act_np[pi]].copy()
                    sx7 = np.where(ux > 0.14, 1, np.where(ux < -0.14, -1, 0)).astype(np.int8)
                    sz7 = np.where(uz > 0.14, 1, np.where(uz < -0.14, -1, 0)).astype(np.int8)
                    fx = np.clip(fx + sx7, -1, 1)
                    fz = np.clip(fz + sz7, -1, 1)
                    act_np[pi] = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
            if inc_slot >= 0:
                te = int(cur_elapsed[inc_slot]) + s * rep
                if te < ref_len:
                    act_np[inc_slot] = ref_actions[te]

            # Role 8: guide_tas (`HS01-4741.tas` or prior WR), overridden by fast donor `.npy` where close (<args.donor_dist)
            r8 = child_role == 8
            cr8 = np.clip(cur_ref[r8], 0, len(seed_to_guide) - 1)
            gi = seed_to_guide[cr8]
            act8 = guide_acts[np.clip(gi, 0, g_len - 1)].copy()
            if donor_acts is not None and seed_to_donor is not None and donor_dist is not None:
                cr_d = np.clip(cur_ref[r8], 0, len(seed_to_donor) - 1)
                use_d = donor_dist[cr_d] < args.donor_dist
                if np.any(use_d):
                    di = seed_to_donor[cr_d[use_d]]
                    act8[use_d] = donor_acts[np.clip(di, 0, d_len - 1)]
            act_np[r8] = act8

            # Role 9: Surgical micro-patch on seed_tas
            r9 = child_role == 9
            act_np[r9] = ref_actions[np.clip(cur_ref[r9], 0, ref_len - 1)]
            in9 = r9 & (s >= inc_pert_start) & (s < inc_pert_end)
            if np.any(in9):
                act_np[in9] = inc_pert_act[in9]

            # Role 10: SR01.tas injection on shared stretches (<args.sr_dist), else micro-patch on guide_tas!
            r10 = child_role == 10
            cr10 = np.clip(cur_ref[r10], 0, len(seed_to_guide) - 1)
            gi10 = seed_to_guide[cr10]
            act10 = guide_acts[np.clip(gi10, 0, g_len - 1)].copy()
            if sr_acts is not None and seed_to_sr is not None and sr_dist is not None:
                cr_sr = np.clip(cur_ref[r10], 0, len(seed_to_sr) - 1)
                use_sr = sr_dist[cr_sr] < args.sr_dist
                if np.any(use_sr):
                    sri = seed_to_sr[cr_sr[use_sr]]
                    act10[use_sr] = sr_acts[np.clip(sri, 0, sr_len - 1)]
            act_np[r10] = act10
            in10 = r10 & (s >= inc_pert_start) & (s < inc_pert_end) & (rng.random(B) < 0.5)
            if np.any(in10):
                act_np[in10] = inc_pert_act[in10]

            # Role 11: Phase-shifted seed_tas or guide_tas (+-1..8f edge timing shift!)
            r11 = child_role == 11
            r11_s = r11 & (~shift_use_guide)
            r11_g = r11 & shift_use_guide
            if np.any(r11_s):
                act_np[r11_s] = ref_actions[np.clip(cur_ref[r11_s] + ref_shift[r11_s], 0, ref_len - 1)]
            if np.any(r11_g):
                gi11 = seed_to_guide[np.clip(cur_ref[r11_g], 0, len(seed_to_guide) - 1)] + ref_shift[r11_g]
                act_np[r11_g] = guide_acts[np.clip(gi11, 0, g_len - 1)]

            # Role 12: 1-phase Macro-Cut burst (RL top-4)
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
            r13 = child_role == 13
            act_np[r13] = greedy_np[r13]
            in13_1 = r13 & (s >= p1_start) & (s < p1_end)
            in13_2 = r13 & (s >= p1_end) & (s < p2_end)
            if np.any(in13_1):
                act_np[in13_1] = burst_free1[in13_1]
            if np.any(in13_2):
                act_np[in13_2] = burst_free2[in13_2]

            # Role 14: Tangent straightening cut
            r14 = child_role == 14
            out14 = r14 & ((s < b_start) | (s >= b_end))
            act_np[out14] = greedy_np[out14]
            in14 = r14 & (s >= b_start) & (s < b_end)
            if np.any(in14):
                act_np[in14] = tangent_action_from_obs(obs[in14])

            # Role 15: Diagonal momentum sprint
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
                            f"  *** [MZ COMMIT FINISH it={it}] active={tot_f}f "
                            f"(vs seed: {tot_f-total_active:+d}f | vs 4741: {tot_f-23749:+d}f) [SAVED] ***",
                            flush=True,
                        )
            alive[alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc)] = False

        commit_obs = obs.copy()
        commit_ref = cur_ref.copy()
        commit_dist = info["dist_to_ref"].copy()
        cm = env.slot_beam_metrics()
        commit_active = cm["active_idx"].copy()
        commit_arc = cm["arc_len"].copy()
        commit_frames = cm["frames_elapsed"].copy()
        commit_pk = popcount_u32(cm["collected_mask"])

        if not np.any(alive):
            print(f"[mz-beam] all slots terminated at it={it}.", flush=True)
            break

        # ---- 2. Zone-Specialist Survival-Verified Lookahead ----
        use_fine_la = (
            args.fine_la_rep1
            and rep == 1
            and any(lo <= int(cur_active_best) <= hi for lo, hi in fine_la_zones)
        )
        eff_la_rep = 1 if use_fine_la else la_rep
        eff_la_steps = min(args.fine_la_frames, la_steps * la_rep) if use_fine_la else la_steps
        env.set_action_repeat(eff_la_rep)
        env.set_episode_max_steps(40000)
        la_alive = alive.copy()
        la_fin = np.zeros(B, dtype=bool)
        la_fin_frames = np.full(B, 10**9, dtype=np.int32)
        la_dist = commit_dist.copy().astype(np.float64)
        la_ref = commit_ref.copy()
        la_acts = np.zeros((eff_la_steps, B), dtype=np.uint8) if eff_la_steps > 0 else None
        la_rl_cached = np.zeros(B, dtype=np.uint8)
        la_rl_valid = np.zeros(B, dtype=bool)
        _wact_fx = np.array([0, 0, 0, -1, 1, -1, 1, -1, 1], dtype=np.int8)
        _wact_fz = np.array([0, 1, -1, 0, 0, 1, 1, -1, -1], dtype=np.int8)
        # Index (fx+1)*3 + (fz+1) -> world action 0..8
        _fxfz_to_wact = np.array([7, 3, 5, 2, 0, 1, 8, 4, 6], dtype=np.uint8)
        la_locked = la_dist <= (args.tier3_ref_dist * 0.45)

        for s in range(eff_la_steps):
            if not np.any(la_alive):
                break
            la_f_est = int(cur_active_best) + s * eff_la_rep
            _, la_step_model = pick_primary_model(la_f_est)
            la_rf_model = pick_rf_model(la_f_est)
            with torch.inference_mode():
                if args.la_rf_mode == "pd264":
                    # Zero-Lag 264 Hz Lateral-PD Reference-Tracking Lookahead:
                    #   d < 2.2u -> exact 264 Hz ref_actions[la_ref] + pure cross-track lateral PD
                    #               (0.00f lag on WR AND 0.00f RL cliff for faster off-line cuts!)
                    #   d >= 2.2u -> Zero-KL RF / Laser fallback for large macro deviations
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    pd_mask = la_alive & (la_dist < 2.2) & (la_dist > 0.08)
                    if np.any(pd_mask):
                        pi = np.where(pd_mask)[0]
                        dx = obs[pi, 16] * 10.0
                        dz = obs[pi, 18] * 10.0
                        dvx = obs[pi, 34] * 20.0
                        dvz = obs[pi, 36] * 20.0
                        rvx = obs[pi, 31] * 20.0
                        rvz = obs[pi, 33] * 20.0
                        rspd = np.hypot(rvx, rvz)
                        good_t = rspd > 1.0
                        tx = np.where(good_t, rvx / np.maximum(rspd, 1e-3), 1.0)
                        tz = np.where(good_t, rvz / np.maximum(rspd, 1e-3), 0.0)
                        nx = -tz
                        nz = tx
                        ux = dx - 0.14 * dvx
                        uz = dz - 0.14 * dvz
                        u_lat = ux * nx + uz * nz
                        ux_l = np.where(good_t, u_lat * nx, ux)
                        uz_l = np.where(good_t, u_lat * nz, uz)
                        fx = _wact_fx[act_la[pi]].copy()
                        fz = _wact_fz[act_la[pi]].copy()
                        ov_x = np.abs(ux_l) > 0.22
                        ov_z = np.abs(uz_l) > 0.22
                        fx[ov_x] = np.where(ux_l[ov_x] > 0.0, 1, -1)
                        fz[ov_z] = np.where(uz_l[ov_z] > 0.0, 1, -1)
                        act_la[pi] = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
                    need_rf = la_alive & (la_dist >= 2.2)
                    la_rl_valid[~need_rf] = False
                    if np.any(need_rf):
                        hold_odd = (eff_la_rep == 1) and (s % 2 == 1)
                        if hold_odd:
                            use_c = need_rf & la_rl_valid
                            act_la[use_c] = la_rl_cached[use_c]
                            need_rf_eval = need_rf & ~la_rl_valid
                        else:
                            need_rf_eval = need_rf
                        if np.any(need_rf_eval):
                            ri = np.where(need_rf_eval)[0]
                            m_use = la_rf_model if la_rf_model is not None else la_step_model
                            a_r = m_use.act_greedy(
                                torch.from_numpy(obs[ri]).to(device, non_blocking=True)
                            ).to(torch.uint8).cpu().numpy()
                            act_la[ri] = a_r
                            la_rl_cached[ri] = a_r
                            la_rl_valid[ri] = True
                elif args.la_rf_mode == "bridge_lock":
                    # 132 Hz Phase-Aligned Zero-Lag Bridge-Lock Lookahead:
                    #   d <= 0.03u (release 0.06u) -> pure 0.00f-lag canon_ref[la_ref]
                    #   0.03u < d < tier3_ref_dist -> PD264 (kd=0.26, th=0.06) steering onto WR line (0.0f neural lag!)
                    #   tier3_ref_dist <= d < 1.8u -> Native-132 Hz Razor specialist
                    #   d >= 1.8u -> RF macro specialist
                    la_locked = np.where(la_locked, la_dist <= 0.06, la_dist <= 0.03)
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    pd_m = la_alive & (~la_locked) & (la_dist < args.tier3_ref_dist)
                    if np.any(pd_m):
                        pi = np.where(pd_m)[0]
                        dx = obs[pi, 16] * 10.0
                        dz = obs[pi, 18] * 10.0
                        ux = dx - 0.26 * (obs[pi, 34] * 20.0)
                        uz = dz - 0.26 * (obs[pi, 36] * 20.0)
                        fx = _wact_fx[act_la[pi]].copy()
                        fz = _wact_fz[act_la[pi]].copy()
                        ov_x = np.abs(ux) > 0.06
                        ov_z = np.abs(uz) > 0.06
                        fx[ov_x] = np.where(ux[ov_x] > 0.0, 1, -1)
                        fz[ov_z] = np.where(uz[ov_z] > 0.0, 1, -1)
                        act_la[pi] = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
                    need_las = la_alive & (~la_locked) & (la_dist >= args.tier3_ref_dist) & (la_dist < 1.8)
                    need_rf = la_alive & (~la_locked) & (la_dist >= 1.8)
                    if np.any(need_las):
                        li = np.where(need_las)[0]
                        act_la[li] = (
                            la_step_model.act_greedy(torch.from_numpy(obs[li]).to(device, non_blocking=True))
                            .to(torch.uint8)
                            .cpu()
                            .numpy()
                        )
                    if np.any(need_rf):
                        ri = np.where(need_rf)[0]
                        m_use = la_rf_model if la_rf_model is not None else la_step_model
                        act_la[ri] = (
                            m_use.act_greedy(torch.from_numpy(obs[ri]).to(device, non_blocking=True))
                            .to(torch.uint8)
                            .cpu()
                            .numpy()
                        )
                elif args.la_rf_mode == "spatial_lock":
                    # Native-264 Hz Zero-Lag Hysteresis Spatial-Lock Lookahead (NO chattering!):
                    #   Lock onto exact 0.00f-lag ref_actions[la_ref] when d <= 0.45 * tier3_ref_dist;
                    #   stay locked while d <= tier3_ref_dist; otherwise run native-264 Hz laser specialist!
                    la_locked = np.where(
                        la_locked,
                        la_dist <= args.tier3_ref_dist,
                        la_dist <= (args.tier3_ref_dist * 0.45),
                    )
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    need_las = la_alive & (~la_locked)
                    if np.any(need_las):
                        li = np.where(need_las)[0]
                        act_la[li] = (
                            la_step_model.act_greedy(torch.from_numpy(obs[li]).to(device, non_blocking=True))
                            .to(torch.uint8)
                            .cpu()
                            .numpy()
                        )
                elif args.la_rf_mode == "spatial_lock_rf":
                    # Zero-Lag Hysteresis Spatial-Lock + Zero-KL RF Macro Continuation:
                    #   d <= tier3_ref_dist (hysteresis) -> exact 0.00f-lag ref_actions[la_ref]
                    #   tier3_ref_dist < d < 1.8         -> native-132Hz Razor specialist
                    #   d >= 1.8                         -> Zero-KL RF macro specialist (doesn't yank macro cuts back!)
                    la_locked = np.where(
                        la_locked,
                        la_dist <= args.tier3_ref_dist,
                        la_dist <= (args.tier3_ref_dist * 0.45),
                    )
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    need_las = la_alive & (~la_locked) & (la_dist < 1.8)
                    need_rf = la_alive & (~la_locked) & (la_dist >= 1.8)
                    if np.any(need_las):
                        li = np.where(need_las)[0]
                        act_la[li] = (
                            la_step_model.act_greedy(torch.from_numpy(obs[li]).to(device, non_blocking=True))
                            .to(torch.uint8)
                            .cpu()
                            .numpy()
                        )
                    if np.any(need_rf):
                        ri = np.where(need_rf)[0]
                        m_use = la_rf_model if la_rf_model is not None else la_step_model
                        act_la[ri] = (
                            m_use.act_greedy(torch.from_numpy(obs[ri]).to(device, non_blocking=True))
                            .to(torch.uint8)
                            .cpu()
                            .numpy()
                        )
                elif args.la_rf_mode == "tier3":
                    # 3-Tier Zero-Noise 264 Hz Closed-Loop Lookahead:
                    #   d < tier3_ref_dist  -> exact spatially-aligned 264 Hz ref_actions[la_ref] (0.0f error on WR!)
                    #   tier3_ref_dist <= d < 1.8 -> Laser PPO specialist (held 2f at rep=1 to match 132 Hz training!)
                    #   d >= 1.8 -> Zero-KL RF macro specialist (held 2f at rep=1!)
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    need_las = la_alive & (la_dist >= args.tier3_ref_dist) & (la_dist < 1.8)
                    need_rf = la_alive & (la_dist >= 1.8)
                    on_ref = la_alive & (la_dist < args.tier3_ref_dist)
                    la_rl_valid[on_ref] = False
                    hold_odd = (eff_la_rep == 1) and (s % 2 == 1)
                    if np.any(need_las):
                        if hold_odd:
                            use_c = need_las & la_rl_valid
                            act_la[use_c] = la_rl_cached[use_c]
                            need_las_eval = need_las & ~la_rl_valid
                        else:
                            need_las_eval = need_las
                        if np.any(need_las_eval):
                            li = np.where(need_las_eval)[0]
                            a_l = la_step_model.act_greedy(
                                torch.from_numpy(obs[li]).to(device, non_blocking=True)
                            ).to(torch.uint8).cpu().numpy()
                            act_la[li] = a_l
                            la_rl_cached[li] = a_l
                            la_rl_valid[li] = True
                    if np.any(need_rf):
                        if hold_odd:
                            use_c = need_rf & la_rl_valid
                            act_la[use_c] = la_rl_cached[use_c]
                            need_rf_eval = need_rf & ~la_rl_valid
                        else:
                            need_rf_eval = need_rf
                        if np.any(need_rf_eval):
                            ri = np.where(need_rf_eval)[0]
                            m_use = la_rf_model if la_rf_model is not None else la_step_model
                            a_r = m_use.act_greedy(
                                torch.from_numpy(obs[ri]).to(device, non_blocking=True)
                            ).to(torch.uint8).cpu().numpy()
                            act_la[ri] = a_r
                            la_rl_cached[ri] = a_r
                            la_rl_valid[ri] = True
                elif args.la_rf_mode == "rf" and la_rf_model is not None:
                    obs_la_t = torch.from_numpy(obs).to(device, non_blocking=True)
                    act_la = la_rf_model.act_greedy(obs_la_t).to(torch.uint8).cpu().numpy()
                elif args.la_rf_mode == "hybrid" and la_rf_model is not None:
                    obs_la_t = torch.from_numpy(obs).to(device, non_blocking=True)
                    act_la = la_step_model.act_greedy(obs_la_t).to(torch.uint8).cpu().numpy()
                    # Slots off the seed line (>1.5u) get Zero-KL Reference-Free lookahead so they are NOT yanked back!
                    off_mask = la_alive & (la_dist > 1.5)
                    if np.any(off_mask):
                        oi = torch.from_numpy(np.where(off_mask)[0]).to(device)
                        act_la[off_mask] = la_rf_model.act_greedy(obs_la_t[oi]).to(torch.uint8).cpu().numpy()
                elif args.la_rf_mode == "fair_pd":
                    # Fair Zero-Lag Lateral-Only PD + Laser + RF Lookahead (ZERO longitudinal braking, ZERO -7f neural bleed!):
                    #   d < 0.75u       -> spatially-aligned ref_actions[la_ref] + Lateral-Only PD (th=0.14, 0.00f bleed, equal for ALL slots!)
                    #   0.75u <= d < 1.8u -> 100%-surv Laser specialist (smooth corner recovery)
                    #   d >= 1.8u       -> Zero-KL RF Macro specialist (never yanks macro cuts back!)
                    act_la = ref_actions[np.clip(la_ref, 0, ref_len - 1)].copy()
                    pd_m = la_alive & (la_dist < 0.75) & (la_dist > 0.05)
                    if np.any(pd_m):
                        si = np.where(pd_m)[0]
                        a_sh = act_la[si]
                        dx = obs[si, 16] * 10.0
                        dz = obs[si, 18] * 10.0
                        vex = obs[si, 34] * 20.0
                        vez = obs[si, 36] * 20.0
                        tx = obs[si, 0] * 20.0
                        tz = obs[si, 2] * 20.0
                        tn = np.hypot(tx, tz) + 1e-6
                        tx /= tn
                        tz /= tn
                        nx = -tz
                        nz = tx
                        u_lat = 1.2 * (dx * nx + dz * nz) - 0.25 * (vex * nx + vez * nz)
                        ux = u_lat * nx
                        uz = u_lat * nz
                        fx = _wact_fx[a_sh].copy()
                        fz = _wact_fz[a_sh].copy()
                        sx = np.where(ux > 0.14, 1, np.where(ux < -0.14, -1, 0)).astype(np.int8)
                        sz = np.where(uz > 0.14, 1, np.where(uz < -0.14, -1, 0)).astype(np.int8)
                        fx = np.clip(fx + sx, -1, 1)
                        fz = np.clip(fz + sz, -1, 1)
                        act_la[si] = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
                    need_las = la_alive & (la_dist >= 0.75) & (la_dist < 1.8)
                    need_rf = la_alive & (la_dist >= 1.8)
                    if np.any(need_las):
                        li = np.where(need_las)[0]
                        act_la[li] = la_step_model.act_greedy(
                            torch.from_numpy(obs[li]).to(device, non_blocking=True)
                        ).to(torch.uint8).cpu().numpy()
                    if np.any(need_rf):
                        ri = np.where(need_rf)[0]
                        m_use = la_rf_model if la_rf_model is not None else la_step_model
                        act_la[ri] = m_use.act_greedy(
                            torch.from_numpy(obs[ri]).to(device, non_blocking=True)
                        ).to(torch.uint8).cpu().numpy()
                elif args.la_rf_mode == "fair_hybrid":
                    # Level-playing-field lookahead ALL THE WAY to the Airship!
                    # Never give inc_slot a secret 0.00f-lag ref-lock advantage at 22,500 (which killed +4f lineages!).
                    obs_la_t = torch.from_numpy(obs).to(device, non_blocking=True)
                    act_la = la_step_model.act_greedy(obs_la_t).to(torch.uint8).cpu().numpy()
                    if la_rf_model is not None:
                        off_mask = la_alive & (la_dist > 1.5)
                        if np.any(off_mask):
                            oi = torch.from_numpy(np.where(off_mask)[0]).to(device)
                            act_la[off_mask] = la_rf_model.act_greedy(obs_la_t[oi]).to(torch.uint8).cpu().numpy()
                    # On the final Airship sprint (la_ref >= airship_exact_from) AND any user-specified
                    # --exact-ref-windows (lo:hi:dist), apply zero-lag spatially-aligned ref_actions[la_ref]
                    # + Lateral-Only PD EQUALLY to ALL on-track slots so +2f..+12f lineages don't bleed lag!
                    ship_m = np.zeros(B, dtype=bool)
                    if args.airship_exact_from > 0:
                        ship_m |= la_alive & (la_ref >= args.airship_exact_from) & (la_dist < 2.5)
                    for w_lo, w_hi, w_d in exact_ref_windows:
                        ship_m |= la_alive & (la_ref >= w_lo) & (la_ref <= w_hi) & (la_dist < w_d)
                    if np.any(ship_m):
                        si = np.where(ship_m)[0]
                        a_sh = ref_actions[np.clip(la_ref[si], 0, ref_len - 1)].copy()
                        dx = obs[si, 16] * 10.0
                        dz = obs[si, 18] * 10.0
                        vex = obs[si, 34] * 20.0
                        vez = obs[si, 36] * 20.0
                        tx = obs[si, 0] * 20.0
                        tz = obs[si, 2] * 20.0
                        tn = np.hypot(tx, tz) + 1e-6
                        tx /= tn
                        tz /= tn
                        nx = -tz
                        nz = tx
                        u_lat = 0.70 * (dx * nx + dz * nz) - 0.20 * (vex * nx + vez * nz)
                        ux = u_lat * nx
                        uz = u_lat * nz
                        fx = _wact_fx[a_sh].copy()
                        fz = _wact_fz[a_sh].copy()
                        # True zero-brake lateral nudge: step fx/fz by at most +-1 (e.g. +1 -> 0, NEVER +1 -> -1 reverse brake!)
                        sx = np.where(ux > 0.14, 1, np.where(ux < -0.14, -1, 0)).astype(np.int8)
                        sz = np.where(uz > 0.14, 1, np.where(uz < -0.14, -1, 0)).astype(np.int8)
                        fx = np.clip(fx + sx, -1, 1)
                        fz = np.clip(fz + sz, -1, 1)
                        act_la[si] = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
                else:
                    obs_la_t = torch.from_numpy(obs).to(device, non_blocking=True)
                    act_la = la_step_model.act_greedy(obs_la_t).to(torch.uint8).cpu().numpy()
            la_acts[s] = act_la
            obs, _, term, trunc, info = env.step(act_la)
            total_sim_frames += int(info["frames_executed"].sum())
            la_dist[la_alive] = info["dist_to_ref"][la_alive]
            la_ref[la_alive] = info["ref_idx"][la_alive]

            newly_fin = la_alive & info["finished"]
            if np.any(newly_fin):
                la_f_now = env.slot_beam_metrics()["frames_elapsed"]
                for i in np.where(newly_fin)[0]:
                    la_fin[i] = True
                    la_alive[i] = False
                    la_tail = la_acts[: s + 1, i]
                    if eff_la_rep != rep:
                        la_tail = np.repeat(la_tail, eff_la_rep // rep)
                    full_seq = np.concatenate(histories[i] + [chunk_acts[:, i], la_tail])
                    tot_f = int(la_f_now[i])
                    la_fin_frames[i] = tot_f
                    if tot_f < best_finished_frames:
                        best_finished_frames = tot_f
                        best_finished_actions = full_seq.copy()
                        save_best(best_finished_actions)
                        print(
                            f"  *** [MZ LA FINISH it={it}] active={tot_f}f "
                            f"(vs seed: {tot_f-total_active:+d}f | vs 4741: {tot_f-23749:+d}f) [SAVED] ***",
                            flush=True,
                        )
            abyss = (obs[:, 8] < -0.5) & (obs[:, 50] == 0.0) & (obs[:, 1] < -0.3)
            la_alive[la_alive & (info["dead"] | info["missed_pickup"] | info["off_track"] | trunc | abyss)] = False

        la_m = env.slot_beam_metrics()
        la_active = la_m["active_idx"].astype(np.float64)
        la_frames = la_m["frames_elapsed"].astype(np.float64)
        la_darc_pk = obs[:, 41].astype(np.float64)
        all_pk_done = la_m["collected_mask"] == all_pk_bitmask
        la_v_along = obs[:, 12].astype(np.float64) * 20.0

        scores = np.full(B, -1e12, dtype=np.float64)
        vel_scores = np.full(B, -1e12, dtype=np.float64)
        lead_scores = np.full(B, -1e12, dtype=np.float64)
        for i in range(B):
            if not alive[i]:
                continue
            cur_ah = float(commit_active[i]) - float(commit_frames[i])
            if la_fin[i]:
                scores[i] = 1e7 - float(la_fin_frames[i])
                vel_scores[i] = scores[i]
                # Keep Lead Sanctuary honest near the Airship: never let a +0f la_fin clone
                # overwrite +3f..+6f lineages on lead_scores before they reach the Airship!
                lead_scores[i] = cur_ah + 2.0 + 0.12 * la_v_along[i]
            elif la_alive[i]:
                past_pk_pen = 800.0 if ((not all_pk_done[i]) and la_darc_pk[i] < -0.04) else 0.0
                dist_pen = 12.0 * max(0.0, la_dist[i] - args.dist_pen_start)
                # Cap sudden single-lookahead projection jumps (e.g. U-turn skip glitch at Point11)
                la_ah_i = la_active[i] - la_frames[i]
                eff_la_active = la_frames[i] + min(la_ah_i, cur_ah + args.la_gain_cap)
                base = eff_la_active - past_pk_pen - dist_pen
                scores[i] = base + args.vel_weight * la_v_along[i]
                if args.sifo_mode:
                    # Slow-In, Fast-Out (SIFO) mode: actively protect branches that sacrifice -10f..-30f
                    # at a turnaround (Point01/Point11/Point05/Life03) to explode +15f..+35f ahead 1280f later!
                    vel_scores[i] = base + (args.vel_weight + 4.5) * la_v_along[i]
                    if past_pk_pen == 0.0 and la_dist[i] <= max(8.0, args.dist_pen_start + 2.0):
                        lead_scores[i] = la_ah_i + 0.20 * la_v_along[i]
                else:
                    # Second Pareto axis protects high-speed AND high-current-lead on-track lineages!
                    on_track_bonus = (1.50 * cur_ah) if la_dist[i] <= max(4.5, args.dist_pen_start) else 0.0
                    vel_scores[i] = base + (args.vel_weight + 3.5) * la_v_along[i] + on_track_bonus
                    # Third Pareto axis (Lead Sanctuary): strictly preserves highest cur_ah surviving lineages
                    # even when greedy lookahead briefly dips at sharp hairpins (PaperBall / Point05)!
                    if past_pk_pen == 0.0 and la_dist[i] <= max(6.5, args.dist_pen_start + 1.0):
                        lead_scores[i] = cur_ah + 0.12 * la_v_along[i] - 0.10 * max(0.0, -la_ah_i)
            else:
                scores[i] = -1e5 + float(commit_active[i]) + 0.5 * la_active[i]
                vel_scores[i] = scores[i]

        pin_this_iter = inc_slot
        if (
            pin_this_iter >= 0
            and getattr(args, "unpin_incumbent_after", 0) > 0
            and cur_active_best >= args.unpin_incumbent_after
        ):
            la_ok_now = la_alive | la_fin
            if np.any(la_ok_now & ((commit_active - commit_frames) >= 2)):
                pin_this_iter = -1
                if np.any(is_incumbent):
                    print(
                        f"[mz-beam] >>> UNPINNED wr incumbent at active={cur_active_best} (lead>=+2f secured!) <<<",
                        flush=True,
                    )

        winners = select_pareto_topk(
            scores, vel_scores, alive, commit_obs, commit_arc, commit_pk, K, M,
            max_per_parent=args.max_per_parent, pinned_idx=pin_this_iter, lead_scores=lead_scores,
        )

        new_hist: list[list[np.ndarray]] = []
        new_inc = np.zeros(B, dtype=bool)
        for wp, w in enumerate(winners):
            wi = int(w)
            hw = histories[wi] + [chunk_acts[:, wi].copy()]
            is_i = (pin_this_iter >= 0) and (wi == pin_this_iter)
            for mi in range(M):
                new_hist.append(hw)
                if is_i:
                    new_inc[wp * M + mi] = True
        histories = new_hist
        is_incumbent = new_inc

        # Restore K parent snapshots and deterministically replay the cs winning commit steps
        env.set_action_repeat(rep)
        env.set_episode_max_steps(40000)
        parent_bank = np.repeat(winners // M, M).astype(np.int64)
        env.restore_from_bank(parent_bank)
        win_chunk = np.repeat(chunk_acts[:, winners], M, axis=1)
        for s_r in range(cs):
            obs, _, _, _, info_r = env.step(np.ascontiguousarray(win_chunk[s_r]))
            total_sim_frames += int(info_r["frames_executed"].sum())
        cur_ref = info_r["ref_idx"].copy()
        cur_elapsed = np.repeat(commit_frames[winners], M).astype(np.int32)

        best_w = int(winners[int(np.argmax(scores[winners]))])
        cur_active_best = int(commit_active[best_w])
        last_pct = 100.0 * float(commit_arc[best_w]) / max(total_arc, 1.0)

        if it == 1 or it % 10 == 0:
            dt = time.perf_counter() - t0
            fps = total_sim_frames / max(dt, 1e-6)
            best_ah = int(commit_active[best_w]) - int(commit_frames[best_w])
            la_ok = la_alive | la_fin
            ok_max = int(np.max(commit_active[la_ok] - commit_frames[la_ok])) if np.any(la_ok) else best_ah
            la_ah = (int(total_active) - int(la_fin_frames[best_w])) if la_fin[best_w] else (int(la_active[best_w]) - int(la_m["frames_elapsed"][best_w]))
            print(
                f"[mz({active_zone}) it={it:3d}] t={commit_frames[best_w]:5d}f | prog={last_pct:5.1f}% pk={int(commit_pk[best_w]):2d}/15 "
                f"act={commit_active[best_w]:5d}/{total_active} ah={best_ah:+4d}f (la_ah={la_ah:+4d}f ok_max={ok_max:+4d}f) | "
                f"alive={alive.sum():3d}/{B} la_ok={la_ok.sum():3d} | best_fin={best_finished_frames if best_finished_frames < 10**9 else -1} | "
                f"{fps:,.0f} fps ({dt:.1f}s)",
                flush=True,
            )

        if best_finished_frames < 10**9 and int(commit_frames[best_w]) >= best_finished_frames + 48:
            break

        for ms_act, ms_path in milestones:
            if ms_act not in milestones_done and cur_active_best >= ms_act:
                milestones_done.add(ms_act)
                la_ok_w = (la_alive[winners] | la_fin[winners])
                tight_ok_w = la_ok_w & (la_dist[winners] <= 3.5)
                cand_pos = np.where(tight_ok_w)[0] if np.any(tight_ok_w) else (
                    np.where(la_ok_w)[0] if np.any(la_ok_w) else np.arange(len(winners))
                )
                pick_metric = lead_scores[winners[cand_pos]]
                if np.all(pick_metric <= -1e11):
                    pick_metric = scores[winners[cand_pos]]
                best_wp = int(cand_pos[int(np.argmax(pick_metric))])
                best_ms_w = int(winners[best_wp])
                ms_acts = np.concatenate(histories[best_wp * M])
                ms_r1 = np.repeat(ms_acts, rep) if rep > 1 else ms_acts
                if prefix_acts_arr is not None:
                    ms_full = np.ascontiguousarray(np.concatenate([prefix_acts_arr, ms_r1]), dtype=np.uint8)
                else:
                    ms_full = np.ascontiguousarray(ms_r1, dtype=np.uint8)
                Path(ms_path).parent.mkdir(parents=True, exist_ok=True)
                np.save(ms_path, ms_full)
                ms_ah = int(commit_active[best_ms_w]) - int(commit_frames[best_ms_w])
                ms_la_ah = int(la_active[best_ms_w]) - int(la_m["frames_elapsed"][best_ms_w])
                print(
                    f"[MZ-MILESTONE SAVED] {ms_path} len={len(ms_full)}f | "
                    f"active={int(commit_active[best_ms_w])}/{total_active} ah={ms_ah:+d}f (la_ah={ms_la_ah:+d}f d={la_dist[best_ms_w]:.2f}u) "
                    f"pk={int(commit_pk[best_ms_w])}/15",
                    flush=True,
                )

        if args.stop_active > 0 and cur_active_best >= args.stop_active:
            # Pick best on-track surviving beam winner (wp = index into winners, so histories[wp*M] is its exact sequence!)
            la_ok_w = (la_alive[winners] | la_fin[winners])
            tight_ok_w = la_ok_w & (la_dist[winners] <= 3.5)
            cand_pos = np.where(tight_ok_w)[0] if np.any(tight_ok_w) else (
                np.where(la_ok_w)[0] if np.any(la_ok_w) else np.arange(len(winners))
            )
            if args.stop_pick == "lead":
                pick_metric = lead_scores[winners[cand_pos]]
                if np.all(pick_metric <= -1e11):
                    pick_metric = scores[winners[cand_pos]]
            else:
                pick_metric = scores[winners[cand_pos]]
            best_wp = int(cand_pos[int(np.argmax(pick_metric))])
            best_relay_w = int(winners[best_wp])
            relay_acts = np.concatenate(histories[best_wp * M])
            tail_r1 = np.repeat(relay_acts, rep) if rep > 1 else relay_acts
            if prefix_acts_arr is not None:
                full_r1 = np.ascontiguousarray(np.concatenate([prefix_acts_arr, tail_r1]), dtype=np.uint8)
            else:
                full_r1 = np.ascontiguousarray(tail_r1, dtype=np.uint8)
            if args.save_prefix_npy:
                Path(args.save_prefix_npy).parent.mkdir(parents=True, exist_ok=True)
                np.save(args.save_prefix_npy, full_r1)
            r_ah = int(commit_active[best_relay_w]) - int(commit_frames[best_relay_w])
            r_la_ah = int(la_active[best_relay_w]) - int(la_m["frames_elapsed"][best_relay_w])
            print(
                f"[MZ-RELAY SAVED] {args.save_prefix_npy} len={len(full_r1)}f | "
                f"active={int(commit_active[best_relay_w])}/{total_active} ah={r_ah:+d}f (la_ah={r_la_ah:+d}f d={la_dist[best_relay_w]:.2f}u) "
                f"pk={int(commit_pk[best_relay_w])}/15",
                flush=True,
            )
            env.clear_beam_bank()
            return

    env.clear_beam_bank()
    elapsed = time.perf_counter() - t0
    print(f"[mz-beam] done in {elapsed:.1f}s ({total_sim_frames:,}f, {total_sim_frames/elapsed:,.0f} fps)", flush=True)
    if best_finished_actions is None:
        print("[mz-beam] ERROR: No finished trajectory found!", flush=True)
        sys.exit(1)

    save_best(best_finished_actions)
    rep_inst = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=True)
    af = int(rep_inst["finish"]) - env.ref_counter_active_frame
    print(
        f"[MZ-BEAM VERIFIED] {out_path}\n"
        f"  finish={rep_inst['finish']} (active={af}f | vs seed: {af-total_active:+d}f | vs 4741: {af-23749:+d}f)\n"
        f"  score={rep_inst['score']} sr_ms={rep_inst['sr_ms']:.3f} L={rep_inst['lives']} E={rep_inst['energy']} cp={rep_inst['checkpoints']}",
        flush=True,
    )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ckpt", type=str, default="rl/checkpoints/ppo_wr384_full/final.pt")
    ap.add_argument("--z1-ckpt", type=str, default="")
    ap.add_argument("--z2-ckpt", type=str, default="rl/checkpoints/ppo_spec_z2/best.pt")
    ap.add_argument("--z3-ckpt", type=str, default="rl/checkpoints/ppo_spec_z3_384/best.pt")
    ap.add_argument("--z4-ckpt", type=str, default="rl/checkpoints/ppo_spec_z4/best.pt")
    ap.add_argument("--laser-zones", nargs="*", default=[], help="Optional fine sub-zones lo:hi:ckpt_path")
    ap.add_argument("--rf-zones", nargs="*", default=[], help="Optional fine RF macro sub-zones lo:hi:ckpt_path")
    ap.add_argument("--ckpt2", type=str, default="rl/checkpoints/ppo_rf384_speed_r2/best.pt")
    ap.add_argument("--rf-z1-ckpt", type=str, default="")
    ap.add_argument("--rf-z2-ckpt", type=str, default="")
    ap.add_argument("--rf-z3-ckpt", type=str, default="")
    ap.add_argument("--rf-z4-ckpt", type=str, default="")
    ap.add_argument("--ckpt3", type=str, default="rl/checkpoints/ppo_r1_wr/best.pt")
    ap.add_argument("--seed-tas", type=str, default="rl/checkpoints/dual_beam_wr_r1.tas")
    ap.add_argument("--guide-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--donor-npy", type=str, default="", help="Optional fast partial `.npy` donor injected into Role 8 where <donor_dist")
    ap.add_argument("--donor-dist", type=float, default=8.0, help="Max spatial distance (u) for Role 8 donor injection")
    ap.add_argument("--sr-tas", type=str, default="results/tas-search/level01/SR01.tas")
    ap.add_argument("--sr-dist", type=float, default=10.0, help="Max spatial distance (u) for Role 10 SR01 injection")
    ap.add_argument("--out-tas", type=str, default="rl/checkpoints/mz_beam_wr.tas")
    ap.add_argument("--num-envs", type=int, default=512)
    ap.add_argument("--beam-width", type=int, default=32)
    ap.add_argument("--threads", type=int, default=8)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--lookahead-repeat", type=int, default=2)
    ap.add_argument("--commit-frames", type=int, default=64)
    ap.add_argument("--fine-commit", type=int, default=32)
    ap.add_argument("--lookahead-frames", type=int, default=768)
    ap.add_argument("--prefix-frames", type=int, default=0)
    ap.add_argument("--prefix-npy", type=str, default="")
    ap.add_argument("--stop-active", type=int, default=0, help="Stop & save best relay prefix .npy upon reaching this active_idx")
    ap.add_argument("--save-prefix-npy", type=str, default="", help="Output .npy path for --stop-active relay checkpoint")
    ap.add_argument("--save-milestones", type=str, default="", help="Comma-separated active:path milestones to save on the fly without stopping")
    ap.add_argument("--unpin-incumbent-after", type=int, default=0, help="Release pinned wr incumbent once active>=this and a surviving lead>=+2f exists")
    ap.add_argument("--off-track-limit", type=float, default=26.0)
    ap.add_argument("--macro-forward-win", type=int, default=0)
    ap.add_argument("--pickup-slack", type=float, default=22.0)
    ap.add_argument("--dist-pen-start", type=float, default=6.0, help="Distance (u) before lookahead dist_pen begins")
    ap.add_argument("--la-gain-cap", type=float, default=14.0, help="Max lookahead ah jump over cur_ah (raise to 60 for SIFO)")
    ap.add_argument("--sifo-mode", action="store_true", default=False, help="Slow-In Fast-Out mode: rank Pareto axes on long-horizon la_ah + speed instead of cur_ah")
    ap.add_argument("--vel-weight", type=float, default=0.35)
    ap.add_argument("--max-per-parent", type=int, default=2)
    ap.add_argument("--pin-incumbent", action=argparse.BooleanOptionalAction, default=True)
    ap.add_argument("--la-rf-mode", choices=("none", "rf", "hybrid", "fair_hybrid", "fair_pd", "tier3", "pd264", "spatial_lock", "spatial_lock_rf", "bridge_lock"), default="none", help="Lookahead policy mode (none|rf|hybrid|fair_hybrid|fair_pd|tier3|pd264|spatial_lock|spatial_lock_rf|bridge_lock)")
    ap.add_argument("--airship-exact-from", type=int, default=22200, help="In fair_hybrid, switch on-track (d<1.2u) lookahead to zero-lag Lateral-PD ref_actions from this active_idx (0=disable)")
    ap.add_argument("--exact-ref-windows", type=str, default="", help="Comma-separated lo:hi:dist windows for zero-lag Lateral-PD ref_actions in fair_hybrid (e.g. 15600:16700:0.45)")
    ap.add_argument("--tier3-ref-dist", type=float, default=0.35, help="Distance threshold (u) for exact ref[cur_ref] in tier3 lookahead")
    ap.add_argument("--stop-pick", choices=("score", "lead"), default="score", help="Winner criterion for --stop-active relay save")
    ap.add_argument("--fine-zones", action="store_true", default=True)
    ap.add_argument("--fine-la-rep1", action="store_true", default=False, help="Use 264 Hz lookahead on critical hairpin zones")
    ap.add_argument("--fine-la-zones", nargs="*", default=[], help="Optional active_idx lo:hi ranges for --fine-la-rep1")
    ap.add_argument("--fine-la-frames", type=int, default=880, help="Lookahead frames when --fine-la-rep1 is active")
    ap.add_argument("--seed", type=int, default=8101)
    args = ap.parse_args()
    run_multi_zone_beam(args)


if __name__ == "__main__":
    main()
