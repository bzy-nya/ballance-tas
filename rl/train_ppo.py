#!/usr/bin/env python3
"""Step 2: High-throughput PPO + Critic Warmup + Decaying BC-KL + Self-Imitation Learning (SIL)
for Ballance Level 01 (HS01-4741 anchor, strict 264 Hz physics, ExtraRewardMode::Instant).

Runs single-node on i7-14700KF (20 physical cores via Rust PyO3 BallanceVecEnv) + RTX 4090 GPU.
"""

from __future__ import annotations

import argparse
import copy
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
from train_bc import evaluate_all_anchors, evaluate_full_level  # noqa: E402


class EliteSILBuffer:
    """Ring buffer of elite (obs, action, return) transitions from successful/fast segments."""

    def __init__(self, capacity: int, obs_dim: int, device: torch.device):
        self.capacity = capacity
        self.obs = torch.zeros((capacity, obs_dim), dtype=torch.float32, device=device)
        self.act = torch.zeros(capacity, dtype=torch.long, device=device)
        self.ret = torch.zeros(capacity, dtype=torch.float32, device=device)
        self.size = 0
        self.ptr = 0

    def add(self, obs: torch.Tensor, act: torch.Tensor, ret: torch.Tensor) -> None:
        n = obs.shape[0]
        if n == 0:
            return
        if n >= self.capacity:
            self.obs.copy_(obs[-self.capacity :])
            self.act.copy_(act[-self.capacity :])
            self.ret.copy_(ret[-self.capacity :])
            self.size = self.capacity
            self.ptr = 0
            return
        end = self.ptr + n
        if end <= self.capacity:
            self.obs[self.ptr : end].copy_(obs)
            self.act[self.ptr : end].copy_(act)
            self.ret[self.ptr : end].copy_(ret)
        else:
            first = self.capacity - self.ptr
            self.obs[self.ptr :].copy_(obs[:first])
            self.act[self.ptr :].copy_(act[:first])
            self.ret[self.ptr :].copy_(ret[:first])
            rem = n - first
            self.obs[:rem].copy_(obs[first:])
            self.act[:rem].copy_(act[first:])
            self.ret[:rem].copy_(ret[first:])
        self.ptr = end % self.capacity
        self.size = min(self.capacity, self.size + n)

    def sample(self, batch_size: int) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor] | None:
        if self.size < batch_size:
            return None
        idx = torch.randint(0, self.size, (batch_size,), device=self.obs.device)
        return self.obs[idx], self.act[idx], self.ret[idx]


def explained_variance(y_pred: torch.Tensor, y_true: torch.Tensor) -> float:
    var_y = torch.var(y_true)
    if var_y < 1e-8:
        return 0.0
    return float(1.0 - torch.var(y_true - y_pred) / var_y)


def load_model(ckpt_path: str, device: torch.device) -> BallanceActorCritic:
    ckpt = torch.load(ckpt_path, map_location=device, weights_only=False)
    model = BallanceActorCritic(
        obs_dim=ckpt["obs_dim"],
        num_actions=ckpt["num_actions"],
        hidden_dim=ckpt["hidden_dim"],
        num_blocks=ckpt["num_blocks"],
    ).to(device)
    model.load_state_dict(ckpt["model_state_dict"], strict=False)
    return model


def save_checkpoint(
    path: Path,
    model: BallanceActorCritic,
    meta: dict,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "model_state_dict": model.state_dict(),
            "obs_dim": model.obs_dim,
            "num_actions": model.num_actions,
            "hidden_dim": model.hidden_dim,
            "num_blocks": model.num_blocks,
            **meta,
        },
        path,
    )


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--init-ckpt", type=str, default="rl/checkpoints/bc_hs01_v2.pt")
    ap.add_argument("--bc-anchor-ckpt", type=str, default="rl/checkpoints/bc_hs01_v2.pt")
    ap.add_argument("--seed-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--out-dir", type=str, default="rl/checkpoints/ppo_r4")
    ap.add_argument("--num-envs", type=int, default=256)
    ap.add_argument("--threads", type=int, default=20)
    ap.add_argument("--action-repeat", type=int, default=4)
    ap.add_argument("--anchor-stride", type=int, default=192)
    ap.add_argument("--rollout-steps", type=int, default=256)
    ap.add_argument("--episode-max-steps", type=int, default=1536)
    ap.add_argument("--updates", type=int, default=160)
    ap.add_argument("--critic-warmup", type=int, default=10)
    ap.add_argument("--ppo-epochs", type=int, default=4)
    ap.add_argument("--minibatches", type=int, default=16)
    ap.add_argument("--gamma", type=float, default=0.995)
    ap.add_argument("--gae-lambda", type=float, default=0.95)
    ap.add_argument("--clip-coef", type=float, default=0.15)
    ap.add_argument("--actor-lr", type=float, default=1.5e-4)
    ap.add_argument("--critic-lr", type=float, default=5e-4)
    ap.add_argument("--ent-coef", type=float, default=0.005)
    ap.add_argument("--kl-start", type=float, default=0.04)
    ap.add_argument("--kl-end", type=float, default=0.002)
    ap.add_argument("--sil-coef", type=float, default=0.15)
    ap.add_argument("--progress-coef", type=float, default=0.015)
    ap.add_argument("--time-penalty", type=float, default=0.012)
    ap.add_argument("--eval-every", type=int, default=20)
    ap.add_argument("--reset-every", type=int, default=16)
    ap.add_argument("--anchor0-envs", type=int, default=32)
    ap.add_argument("--seed", type=int, default=42)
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
        off_track_limit=30.0,
        enforce_pickups=True,
        auto_reset=True,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    env.set_reward_weights(args.progress_coef, args.time_penalty, 0.0)
    print(
        f"[ppo] device={device} | envs={env.num_envs} threads={args.threads} "
        f"repeat={args.action_repeat} ({env.control_hz:.1f}Hz) anchors={env.num_anchors} "
        f"active_ref_frames={env.total_active_frames} | "
        f"batch={args.num_envs * args.rollout_steps:,} trans/upd "
        f"({args.num_envs * args.rollout_steps * args.action_repeat:,} eng_frames/upd)"
    )

    model = load_model(args.init_ckpt, device)
    bc_ref = load_model(args.bc_anchor_ckpt, device)
    bc_ref.eval()
    for p in bc_ref.parameters():
        p.requires_grad_(False)

    actor_opt = torch.optim.AdamW(model.actor_parameters(), lr=args.actor_lr, eps=1e-5, weight_decay=1e-4)
    critic_opt = torch.optim.AdamW(model.critic_parameters(), lr=args.critic_lr, eps=1e-5, weight_decay=1e-4)

    sil_buf = EliteSILBuffer(capacity=131_072, obs_dim=env.obs_dim, device=device)

    # Pre-allocated GPU rollout buffers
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

    # Track per-anchor rolling failure counts for periodic prioritized hard-anchor resets
    n_anchors = env.num_anchors
    anchor_fails = np.ones(n_anchors, dtype=np.float64)
    anchor_trials = np.ones(n_anchors, dtype=np.float64)

    obs_np, _ = env.reset()
    obs_t = torch.from_numpy(obs_np).to(device)

    # Baseline evaluation before PPO
    def run_eval(tag: str, upd: int) -> dict:
        eval_rep = args.action_repeat
        eval_steps = 1024 // eval_rep
        rsi = evaluate_all_anchors(env, model, device, eval_steps=eval_steps, action_repeat=eval_rep)
        full_tas = str(out_dir / f"full_u{upd:04d}_r{eval_rep}.tas")
        full = evaluate_full_level(env, model, device, action_repeat=eval_rep, export_path=full_tas)
        # Restore training config
        env.set_auto_reset(True)
        env.set_action_repeat(args.action_repeat)
        env.set_episode_max_steps(args.episode_max_steps)
        print(
            f"[eval {tag}] RSI(124a,1024f,r={eval_rep}): surv={100*rsi['survival_rate']:5.1f}% "
            f"(fin={rsi['finished']} dead={rsi['dead']} miss={rsi['missed_pickup']} off={rsi['off_track']}) "
            f"alive={rsi['mean_steps_survived']:.1f}/{eval_steps} ahead={rsi['mean_frames_ahead']:+.1f}f | "
            f"FULL(r={eval_rep}): fin={full['finished']} prog={full['progress_pct']:5.1f}% "
            f"frames={full['frames_used']} ahead={full['frames_ahead']:+.1f}f"
        )
        return {"update": upd, "rsi": rsi, "full": full}

    history: list[dict] = []
    ev0 = run_eval("init", 0)
    history.append(ev0)
    obs_np, _ = env.reset()
    obs_t = torch.from_numpy(obs_np).to(device)

    best_score = (
        int(ev0["full"]["finished"]),
        -float(ev0["full"]["frames_used"])
        if ev0["full"]["finished"]
        else float(ev0["full"]["progress_pct"]),
        float(ev0["rsi"]["survival_rate"]),
        float(ev0["rsi"]["mean_frames_ahead"]),
    )
    best_finish_frames = 10**9
    t_start = time.perf_counter()
    total_env_frames = 0

    for upd in range(1, args.updates + 1):
        t_u0 = time.perf_counter()
        is_warmup = upd <= args.critic_warmup

        # Periodically re-seed envs onto failure-prioritized hard anchors + anchor 0 full-level runs
        if args.reset_every > 0 and upd % args.reset_every == 1:
            fail_rate = anchor_fails / anchor_trials
            probs = 0.5 / n_anchors + 0.5 * (fail_rate / fail_rate.sum())
            chosen = np.random.choice(n_anchors, size=N, p=probs).astype(np.int64)
            k0 = min(args.anchor0_envs, N)
            chosen[:k0] = 0
            obs_np, _ = env.reset(chosen)
            obs_t = torch.from_numpy(obs_np).to(device)

        # ---- 1. Rollout collection ----
        model.eval()
        upd_fin = 0
        upd_dead = 0
        upd_miss = 0
        upd_off = 0
        upd_frames = 0
        upd_ahead_sum = 0.0
        upd_done_cnt = 0

        t_roll0 = time.perf_counter()
        with torch.inference_mode():
            for t in range(T):
                buf_obs[t].copy_(obs_t)
                logits, val = model(obs_t)
                dist = Categorical(logits=logits)
                act = dist.sample()
                logp = dist.log_prob(act)

                buf_act[t].copy_(act)
                buf_logp[t].copy_(logp)
                buf_val[t].copy_(val)

                act_np = act.to(torch.uint8).cpu().numpy()
                next_obs_np, rew_np, term_np, trunc_np, info = env.step(act_np)

                buf_rew[t].copy_(torch.from_numpy(rew_np), non_blocking=True)
                buf_term[t].copy_(torch.from_numpy(term_np), non_blocking=True)
                buf_trunc[t].copy_(torch.from_numpy(trunc_np), non_blocking=True)
                fail_np = info["dead"] | info["missed_pickup"] | info["off_track"]
                buf_fail[t].copy_(torch.from_numpy(fail_np), non_blocking=True)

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
                    upd_done_cnt += len(aids)

                    # Update EMA anchor difficulty
                    failed = deads | misses | offs
                    for aid, is_fail in zip(aids, failed):
                        if 0 <= aid < n_anchors:
                            anchor_trials[aid] = 0.98 * anchor_trials[aid] + 1.0
                            anchor_fails[aid] = 0.98 * anchor_fails[aid] + (1.0 if is_fail else 0.0)

                obs_t = torch.from_numpy(next_obs_np).to(device, non_blocking=True)

            next_val = model.critic_value(obs_t)
        dt_roll = time.perf_counter() - t_roll0
        total_env_frames += upd_frames

        # ---- 2. Compute GAE advantages & returns (exact truncation bootstrap) ----
        adv = torch.zeros_like(buf_rew)
        last_gae = torch.zeros(N, dtype=torch.float32, device=device)
        for t in reversed(range(T)):
            term_t = buf_term[t].float()
            trunc_t = buf_trunc[t].float()
            non_done = 1.0 - (buf_term[t] | buf_trunc[t]).float()
            # On true next state (not term, not trunc): use next step's V.
            # On truncation: bootstrap from current step's V(s_t) (auto_reset already replaced s_{t+1}).
            # On termination: next value = 0.
            nv = next_val if t == T - 1 else buf_val[t + 1]
            bootstrap_v = non_done * nv + trunc_t * (1.0 - term_t) * buf_val[t]
            delta = buf_rew[t] + args.gamma * bootstrap_v - buf_val[t]
            last_gae = delta + args.gamma * args.gae_lambda * non_done * last_gae
            adv[t] = last_gae
        returns = adv + buf_val

        # ---- 3. Feed top elite positive-advantage trajectories into SIL buffer ----
        # Select env columns with zero failure (finished or high return)
        if not is_warmup:
            col_failed = buf_fail.any(dim=0)
            col_ret = returns.mean(dim=0)
            thresh = torch.quantile(col_ret, 0.85)
            elite_cols = (~col_failed) & (col_ret >= thresh)
            if elite_cols.any():
                e_obs = buf_obs[:, elite_cols].reshape(-1, D)
                e_act = buf_act[:, elite_cols].reshape(-1)
                e_ret = returns[:, elite_cols].reshape(-1)
                sil_buf.add(e_obs, e_act, e_ret)

        # ---- 4. PPO + Critic + KL + SIL optimization ----
        b_obs = buf_obs.reshape(-1, D)
        b_act = buf_act.reshape(-1)
        b_logp = buf_logp.reshape(-1)
        b_val = buf_val.reshape(-1)
        b_adv = adv.reshape(-1)
        b_ret = returns.reshape(-1)

        ev = explained_variance(b_val, b_ret)
        b_adv_norm = (b_adv - b_adv.mean()) / (b_adv.std() + 1e-8)

        # Decay LR & BC-KL smoothly after warmup
        frac = max(0.0, (upd - args.critic_warmup) / max(1, args.updates - args.critic_warmup))
        kl_coef = args.kl_start * (1.0 - frac) + args.kl_end * frac
        cur_actor_lr = args.actor_lr * (1.0 - 0.85 * frac)
        cur_critic_lr = args.critic_lr * (1.0 - 0.7 * frac)
        for pg in actor_opt.param_groups:
            pg["lr"] = cur_actor_lr
        for pg in critic_opt.param_groups:
            pg["lr"] = cur_critic_lr

        batch_size = T * N
        mb_size = batch_size // args.minibatches

        t_opt0 = time.perf_counter()
        model.train()
        pg_loss_acc = 0.0
        v_loss_acc = 0.0
        ent_acc = 0.0
        kl_bc_acc = 0.0
        sil_loss_acc = 0.0
        clip_frac_acc = 0.0
        n_mb = 0

        for _ in range(args.ppo_epochs):
            perm = torch.randperm(batch_size, device=device)
            for s in range(0, batch_size, mb_size):
                idx = perm[s : s + mb_size]
                mb_obs = b_obs[idx]
                mb_act = b_act[idx]
                mb_ret = b_ret[idx]
                mb_val_old = b_val[idx]

                # Critic update (independent trunk!)
                new_val = model.critic_value(mb_obs)
                v_clipped = mb_val_old + (new_val - mb_val_old).clamp(-args.clip_coef * 10.0, args.clip_coef * 10.0)
                v_loss = 0.5 * torch.max((new_val - mb_ret).pow(2), (v_clipped - mb_ret).pow(2)).mean()

                critic_opt.zero_grad(set_to_none=True)
                v_loss.backward()
                torch.nn.utils.clip_grad_norm_(model.critic_parameters(), 1.0)
                critic_opt.step()
                v_loss_acc += float(v_loss.item())

                if not is_warmup:
                    mb_logp_old = b_logp[idx]
                    mb_adv = b_adv_norm[idx]

                    new_logits = model.actor_logits(mb_obs)
                    dist = Categorical(logits=new_logits)
                    new_logp = dist.log_prob(mb_act)
                    entropy = dist.entropy().mean()

                    log_ratio = new_logp - mb_logp_old
                    ratio = log_ratio.exp()
                    pg1 = -mb_adv * ratio
                    pg2 = -mb_adv * ratio.clamp(1.0 - args.clip_coef, 1.0 + args.clip_coef)
                    pg_loss = torch.max(pg1, pg2).mean()

                    # Gentle KL regularization toward BC prior (decays to near-zero)
                    with torch.inference_mode():
                        bc_logits = bc_ref.actor_logits(mb_obs)
                        bc_logp_all = F.log_softmax(bc_logits, dim=-1)
                    cur_logp_all = F.log_softmax(new_logits, dim=-1)
                    cur_p_all = cur_logp_all.exp()
                    kl_bc = (cur_p_all * (cur_logp_all - bc_logp_all)).sum(dim=-1).mean()

                    actor_loss = pg_loss - args.ent_coef * entropy + kl_coef * kl_bc

                    # Self-Imitation Learning loss on elite positive-return buffer
                    sil_val = 0.0
                    if args.sil_coef > 0.0:
                        sil_batch = sil_buf.sample(min(1024, mb_size))
                        if sil_batch is not None:
                            so, sa, sr = sil_batch
                            with torch.inference_mode():
                                sv = model.critic_value(so)
                            s_adv = (sr - sv).clamp(min=0.0, max=10.0)
                            if s_adv.sum() > 1e-4:
                                s_logits = model.actor_logits(so)
                                s_nll = F.cross_entropy(s_logits, sa, reduction="none")
                                sil_loss = (s_adv * s_nll).mean()
                                actor_loss = actor_loss + args.sil_coef * sil_loss
                                sil_val = float(sil_loss.item())

                    actor_opt.zero_grad(set_to_none=True)
                    actor_loss.backward()
                    torch.nn.utils.clip_grad_norm_(model.actor_parameters(), 0.5)
                    actor_opt.step()

                    pg_loss_acc += float(pg_loss.item())
                    ent_acc += float(entropy.item())
                    kl_bc_acc += float(kl_bc.item())
                    sil_loss_acc += sil_val
                    clip_frac_acc += float(((ratio - 1.0).abs() > args.clip_coef).float().mean().item())
                n_mb += 1

        dt_opt = time.perf_counter() - t_opt0
        dt_upd = time.perf_counter() - t_u0
        fps = upd_frames / dt_upd
        mean_ep_ahead = upd_ahead_sum / max(1, upd_done_cnt)

        if upd == 1 or upd == args.critic_warmup or upd % 10 == 0 or upd == args.updates:
            phase_tag = "WARM" if is_warmup else "PPO "
            print(
                f"[{phase_tag} {upd:03d}/{args.updates}] {fps:7,.0f} fps "
                f"(roll={dt_roll:.2f}s opt={dt_opt:.2f}s) | "
                f"ev={ev:+.3f} vL={v_loss_acc/n_mb:.3f} pgL={pg_loss_acc/n_mb:+.4f} "
                f"ent={ent_acc/n_mb:.3f} kl={kl_bc_acc/n_mb:.3f} sil={sil_loss_acc/n_mb:.3f} "
                f"clip={100*clip_frac_acc/n_mb:4.1f}% | "
                f"ep(fin={upd_fin:3d} dead={upd_dead:3d} miss={upd_miss:3d} off={upd_off:3d} ahead={mean_ep_ahead:+.0f}f)"
            )

        if upd % args.eval_every == 0 or upd == args.updates:
            ev_res = run_eval(f"u{upd:03d}", upd)
            history.append(ev_res)
            score_key = (
                int(ev_res["full"]["finished"]),
                -float(ev_res["full"]["frames_used"])
                if ev_res["full"]["finished"]
                else float(ev_res["full"]["progress_pct"]),
                float(ev_res["rsi"]["survival_rate"]),
                float(ev_res["rsi"]["mean_frames_ahead"]),
            )
            if score_key > best_score:
                best_score = score_key
                if ev_res["full"]["finished"]:
                    best_finish_frames = min(best_finish_frames, int(ev_res["full"]["frames_used"]))
                save_checkpoint(
                    out_dir / "best.pt",
                    model,
                    {"update": upd, "action_repeat": args.action_repeat, "eval": ev_res},
                )
            # Re-sync training envs after eval
            obs_np, _ = env.reset()
            obs_t = torch.from_numpy(obs_np).to(device)

    save_checkpoint(
        out_dir / "final.pt",
        model,
        {"update": args.updates, "action_repeat": args.action_repeat, "history": history},
    )
    (out_dir / "history.json").write_text(json.dumps(history, indent=2))
    elapsed = time.perf_counter() - t_start
    print(
        f"[done] {args.updates} updates ({total_env_frames:,} engine frames) in {elapsed:.1f}s "
        f"({total_env_frames/elapsed:,.0f} avg fps) | saved to {out_dir}"
    )


if __name__ == "__main__":
    main()
