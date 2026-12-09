#!/usr/bin/env python3
"""Surgical Single-Zone 264 Hz BC + Perturbation-Recovery Fine-Tuner.

Locks an existing zone specialist (e.g. `z3a_m83_r1_razor/best.pt`) onto the exact 264 Hz
reference line of a new WR `.tas` inside `[min_active, max_active]` in ~15 seconds on GPU,
so hairpins like Paper Room PK09 (14,600..15,050) and PK10->PK11 (15,850..16,250) drop from
`-10f..-18f` lag down to `-1f..+1f` razor sharpness!
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from multi_zone_beam import canonicalize_132hz  # noqa: E402
from train_ppo import load_model, save_checkpoint  # noqa: E402


def eval_zone(env, model, device, anchors: np.ndarray, steps: int = 512) -> tuple[float, float, float, float]:
    model.eval()
    B = len(anchors)
    obs, _ = env.reset(anchors)
    alive = np.ones(B, dtype=bool)
    for _ in range(steps):
        with torch.inference_mode():
            logits, _ = model(torch.from_numpy(obs).to(device))
            act = logits.argmax(dim=-1).to(torch.uint8).cpu().numpy()
        obs, _, _, _, info = env.step(act)
        alive &= ~(info["dead"] | info["off_track"] | info["missed_pickup"])
    bm = env.slot_beam_metrics()
    ah = bm["active_idx"].astype(np.float64) - (anchors * 120 + bm["frames_elapsed"]).astype(np.float64)
    surv = float(alive.mean()) * 100.0
    if np.any(alive):
        s_ah = ah[alive]
        return surv, float(s_ah.mean()), float(np.percentile(s_ah, 90)), float(s_ah.max())
    return 0.0, -999.0, -999.0, -999.0


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--init-ckpt", type=str, required=True)
    ap.add_argument("--seed-tas", type=str, required=True)
    ap.add_argument("--out", type=str, required=True)
    ap.add_argument("--min-active", type=int, required=True)
    ap.add_argument("--max-active", type=int, required=True)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--margin", type=int, default=300)
    ap.add_argument("--epochs", type=int, default=80)
    ap.add_argument("--batch-size", type=int, default=512)
    ap.add_argument("--lr", type=float, default=2e-4)
    ap.add_argument("--obs-noise", type=float, default=0.008)
    ap.add_argument("--dagger-rounds", type=int, default=3)
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--seed", type=int, default=9101)
    args = ap.parse_args()

    torch.manual_seed(args.seed)
    np.random.seed(args.seed)
    rng = np.random.default_rng(args.seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")

    rep = args.action_repeat
    eval_steps = 1024 // rep
    lo = max(0, args.min_active - args.margin)
    hi = args.max_active + args.margin

    # 1. Exact 132 Hz parity-canonicalized trajectory replay to collect clean (obs, ref_act) pairs in [lo, hi]
    env1 = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        episode_max_steps=40000,
        off_track_limit=30.0,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    live_par = int(env1.ref_counter_active_frame) % 2
    ref_acts = np.array(env1.ref_world_actions(), dtype=np.uint8)
    if rep == 2:
        ref_acts = canonicalize_132hz(ref_acts, live_par)
    hi = min(hi, len(ref_acts))
    obs, _ = env1.reset(np.array([0], dtype=np.int64))
    clean_obs_list = []
    clean_act_list = []
    for t in range(hi):
        if t >= lo and (rep == 1 or (t % 2 == 0)):
            clean_obs_list.append(obs[0].copy())
            clean_act_list.append(int(ref_acts[t]))
        obs, _, _, _, inf = env1.step(np.array([ref_acts[t]], dtype=np.uint8))
        if inf["finished"][0]:
            break
    del env1

    base_obs = np.stack(clean_obs_list).astype(np.float32)
    base_act = np.array(clean_act_list, dtype=np.int64)
    print(f"[fine-bc rep={rep} live_par={live_par}] collected {len(base_obs)} exact frames in [{lo}..{hi}] from {args.seed_tas}", flush=True)

    # 2. Eval env on stride-120 anchors covering [min_active, max_active]
    a_lo = args.min_active // 120
    a_hi = args.max_active // 120
    anchors = np.arange(a_lo, a_hi + 1, dtype=np.int64)
    B_eval = len(anchors)
    env_eval = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=B_eval,
        threads=args.threads,
        action_repeat=rep,
        anchor_stride=120,
        episode_max_steps=eval_steps + 64,
        off_track_limit=22.0,
        auto_reset=False,
        instant_extra_rewards=True,
    )

    model = load_model(args.init_ckpt, device)
    surv0, mean0, p90_0, max0 = eval_zone(env_eval, model, device, anchors, steps=eval_steps)
    print(f"[fine-bc INIT] surv={surv0:5.1f}% mean={mean0:+6.2f}f p90={p90_0:+5.1f}f max={max0:+5.1f}f", flush=True)

    best_score = (surv0, mean0)
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    save_checkpoint(out_path, model, {"surv": surv0, "mean_ahead": mean0})

    # Collect DAgger/on-policy states labeled with exact ref_acts[ref_idx] (plus Lateral-Only PD when d>0.08u)
    _wact_fx = np.array([0, 0, 0, -1, 1, -1, 1, -1, 1], dtype=np.int8)
    _wact_fz = np.array([0, 1, -1, 0, 0, 1, 1, -1, -1], dtype=np.int8)
    _fxfz_to_wact = np.array([7, 3, 5, 2, 0, 1, 8, 4, 6], dtype=np.uint8)

    agg_obs = [base_obs, base_obs]  # 2x weight on exact WR trajectory
    agg_act = [base_act, base_act]

    actor_params = [p for n, p in model.named_parameters() if not ("critic" in n or "val" in n or "value" in n)]
    opt = torch.optim.Adam(actor_params, lr=args.lr, weight_decay=1e-5)

    t0 = time.perf_counter()
    for rd in range(args.dagger_rounds + 1):
        X = np.concatenate(agg_obs, axis=0)
        Y = np.concatenate(agg_act, axis=0)
        Xt = torch.from_numpy(X).to(device)
        Yt = torch.from_numpy(Y).to(device)
        N = len(X)
        ep_rd = args.epochs if rd == 0 else max(25, args.epochs // 2)
        model.train()
        for ep in range(1, ep_rd + 1):
            perm = torch.randperm(N, device=device)
            loss_sum = 0.0
            nb = 0
            for s in range(0, N, args.batch_size):
                idx = perm[s : s + args.batch_size]
                bx = Xt[idx]
                if args.obs_noise > 0:
                    bx = bx + torch.randn_like(bx) * args.obs_noise
                logits = model.actor_logits(bx)
                loss = F.cross_entropy(logits, Yt[idx])
                opt.zero_grad(set_to_none=True)
                loss.backward()
                torch.nn.utils.clip_grad_norm_(actor_params, 1.0)
                opt.step()
                loss_sum += float(loss.item())
                nb += 1
        surv, mean_ah, p90_ah, max_ah = eval_zone(env_eval, model, device, anchors, steps=eval_steps)
        print(
            f"[fine-bc rd={rd}/{args.dagger_rounds}] N={N:6d} loss={loss_sum/max(1,nb):.4f} | "
            f"surv={surv:5.1f}% mean={mean_ah:+6.2f}f p90={p90_ah:+5.1f}f max={max_ah:+5.1f}f ({time.perf_counter()-t0:.1f}s)",
            flush=True,
        )
        if (surv > best_score[0] + 0.1) or (abs(surv - best_score[0]) <= 0.1 and mean_ah > best_score[1]):
            best_score = (surv, mean_ah)
            save_checkpoint(out_path, model, {"surv": surv, "mean_ahead": mean_ah})
            print(f"  *** SAVED BEST -> {out_path} (surv={surv:.1f}% mean={mean_ah:+.2f}f) ***", flush=True)

        if rd < args.dagger_rounds:
            # Roll out current policy on all zone anchors and label close states (d < 1.2u) with PD-corrected ref action!
            model.eval()
            obs, _ = env_eval.reset(anchors)
            alive = np.ones(B_eval, dtype=bool)
            d_obs, d_act = [], []
            for step in range(eval_steps):
                with torch.inference_mode():
                    logits, _ = model(torch.from_numpy(obs).to(device))
                    if rd == 1:
                        act = torch.distributions.Categorical(logits=logits * 2.0).sample().to(torch.uint8).cpu().numpy()
                    else:
                        act = logits.argmax(dim=-1).to(torch.uint8).cpu().numpy()
                obs_prev = obs.copy()
                obs, _, _, _, inf = env_eval.step(act)
                ridx = inf["ref_idx"]
                dist = inf["dist_to_ref"]
                # Expert label for obs_prev when close to ref line: ref_acts[ridx_prev] + gentle PD correction
                good = alive & (~inf["dead"]) & (~inf["off_track"]) & (~inf["missed_pickup"]) & (dist < 1.2)
                if np.any(good):
                    gi = np.where(good)[0]
                    r_cl = np.clip(ridx[gi] - rep, 0, len(ref_acts) - 1)
                    ea = ref_acts[r_cl].copy()
                    dx = obs_prev[gi, 16] * 10.0
                    dz = obs_prev[gi, 18] * 10.0
                    dvx = obs_prev[gi, 34] * 20.0
                    dvz = obs_prev[gi, 36] * 20.0
                    ux = dx - 0.18 * dvx
                    uz = dz - 0.18 * dvz
                    fx = _wact_fx[ea].copy()
                    fz = _wact_fz[ea].copy()
                    ov_x = (dist[gi] > 0.08) & (np.abs(ux) > 0.25)
                    ov_z = (dist[gi] > 0.08) & (np.abs(uz) > 0.25)
                    fx[ov_x] = np.where(ux[ov_x] > 0.0, 1, -1)
                    fz[ov_z] = np.where(uz[ov_z] > 0.0, 1, -1)
                    ea = _fxfz_to_wact[(fx + 1) * 3 + (fz + 1)]
                    d_obs.append(obs_prev[gi])
                    d_act.append(ea.astype(np.int64))
                alive &= ~(inf["dead"] | inf["off_track"] | inf["missed_pickup"])
            if d_obs:
                agg_obs.append(np.concatenate(d_obs, axis=0))
                agg_act.append(np.concatenate(d_act, axis=0))

    print(f"[fine-bc DONE] best surv={best_score[0]:.1f}% mean={best_score[1]:+.2f}f -> {out_path}", flush=True)


if __name__ == "__main__":
    main()
