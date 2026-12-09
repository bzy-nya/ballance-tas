#!/usr/bin/env python3
"""Segment-Specialist & Full-Level Reference-Free PPO Trainer for Ballance Level 01.

Designed for low-compute, high-leverage macro route discovery:
  - Asymmetric Actor-Critic: Actor can be 100% Reference-Free (zeroes out the 22 ref-line
    features), while Critic retains full 96-dim obs for sharp GAE advantages.
  - Supports concentrating 100% of training on a target segment `[min_anchor, max_anchor]`
    (converges in 3-5 minutes on 10 CPU threads + <500 MiB VRAM!).
  - Speed-surplus reward (`time_penalty >= progress_coef`) + wide `off_track_limit` (60-80u)
    + speed-filtered Elite SIL (only imitates zero-failure trajectories that beat reference!).
  - Supports bootstrapping directly from any new `.tas` world record!
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from torch.distributions import Categorical

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from model import BallanceActorCritic  # noqa: E402
from train_ppo import EliteSILBuffer, explained_variance, load_model, save_checkpoint  # noqa: E402


@torch.inference_mode()
def evaluate_segment_anchors(
    env: ballance_rl.BallanceVecEnv,
    model: BallanceActorCritic,
    device: torch.device,
    min_anchor: int,
    max_anchor: int,
    eval_steps: int,
    action_repeat: int,
) -> dict:
    model.eval()
    env.set_auto_reset(False)
    env.set_action_repeat(action_repeat)
    env.set_episode_max_steps(eval_steps + 4)

    aids = list(range(min_anchor, max_anchor + 1))
    n_tot = len(aids)
    B = env.num_envs

    surv = 0
    fin = 0
    dead = 0
    miss = 0
    off = 0
    aheads_surv: list[float] = []
    aheads_all: list[float] = []

    for s0 in range(0, n_tot, B):
        chunk = aids[s0 : s0 + B]
        m = len(chunk)
        arr = np.zeros(B, dtype=np.int64)
        arr[:m] = chunk
        obs, _ = env.reset(arr)
        alive = np.zeros(B, dtype=bool)
        alive[:m] = True
        fin_m = np.zeros(B, dtype=bool)
        dead_m = np.zeros(B, dtype=bool)
        miss_m = np.zeros(B, dtype=bool)
        off_m = np.zeros(B, dtype=bool)
        last_ahead = np.zeros(B, dtype=np.float32)

        for _ in range(eval_steps):
            if not np.any(alive):
                break
            act = model.act_greedy(torch.from_numpy(obs).to(device)).to(torch.uint8).cpu().numpy()
            obs, _, term, trunc, info = env.step(act)
            last_ahead[alive] = info["frames_ahead"][alive]
            nf = alive & info["finished"]
            nd = alive & info["dead"]
            nm = alive & info["missed_pickup"]
            no = alive & info["off_track"]
            fin_m |= nf
            dead_m |= nd
            miss_m |= nm
            off_m |= no
            alive &= ~(nf | nd | nm | no | trunc)

        for i in range(m):
            aheads_all.append(float(last_ahead[i]))
            if fin_m[i]:
                fin += 1
                surv += 1
                aheads_surv.append(float(last_ahead[i]))
            elif dead_m[i]:
                dead += 1
            elif miss_m[i]:
                miss += 1
            elif off_m[i]:
                off += 1
            else:
                surv += 1
                aheads_surv.append(float(last_ahead[i]))

    return {
        "n_anchors": n_tot,
        "survival_rate": surv / max(1, n_tot),
        "finished": fin,
        "dead": dead,
        "missed_pickup": miss,
        "off_track": off,
        "mean_ahead_surv": float(np.mean(aheads_surv)) if aheads_surv else -999.0,
        "p90_ahead_surv": float(np.percentile(aheads_surv, 90)) if aheads_surv else -999.0,
        "max_ahead_surv": float(np.max(aheads_surv)) if aheads_surv else -999.0,
        "mean_ahead_all": float(np.mean(aheads_all)) if aheads_all else -999.0,
    }


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--init-ckpt", type=str, default="rl/checkpoints/ppo_reffree_r2/best.pt")
    ap.add_argument("--bc-anchor-ckpt", type=str, default="")
    ap.add_argument("--seed-tas", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    ap.add_argument("--out-dir", type=str, default="rl/checkpoints/ppo_seg")
    ap.add_argument("--reffree", action="store_true", default=True)
    ap.add_argument("--with-ref", dest="reffree", action="store_false")
    ap.add_argument("--min-active", type=int, default=0, help="Start active frame of target segment")
    ap.add_argument("--max-active", type=int, default=24000, help="End active frame of target segment")
    ap.add_argument("--num-envs", type=int, default=128)
    ap.add_argument("--threads", type=int, default=10)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--anchor-stride", type=int, default=160)
    ap.add_argument("--rollout-steps", type=int, default=256)
    ap.add_argument("--episode-max-steps", type=int, default=1024)
    ap.add_argument("--off-track-limit", type=float, default=70.0)
    ap.add_argument("--macro-forward-win", type=int, default=0, help="Macro gap-jump forward scan window (frames; 0=off)")
    ap.add_argument("--pickup-slack", type=float, default=22.0, help="Arc-length slack before missed_pickup fires")
    ap.add_argument("--max-drop-y", type=float, default=999.0, help="Anti-cliff vertical drop below ref_y before off_track")
    ap.add_argument("--updates", type=int, default=240)
    ap.add_argument("--critic-warmup", type=int, default=12)
    ap.add_argument("--ppo-epochs", type=int, default=4)
    ap.add_argument("--minibatches", type=int, default=8)
    ap.add_argument("--gamma", type=float, default=0.997)
    ap.add_argument("--gae-lambda", type=float, default=0.95)
    ap.add_argument("--clip-coef", type=float, default=0.15)
    ap.add_argument("--actor-lr", type=float, default=1.2e-4)
    ap.add_argument("--critic-lr", type=float, default=5e-4)
    ap.add_argument("--ent-start", type=float, default=0.010)
    ap.add_argument("--ent-end", type=float, default=0.002)
    ap.add_argument("--kl-start", type=float, default=0.015)
    ap.add_argument("--kl-end", type=float, default=0.0)
    ap.add_argument("--sil-coef", type=float, default=0.20)
    ap.add_argument("--progress-coef", type=float, default=0.015)
    ap.add_argument("--time-penalty", type=float, default=0.0155)
    ap.add_argument("--trunc-ah-bonus", type=float, default=0.0, help="Terminal reward bonus * clipped frames_ahead on clean trunc/finish")
    ap.add_argument("--eval-every", type=int, default=30)
    ap.add_argument("--reset-every", type=int, default=10)
    ap.add_argument("--seed", type=int, default=2026)
    args = ap.parse_args()

    torch.manual_seed(args.seed)
    np.random.seed(args.seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=args.num_envs,
        threads=args.threads,
        action_repeat=args.action_repeat,
        anchor_stride=args.anchor_stride,
        episode_max_steps=args.episode_max_steps,
        off_track_limit=args.off_track_limit,
        enforce_pickups=True,
        auto_reset=True,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    env.set_reward_weights(args.progress_coef, args.time_penalty, 0.0)
    if args.macro_forward_win > 0 or args.pickup_slack != 22.0 or args.max_drop_y < 900.0:
        env.set_macro_skip_mode(args.macro_forward_win, args.pickup_slack, args.max_drop_y)

    ainfo = env.anchor_info()
    anchor_active = ainfo["movie_frame"] - env.ref_counter_active_frame
    valid_a = np.where((anchor_active >= args.min_active) & (anchor_active <= args.max_active))[0]
    min_a = int(valid_a[0]) if len(valid_a) > 0 else 0
    max_a = int(valid_a[-1]) if len(valid_a) > 0 else (env.num_anchors - 1)
    env.set_anchor_range(min_a, max_a)
    n_seg_a = max_a - min_a + 1

    print(
        f"[ppo-seg] seed={args.seed_tas} | reffree={args.reffree} | "
        f"anchors=[{min_a}..{max_a}] ({n_seg_a}/{env.num_anchors}, active={anchor_active[min_a]}..{anchor_active[max_a]}f)\n"
        f"          envs={args.num_envs} threads={args.threads} rep={args.action_repeat} "
        f"ep_steps={args.episode_max_steps} off_lim={args.off_track_limit} "
        f"rew=({args.progress_coef},{args.time_penalty},trunc_ah={args.trunc_ah_bonus}) upd={args.updates}",
        flush=True,
    )

    model = load_model(args.init_ckpt, device)
    if args.reffree:
        model.enable_reference_free_actor()
    else:
        model.actor_obs_mask.fill_(1.0)

    bc_ref = None
    if args.bc_anchor_ckpt and args.kl_start > 0.0:
        bc_ref = load_model(args.bc_anchor_ckpt, device)
        if args.reffree:
            bc_ref.enable_reference_free_actor()
        bc_ref.eval()
        for p in bc_ref.parameters():
            p.requires_grad_(False)
    elif args.kl_start > 0.0:
        bc_ref = load_model(args.init_ckpt, device)
        if args.reffree:
            bc_ref.enable_reference_free_actor()
        bc_ref.eval()
        for p in bc_ref.parameters():
            p.requires_grad_(False)

    actor_opt = torch.optim.AdamW(model.actor_parameters(), lr=args.actor_lr, eps=1e-5, weight_decay=1e-4)
    critic_opt = torch.optim.AdamW(model.critic_parameters(), lr=args.critic_lr, eps=1e-5, weight_decay=1e-4)
    sil_buf = EliteSILBuffer(capacity=131_072, obs_dim=env.obs_dim, device=device)

    T = args.rollout_steps
    N = args.num_envs
    D = env.obs_dim
    buf_obs = torch.zeros((T, N, D), dtype=torch.float32, device=device)
    buf_act = torch.zeros((T, N), dtype=torch.long, device=device)
    buf_logp = torch.zeros((T, N), dtype=torch.float32, device=device)
    buf_val = torch.zeros((T, N), dtype=torch.float32, device=device)
    buf_rew = torch.zeros((T, N), dtype=torch.float32, device=device)
    buf_term = torch.zeros((T, N), dtype=torch.bool, device=device)
    buf_trunc = torch.zeros((T, N), dtype=torch.bool, device=device)
    buf_fail = torch.zeros((T, N), dtype=torch.bool, device=device)
    buf_ahead = torch.zeros((T, N), dtype=torch.float32, device=device)

    anchor_fails = np.ones(n_seg_a, dtype=np.float64)
    anchor_trials = np.ones(n_seg_a, dtype=np.float64)

    def do_eval(tag: str, upd: int) -> dict:
        ev = evaluate_segment_anchors(
            env, model, device, min_a, max_a,
            eval_steps=1024 // args.action_repeat,
            action_repeat=args.action_repeat,
        )
        env.set_auto_reset(True)
        env.set_action_repeat(args.action_repeat)
        env.set_episode_max_steps(args.episode_max_steps)
        print(
            f"[eval {tag}] seg[{min_a}..{max_a}] surv={100*ev['survival_rate']:5.1f}% "
            f"(fin={ev['finished']} dead={ev['dead']} miss={ev['missed_pickup']} off={ev['off_track']}) | "
            f"ahead_surv: mean={ev['mean_ahead_surv']:+.2f}f p90={ev['p90_ahead_surv']:+.1f}f max={ev['max_ahead_surv']:+.1f}f",
            flush=True,
        )
        return {"update": upd, **ev}

    history: list[dict] = []
    ev0 = do_eval("init", 0)
    history.append(ev0)
    best_key = (min(0.92, round(ev0["survival_rate"], 2)), ev0["mean_ahead_surv"] + 0.25 * ev0["p90_ahead_surv"])
    best_max_ahead = float(ev0["max_ahead_surv"]) if ev0["survival_rate"] >= 0.85 else -999.0
    save_checkpoint(out_dir / "best.pt", model, {"update": 0, "eval": ev0})

    obs_np, _ = env.reset()
    obs_t = torch.from_numpy(obs_np).to(device)
    t_start = time.perf_counter()
    total_env_frames = 0

    for upd in range(1, args.updates + 1):
        t_u0 = time.perf_counter()
        is_warmup = upd <= args.critic_warmup

        if args.reset_every > 0 and upd % args.reset_every == 1:
            fail_rate = anchor_fails / anchor_trials
            probs = 0.55 / n_seg_a + 0.45 * (fail_rate / fail_rate.sum())
            chosen = (min_a + np.random.choice(n_seg_a, size=N, p=probs)).astype(np.int64)
            obs_np, _ = env.reset(chosen)
            obs_t = torch.from_numpy(obs_np).to(device)

        model.eval()
        upd_fin = upd_dead = upd_miss = upd_off = upd_frames = upd_done = 0
        upd_ahead_sum = 0.0
        upd_max_ahead = -999.0

        with torch.inference_mode():
            for t in range(T):
                buf_obs[t].copy_(obs_t)
                logits, val = model(obs_t)
                dist = Categorical(logits=logits)
                act = dist.sample()
                buf_act[t].copy_(act)
                buf_logp[t].copy_(dist.log_prob(act))
                buf_val[t].copy_(val)

                next_obs_np, rew_np, term_np, trunc_np, info = env.step(act.to(torch.uint8).cpu().numpy())
                fail_np = info["dead"] | info["missed_pickup"] | info["off_track"]
                if args.trunc_ah_bonus > 0.0:
                    done_ok = (trunc_np | info["finished"]) & (~fail_np)
                    if np.any(done_ok):
                        rew_np = rew_np.copy()
                        rew_np[done_ok] += args.trunc_ah_bonus * np.clip(info["frames_ahead"][done_ok], -40.0, 60.0)
                buf_rew[t].copy_(torch.from_numpy(rew_np), non_blocking=True)
                buf_term[t].copy_(torch.from_numpy(term_np), non_blocking=True)
                buf_trunc[t].copy_(torch.from_numpy(trunc_np), non_blocking=True)
                buf_fail[t].copy_(torch.from_numpy(fail_np), non_blocking=True)
                buf_ahead[t].copy_(torch.from_numpy(info["frames_ahead"]), non_blocking=True)

                upd_frames += int(info["frames_executed"].sum())
                done_mask = term_np | trunc_np
                if np.any(done_mask):
                    aids = info["anchor_id"][done_mask]
                    fins = info["finished"][done_mask]
                    deads = info["dead"][done_mask]
                    misses = info["missed_pickup"][done_mask]
                    offs = info["off_track"][done_mask]
                    aheads = info["frames_ahead"][done_mask]
                    upd_fin += int(fins.sum())
                    upd_dead += int(deads.sum())
                    upd_miss += int(misses.sum())
                    upd_off += int(offs.sum())
                    upd_ahead_sum += float(aheads.sum())
                    upd_done += len(aids)
                    ok_m = ~(deads | misses | offs)
                    if np.any(ok_m):
                        upd_max_ahead = max(upd_max_ahead, float(aheads[ok_m].max()))
                    for aid, is_fail in zip(aids, deads | misses | offs):
                        if min_a <= aid <= max_a:
                            idx_a = int(aid) - min_a
                            anchor_trials[idx_a] = 0.97 * anchor_trials[idx_a] + 1.0
                            anchor_fails[idx_a] = 0.97 * anchor_fails[idx_a] + (1.0 if is_fail else 0.0)

                obs_t = torch.from_numpy(next_obs_np).to(device, non_blocking=True)
            next_val = model.critic_value(obs_t)

        total_env_frames += upd_frames

        # GAE
        adv = torch.zeros_like(buf_rew)
        last_gae = torch.zeros(N, dtype=torch.float32, device=device)
        for t in reversed(range(T)):
            term_t = buf_term[t].float()
            trunc_t = buf_trunc[t].float()
            non_done = 1.0 - (buf_term[t] | buf_trunc[t]).float()
            nv = next_val if t == T - 1 else buf_val[t + 1]
            bootstrap_v = non_done * nv + trunc_t * (1.0 - term_t) * buf_val[t]
            delta = buf_rew[t] + args.gamma * bootstrap_v - buf_val[t]
            last_gae = delta + args.gamma * args.gae_lambda * non_done * last_gae
            adv[t] = last_gae
        returns = adv + buf_val

        # Speed-filtered Elite SIL: admit ONLY zero-failure, zero-reset trajectories that genuinely beat reference speed!
        if not is_warmup:
            col_failed = buf_fail.any(dim=0)
            col_reset = (buf_term | buf_trunc).any(dim=0)
            col_gain = buf_ahead[-1] - buf_ahead[0]
            ok_cols = (~col_failed) & (~col_reset) & (buf_ahead[-1] >= -1.0)
            if ok_cols.any():
                ok_gains = col_gain[ok_cols]
                thresh = max(0.5, float(torch.quantile(ok_gains, 0.80).item()))
                elite_cols = ok_cols & (col_gain >= thresh)
                if elite_cols.any():
                    sil_buf.add(
                        buf_obs[:, elite_cols].reshape(-1, D),
                        buf_act[:, elite_cols].reshape(-1),
                        returns[:, elite_cols].reshape(-1),
                    )

        b_obs = buf_obs.reshape(-1, D)
        b_act = buf_act.reshape(-1)
        b_logp = buf_logp.reshape(-1)
        b_val = buf_val.reshape(-1)
        b_adv = adv.reshape(-1)
        b_ret = returns.reshape(-1)

        ev = explained_variance(b_val, b_ret)
        b_adv_norm = (b_adv - b_adv.mean()) / (b_adv.std() + 1e-8)

        frac = max(0.0, (upd - args.critic_warmup) / max(1, args.updates - args.critic_warmup))
        kl_coef = args.kl_start * (1.0 - frac) + args.kl_end * frac
        ent_coef = args.ent_start * (1.0 - frac) + args.ent_end * frac
        cur_actor_lr = args.actor_lr * (1.0 - 0.80 * frac)
        cur_critic_lr = args.critic_lr * (1.0 - 0.70 * frac)
        for pg in actor_opt.param_groups:
            pg["lr"] = cur_actor_lr
        for pg in critic_opt.param_groups:
            pg["lr"] = cur_critic_lr

        batch_size = T * N
        mb_size = batch_size // args.minibatches
        model.train()
        v_acc = pg_acc = ent_acc = kl_acc = sil_acc = 0.0
        n_mb = 0

        for _ in range(args.ppo_epochs):
            perm = torch.randperm(batch_size, device=device)
            for s in range(0, batch_size, mb_size):
                idx = perm[s : s + mb_size]
                mb_obs, mb_act, mb_ret, mb_val_old = b_obs[idx], b_act[idx], b_ret[idx], b_val[idx]

                new_val = model.critic_value(mb_obs)
                v_clip = mb_val_old + (new_val - mb_val_old).clamp(-args.clip_coef * 10.0, args.clip_coef * 10.0)
                v_loss = 0.5 * torch.max((new_val - mb_ret).pow(2), (v_clip - mb_ret).pow(2)).mean()
                critic_opt.zero_grad(set_to_none=True)
                v_loss.backward()
                torch.nn.utils.clip_grad_norm_(model.critic_parameters(), 1.0)
                critic_opt.step()
                v_acc += float(v_loss.item())

                if not is_warmup:
                    new_logits = model.actor_logits(mb_obs)
                    dist = Categorical(logits=new_logits)
                    new_logp = dist.log_prob(mb_act)
                    entropy = dist.entropy().mean()
                    ratio = (new_logp - b_logp[idx]).exp()
                    mb_adv = b_adv_norm[idx]
                    pg_loss = torch.max(-mb_adv * ratio, -mb_adv * ratio.clamp(1.0 - args.clip_coef, 1.0 + args.clip_coef)).mean()

                    actor_loss = pg_loss - ent_coef * entropy
                    if bc_ref is not None and kl_coef > 1e-6:
                        with torch.inference_mode():
                            bc_logp_all = F.log_softmax(bc_ref.actor_logits(mb_obs), dim=-1)
                        cur_logp_all = F.log_softmax(new_logits, dim=-1)
                        kl_bc = (cur_logp_all.exp() * (cur_logp_all - bc_logp_all)).sum(dim=-1).mean()
                        actor_loss = actor_loss + kl_coef * kl_bc
                        kl_acc += float(kl_bc.item())

                    if args.sil_coef > 0.0:
                        sb = sil_buf.sample(min(1024, mb_size))
                        if sb is not None:
                            so, sa, sr = sb
                            with torch.inference_mode():
                                sv = model.critic_value(so)
                            s_adv = (sr - sv).clamp(min=0.0, max=10.0)
                            if s_adv.sum() > 1e-4:
                                sil_loss = (s_adv * F.cross_entropy(model.actor_logits(so), sa, reduction="none")).mean()
                                actor_loss = actor_loss + args.sil_coef * sil_loss
                                sil_acc += float(sil_loss.item())

                    actor_opt.zero_grad(set_to_none=True)
                    actor_loss.backward()
                    torch.nn.utils.clip_grad_norm_(model.actor_parameters(), 0.5)
                    actor_opt.step()
                    pg_acc += float(pg_loss.item())
                    ent_acc += float(entropy.item())
                n_mb += 1

        dt_u = time.perf_counter() - t_u0
        fps = upd_frames / max(dt_u, 1e-6)
        if upd == 1 or upd == args.critic_warmup or upd % 15 == 0 or upd == args.updates:
            tag = "WARM" if is_warmup else "PPO "
            print(
                f"[{tag} {upd:03d}/{args.updates}] {fps:7,.0f} fps | ev={ev:+.3f} vL={v_acc/n_mb:.3f} "
                f"ent={ent_acc/n_mb:.3f} kl={kl_acc/n_mb:.3f} sil={sil_acc/n_mb:.3f} (buf={sil_buf.size}) | "
                f"ep(fin={upd_fin} dead={upd_dead} miss={upd_miss} off={upd_off} ah={upd_ahead_sum/max(1,upd_done):+.1f}f max_ok={upd_max_ahead:+.1f}f)",
                flush=True,
            )

        if upd % args.eval_every == 0 or upd == args.updates:
            ev_res = do_eval(f"u{upd:03d}", upd)
            history.append(ev_res)
            # Prioritize high survival (>= 92%) + strong speed gains!
            surv_bucket = min(0.92, round(ev_res["survival_rate"], 2))
            key = (surv_bucket, ev_res["mean_ahead_surv"] + 0.25 * ev_res["p90_ahead_surv"])
            if key > best_key:
                best_key = key
                save_checkpoint(out_dir / "best.pt", model, {"update": upd, "eval": ev_res})
            if ev_res["survival_rate"] >= 0.85 and float(ev_res["max_ahead_surv"]) > best_max_ahead:
                best_max_ahead = float(ev_res["max_ahead_surv"])
                save_checkpoint(out_dir / "best_max.pt", model, {"update": upd, "eval": ev_res})
            if upd % 500 == 0 and upd < args.updates:
                save_checkpoint(out_dir / f"u{upd:04d}.pt", model, {"update": upd, "eval": ev_res})
            obs_np, _ = env.reset()
            obs_t = torch.from_numpy(obs_np).to(device)

    save_checkpoint(out_dir / "final.pt", model, {"update": args.updates, "history": history})
    (out_dir / "history.json").write_text(json.dumps(history, indent=2))
    elapsed = time.perf_counter() - t_start
    print(f"[ppo-seg] done {args.updates} upd ({total_env_frames:,}f) in {elapsed:.1f}s -> {out_dir}", flush=True)


if __name__ == "__main__":
    main()
