#!/usr/bin/env python3
"""Hybrid V2 Zero-Prior Engine (Method B):
On-Policy PPO/GAE Policy + Phasic Large-Memory Off-Policy Distributional Value (Chunk-Lambda)
+ Stratified Go-Explore Archive + 6-Ply Deep AlphaZero Tree Search.

Designed for apples-to-apples scientific comparison against Pure Off-Policy (`zero_train.py`)
on the EXACT same 160-dim zero-prior `BallanceZeroEnv`, `BallanceZeroNet`, `VramSequentialReplay`,
`EliteSearchBuffer`, and `evaluate_start_zero`.

Architecture per cycle (~2.0s wall clock):
  1. Double-buffered Rollout (T=256 x 512 envs = 131,072 steps = 262,144 phys frames):
     - Group 0 Rust stepping overlapped with Group 1 GPU BF16 inference.
     - Every transition pushed simultaneously into 12M-25M VRAM `VramSequentialReplay`.
     - Finished runs automatically populate `RecordPool` and export bit-exact `.tas` files.
  2. Exact On-Policy GAE (gamma=0.9999, lam=0.95) using Clipped 3-Head Ensemble Min-Q:
     - Zero OOD bootstrapping error, exact truncation vs termination handling.
     - Clipped PPO policy update + HL-Gauss Distributional Value update (zero BC-KL!).
  3. Phasic Auxiliary Off-Policy Value Consolidation + Overlapped 6-Ply AlphaZero Search:
     - CPU+Search-Stream runs multi-ply real-physics AlphaZero Search from `PhysicsArchive`,
       admitting Pareto-better states and pushing `(pi_search, v_search)` to `EliteSearchBuffer`.
     - Concurrently on RTX 4090 Main Thread: high-UTD BF16 `Chunk-Lambda(H=64)` updates
       on the 12M-25M VRAM Replay (training 3-Head Distributional Q-Ensemble with PPG-style
       policy KL anchor) + Advantage-Gated (`v_target > v_cur`) AlphaZero/Record distillation!
"""

from __future__ import annotations

import argparse
import concurrent.futures
import copy
import faulthandler
import json
import os
import signal
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

RL_DIR = Path(__file__).resolve().parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from zero_model import BallanceZeroNet, hl_gauss_probs  # noqa: E402
from zero_replay import EliteSearchBuffer, VramSequentialReplay  # noqa: E402
from zero_train import (  # noqa: E402
    compute_discounted_returns,
    evaluate_start_zero,
    get_gpu_stats,
    get_rss_gb,
    run_alphazero_search_cycle,
    save_full_checkpoint,
    trigger_virtools_certify,
)


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Ballance Level 01 Hybrid PPO+OffPolicy-Value+AlphaZero")
    p.add_argument("--out-dir", type=str, default="rl/checkpoints/h2h_method_b_hybrid")
    p.add_argument("--records-dir", type=str, default="")
    p.add_argument("--seed-tas", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    p.add_argument(
        "--extra-seed-tas",
        type=str,
        default="results/tas-search/level01/HS01-4741.tas",
    )
    p.add_argument("--resume", type=str, default="")

    # Identical environment & memory config to Method A
    p.add_argument("--num-envs", type=int, default=512)
    p.add_argument("--search-pool", type=int, default=512)
    p.add_argument("--threads", type=int, default=20)
    p.add_argument("--action-repeat", type=int, default=2)
    p.add_argument("--max-steps", type=int, default=4096)
    p.add_argument("--max-archive", type=int, default=8000)
    p.add_argument("--replay-t-ring", type=int, default=24000)
    p.add_argument("--elite-cap", type=int, default=2_000_000)

    # Identical network architecture to Method A
    p.add_argument("--hidden-dim", type=int, default=512)
    p.add_argument("--num-blocks", type=int, default=4)
    p.add_argument("--num-ensemble", type=int, default=3)

    # Hybrid PPO/GAE + Phasic Off-Policy Value + AlphaZero Search hyperparameters
    p.add_argument("--duration-sec", type=float, default=900.0)
    p.add_argument("--rollout-steps", type=int, default=256)
    p.add_argument("--ppo-epochs", type=int, default=3)
    p.add_argument("--ppo-minibatch", type=int, default=8192)
    p.add_argument("--clip-eps", type=float, default=0.15)
    p.add_argument("--ent-coef", type=float, default=0.008)
    p.add_argument("--ent-coef-end", type=float, default=0.002)
    p.add_argument("--vf-coef", type=float, default=1.0)
    p.add_argument("--death-penalty", type=float, default=0.0)
    p.add_argument("--stall-frames", type=int, default=900)
    p.add_argument("--aux-updates", type=int, default=24)
    p.add_argument("--aux-batch-size", type=int, default=8192)
    p.add_argument("--elite-batch", type=int, default=2048)
    p.add_argument("--chunk-len", type=int, default=64)
    p.add_argument("--gae-lambda", type=float, default=0.95)
    p.add_argument("--gamma", type=float, default=0.9999)
    p.add_argument("--lr", type=float, default=3e-4)
    p.add_argument("--lr-end", type=float, default=6e-5)
    p.add_argument("--aux-lr-scale", type=float, default=0.75)
    p.add_argument("--ppg-beta-clone", type=float, default=1.0)
    p.add_argument("--elite-pi-coef", type=float, default=0.20)
    p.add_argument("--tau", type=float, default=0.008)

    # AlphaZero Multi-Ply Search config (identical depth/macro to Method A)
    p.add_argument("--search-cycles-per-iter", type=int, default=3)
    p.add_argument("--search-roots", type=int, default=32)
    p.add_argument("--search-depth", type=int, default=6)
    p.add_argument("--search-macro-frames", type=int, default=20)
    p.add_argument("--start-prob", type=float, default=0.25)
    p.add_argument("--archive-stride", type=int, default=128)
    p.add_argument("--pretrain-steps", type=int, default=300)

    # Logging / Eval / Checkpointing
    p.add_argument("--log-every-sec", type=float, default=15.0)
    p.add_argument("--eval-every-sec", type=float, default=180.0)
    p.add_argument("--save-every-sec", type=float, default=300.0)
    p.add_argument("--compile", action="store_true")
    p.add_argument("--seed", type=int, default=42)
    return p.parse_args()


def main() -> None:
    faulthandler.register(signal.SIGUSR1, all_threads=True)
    args = parse_args()
    torch.manual_seed(args.seed)
    np.random.seed(args.seed)
    torch.backends.cuda.matmul.allow_tf32 = True
    torch.backends.cudnn.allow_tf32 = True
    torch.set_float32_matmul_precision("high")

    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    records_dir = Path(args.records_dir) if args.records_dir else (out_dir / "records")
    records_dir.mkdir(parents=True, exist_ok=True)
    metrics_path = out_dir / "metrics.jsonl"

    print(
        f"[HybridTrain] Starting V2 Hybrid (PPO/GAE + Phasic Off-Policy Value + AlphaZero) "
        f"on {device} | gamma={args.gamma} lam={args.gae_lambda} H_roll={args.rollout_steps} "
        f"out={out_dir}",
        flush=True,
    )

    t_boot = time.perf_counter()
    env = ballance_rl.BallanceZeroEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=args.num_envs,
        action_repeat=args.action_repeat,
        max_steps=args.max_steps,
        max_archive_entries=args.max_archive,
        search_pool_size=args.search_pool,
        threads=args.threads,
        seed=args.seed,
        instant_extra_rewards=True,
    )
    # Pure High-Score objective reward (death_penalty=0.0 eliminates circling loophole mathematically!)
    env.set_config(
        action_repeat=args.action_repeat,
        max_steps=args.max_steps,
        stall_frames=args.stall_frames,
        archive_check_stride=args.archive_stride,
        start_prob=args.start_prob,
        auto_reset=True,
        finish_bonus=20.0,
        death_penalty=args.death_penalty,
        reward_scale=0.01,
    )

    obs_dim = env.obs_dim
    num_actions = env.num_actions
    group_size = env.group_size

    net = BallanceZeroNet(
        obs_dim=obs_dim,
        num_actions=num_actions,
        hidden_dim=args.hidden_dim,
        num_blocks=args.num_blocks,
        num_ensemble=args.num_ensemble,
        num_bins=101,
        v_min=-10.0,
        v_max=65.0,
    ).to(device)
    target_net = copy.deepcopy(net).to(device)
    target_net.eval()
    search_net = copy.deepcopy(net).to(device)
    search_net.eval()
    for p in target_net.parameters():
        p.requires_grad_(False)
    for p in search_net.parameters():
        p.requires_grad_(False)

    optimizer = torch.optim.AdamW(
        net.parameters(), lr=args.lr, weight_decay=1e-4, betas=(0.9, 0.99), fused=True
    )

    if args.resume and Path(args.resume).exists():
        ck = torch.load(args.resume, map_location=device, weights_only=False)
        sd = ck.get("model_state_dict", ck.get("net"))
        tsd = ck.get("target_state_dict", ck.get("target_net", sd))
        net.load_state_dict(sd)
        target_net.load_state_dict(tsd)
        search_net.load_state_dict(sd)
        opt_sd = ck.get("optimizer_state_dict", ck.get("optimizer"))
        if opt_sd is not None:
            try:
                optimizer.load_state_dict(opt_sd)
            except Exception as e:
                print(f"[HybridTrain] warn: skipped optimizer resume ({e})", flush=True)
        print(f"[HybridTrain] Resumed weights from {args.resume}", flush=True)

    replay = VramSequentialReplay(
        num_envs=args.num_envs,
        t_ring=args.replay_t_ring,
        obs_dim=obs_dim,
        device=device,
    )
    record_buf = EliteSearchBuffer(
        capacity=500_000, obs_dim=obs_dim, num_actions=num_actions, device=device
    )
    elite_buf = EliteSearchBuffer(
        capacity=args.elite_cap, obs_dim=obs_dim, num_actions=num_actions, device=device
    )

    # Identical Phase 1 Seed Injection + obs normalization stats (ZERO BC-KL lock!)
    seed_paths = [args.seed_tas]
    if args.extra_seed_tas:
        for sp in args.extra_seed_tas.split(","):
            sp = sp.strip()
            if sp and Path(sp).exists() and sp not in seed_paths:
                seed_paths.append(sp)
    seed_obs_list: list[torch.Tensor] = []
    seed_act_list: list[torch.Tensor] = []
    seed_ret_list: list[torch.Tensor] = []
    seed_np_obs: list[np.ndarray] = []
    for sp in seed_paths:
        sb = env.inject_seed_tas(sp, 192, True)
        seed_np_obs.append(sb["obs"])
        s_obs = torch.from_numpy(sb["obs"]).float()
        s_act = torch.from_numpy(sb["actions"]).long()
        s_rew = sb["rewards"]
        s_done = sb["dones"]
        s_disc = compute_discounted_returns(s_rew, s_done, args.gamma)
        s_pi = (
            F.one_hot(s_act, num_classes=num_actions).float() * 0.94
            + 0.06 / num_actions
        )
        s_rem = torch.from_numpy(sb["rem_time_sec"]).float()
        record_buf.add_batch(
            obs=s_obs,
            act=s_act,
            pi_target=s_pi,
            v_target=torch.from_numpy(s_disc).float(),
            rem_time=s_rem,
            weight=1.0,
        )
        elite_buf.add_batch(
            obs=s_obs,
            act=s_act,
            pi_target=s_pi,
            v_target=torch.from_numpy(s_disc).float(),
            rem_time=s_rem,
            weight=1.0,
        )
        seed_obs_list.append(s_obs)
        seed_act_list.append(s_act)
        seed_ret_list.append(torch.from_numpy(s_disc).float())
        print(
            f"[HybridTrain] Injected seed {sp}: {len(s_act)} steps, "
            f"disc_ret[0]={s_disc[0]:.3f} (gamma={args.gamma}), rem_time[0]={sb['rem_time_sec'][0]:.2f}s",
            flush=True,
        )

    if not args.resume:
        all_seed_obs = np.concatenate(seed_np_obs, axis=0)
        obs_mean = torch.from_numpy(all_seed_obs.mean(axis=0))
        obs_std = torch.from_numpy(all_seed_obs.std(axis=0)).clamp(min=0.05)
        net.set_obs_stats(obs_mean, obs_std)
        target_net.set_obs_stats(obs_mean, obs_std)
        search_net.set_obs_stats(obs_mean, obs_std)

    seed_eval_obs = torch.cat(seed_obs_list, dim=0).to(device)
    seed_eval_act = torch.cat(seed_act_list, dim=0).to(device)
    seed_eval_ret = torch.cat(seed_ret_list, dim=0).to(device)
    if len(seed_eval_obs) > 8192:
        idx_sub = torch.linspace(0, len(seed_eval_obs) - 1, 8192, device=device).long()
        seed_eval_obs = seed_eval_obs[idx_sub]
        seed_eval_act = seed_eval_act[idx_sub]
        seed_eval_ret = seed_eval_ret[idx_sub]

    # Single-threaded torch.compile pre-compilation (zero fork/futex deadlock!)
    train_net = net
    eval_target = target_net
    if args.compile and device.type == "cuda":
        import torch._inductor.config as inductor_cfg

        inductor_cfg.compile_threads = 1
        train_net = torch.compile(net, mode="default")
        eval_target = torch.compile(target_net, mode="default")
        print("[HybridTrain] Pre-compiling BF16 graphs (single-threaded)...", flush=True)
        for bs in sorted({args.ppo_minibatch, args.aux_batch_size, args.elite_batch, 4096, group_size}):
            dummy = torch.zeros((bs, obs_dim), device=device)
            with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                p0, q0, t0 = train_net(dummy)
            (p0.float().sum() + q0.float().sum() + t0.float().sum()).backward()
            optimizer.zero_grad(set_to_none=True)
            with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
                _ = train_net(dummy)
                _ = eval_target(dummy)
        torch.cuda.synchronize()
        print("[HybridTrain] Compile ready.", flush=True)

    # Brief Value + Policy warm-start from RecordPool (~3s, identical to Method A warmup)
    if args.pretrain_steps > 0 and not args.resume:
        net.train()
        for _ in range(args.pretrain_steps):
            eb = record_buf.sample(min(4096, record_buf.size))
            if eb is None:
                break
            e_obs, e_act, e_pi, e_v, e_rt, e_ht, e_w = eb
            e_v_cl = e_v.clamp(net.v_min, net.v_max)
            e_tgt = hl_gauss_probs(e_v_cl, net.support, net.hl_sigma)
            with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                pi_l, q_l, rt_l = train_net(e_obs)
                idx_ea = e_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                q_e = q_l.gather(2, idx_ea).squeeze(2).float()
                loss_q = (-(e_tgt.unsqueeze(0) * F.log_softmax(q_e, dim=-1)).sum(dim=-1).mean(dim=0)).mean()
                loss_p = -(e_pi * F.log_softmax(pi_l.float(), dim=-1)).sum(dim=-1).mean()
                loss_t = torch.zeros((), device=device)
                if e_ht.any():
                    t_probs = hl_gauss_probs(e_rt[e_ht], net.time_support, net.time_sigma)
                    loss_t = -(t_probs * F.log_softmax(rt_l[e_ht].float(), dim=-1)).sum(dim=-1).mean()
                loss = loss_q + 0.5 * loss_p + 0.15 * loss_t
            optimizer.zero_grad(set_to_none=True)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 2.0)
            optimizer.step()
        target_net.load_state_dict(net.state_dict())
        search_net.load_state_dict(net.state_dict())
        with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
            sp, sq, _ = net(seed_eval_obs)
            s_acc = float((sp.float().argmax(dim=-1) == seed_eval_act).float().mean().item())
            s_qmin, _ = net.q_min_mean(sq)
            s_v = (F.softmax(sp.float(), dim=-1) * s_qmin).sum(dim=-1)
            s_mae = float((s_v - seed_eval_ret).abs().mean().item())
        print(
            f"[HybridTrain] Warm-start {args.pretrain_steps} steps done | "
            f"seed_acc={s_acc*100:.2f}% seed_v_mae={s_mae:.3f}",
            flush=True,
        )

    print(
        f"[HybridTrain] Ready in {time.perf_counter() - t_boot:.2f}s | "
        f"params={net.count_parameters()/1e6:.2f}M | replay_cap={replay.capacity/1e6:.2f}M "
        f"({replay.vram_mb()/1024:.2f} GB VRAM) | "
        f"record_cap={record_buf.capacity/1e6:.2f}M + search_cap={elite_buf.capacity/1e6:.2f}M "
        f"({(record_buf.vram_mb()+elite_buf.vram_mb())/1024:.2f} GB VRAM) | "
        f"archive={env.archive_stats()}",
        flush=True,
    )

    # Pre-allocate On-Policy Rollout Buffers directly on GPU VRAM!
    # Shape: [T_roll, 2, group_size, ...] so both groups stay completely contiguous & zero-copy
    t_roll = args.rollout_steps
    roll_obs = torch.empty((t_roll, 2, group_size, obs_dim), dtype=torch.float32, device=device)
    roll_act = torch.empty((t_roll, 2, group_size), dtype=torch.long, device=device)
    roll_logp = torch.empty((t_roll, 2, group_size), dtype=torch.float32, device=device)
    roll_val = torch.empty((t_roll, 2, group_size), dtype=torch.float32, device=device)
    roll_rew = torch.empty((t_roll, 2, group_size), dtype=torch.float32, device=device)
    roll_done = torch.empty((t_roll, 2, group_size), dtype=torch.bool, device=device)
    roll_trunc = torch.empty((t_roll, 2, group_size), dtype=torch.bool, device=device)

    o0_np, _ = env.reset_group(0)
    o1_np, _ = env.reset_group(1)
    obs_g = [
        torch.from_numpy(o0_np).to(device),
        torch.from_numpy(o1_np).to(device),
    ]

    step_exec = concurrent.futures.ThreadPoolExecutor(max_workers=1)
    search_exec = concurrent.futures.ThreadPoolExecutor(max_workers=1)
    search_stream = torch.cuda.Stream(device=device) if device.type == "cuda" else None

    rng = torch.Generator(device=device)
    rng.manual_seed(args.seed + 777)

    # Stats tracking
    total_env_steps = 0
    total_phys_frames = 0
    total_updates = 0
    total_clears = 0
    best_score = 4741
    best_active_frames = 23745
    any_clear_best_score = 0
    any_clear_best_frames = 999999

    t_start = time.perf_counter()
    t_last_log = t_start
    t_last_eval = t_start
    t_last_save = t_start
    next_hour_snap = 1

    win_env_steps = 0
    win_phys_frames = 0
    win_updates = 0
    win_ppo_pi_g = torch.zeros((), device=device)
    win_ppo_vf_g = torch.zeros((), device=device)
    win_ppo_ent_g = torch.zeros((), device=device)
    win_ppo_kl_g = torch.zeros((), device=device)
    win_aux_td_g = torch.zeros((), device=device)
    win_q_mean_g = torch.zeros((), device=device)
    win_q_top_g = torch.zeros((), device=device)
    win_q_std_g = torch.zeros((), device=device)
    win_search_ms = 0.0
    win_search_v_imp = 0.0
    win_search_count = 0
    win_cycles = 0

    num_chunks = max(1, args.aux_batch_size // args.chunk_len)
    eff_aux_batch = num_chunks * args.chunk_len
    total_roll_samples = t_roll * 2 * group_size

    def sample_policy_and_value(o: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
            pi_l, q_l, _ = train_net(o)
        logits = pi_l.float()
        log_probs = F.log_softmax(logits, dim=-1)
        probs = log_probs.exp()
        acts = torch.multinomial(probs, 1, generator=rng).squeeze(-1)
        logp = log_probs.gather(1, acts.unsqueeze(-1)).squeeze(-1)
        # Conservative 3-Head Clipped Ensemble Min-Q expected state value V(s)
        qmin, _ = net.q_min_mean(q_l)
        val = (probs * qmin).sum(dim=-1)
        return acts, logp, val

    def run_bg_search_cycles(n_cycles: int) -> list[dict]:
        out = []
        ctx = torch.cuda.stream(search_stream) if search_stream is not None else torch.no_grad()
        with ctx:
            for _ in range(n_cycles):
                out.append(
                    run_alphazero_search_cycle(
                        env=env,
                        net=search_net,
                        elite_buf=elite_buf,
                        device=device,
                        num_roots=args.search_roots,
                        depth=args.search_depth,
                        macro_frames=args.search_macro_frames,
                        action_repeat=args.action_repeat,
                        gamma=args.gamma,
                        start_prob=0.05,
                    )
                )
        if search_stream is not None:
            search_stream.synchronize()
        return out

    def drain_finished_records() -> None:
        nonlocal total_clears, best_score, best_active_frames, any_clear_best_score, any_clear_best_frames
        recs = env.pop_finished_records(str(records_dir))
        if not recs:
            return
        for rec in recs:
            total_clears += 1
            sc = int(rec["score"])
            af = int(rec["active_frames"])
            if sc > any_clear_best_score or (sc == any_clear_best_score and af < any_clear_best_frames):
                any_clear_best_score = sc
                any_clear_best_frames = af
            is_wr = sc > best_score or (sc == best_score and af < best_active_frames)
            if is_wr:
                best_score = sc
                best_active_frames = af
                print(
                    f"\n*** [NEW RECORD!] score={sc} lives={rec['lives']} "
                    f"active_frames={af} sr_ms={rec['sr_ms']:.2f} "
                    f"pickups={rec['pickup_count']} tas={rec['tas_path']} ***\n",
                    flush=True,
                )
                if rec.get("tas_path"):
                    tp = Path(rec["tas_path"])
                    cert_out = records_dir / f"{tp.stem}_certified.tas"
                    cert_log = records_dir / f"{tp.stem}_certify.log"
                    trigger_virtools_certify(tp, cert_out, cert_log)
            # ONLY re-inject genuine NEW RECORDs (prevents 100+ redundant level reloads & RAM fragmentation!)
            if rec.get("tas_path") and is_wr:
                try:
                    rb = env.inject_seed_tas(rec["tas_path"], 128, True)
                    disc = compute_discounted_returns(rb["rewards"], rb["dones"], args.gamma)
                    r_obs = torch.from_numpy(rb["obs"]).float()
                    r_act = torch.from_numpy(rb["actions"]).long()
                    r_pi = (
                        F.one_hot(r_act, num_classes=num_actions).float() * 0.96
                        + 0.04 / num_actions
                    )
                    r_rem = torch.from_numpy(rb["rem_time_sec"]).float()
                    record_buf.add_batch(
                        r_obs, r_act, r_pi, torch.from_numpy(disc).float(), rem_time=r_rem, weight=2.5
                    )
                    elite_buf.add_batch(
                        r_obs, r_act, r_pi, torch.from_numpy(disc).float(), rem_time=r_rem, weight=2.5
                    )
                except Exception as exc:
                    print(f"[HybridTrain] warn: re-inject record failed: {exc}", flush=True)

    try:
        while (time.perf_counter() - t_start) < args.duration_sec:
            now = time.perf_counter()
            frac = min(1.0, (now - t_start) / max(args.duration_sec, 1.0))
            ent_coef = args.ent_coef + (args.ent_coef_end - args.ent_coef) * frac
            per_beta = 0.4 + 0.6 * frac
            cos_mult = 0.5 * (1.0 + float(np.cos(np.pi * frac)))
            cur_lr = args.lr_end + (args.lr - args.lr_end) * cos_mult

            # ==================================================================
            # PHASE 1: Double-Buffered On-Policy Rollout (T=256 x 512 envs)
            # ==================================================================
            net.eval()
            # Kick off step 0 on group 0 while inferring group 1
            a0, lp0, v0 = sample_policy_and_value(obs_g[0])
            fut = step_exec.submit(env.step_group, 0, a0.to(torch.uint8).cpu().numpy())
            prev_act = [a0, None]
            prev_lp = [lp0, None]
            prev_val = [v0, None]
            prev_obs = [obs_g[0], None]

            for t in range(t_roll):
                # Infer Group 1 while Group 0 is stepping in Rust
                a1, lp1, v1 = sample_policy_and_value(obs_g[1])
                prev_act[1], prev_lp[1], prev_val[1], prev_obs[1] = a1, lp1, v1, obs_g[1]

                # Finish Group 0 Rust step -> immediately launch Group 1 Rust step!
                n_obs0, rew0, done0, trunc0, _ = fut.result()
                fut = step_exec.submit(env.step_group, 1, a1.to(torch.uint8).cpu().numpy())

                # Store Group 0 transition into Rollout Buffer + 12M VRAM Replay
                r0_t = torch.from_numpy(rew0).to(device, non_blocking=True)
                d0_t = torch.from_numpy(done0).to(device, non_blocking=True)
                tr0_t = torch.from_numpy(trunc0).to(device, non_blocking=True)
                roll_obs[t, 0].copy_(prev_obs[0])
                roll_act[t, 0].copy_(prev_act[0])
                roll_logp[t, 0].copy_(prev_lp[0])
                roll_val[t, 0].copy_(prev_val[0])
                roll_rew[t, 0].copy_(r0_t)
                roll_done[t, 0].copy_(d0_t)
                roll_trunc[t, 0].copy_(tr0_t)
                replay.add_group_step(
                    0,
                    prev_obs[0],
                    prev_act[0].to(torch.uint8),
                    r0_t,
                    d0_t,
                    tr0_t,
                )
                obs_g[0] = torch.from_numpy(n_obs0).to(device, non_blocking=True)

                # Infer next Group 0 (if t + 1 < t_roll) while Group 1 is stepping in Rust
                if t + 1 < t_roll:
                    a0, lp0, v0 = sample_policy_and_value(obs_g[0])
                    prev_act[0], prev_lp[0], prev_val[0], prev_obs[0] = a0, lp0, v0, obs_g[0]

                # Finish Group 1 Rust step -> immediately launch next Group 0 Rust step!
                n_obs1, rew1, done1, trunc1, _ = fut.result()
                if t + 1 < t_roll:
                    fut = step_exec.submit(env.step_group, 0, a0.to(torch.uint8).cpu().numpy())
                else:
                    fut = None

                r1_t = torch.from_numpy(rew1).to(device, non_blocking=True)
                d1_t = torch.from_numpy(done1).to(device, non_blocking=True)
                tr1_t = torch.from_numpy(trunc1).to(device, non_blocking=True)
                roll_obs[t, 1].copy_(prev_obs[1])
                roll_act[t, 1].copy_(prev_act[1])
                roll_logp[t, 1].copy_(prev_lp[1])
                roll_val[t, 1].copy_(prev_val[1])
                roll_rew[t, 1].copy_(r1_t)
                roll_done[t, 1].copy_(d1_t)
                roll_trunc[t, 1].copy_(tr1_t)
                replay.add_group_step(
                    1,
                    prev_obs[1],
                    prev_act[1].to(torch.uint8),
                    r1_t,
                    d1_t,
                    tr1_t,
                )
                obs_g[1] = torch.from_numpy(n_obs1).to(device, non_blocking=True)

            total_env_steps += total_roll_samples
            total_phys_frames += total_roll_samples * args.action_repeat
            win_env_steps += total_roll_samples
            win_phys_frames += total_roll_samples * args.action_repeat

            drain_finished_records()

            # ==================================================================
            # PHASE 2: Exact On-Policy GAE (gamma=0.9999, lam=0.95) + Clipped PPO
            # ==================================================================
            with torch.no_grad():
                last_val = torch.empty((2, group_size), dtype=torch.float32, device=device)
                for g in (0, 1):
                    _, _, lv = sample_policy_and_value(obs_g[g])
                    last_val[g] = lv

                adv = torch.empty((t_roll, 2, group_size), dtype=torch.float32, device=device)
                last_gae = torch.zeros((2, group_size), dtype=torch.float32, device=device)
                gam = args.gamma
                lam = args.gae_lambda
                for t in range(t_roll - 1, -1, -1):
                    next_v = last_val if t == t_roll - 1 else roll_val[t + 1]
                    done_t = roll_done[t]
                    trunc_t = roll_trunc[t]
                    # True terminal (`done_t`): bootstrap 0; truncation (`trunc_t` & not `done_t`):
                    # next obs was auto-reset so break GAE chain cleanly & bootstrap current V!
                    not_term = (~done_t).float()
                    not_reset = (~(done_t | trunc_t)).float()
                    # For non-reset steps next_v is V(s_{t+1}); for trunc steps use roll_val[t]
                    # (conservative zero-TD bootstrap at auto-reset boundary).
                    boot_v = torch.where(trunc_t & (~done_t), roll_val[t], next_v)
                    delta = roll_rew[t] + gam * not_term * boot_v - roll_val[t]
                    last_gae = delta + gam * lam * not_reset * last_gae
                    adv[t] = last_gae

                ret = (adv + roll_val).clamp(net.v_min, net.v_max)

            # Flatten [T, 2, G] -> [N]
            flat_obs = roll_obs.reshape(total_roll_samples, obs_dim)
            flat_act = roll_act.reshape(total_roll_samples)
            flat_old_logp = roll_logp.reshape(total_roll_samples)
            flat_adv = adv.reshape(total_roll_samples)
            flat_ret = ret.reshape(total_roll_samples)
            # Exclude auto-reset trunc steps from policy loss only? No, keep valid (not trunc) mask
            flat_valid = (~roll_trunc).reshape(total_roll_samples).float()
            # Normalize advantages over valid samples
            v_sum = flat_valid.sum().clamp(min=1.0)
            adv_mean = (flat_adv * flat_valid).sum() / v_sum
            adv_var = (((flat_adv - adv_mean) ** 2) * flat_valid).sum() / v_sum
            flat_adv_norm = (flat_adv - adv_mean) / (adv_var.sqrt() + 1e-6)

            net.train()
            mb_size = args.ppo_minibatch
            n_mb = total_roll_samples // mb_size
            for pg in optimizer.param_groups:
                pg["lr"] = cur_lr

            for _ in range(args.ppo_epochs):
                perm = torch.randperm(total_roll_samples, device=device)
                for m in range(n_mb):
                    idx = perm[m * mb_size : (m + 1) * mb_size]
                    mb_obs = flat_obs[idx]
                    mb_act = flat_act[idx]
                    mb_old_lp = flat_old_logp[idx]
                    mb_adv = flat_adv_norm[idx]
                    mb_ret = flat_ret[idx]
                    mb_val_m = flat_valid[idx]
                    mb_tgt_probs = hl_gauss_probs(mb_ret, net.support, net.hl_sigma)

                    with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                        pi_l, q_l, _ = train_net(mb_obs)
                        log_probs = F.log_softmax(pi_l.float(), dim=-1)
                        probs = log_probs.exp()
                        new_lp = log_probs.gather(1, mb_act.unsqueeze(-1)).squeeze(-1)
                        log_ratio = (new_lp - mb_old_lp).clamp(-10.0, 10.0)
                        ratio = log_ratio.exp()

                        pg1 = -mb_adv * ratio
                        pg2 = -mb_adv * ratio.clamp(1.0 - args.clip_eps, 1.0 + args.clip_eps)
                        v_cnt = mb_val_m.sum().clamp(min=1.0)
                        loss_pi = (torch.maximum(pg1, pg2) * mb_val_m).sum() / v_cnt
                        entropy = -(probs * log_probs).sum(dim=-1)
                        loss_ent = -(entropy * mb_val_m).sum() / v_cnt

                        # Train 3-Head HL-Gauss Distributional Q-Ensemble on taken action -> GAE return!
                        idx_a = mb_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                        q_taken = q_l.gather(2, idx_a).squeeze(2).float()
                        ce_vf = -(mb_tgt_probs.unsqueeze(0) * F.log_softmax(q_taken, dim=-1)).sum(dim=-1)
                        loss_vf = (ce_vf.mean(dim=0) * mb_val_m).sum() / v_cnt

                        loss = loss_pi + args.vf_coef * loss_vf + ent_coef * loss_ent

                    optimizer.zero_grad(set_to_none=True)
                    loss.backward()
                    torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
                    optimizer.step()

                    total_updates += 1
                    win_updates += 1
                    with torch.no_grad():
                        approx_kl = ((ratio - 1.0) - log_ratio).mean()
                        win_ppo_pi_g += loss_pi.detach()
                        win_ppo_vf_g += loss_vf.detach()
                        win_ppo_ent_g += entropy.mean().detach()
                        win_ppo_kl_g += approx_kl.detach()

            # ==================================================================
            # PHASE 3: Phasic Off-Policy Large-Memory Value Consolidation
            #          + Overlapped 6-Ply Deep AlphaZero Tree Search!
            # ==================================================================
            # Snapshot weights to search_net & launch Rust 6-ply AlphaZero Search in parallel!
            search_net.load_state_dict(net.state_dict())
            if device.type == "cuda":
                torch.cuda.synchronize()
            search_fut = search_exec.submit(run_bg_search_cycles, args.search_cycles_per_iter)

            # Concurrently run High-UTD BF16 Off-Policy Chunk-Lambda Value + Elite Search Distillation!
            if min(replay.size_per_group) > args.chunk_len + 16:
                for pg in optimizer.param_groups:
                    pg["lr"] = cur_lr * args.aux_lr_scale

                for u in range(args.aux_updates):
                    obs_seq, act_seq, rew_seq, done_seq, trunc_seq, c_isw, t_seq, e_seq = (
                        replay.sample_chunks(
                            num_chunks=num_chunks, chunk_len=args.chunk_len, per_beta=per_beta
                        )
                    )
                    c_sz, h_len = act_seq.shape
                    b_obs = obs_seq[:, :h_len, :].reshape(eff_aux_batch, obs_dim)
                    b_act = act_seq.reshape(eff_aux_batch)
                    b_valid = (~trunc_seq).reshape(eff_aux_batch).float()
                    b_isw = c_isw.unsqueeze(1).expand(-1, h_len).reshape(eff_aux_batch) * b_valid

                    with torch.no_grad():
                        obs_tail = obs_seq[:, 1:, :].reshape(eff_aux_batch, obs_dim)
                        with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                            # PPG anchor logits from search_net (snapshot of post-PPO policy!)
                            anchor_pi_l, _, _ = search_net(b_obs)
                            next_pi_on, next_q_on, _ = train_net(obs_tail)
                            _, next_q_tg, _ = eval_target(obs_tail)
                            cur_pi_tg, cur_q_tg, _ = eval_target(b_obs)

                        anchor_probs = F.softmax(anchor_pi_l.float(), dim=-1)
                        cur_qmin_tg, _ = target_net.q_min_mean(cur_q_tg)
                        v_cur_seq = (
                            (F.softmax(cur_pi_tg.float(), dim=-1) * cur_qmin_tg)
                            .sum(dim=-1)
                            .view(c_sz, h_len)
                        )

                        next_qmin_tg, _ = target_net.q_min_mean(next_q_tg)
                        next_probs = F.softmax(next_pi_on.float(), dim=-1)
                        next_qm_on, _ = net.q_min_mean(next_q_on)
                        in_sup = (next_probs > 0.02).float()
                        best_na = (next_qm_on - (1.0 - in_sup) * 1e4).argmax(dim=-1)
                        idx_flat = torch.arange(eff_aux_batch, device=device)
                        v_next_opt = next_qmin_tg[idx_flat, best_na]
                        v_next_exp = (next_probs * next_qmin_tg).sum(dim=-1)
                        v_next_seq = (0.50 * v_next_opt + 0.50 * v_next_exp).view(c_sz, h_len)

                        g_lam = torch.empty((c_sz, h_len), dtype=torch.float32, device=device)
                        next_ret = v_next_seq[:, h_len - 1]
                        lam = args.gae_lambda
                        gam = args.gamma
                        for t in range(h_len - 1, -1, -1):
                            r_t = rew_seq[:, t]
                            d_t = done_seq[:, t]
                            tr_t = trunc_seq[:, t]
                            v_t1 = v_next_seq[:, t]
                            cont = (~d_t).float()
                            boot = (1.0 - lam) * v_t1 + lam * next_ret
                            ret_t = r_t + gam * cont * boot
                            g_lam[:, t] = ret_t
                            next_ret = torch.where(d_t | tr_t, v_cur_seq[:, t], ret_t)

                        td_target = g_lam.reshape(eff_aux_batch).clamp(net.v_min, net.v_max)
                        tgt_probs = hl_gauss_probs(td_target, net.support, net.hl_sigma)

                    with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                        pi_l, q_l, _ = train_net(b_obs)
                        idx_a = b_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                        q_taken = q_l.gather(2, idx_a).squeeze(2).float()
                        ce_td = -(tgt_probs.unsqueeze(0) * F.log_softmax(q_taken, dim=-1)).sum(dim=-1)
                        loss_td = (ce_td.mean(dim=0) * b_isw).sum() / b_valid.sum().clamp(min=1.0)
                        # PPG behavioral clone anchor: lets Value update shared trunk WITHOUT hurting PPO policy!
                        loss_clone = F.kl_div(
                            F.log_softmax(pi_l.float(), dim=-1), anchor_probs, reduction="batchmean"
                        )
                        with torch.no_grad():
                            qm_c, qt_c, qs_c = net.q_stats(q_l.detach(), top_frac=0.15)

                    # Advantage-Gated AlphaZero Search + Verified RecordPool Distillation!
                    # Only pulls policy toward elite/search targets where v_target > v_cur(s)
                    # -> ZERO BC-KL lock! Automatically drops old seeds once RL finds better lines!
                    loss_eq = torch.zeros((), device=device)
                    loss_epi = torch.zeros((), device=device)
                    loss_rt = torch.zeros((), device=device)
                    half_eb = args.elite_batch // 2
                    rb_s = record_buf.sample(half_eb)
                    sb_s = elite_buf.sample(args.elite_batch - half_eb)
                    eb = (
                        tuple(torch.cat([a, b], dim=0) for a, b in zip(rb_s, sb_s, strict=True))
                        if (rb_s is not None and sb_s is not None)
                        else (sb_s if sb_s is not None else rb_s)
                    )
                    if eb is not None:
                        e_obs, e_act, e_pi, e_v, e_rt, e_ht, e_w = eb
                        e_v_cl = e_v.clamp(net.v_min, net.v_max)
                        e_tgt_p = hl_gauss_probs(e_v_cl, net.support, net.hl_sigma)
                        with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
                            ep_tg, eq_tg, _ = eval_target(e_obs)
                            eq_min, _ = target_net.q_min_mean(eq_tg)
                            ev_cur = (F.softmax(ep_tg.float(), dim=-1) * eq_min).sum(dim=-1)
                            # Self-Imitation / AlphaZero positive advantage gate!
                            adv_gate = ((e_v_cl - ev_cur) > 0.02).float()
                        with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                            epi_l, eq_l, ert_l = train_net(e_obs)
                            idx_ea = e_act.view(1, -1, 1, 1).expand(
                                net.num_ensemble, -1, 1, net.num_bins
                            )
                            eq_taken = eq_l.gather(2, idx_ea).squeeze(2).float()
                            ece_q = -(e_tgt_p.unsqueeze(0) * F.log_softmax(eq_taken, dim=-1)).sum(dim=-1)
                            loss_eq = (ece_q.mean(dim=0) * e_w).mean()
                            ce_epi = -(e_pi * F.log_softmax(epi_l.float(), dim=-1)).sum(dim=-1)
                            loss_epi = (ce_epi * e_w * adv_gate).sum() / (e_w * adv_gate).sum().clamp(min=1.0)
                            if e_ht.any():
                                t_probs = hl_gauss_probs(e_rt[e_ht], net.time_support, net.time_sigma)
                                loss_rt = -(t_probs * F.log_softmax(ert_l[e_ht].float(), dim=-1)).sum(dim=-1).mean()

                    loss_aux = (
                        loss_td
                        + args.ppg_beta_clone * loss_clone
                        + 0.50 * loss_eq
                        + args.elite_pi_coef * loss_epi
                        + 0.05 * loss_rt
                    )
                    optimizer.zero_grad(set_to_none=True)
                    loss_aux.backward()
                    torch.nn.utils.clip_grad_norm_(net.parameters(), 2.0)
                    optimizer.step()

                    total_updates += 1
                    win_updates += 1
                    with torch.no_grad():
                        win_aux_td_g += loss_td.detach()
                        win_q_mean_g += qm_c.mean().detach()
                        win_q_top_g += qt_c.mean().detach()
                        win_q_std_g += qs_c.mean().detach()

                    if (u + 1) % 8 == 0:
                        with torch.no_grad():
                            new_p = (
                                (ce_td.mean(dim=0).view(c_sz, h_len).mean(dim=1) + 0.05)
                                .clamp(0.05, 50.0)
                            )
                            replay.update_priorities(t_seq[:, 0], e_seq[:, 0], new_p)

                # Soft EMA update of Target Ensemble
                with torch.no_grad():
                    for p, tp in zip(net.parameters(), target_net.parameters(), strict=True):
                        tp.data.lerp_(p.data, args.tau)

            # Join background AlphaZero Search
            s_results = search_fut.result()
            for sm in s_results:
                win_search_ms += sm["search_ms"]
                win_search_v_imp += sm["v_imp_mean"]
                win_search_count += 1
            drain_finished_records()
            win_cycles += 1

            # ==================================================================
            # Logging, Start-0 Eval, Checkpointing
            # ==================================================================
            now = time.perf_counter()
            if now - t_last_log >= args.log_every_sec:
                dt_log = max(now - t_last_log, 1e-6)
                astats = env.archive_stats()
                gpu_u, vram_gb = get_gpu_stats()
                ram_gb = get_rss_gb()
                n_ppo = max(1, win_cycles * args.ppo_epochs * n_mb)
                n_aux = max(1, win_cycles * args.aux_updates)
                ns = max(1, win_search_count)
                ppo_pi_v = float(win_ppo_pi_g.item()) / n_ppo
                ppo_vf_v = float(win_ppo_vf_g.item()) / n_ppo
                ppo_ent_v = float(win_ppo_ent_g.item()) / n_ppo
                ppo_kl_v = float(win_ppo_kl_g.item()) / n_ppo
                td_v = float(win_aux_td_g.item()) / n_aux
                qm_v = float(win_q_mean_g.item()) / n_aux
                qt_v = float(win_q_top_g.item()) / n_aux
                qs_v = float(win_q_std_g.item()) / n_aux
                row = {
                    "elapsed_sec": round(now - t_start, 1),
                    "total_steps": total_env_steps,
                    "total_frames": total_phys_frames,
                    "total_updates": total_updates,
                    "env_fps": round(win_phys_frames / dt_log, 1),
                    "iter_sps": round(win_env_steps / dt_log, 1),
                    "learner_ups": round(win_updates / dt_log, 2),
                    "gpu_util": gpu_u,
                    "vram_gb": round(vram_gb, 2),
                    "ram_gb": round(ram_gb, 2),
                    "ppo_pi_loss": round(ppo_pi_v, 4),
                    "ppo_vf_loss": round(ppo_vf_v, 4),
                    "ppo_ent": round(ppo_ent_v, 4),
                    "ppo_kl": round(ppo_kl_v, 5),
                    "td_loss": round(td_v, 4),
                    "q_mean": round(qm_v, 3),
                    "q_top": round(qt_v, 3),
                    "q_std": round(qs_v, 4),
                    "search_ms": round(win_search_ms / ns, 2) if win_search_count else 0.0,
                    "search_v_imp": round(win_search_v_imp / ns, 4) if win_search_count else 0.0,
                    "archive_cells": astats["num_cells"],
                    "archive_entries": astats["live_entries"],
                    "archive_imp": astats["total_improvements"],
                    "archive_evict": astats["total_evictions"],
                    "replay_fill": replay.total_size,
                    "elite_fill": elite_buf.size,
                    "clears": total_clears,
                    "best_clear_score": any_clear_best_score,
                    "best_clear_frames": any_clear_best_frames,
                    "wr_score": best_score,
                    "wr_frames": best_active_frames,
                }
                with open(metrics_path, "a", encoding="utf-8") as mf:
                    mf.write(json.dumps(row) + "\n")
                print(
                    f"[{row['elapsed_sec']:7.1f}s] fps={row['env_fps']:,.0f} sps={row['iter_sps']:,.0f} "
                    f"ups={row['learner_ups']:5.1f} GPU={gpu_u:4.0f}% VRAM={vram_gb:4.1f}G RAM={ram_gb:4.1f}G | "
                    f"vf={row['ppo_vf_loss']:.3f} td={row['td_loss']:.3f} ent={row['ppo_ent']:.3f} kl={row['ppo_kl']:.4f} "
                    f"Q={row['q_mean']:.2f}/{row['q_top']:.2f}±{row['q_std']:.3f} | "
                    f"arch={row['archive_cells']}c/{row['archive_entries']}e(+{row['archive_imp']}imp) "
                    f"srch={row['search_ms']:.1f}ms(dV={row['search_v_imp']:+.3f}) | "
                    f"clears={total_clears} best={any_clear_best_score}/{any_clear_best_frames}f",
                    flush=True,
                )
                t_last_log = now
                win_env_steps = 0
                win_phys_frames = 0
                win_updates = 0
                win_ppo_pi_g.zero_()
                win_ppo_vf_g.zero_()
                win_ppo_ent_g.zero_()
                win_ppo_kl_g.zero_()
                win_aux_td_g.zero_()
                win_q_mean_g.zero_()
                win_q_top_g.zero_()
                win_q_std_g.zero_()
                win_search_ms = 0.0
                win_search_v_imp = 0.0
                win_search_count = 0
                win_cycles = 0

            if now - t_last_eval >= args.eval_every_sec:
                net.eval()
                t_ev0 = time.perf_counter()
                ev = evaluate_start_zero(env, net, device, eval_slots=32, max_eval_steps=12_800)
                ev_dt = time.perf_counter() - t_ev0
                with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
                    sp, sq, _ = net(seed_eval_obs)
                    sp_probs = F.softmax(sp.float(), dim=-1)
                    s_acc = float((sp_probs.argmax(dim=-1) == seed_eval_act).float().mean().item())
                    s_ent = float((-(sp_probs * (sp_probs.clamp(min=1e-8)).log()).sum(dim=-1)).mean().item())
                    s_qmin, _ = net.q_min_mean(sq)
                    s_v = (sp_probs * s_qmin).sum(dim=-1)
                    s_mae = float((s_v - seed_eval_ret).abs().mean().item())
                print(
                    f"  [EVAL Start-0 @ {now - t_start:6.1f}s] clears={ev['clears']}/{ev['eval_slots']} "
                    f"(greedy={ev['greedy_clears']}/8, {ev['clear_rate']*100:.1f}%) "
                    f"max_sec={ev['max_sec']}/3 max_pk={ev['max_pk']}/15 "
                    f"mean_ret={ev['mean_ret']:+.2f} max_ret={ev['max_ret']:+.2f} "
                    f"mean_f={ev['mean_frames']:.0f} max_f={ev['max_frames']} eval_sec={ev_dt:.1f}s | "
                    f"seed_acc={s_acc*100:.2f}% seed_ent={s_ent:.3f} seed_v_mae={s_mae:.3f}",
                    flush=True,
                )
                drain_finished_records()
                t_last_eval = time.perf_counter()

            if now - t_last_save >= args.save_every_sec:
                meta_snap = {
                    "elapsed_sec": now - t_start,
                    "total_steps": total_env_steps,
                    "total_updates": total_updates,
                    "best_score": best_score,
                    "best_active_frames": best_active_frames,
                }
                save_full_checkpoint(out_dir / "latest.pt", net, target_net, optimizer, meta_snap)
                if (now - t_start) >= next_hour_snap * 3600.0:
                    save_full_checkpoint(
                        out_dir / f"hour_{next_hour_snap}.pt", net, target_net, optimizer, meta_snap
                    )
                    next_hour_snap += 1
                t_last_save = now
    finally:
        step_exec.shutdown(wait=False)
        search_exec.shutdown(wait=False)
        save_full_checkpoint(
            out_dir / "final.pt",
            net,
            target_net,
            optimizer,
            {
                "elapsed_sec": time.perf_counter() - t_start,
                "total_steps": total_env_steps,
                "total_updates": total_updates,
                "best_score": best_score,
                "best_active_frames": best_active_frames,
            },
        )
        print(
            f"[HybridTrain] Finished cleanly. Saved {out_dir / 'final.pt'} | "
            f"total_steps={total_env_steps:,} total_updates={total_updates:,} | "
            f"clears={total_clears} best_clear={any_clear_best_score}/{any_clear_best_frames}f | "
            f"WR={best_score}/{best_active_frames}f",
            flush=True,
        )


if __name__ == "__main__":
    main()
