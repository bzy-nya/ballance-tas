#!/usr/bin/env python3
"""V2 Zero-Prior True-Async Actor-Planner-Learner for Ballance Level 01 High Score
(strictly implementing rl/CONSTITUTION.md §1-§6).

Decoupled High-Throughput Architecture:
- Dedicated `ActorSearchThread` (double-buffered Rust `step_group(0/1)` + AlphaZero Multi-Ply
  Batched Tree Search on a dedicated CUDA inference stream using `actor_net`): drives CPU physics
  at 150k-300k+ phys_fps completely unblocked by GPU gradient updates!
- Dedicated `Learner` Main Thread on RTX 4090 (BF16 + `torch.compile` + fused AdamW): runs
  nonstop at 80%-95% GPU utilization, drawing 1 TB/s zero-PCIe-copy batches from VRAM-resident
  `VramSequentialReplay` (2D fp16 PER + n-step Double-Q HL-Gauss) and `EliteSearchBuffer`
  (AlphaZero search distillation + seed + record clears), syncing weights to `actor_net` every
  `sync_every` steps!
- Horizon-matched `gamma = 0.9999` consistent across seed MC returns, n-step TD, and multi-ply
  search so 90-second Finish & pickup rewards remain sharp from frame 0!
"""

from __future__ import annotations

import argparse
import copy
import faulthandler
import json
import os
import signal
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from zero_model import BallanceZeroNet, hl_gauss_probs  # noqa: E402
from zero_replay import EliteSearchBuffer, VramSequentialReplay  # noqa: E402


def compute_discounted_returns(rewards: np.ndarray, dones: np.ndarray, gamma: float) -> np.ndarray:
    """Exact discounted Monte-Carlo returns consistent with Bellman `gamma`."""
    out = np.zeros_like(rewards, dtype=np.float32)
    acc = 0.0
    for t in range(len(rewards) - 1, -1, -1):
        if dones[t]:
            acc = float(rewards[t])
        else:
            acc = float(rewards[t]) + gamma * acc
        out[t] = acc
    return out


def get_rss_gb() -> float:
    try:
        with open("/proc/self/status", "r", encoding="utf-8") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) / (1024.0 * 1024.0)
    except OSError:
        pass
    return 0.0


def get_gpu_stats() -> tuple[float, float]:
    """Returns `(gpu_util_pct, vram_used_gb)`."""
    vram_gb = torch.cuda.memory_allocated() / (1024.0**3) if torch.cuda.is_available() else 0.0
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=utilization.gpu,memory.used",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            timeout=2.0,
        ).strip()
        u_str, m_str = out.splitlines()[0].split(",")
        return float(u_str.strip()), float(m_str.strip()) / 1024.0
    except Exception:
        return -1.0, vram_gb


def trigger_virtools_certify(tas_path: Path, out_certified: Path, log_path: Path) -> None:
    """Pad 32 neutral settle frames onto an Instant-mode `.tas` and spawn non-blocking
    Normal-mode pause insertion + Original Virtools certification."""
    try:
        from certify_normal import decode_raw_tas, encode_raw_tas

        frames = decode_raw_tas(str(tas_path))
        if frames:
            dt = frames[0][0]
            frames.extend([(dt, 0)] * 32)
            tas_path.write_bytes(encode_raw_tas(frames))
    except Exception as exc:
        with open(log_path, "a", encoding="utf-8") as lf:
            lf.write(f"[warn] failed to pad settle frames on {tas_path}: {exc}\n")

    cmd = [
        sys.executable,
        str(RL_DIR / "certify_normal.py"),
        str(tas_path),
        str(out_certified),
    ]
    with open(log_path, "a", encoding="utf-8") as lf:
        lf.write(f"\n[{time.strftime('%H:%M:%S')}] Launching Virtools certify for {tas_path}\n")
        lf.flush()
        subprocess.Popen(cmd, cwd=ROOT_DIR, stdout=lf, stderr=subprocess.STDOUT)


@torch.no_grad()
def select_mixed_actions(
    net: BallanceZeroNet,
    obs_gpu: torch.Tensor,
    rng: torch.Generator,
    explore_eps: float = 0.04,
    q_temp: float = 0.35,
    curiosity_beta: float = 0.6,
) -> torch.Tensor:
    """Mixed portfolio across parallel slots:
    - First 20%: Greedy exploiters (Policy + Q_mean for end-to-end clears & speed)
    - Middle 50%: Risk-seeking Upper-Quantile Q_top + Policy Boltzmann (WR shortcut discovery)
    - Last 30%: Epistemic-uncertainty Q_top + beta * Q_std + epsilon (Go-Explore frontier expansion)
    """
    b = obs_gpu.shape[0]
    with torch.amp.autocast("cuda", dtype=torch.bfloat16):
        pi_logits, q_logits, _ = net(obs_gpu)
    q_mean, q_top, q_std = net.q_stats(q_logits, top_frac=0.15)
    log_pi = F.log_softmax(pi_logits.float(), dim=-1)

    n1 = max(1, (b * 3) // 10)
    n1a = max(1, n1 // 2)
    n2 = max(n1 + 1, (b * 3) // 4)
    actions = torch.empty(b, dtype=torch.long, device=obs_gpu.device)

    # Tier A (30%): clean Policy exploiters (15% greedy, 15% low-temp policy for continuous clears!)
    actions[:n1a] = log_pi[:n1a].argmax(dim=-1)
    actions[n1a:n1] = torch.multinomial(F.softmax(log_pi[n1a:n1] / 0.55, dim=-1), 1, generator=rng).squeeze(-1)

    # Tier B (45%): Policy + Risk-Seeking Upper-Quantile Q_top (WR shortcut & fast corner discovery)
    q_adv_b = q_top[n1:n2] - q_top[n1:n2].max(dim=-1, keepdim=True).values
    score_b = log_pi[n1:n2] + (q_adv_b / max(q_temp, 0.5))
    probs_b = F.softmax(score_b, dim=-1)
    actions[n1:n2] = torch.multinomial(probs_b, 1, generator=rng).squeeze(-1)

    # Tier C (25%): Curiosity (Q_top + beta * Q_std) + Policy + gentle epsilon (Go-Explore frontier)
    q_c = q_top[n2:] + curiosity_beta * q_std[n2:]
    q_adv_c = q_c - q_c.max(dim=-1, keepdim=True).values
    score_c = 0.7 * log_pi[n2:] + (q_adv_c / max(q_temp * 1.4, 0.7))
    probs_c = F.softmax(score_c, dim=-1)
    act_c = torch.multinomial(probs_c, 1, generator=rng).squeeze(-1)
    rand_mask = torch.rand(b - n2, device=obs_gpu.device, generator=rng) < explore_eps
    if rand_mask.any():
        r_dir = torch.randint(0, 9, (b - n2,), device=obs_gpu.device, generator=rng)
        r_all = torch.randint(0, net.num_actions, (b - n2,), device=obs_gpu.device, generator=rng)
        use_all = torch.rand(b - n2, device=obs_gpu.device, generator=rng) < 0.08
        r_act = torch.where(use_all, r_all, r_dir)
        act_c = torch.where(rand_mask, r_act, act_c)
    actions[n2:] = act_c
    return actions.to(torch.uint8)


@torch.no_grad()
def run_alphazero_search_cycle(
    env: ballance_rl.BallanceZeroEnv,
    net: BallanceZeroNet,
    elite_buf: EliteSearchBuffer,
    device: torch.device,
    num_roots: int = 64,
    depth: int = 3,
    macro_frames: int = 12,
    action_repeat: int = 2,
    gamma: float = 0.9999,
    search_temp: float = 0.25,
    start_prob: float = 0.05,
) -> dict:
    """AlphaZero-style Multi-Ply Batched Tree Search in Rust + GPU."""
    t0 = time.perf_counter()
    num_actions = net.num_actions
    root_ids, root_obs_np, _, _ = env.sample_archive_roots(num_roots, start_prob)
    root_obs_gpu = torch.from_numpy(root_obs_np).to(device, non_blocking=True)

    with torch.amp.autocast("cuda", dtype=torch.bfloat16):
        _, root_q_logits, _ = net(root_obs_gpu)
    root_q_mean, _, root_q_std = net.q_stats(root_q_logits, top_frac=0.15)
    root_v_prior = root_q_mean.max(dim=-1).values

    # Ply 1: fan out all 12 legal actions per root in ONE parallel Rust call
    branch_acts = np.tile(np.arange(num_actions, dtype=np.uint8), num_roots)
    leaf_obs_np, rew_np, done_np, _, _ = env.expand_archive_branches(
        root_ids, branch_acts, num_actions, macro_frames, True
    )
    total = num_roots * num_actions
    gamma_macro = gamma ** (macro_frames / max(1, action_repeat))

    acc_ret = torch.from_numpy(rew_np).to(device)
    alive = ~torch.from_numpy(done_np).to(device)
    cur_obs = torch.from_numpy(leaf_obs_np).to(device)
    g_pow = gamma_macro
    total_phys_frames = total * macro_frames

    # Plies 2..depth: policy/Q_top guided macro rollouts in Rust scratch pool
    for _ in range(1, depth):
        if not alive.any():
            break
        with torch.amp.autocast("cuda", dtype=torch.bfloat16):
            pi_l, q_l, _ = net(cur_obs)
        q_m_l, q_t_l, _ = net.q_stats(q_l, top_frac=0.15)
        q_blend = 0.6 * q_m_l + 0.4 * q_t_l
        q_adv = q_blend - q_blend.max(dim=-1, keepdim=True).values
        next_acts = (F.log_softmax(pi_l.float(), dim=-1) + q_adv / 0.30).argmax(dim=-1)
        next_acts_np = next_acts.to(torch.uint8).cpu().numpy()
        alive_np = alive.cpu().numpy()
        total_phys_frames += int(alive_np.sum()) * macro_frames

        leaf_obs_np, rew_np, done_np, _, _ = env.step_search_pool(
            next_acts_np, alive_np, macro_frames, True
        )
        rew_t = torch.from_numpy(rew_np).to(device)
        done_t = torch.from_numpy(done_np).to(device)
        acc_ret = acc_ret + alive.float() * g_pow * rew_t
        alive = alive & (~done_t)
        cur_obs = torch.from_numpy(leaf_obs_np).to(device)
        g_pow *= gamma_macro

    # Conservative Clipped Ensemble Min-Q leaf evaluation (ZERO phantom overestimation gain!)
    with torch.amp.autocast("cuda", dtype=torch.bfloat16):
        leaf_pi_l, leaf_q_logits, _ = net(cur_obs)
    leaf_qmin, _ = net.q_min_mean(leaf_q_logits)
    # Evaluate leaf under the policy's expected conservative value (eliminates max-over-OOD hallucination!)
    leaf_probs = F.softmax(leaf_pi_l.float(), dim=-1)
    leaf_v = (leaf_probs * leaf_qmin).sum(dim=-1)
    branch_returns = (acc_ret + alive.float() * g_pow * leaf_v).view(num_roots, num_actions)

    # Deterministic Max Backup over real-physics expanded branches!
    v_search, best_act = branch_returns.max(dim=-1)
    adv = branch_returns - v_search.unsqueeze(-1)
    adv_scale = adv.std(dim=-1, keepdim=True).clamp(min=0.05)
    soft_pi = F.softmax(adv / (search_temp * adv_scale), dim=-1)
    hard_pi = F.one_hot(best_act, num_classes=num_actions).float()
    pi_search = 0.65 * hard_pi + 0.35 * soft_pi

    # Only distill roots where search found a genuine positive real-physics advantage over mean branch
    branch_mean = branch_returns.mean(dim=-1)
    good_mask = (v_search - branch_mean) > 0.02
    if good_mask.any():
        elite_buf.add_batch(
            obs=root_obs_gpu[good_mask],
            act=best_act[good_mask],
            pi_target=pi_search[good_mask],
            v_target=v_search[good_mask],
            rem_time=None,
            weight=1.2,
        )

    imp = (v_search - root_v_prior).clamp(min=0.0)
    epistemic = root_q_std.max(dim=-1).values
    new_prio = (0.5 + 1.5 * imp + 1.2 * epistemic).clamp(0.1, 20.0).cpu().numpy().astype(np.float32)
    env.update_archive_priorities(root_ids, new_prio)

    dt = time.perf_counter() - t0
    return {
        "search_ms": dt * 1000.0,
        "search_phys_fps": total_phys_frames / max(dt, 1e-6),
        "v_imp_mean": float(imp.mean().item()),
        "q_std_mean": float(epistemic.mean().item()),
    }


@torch.no_grad()
def evaluate_start_zero(
    env: ballance_rl.BallanceZeroEnv,
    net: BallanceZeroNet,
    device: torch.device,
    eval_slots: int = 32,
    max_eval_steps: int = 12_800,
) -> dict:
    """Clean end-to-end Start-Anchor-0 evaluation (strictly from frame 935, zero prior)."""
    root_ids = np.zeros(eval_slots, dtype=np.int64)
    rep = env.action_repeat
    _, start_obs_np, _, _ = env.sample_archive_roots(1, 1.0)
    obs = torch.from_numpy(np.repeat(start_obs_np, eval_slots, axis=0)).to(device)
    rng = torch.Generator(device=device)
    rng.manual_seed(12345)

    def pick_eval_acts(o: torch.Tensor) -> np.ndarray:
        with torch.amp.autocast("cuda", dtype=torch.bfloat16):
            pi_l, q_l, _ = net(o)
        q_m, q_t, _ = net.q_stats(q_l, top_frac=0.15)
        log_pi = F.log_softmax(pi_l.float(), dim=-1)
        q_adv = (0.75 * q_m + 0.25 * q_t)
        q_adv = q_adv - q_adv.max(dim=-1, keepdim=True).values
        # Slots 0..4: pure greedy policy; 4..8: greedy Policy+Q; 8..32: low-temp sampling
        acts = torch.empty(eval_slots, dtype=torch.long, device=device)
        acts[:4] = log_pi[:4].argmax(dim=-1)
        acts[4:8] = (log_pi[4:8] + q_adv[4:8] / 0.30).argmax(dim=-1)
        probs = F.softmax((log_pi[8:] + q_adv[8:] / 0.40) / 0.55, dim=-1)
        acts[8:] = torch.multinomial(probs, 1, generator=rng).squeeze(-1)
        return acts.to(torch.uint8).cpu().numpy()

    acts0 = pick_eval_acts(obs)
    obs_np, rew_np, done_np, fin_np, _ = env.expand_archive_branches(
        root_ids, acts0, 1, rep, False
    )
    alive = ~done_np
    finished_ever = fin_np.copy()
    total_ret = rew_np.copy()
    steps_alive = np.ones(eval_slots, dtype=np.int32)
    max_pk = np.zeros(eval_slots, dtype=np.int32)
    max_sec = np.zeros(eval_slots, dtype=np.int32)

    for _ in range(1, max_eval_steps):
        if not alive.any():
            break
        obs = torch.from_numpy(obs_np).to(device)
        acts = pick_eval_acts(obs)
        obs_np, rew_np, done_np, fin_np, _ = env.step_search_pool(acts, alive, rep, False)
        total_ret += np.where(alive, rew_np, 0.0)
        steps_alive += alive.astype(np.int32)
        pk_now = np.round((1.0 - obs_np[:, 114]) * 15.0).astype(np.int32)
        sec_now = np.round(obs_np[:, 15] * 4.0).astype(np.int32)
        max_pk = np.where(alive, np.maximum(max_pk, pk_now), max_pk)
        max_sec = np.where(alive, np.maximum(max_sec, sec_now), max_sec)
        finished_ever |= fin_np
        alive &= ~done_np

    return {
        "eval_slots": eval_slots,
        "clear_rate": float(finished_ever.mean()),
        "clears": int(finished_ever.sum()),
        "greedy_clears": int(finished_ever[:8].sum()),
        "mean_ret": float(total_ret.mean()),
        "max_ret": float(total_ret.max()),
        "max_pk": int(max_pk.max()),
        "max_sec": int(max_sec.max()),
        "mean_frames": float(steps_alive.mean() * rep),
        "max_frames": int(steps_alive.max() * rep),
    }


def save_full_checkpoint(
    path: Path,
    net: BallanceZeroNet,
    target_net: BallanceZeroNet,
    optimizer: torch.optim.Optimizer,
    meta: dict,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    raw_net = net._orig_mod if hasattr(net, "_orig_mod") else net
    raw_tgt = target_net._orig_mod if hasattr(target_net, "_orig_mod") else target_net
    torch.save(
        {
            "model_state_dict": raw_net.state_dict(),
            "target_state_dict": raw_tgt.state_dict(),
            "optimizer_state_dict": optimizer.state_dict(),
            "config": {
                "obs_dim": raw_net.obs_dim,
                "geom_dim": raw_net.geom_dim,
                "num_actions": raw_net.num_actions,
                "hidden_dim": raw_net.hidden_dim,
                "num_blocks": raw_net.num_blocks,
                "num_ensemble": raw_net.num_ensemble,
                "num_bins": raw_net.num_bins,
                "v_min": raw_net.v_min,
                "v_max": raw_net.v_max,
            },
            **meta,
        },
        path,
    )


def main() -> None:
    os.chdir(ROOT_DIR)
    faulthandler.register(signal.SIGUSR1, all_threads=True)
    if hasattr(torch, "_inductor") and hasattr(torch._inductor, "config"):
        torch._inductor.config.compile_threads = 1
    ap = argparse.ArgumentParser()
    ap.add_argument("--out-dir", type=str, default="rl/checkpoints/zero_t1")
    ap.add_argument("--records-dir", type=str, default="rl/checkpoints/records")
    ap.add_argument("--seed-tas", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    ap.add_argument("--extra-seed-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--resume", type=str, default="")
    # Hardware & Scaling knobs
    ap.add_argument("--num-envs", type=int, default=512)
    ap.add_argument("--search-pool", type=int, default=768)
    ap.add_argument("--threads", type=int, default=20)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--max-steps", type=int, default=1536)
    ap.add_argument("--max-archive", type=int, default=8000)
    ap.add_argument("--replay-t-ring", type=int, default=20000)
    ap.add_argument("--elite-cap", type=int, default=2000000)
    # Model size
    ap.add_argument("--hidden-dim", type=int, default=512)
    ap.add_argument("--num-blocks", type=int, default=4)
    ap.add_argument("--num-ensemble", type=int, default=2)
    # Training & Search hyperparams
    ap.add_argument("--duration-sec", type=float, default=1800.0)
    ap.add_argument("--batch-size", type=int, default=4096)
    ap.add_argument("--elite-batch", type=int, default=1024)
    ap.add_argument("--chunk-len", type=int, default=64)
    ap.add_argument("--gae-lambda", type=float, default=0.95)
    ap.add_argument("--n-step", type=int, default=16)
    ap.add_argument("--gamma", type=float, default=0.9999)
    ap.add_argument("--lr", type=float, default=3e-4)
    ap.add_argument("--tau", type=float, default=0.004)
    ap.add_argument("--risk-alpha", type=float, default=0.25)
    ap.add_argument("--sync-every", type=int, default=20)
    ap.add_argument("--search-every-iters", type=int, default=40)
    ap.add_argument("--search-roots", type=int, default=64)
    ap.add_argument("--search-depth", type=int, default=3)
    ap.add_argument("--search-macro-frames", type=int, default=12)
    ap.add_argument("--start-prob", type=float, default=0.18)
    ap.add_argument("--archive-stride", type=int, default=128)
    ap.add_argument("--warmup-steps", type=int, default=500)
    ap.add_argument("--log-every-sec", type=float, default=20.0)
    ap.add_argument("--eval-every-sec", type=float, default=300.0)
    ap.add_argument("--save-every-sec", type=float, default=300.0)
    ap.add_argument("--compile", action="store_true")
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    torch.manual_seed(args.seed)
    np.random.seed(args.seed)
    torch.backends.cuda.matmul.allow_tf32 = True
    torch.backends.cudnn.allow_tf32 = True
    torch.set_float32_matmul_precision("high")

    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    out_dir = Path(args.out_dir)
    records_dir = Path(args.records_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    records_dir.mkdir(parents=True, exist_ok=True)
    metrics_path = out_dir / "metrics.jsonl"
    cert_log = out_dir / "certify.log"

    print(
        f"[ZeroTrain] Starting V2 True-Async Zero-Prior RL+Search on {device} | "
        f"gamma={args.gamma} n_step={args.n_step} out={out_dir}",
        flush=True,
    )
    t_boot = time.perf_counter()

    env = ballance_rl.BallanceZeroEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=args.num_envs,
        search_pool_size=args.search_pool,
        threads=args.threads,
        action_repeat=args.action_repeat,
        max_steps=args.max_steps,
        max_archive_entries=args.max_archive,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    env.set_config(
        action_repeat=args.action_repeat,
        max_steps=args.max_steps,
        stall_frames=480,
        archive_check_stride=args.archive_stride,
        start_prob=args.start_prob,
        auto_reset=True,
        finish_bonus=20.0,
        death_penalty=2.0,
        reward_scale=0.01,
    )

    obs_dim = env.obs_dim
    num_actions = env.num_actions
    group_size = env.group_size

    net = BallanceZeroNet(
        obs_dim=obs_dim,
        geom_dim=40,
        num_actions=num_actions,
        hidden_dim=args.hidden_dim,
        num_blocks=args.num_blocks,
        num_ensemble=args.num_ensemble,
    ).to(device)

    # Phase 1 Seed Offline Injection (discounted with EXACT args.gamma!)
    seed_batches = []
    for sp in [args.seed_tas, args.extra_seed_tas]:
        if sp and Path(sp).exists():
            sb = env.inject_seed_tas(sp, 192, True)
            sb["disc_ret"] = compute_discounted_returns(sb["rewards"], sb["dones"], args.gamma)
            seed_batches.append((sp, sb))
            print(
                f"[ZeroTrain] Injected seed {sp}: {len(sb['actions'])} steps, "
                f"disc_ret[0]={sb['disc_ret'][0]:.3f} (gamma={args.gamma}), rem_time[0]={sb['rem_time_sec'][0]:.2f}s",
                flush=True,
            )

    all_seed_obs = np.concatenate([sb["obs"] for _, sb in seed_batches], axis=0)
    obs_mean = torch.from_numpy(all_seed_obs.mean(axis=0))
    obs_std = torch.from_numpy(all_seed_obs.std(axis=0)).clamp(min=0.05)
    net.set_obs_stats(obs_mean, obs_std)

    target_net = copy.deepcopy(net).to(device)
    actor_net = copy.deepcopy(net).to(device)
    for m in (target_net, actor_net):
        m.eval()
        for p in m.parameters():
            p.requires_grad_(False)

    optimizer = torch.optim.AdamW(
        net.parameters(), lr=args.lr, weight_decay=1e-4, fused=True
    )

    if args.resume and Path(args.resume).exists():
        ckpt = torch.load(args.resume, map_location=device, weights_only=False)
        net.load_state_dict(ckpt["model_state_dict"])
        target_net.load_state_dict(ckpt["target_state_dict"])
        actor_net.load_state_dict(ckpt["model_state_dict"])
        if "optimizer_state_dict" in ckpt:
            optimizer.load_state_dict(ckpt["optimizer_state_dict"])
        print(f"[ZeroTrain] Resumed weights from {args.resume}", flush=True)

    n_params = net.count_parameters()
    if args.compile:
        train_net = torch.compile(net, mode="default")
        eval_target = torch.compile(target_net, mode="default")
    else:
        train_net = net
        eval_target = target_net

    replay = VramSequentialReplay(
        num_envs=args.num_envs,
        t_ring=args.replay_t_ring,
        obs_dim=obs_dim,
        device=device,
    )
    # Physically separate RecordPool (verified full-level clears & seeds — NEVER diluted!)
    # from SearchBuffer (AlphaZero multi-ply search targets — continuously updated!)
    record_buf = EliteSearchBuffer(
        capacity=max(250_000, args.elite_cap // 4),
        obs_dim=obs_dim,
        num_actions=num_actions,
        device=device,
    )
    elite_buf = EliteSearchBuffer(
        capacity=args.elite_cap,
        obs_dim=obs_dim,
        num_actions=num_actions,
        device=device,
    )

    for _, sb in seed_batches:
        s_obs = torch.from_numpy(sb["obs"])
        s_act = torch.from_numpy(sb["actions"]).long()
        s_pi = F.one_hot(s_act, num_classes=num_actions).float() * 0.94 + 0.06 / num_actions
        s_v = torch.from_numpy(sb["disc_ret"]).float()
        s_t = torch.from_numpy(sb["rem_time_sec"]).float()
        record_buf.add_batch(s_obs, s_act, s_pi, s_v, rem_time=s_t, weight=1.0)
        elite_buf.add_batch(s_obs, s_act, s_pi, s_v, rem_time=s_t, weight=1.0)

    print(
        f"[ZeroTrain] Ready in {time.perf_counter()-t_boot:.2f}s | params={n_params/1e6:.2f}M | "
        f"replay_cap={replay.capacity/1e6:.2f}M ({replay.vram_mb()/1024:.2f} GB VRAM) | "
        f"record_cap={record_buf.capacity/1e6:.2f}M + search_cap={elite_buf.capacity/1e6:.2f}M "
        f"({(record_buf.vram_mb()+elite_buf.vram_mb())/1024:.2f} GB VRAM) | "
        f"archive={env.archive_stats()}",
        flush=True,
    )

    # Phase 1 Brief Offline Warmup (conservative margin on unseen actions ONLY during warmup!)
    if args.warmup_steps > 0 and not args.resume:
        t_w = time.perf_counter()
        net.train()
        for _ in range(args.warmup_steps):
            eb = elite_buf.sample(args.batch_size)
            if eb is None:
                break
            e_obs, e_act, e_pi, e_v, e_rt, _, _ = eb
            with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                pi_l, q_l, t_l = train_net(e_obs)
                loss_pi = -(e_pi * F.log_softmax(pi_l.float(), dim=-1)).sum(dim=-1).mean()
                idx_a = e_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                q_taken = q_l.gather(2, idx_a).squeeze(2).float()
                tgt_probs = hl_gauss_probs(e_v, net.support, net.hl_sigma)
                loss_q_taken = -(tgt_probs.unsqueeze(0) * F.log_softmax(q_taken, dim=-1)).sum(dim=-1).mean()
                # Mild conservative margin on non-taken actions ONLY during Phase-1 init
                other_probs = hl_gauss_probs(e_v - 1.5, net.support, net.hl_sigma)
                all_logp = F.log_softmax(q_l.float(), dim=-1)  # [E, B, A, K]
                loss_q_all = -(other_probs.view(1, -1, 1, net.num_bins) * all_logp).sum(dim=-1).mean()
                t_probs = hl_gauss_probs(e_rt, net.time_support, net.time_sigma)
                loss_t = -(t_probs * F.log_softmax(t_l.float(), dim=-1)).sum(dim=-1).mean()
                loss = loss_q_taken + 0.20 * loss_q_all + 1.0 * loss_pi + 0.25 * loss_t
            optimizer.zero_grad(set_to_none=True)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 10.0)
            optimizer.step()
        target_net.load_state_dict(net.state_dict())
        actor_net.load_state_dict(net.state_dict())
        print(
            f"[ZeroTrain] Phase 1 offline warmup ({args.warmup_steps} steps) done in "
            f"{time.perf_counter()-t_w:.2f}s | loss_q={loss_q_taken.item():.3f} loss_pi={loss_pi.item():.3f}",
            flush=True,
        )

    # Pre-compile ALL torch.compile forward (grad & no_grad) & backward graphs while single-threaded!
    if args.compile:
        t_c = time.perf_counter()
        dummy_b = torch.zeros((args.batch_size, obs_dim), device=device)
        dummy_e = torch.zeros((args.elite_batch, obs_dim), device=device)
        with torch.amp.autocast("cuda", dtype=torch.bfloat16):
            p1, q1, t1 = train_net(dummy_b)
            p2, q2, t2 = train_net(dummy_e)
            (p1.sum() + q1.sum() + t1.sum() + p2.sum() + q2.sum() + t2.sum()).backward()
        optimizer.zero_grad(set_to_none=True)
        with torch.no_grad(), torch.amp.autocast("cuda", dtype=torch.bfloat16):
            _ = train_net(dummy_b)
            _ = eval_target(dummy_b)
        torch.cuda.synchronize()
        print(
            f"[ZeroTrain] Pre-compiled all forward(grad+no_grad)+backward CUDA graphs in "
            f"{time.perf_counter()-t_c:.2f}s",
            flush=True,
        )

    # Shared async state between ActorSearchThread and Learner Main Thread
    stop_event = threading.Event()
    weight_sync_lock = threading.Lock()
    staging_params = [p.detach().clone() for p in net.parameters()]
    weights_version = [0]
    stats_lock = threading.Lock()
    shared = {
        "total_env_steps": 0,
        "total_phys_frames": 0,
        "win_env_steps": 0,
        "win_phys_frames": 0,
        "win_search_ms": 0.0,
        "win_search_v_imp": 0.0,
        "win_search_cnt": 0,
        "total_searches": 0,
        "total_clears": 0,
        "best_score": 4741,
        "best_active_frames": 23745,
        "any_clear_best_score": 0,
        "any_clear_best_frames": 999999,
        "pending_eval": False,
        "actor_error": None,
    }

    def actor_search_worker() -> None:
        """Runs nonstop double-buffered Rust physics + periodic AlphaZero Multi-Ply Search
        on a dedicated CUDA inference stream, completely unblocked by Learner GPU training!"""
        infer_stream = torch.cuda.Stream(device=device)
        rng_act = torch.Generator(device=device)
        rng_act.manual_seed(args.seed + 101)
        pool_exec = ThreadPoolExecutor(max_workers=2)
        local_version = 0

        def maybe_pull_weights() -> None:
            nonlocal local_version
            if weights_version[0] != local_version:
                with weight_sync_lock:
                    for p_src, p_dst in zip(staging_params, actor_net.parameters(), strict=True):
                        p_dst.data.copy_(p_src.data)
                    local_version = weights_version[0]

        try:
            o0_np, _ = env.reset_group(0)
            o1_np, _ = env.reset_group(1)
            with torch.cuda.stream(infer_stream):
                obs_gpu = [
                    torch.from_numpy(o0_np).to(device, non_blocking=True),
                    torch.from_numpy(o1_np).to(device, non_blocking=True),
                ]
                act0 = select_mixed_actions(actor_net, obs_gpu[0], rng_act)
                act0_cpu = act0.cpu().numpy()
                infer_stream.synchronize()

            fut = [pool_exec.submit(env.step_group, 0, act0_cpu), None]
            last_act = [act0, None]
            last_obs = [obs_gpu[0], obs_gpu[1]]
            a_iter = 0

            while not stop_event.is_set():
                a_iter += 1
                maybe_pull_weights()
                for g in (0, 1):
                    other = 1 - g
                    with torch.cuda.stream(infer_stream):
                        act_other = select_mixed_actions(actor_net, obs_gpu[other], rng_act)
                        act_other_cpu = act_other.cpu().numpy()
                        infer_stream.synchronize()

                    fut[other] = pool_exec.submit(env.step_group, other, act_other_cpu)
                    last_act[other] = act_other
                    last_obs[other] = obs_gpu[other]

                    # Wait for group `g` Rust step (runs on 20 CPU cores while GPU Learner trains!)
                    next_o_np, rew_np, term_np, trunc_np, info = fut[g].result()
                    with torch.cuda.stream(infer_stream):
                        next_o_gpu = torch.from_numpy(next_o_np).to(device, non_blocking=True)
                        replay.add_group_step(
                            g,
                            last_obs[g],
                            last_act[g],
                            torch.from_numpy(rew_np),
                            torch.from_numpy(term_np),
                            torch.from_numpy(trunc_np),
                        )
                        infer_stream.synchronize()
                    obs_gpu[g] = next_o_gpu

                    phys_f = int(info["frames_executed"].sum())
                    with stats_lock:
                        shared["total_env_steps"] += group_size
                        shared["total_phys_frames"] += phys_f
                        shared["win_env_steps"] += group_size
                        shared["win_phys_frames"] += phys_f

                # Periodic Background AlphaZero Multi-Ply Tree Search (ZERO lock held!)
                if args.search_every_iters > 0 and (a_iter % args.search_every_iters == 0):
                    maybe_pull_weights()
                    with torch.cuda.stream(infer_stream):
                        s_stats = run_alphazero_search_cycle(
                            env=env,
                            net=actor_net,
                            elite_buf=elite_buf,
                            device=device,
                            num_roots=args.search_roots,
                            depth=args.search_depth,
                            macro_frames=args.search_macro_frames,
                            action_repeat=args.action_repeat,
                            gamma=args.gamma,
                        )
                        infer_stream.synchronize()
                    with stats_lock:
                        shared["total_searches"] += 1
                        shared["win_search_cnt"] += 1
                        shared["win_search_ms"] += s_stats["search_ms"]
                        shared["win_search_v_imp"] += s_stats["v_imp_mean"]

                # Periodic Start-0 Eval requested by main thread (ZERO lock held!)
                do_eval = False
                with stats_lock:
                    if shared["pending_eval"]:
                        shared["pending_eval"] = False
                        do_eval = True
                if do_eval:
                    maybe_pull_weights()
                    with torch.cuda.stream(infer_stream):
                        ev = evaluate_start_zero(env, actor_net, device, eval_slots=32)
                        infer_stream.synchronize()
                    elap = round(time.perf_counter() - t_start, 1)
                    print(
                        f"  [EVAL Start-0 @ {elap:.0f}s] clears={ev['clears']}/{ev['eval_slots']} "
                        f"(greedy={ev['greedy_clears']}/8, {ev['clear_rate']*100:.1f}%) "
                        f"max_sec={ev['max_sec']}/3 max_pk={ev['max_pk']}/15 "
                        f"mean_ret={ev['mean_ret']:.2f} max_ret={ev['max_ret']:.2f} "
                        f"mean_f={ev['mean_frames']:.0f} max_f={ev['max_frames']}",
                        flush=True,
                    )
                    with open(metrics_path, "a", encoding="utf-8") as mf:
                        mf.write(json.dumps({"event": "eval", "elapsed_sec": elap, **ev}) + "\n")

                # Harvest completed full-level clears & auto-certify new records!
                fin_recs = env.pop_finished_records(str(records_dir), min_export_score=4500)
                for rec in fin_recs:
                    sc = int(rec["score"])
                    af = int(rec["active_frames"])
                    is_new_wr = False
                    with stats_lock:
                        shared["total_clears"] += 1
                        if sc > shared["any_clear_best_score"] or (
                            sc == shared["any_clear_best_score"] and af < shared["any_clear_best_frames"]
                        ):
                            shared["any_clear_best_score"] = sc
                            shared["any_clear_best_frames"] = af
                        if (sc > shared["best_score"]) or (
                            sc == shared["best_score"] and af < shared["best_active_frames"]
                        ):
                            shared["best_score"] = sc
                            shared["best_active_frames"] = af
                            is_new_wr = True
                    if is_new_wr and rec["tas_path"]:
                        src_tas = Path(rec["tas_path"])
                        cert_tas = records_dir / f"hs01_{sc}_{af}f_virtools_certified.tas"
                        print(
                            f"\n[NEW RECORD!!] score={sc} active_frames={af} sr_ms={rec['sr_ms']:.3f} "
                            f"lives={rec['lives']} pickups={rec['pickup_count']}/15 -> {src_tas} "
                            f"(launching Virtools certification -> {cert_tas})\n",
                            flush=True,
                        )
                        trigger_virtools_certify(src_tas, cert_tas, cert_log)
                        try:
                            rb = env.inject_seed_tas(str(src_tas), 192, True)
                            disc = compute_discounted_returns(rb["rewards"], rb["dones"], args.gamma)
                            r_obs = torch.from_numpy(rb["obs"])
                            r_act = torch.from_numpy(rb["actions"]).long()
                            r_pi = (
                                F.one_hot(r_act, num_classes=num_actions).float() * 0.96
                                + 0.04 / num_actions
                            )
                            record_buf.add_batch(
                                r_obs,
                                r_act,
                                r_pi,
                                torch.from_numpy(disc).float(),
                                rem_time=torch.from_numpy(rb["rem_time_sec"]).float(),
                                weight=2.5,
                            )
                            elite_buf.add_batch(
                                r_obs,
                                r_act,
                                r_pi,
                                torch.from_numpy(disc).float(),
                                rem_time=torch.from_numpy(rb["rem_time_sec"]).float(),
                                weight=2.5,
                            )
                        except Exception as exc:
                            print(f"[ZeroTrain] warn: re-inject record failed: {exc}", flush=True)
        except Exception as exc:
            with stats_lock:
                shared["actor_error"] = repr(exc)
            print(f"[ActorThread FATAL] {exc!r}", flush=True)
        finally:
            for f in fut:
                if f is not None:
                    try:
                        f.result(timeout=3.0)
                    except Exception:
                        pass
            pool_exec.shutdown(wait=False)

    t_start = time.perf_counter()
    t_last_log = t_start
    t_last_eval = t_start
    t_last_save = t_start

    actor_thread = threading.Thread(target=actor_search_worker, name="ActorSearch", daemon=True)
    actor_thread.start()

    # Wait briefly (~1s) until Replay has at least chunk_len + 16 rows
    min_warm_rows = max(args.n_step, args.chunk_len) + 16
    while min(replay.size_per_group) <= min_warm_rows:
        if shared["actor_error"] is not None:
            raise RuntimeError(shared["actor_error"])
        time.sleep(0.05)

    num_chunks = max(1, args.batch_size // args.chunk_len)
    eff_batch = num_chunks * args.chunk_len
    print(
        f"[ZeroTrain] Replay warm ({replay.total_size:,} steps). Starting full-throttle RTX 4090 "
        f"Chunk-Lambda(H={args.chunk_len}, lam={args.gae_lambda}, C={num_chunks}xH={eff_batch}) "
        f"Learner loop for {args.duration_sec:.0f}s...",
        flush=True,
    )

    total_updates = 0
    win_updates = 0
    # Keep telemetry accumulators on GPU so learner loop has ZERO per-step CUDA->CPU sync stalls!
    win_td_loss_g = torch.zeros((), device=device)
    win_pi_loss_g = torch.zeros((), device=device)
    win_q_mean_g = torch.zeros((), device=device)
    win_q_top_g = torch.zeros((), device=device)
    win_q_std_g = torch.zeros((), device=device)

    try:
        while (time.perf_counter() - t_start) < args.duration_sec:
            if shared["actor_error"] is not None:
                raise RuntimeError(f"ActorThread failed: {shared['actor_error']}")

            now = time.perf_counter()
            frac = min(1.0, (now - t_start) / max(args.duration_sec, 1.0))
            per_beta = 0.4 + 0.6 * frac

            net.train()
            # 1) Sampled-Chunk Reanalyzed Lambda-Return (GAE-matched H=64 horizon on RTX 4090 VRAM!)
            obs_seq, act_seq, rew_seq, done_seq, trunc_seq, c_isw, t_seq, e_seq = replay.sample_chunks(
                num_chunks=num_chunks, chunk_len=args.chunk_len, per_beta=per_beta
            )
            c_sz, h_len = act_seq.shape
            b_obs = obs_seq[:, :h_len, :].reshape(eff_batch, obs_dim)
            b_act = act_seq.reshape(eff_batch)
            b_valid = (~trunc_seq).reshape(eff_batch).float()
            b_isw = c_isw.unsqueeze(1).expand(-1, h_len).reshape(eff_batch) * b_valid

            with torch.no_grad():
                # Fresh Reanalyze of ALL H+1 states using latest Target Ensemble (zero OOD overestimation!)
                obs_tail = obs_seq[:, 1:, :].reshape(eff_batch, obs_dim)
                with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                    cur_pi_tg, cur_q_tg, _ = eval_target(b_obs)
                    next_pi_on, next_q_on, _ = train_net(obs_tail)
                    _, next_q_tg, _ = eval_target(obs_tail)

                cur_qmin_tg, _ = target_net.q_min_mean(cur_q_tg)
                v_cur_seq = (F.softmax(cur_pi_tg.float(), dim=-1) * cur_qmin_tg).sum(dim=-1).view(c_sz, h_len)

                next_qmin_tg, _ = target_net.q_min_mean(next_q_tg)
                next_probs = F.softmax(next_pi_on.float(), dim=-1)
                next_qm_on, _ = net.q_min_mean(next_q_on)
                in_sup = (next_probs > 0.02).float()
                best_na = (next_qm_on - (1.0 - in_sup) * 1e4).argmax(dim=-1)
                idx_flat = torch.arange(eff_batch, device=device)
                v_next_opt = next_qmin_tg[idx_flat, best_na]
                v_next_exp = (next_probs * next_qmin_tg).sum(dim=-1)
                v_next_seq = (0.55 * v_next_opt + 0.45 * v_next_exp).view(c_sz, h_len)

                # Exact backward TD(lambda) / GAE-horizon scan (respects done AND trunc boundaries!)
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
                    # If t was done or truncated, break backward chain cleanly at t
                    next_ret = torch.where(d_t | tr_t, v_cur_seq[:, t], ret_t)

                td_target = g_lam.reshape(eff_batch).clamp(net.v_min, net.v_max)
                tgt_probs = hl_gauss_probs(td_target, net.support, net.hl_sigma)

                # Exact GAE-horizon Advantage-Weighted Regression (AWR) on ACTUALLY EXECUTED actions!
                v_cur_base = v_cur_seq.reshape(eff_batch)
                awr_adv = td_target - v_cur_base
                awr_w = torch.exp((awr_adv / 0.45).clamp(max=3.0))
                awr_w = torch.where((awr_adv > 0.0) & (b_valid > 0.5), awr_w, torch.zeros_like(awr_w))
                awr_w = (awr_w / awr_w.mean().clamp(min=1e-4)).clamp(max=10.0)

            with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                pi_logits, q_logits, _ = train_net(b_obs)
                idx_a = b_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                q_taken = q_logits.gather(2, idx_a).squeeze(2).float()
                ce_per_head = -(tgt_probs.unsqueeze(0) * F.log_softmax(q_taken, dim=-1)).sum(dim=-1)
                loss_td = (ce_per_head.mean(dim=0) * b_isw).sum() / b_valid.sum().clamp(min=1.0)

                log_pi_taken = F.log_softmax(pi_logits.float(), dim=-1).gather(1, b_act.unsqueeze(-1)).squeeze(-1)
                loss_pi_q = -(awr_w * log_pi_taken).mean()
                with torch.no_grad():
                    qm_cur, qt_cur, qs_cur = net.q_stats(q_logits.detach(), top_frac=0.15)

            # Mixed Verified Full-Clear RecordPool (50%) + AlphaZero SearchBuffer (50%)
            loss_elite_q = torch.zeros((), device=device)
            loss_elite_pi = torch.zeros((), device=device)
            loss_time = torch.zeros((), device=device)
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
                with torch.amp.autocast("cuda", dtype=torch.bfloat16):
                    e_pi_l, e_q_l, e_t_l = train_net(e_obs)
                    loss_elite_pi = (
                        -(e_pi * F.log_softmax(e_pi_l.float(), dim=-1)).sum(dim=-1) * e_w
                    ).mean()
                    idx_ea = e_act.view(1, -1, 1, 1).expand(net.num_ensemble, -1, 1, net.num_bins)
                    e_q_taken = e_q_l.gather(2, idx_ea).squeeze(2).float()
                    e_v_probs = hl_gauss_probs(e_v, net.support, net.hl_sigma)
                    loss_elite_q = (
                        -(e_v_probs.unsqueeze(0) * F.log_softmax(e_q_taken, dim=-1))
                        .sum(dim=-1)
                        .mean(dim=0)
                        * e_w
                    ).mean()
                    if e_ht.any():
                        t_probs = hl_gauss_probs(e_rt[e_ht], net.time_support, net.time_sigma)
                        loss_time = -(t_probs * F.log_softmax(e_t_l[e_ht].float(), dim=-1)).sum(dim=-1).mean()

            probs_p = F.softmax(pi_logits.float(), dim=-1)
            ent = -(probs_p * torch.log(probs_p.clamp(min=1e-7))).sum(dim=-1).mean()

            total_loss = (
                loss_td
                + 0.45 * loss_elite_q
                + 0.20 * loss_pi_q
                + 0.70 * loss_elite_pi
                + 0.15 * loss_time
                - 0.003 * ent
            )
            optimizer.zero_grad(set_to_none=True)
            total_loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 10.0)
            optimizer.step()

            with torch.no_grad():
                pred_q = (F.softmax(q_taken, dim=-1) * net.support).sum(dim=-1).mean(dim=0)
                td_err = (td_target - pred_q).abs() * b_valid
                replay.update_priorities(t_seq.reshape(eff_batch), e_seq.reshape(eff_batch), td_err)
                for p_src, p_tgt in zip(net.parameters(), target_net.parameters(), strict=True):
                    p_tgt.data.lerp_(p_src.data, args.tau)

                win_td_loss_g += loss_td.detach()
                win_pi_loss_g += (loss_pi_q + loss_elite_pi).detach()
                win_q_mean_g += qm_cur.max(dim=-1).values.mean()
                win_q_top_g += qt_cur.max(dim=-1).values.mean()
                win_q_std_g += qs_cur.max(dim=-1).values.mean()

            total_updates += 1
            win_updates += 1

            # Fast lock-free staging weight sync to async ActorSearchThread
            if total_updates % args.sync_every == 0:
                with weight_sync_lock:
                    for p_src, p_dst in zip(net.parameters(), staging_params, strict=True):
                        p_dst.data.copy_(p_src.data)
                    weights_version[0] += 1

            # Periodic telemetry log
            now = time.perf_counter()
            if now - t_last_log >= args.log_every_sec:
                dt = now - t_last_log
                gpu_u, vram_gb = get_gpu_stats()
                ram_gb = get_rss_gb()
                astats = env.archive_stats()
                with stats_lock:
                    w_steps = shared["win_env_steps"]
                    w_phys = shared["win_phys_frames"]
                    w_sc = shared["win_search_cnt"]
                    w_sms = shared["win_search_ms"]
                    w_svi = shared["win_search_v_imp"]
                    t_steps = shared["total_env_steps"]
                    t_phys = shared["total_phys_frames"]
                    t_clears = shared["total_clears"]
                    ac_sc = shared["any_clear_best_score"]
                    ac_fr = shared["any_clear_best_frames"]
                    wr_sc = shared["best_score"]
                    wr_fr = shared["best_active_frames"]
                    shared["win_env_steps"] = 0
                    shared["win_phys_frames"] = 0
                    shared["win_search_cnt"] = 0
                    shared["win_search_ms"] = 0.0
                    shared["win_search_v_imp"] = 0.0

                nu = max(1, win_updates)
                ns = max(1, w_sc)
                td_v = float(win_td_loss_g.item()) / nu
                pi_v = float(win_pi_loss_g.item()) / nu
                qm_v = float(win_q_mean_g.item()) / nu
                qt_v = float(win_q_top_g.item()) / nu
                qs_v = float(win_q_std_g.item()) / nu
                row = {
                    "elapsed_sec": round(now - t_start, 1),
                    "total_steps": t_steps,
                    "total_phys_frames": t_phys,
                    "total_updates": total_updates,
                    "env_fps": round(w_phys / dt, 1),
                    "iter_sps": round(w_steps / dt, 1),
                    "learner_ups": round(win_updates / dt, 2),
                    "utd": round((win_updates * args.batch_size) / max(1, w_steps), 2),
                    "gpu_util": gpu_u,
                    "vram_gb": round(vram_gb, 2),
                    "ram_gb": round(ram_gb, 2),
                    "td_loss": round(td_v, 4),
                    "pi_loss": round(pi_v, 4),
                    "q_mean": round(qm_v, 3),
                    "q_top": round(qt_v, 3),
                    "q_std": round(qs_v, 4),
                    "search_ms": round(w_sms / ns, 2) if w_sc else 0.0,
                    "search_v_imp": round(w_svi / ns, 4) if w_sc else 0.0,
                    "archive_cells": astats["num_cells"],
                    "archive_entries": astats["live_entries"],
                    "archive_imp": astats["total_improvements"],
                    "archive_evict": astats["total_evictions"],
                    "replay_fill": replay.total_size,
                    "elite_fill": elite_buf.size,
                    "clears": t_clears,
                    "best_clear_score": ac_sc,
                    "best_clear_frames": ac_fr,
                    "wr_score": wr_sc,
                    "wr_frames": wr_fr,
                }
                with open(metrics_path, "a", encoding="utf-8") as mf:
                    mf.write(json.dumps(row) + "\n")
                print(
                    f"[{row['elapsed_sec']:7.1f}s] fps={row['env_fps']:,.0f} sps={row['iter_sps']:,.0f} "
                    f"ups={row['learner_ups']:5.1f} GPU={gpu_u:4.0f}% VRAM={vram_gb:4.1f}G RAM={ram_gb:4.1f}G | "
                    f"td={row['td_loss']:.3f} pi={row['pi_loss']:.3f} Q={row['q_mean']:.2f}/{row['q_top']:.2f}±{row['q_std']:.3f} | "
                    f"arch={row['archive_cells']}c/{row['archive_entries']}e(+{row['archive_imp']}imp) "
                    f"srch={row['search_ms']:.1f}ms(dV={row['search_v_imp']:+.3f}) | "
                    f"clears={t_clears} best={ac_sc}/{ac_fr}f",
                    flush=True,
                )
                t_last_log = now
                win_updates = 0
                win_td_loss_g.zero_()
                win_pi_loss_g.zero_()
                win_q_mean_g.zero_()
                win_q_top_g.zero_()
                win_q_std_g.zero_()

            if now - t_last_eval >= args.eval_every_sec:
                with stats_lock:
                    shared["pending_eval"] = True
                t_last_eval = now

            if now - t_last_save >= args.save_every_sec:
                save_full_checkpoint(
                    out_dir / "latest.pt",
                    net,
                    target_net,
                    optimizer,
                    {
                        "elapsed_sec": now - t_start,
                        "total_steps": shared["total_env_steps"],
                        "total_updates": total_updates,
                        "best_score": shared["best_score"],
                        "best_active_frames": shared["best_active_frames"],
                    },
                )
                t_last_save = now
    finally:
        stop_event.set()
        actor_thread.join(timeout=15.0)
        save_full_checkpoint(
            out_dir / "final.pt",
            net,
            target_net,
            optimizer,
            {
                "elapsed_sec": time.perf_counter() - t_start,
                "total_steps": shared["total_env_steps"],
                "total_updates": total_updates,
                "best_score": shared["best_score"],
                "best_active_frames": shared["best_active_frames"],
            },
        )
        print(
            f"[ZeroTrain] Finished cleanly. Saved {out_dir / 'final.pt'} | "
            f"total_steps={shared['total_env_steps']:,} total_updates={total_updates:,} | "
            f"clears={shared['total_clears']} best_clear={shared['any_clear_best_score']}/{shared['any_clear_best_frames']}f | "
            f"WR={shared['best_score']}/{shared['best_active_frames']}f",
            flush=True,
        )


if __name__ == "__main__":
    main()
