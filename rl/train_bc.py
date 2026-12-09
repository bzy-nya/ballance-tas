#!/usr/bin/env python3
"""Step 1: Verify Rust PyO3 BallanceVecEnv, benchmark CPU+GPU throughput,
train GPU Behavioral Cloning (BC) warmstart from HS01-4741 + variants,
and evaluate closed-loop survival/pace across all Level 01 RSI anchors.
"""

from __future__ import annotations

import argparse
import glob
import os
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

# Ensure `rl/` is importable regardless of cwd
RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from model import BallanceActorCritic  # noqa: E402


def discover_expert_tas() -> list[str]:
    """Collect HS01-4741 + 4740 + full-level 25277..25281 search trajectories."""
    candidates = [
        "results/tas-search/level01/HS01-4741.tas",
        "fixtures/tas/HS01_fabfcbf78bb8.tas",
        "results/tas-search/level01/segments/HS01-25277.tas",
        "results/tas-search/level01/segments/HS01-25278.tas",
        "results/tas-search/level01/segments/HS01-25279.tas",
        "results/tas-search/level01/segments/HS01-25280.tas",
        "results/tas-search/level01/segments/HS01-25281.tas",
    ]
    return [p for p in candidates if (ROOT_DIR / p).exists()]


def bench_vec_env(
    env: ballance_rl.BallanceVecEnv,
    model: BallanceActorCritic,
    device: torch.device,
    steps: int = 400,
) -> dict[str, float]:
    n = env.num_envs
    rep = env.action_repeat
    rng = np.random.default_rng(123)

    # 1. Pure Rust VecEnv + PyO3 overhead (random actions)
    env.reset()
    rand_acts = rng.integers(0, 9, size=(steps, n), dtype=np.uint8)
    for i in range(20):
        env.step(rand_acts[i % steps])
    t0 = time.perf_counter()
    total_frames = 0
    for i in range(steps):
        _, _, _, _, info = env.step(rand_acts[i])
        total_frames += int(info["frames_executed"].sum())
    dt_rust = time.perf_counter() - t0

    # 2. End-to-end Rust VecEnv + RTX 4090 PyTorch GPU inference
    obs, _ = env.reset()
    model.eval()
    for _ in range(20):
        obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
        acts = model.act_greedy(obs_t).to(torch.uint8).cpu().numpy()
        obs, _, _, _, _ = env.step(acts)
    torch.cuda.synchronize(device) if device.type == "cuda" else None

    t0 = time.perf_counter()
    gpu_frames = 0
    for _ in range(steps):
        obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
        acts = model.act_greedy(obs_t).to(torch.uint8).cpu().numpy()
        obs, _, _, _, info = env.step(acts)
        gpu_frames += int(info["frames_executed"].sum())
    torch.cuda.synchronize(device) if device.type == "cuda" else None
    dt_gpu = time.perf_counter() - t0

    return {
        "rust_only_tps": (steps * n) / dt_rust,
        "rust_only_fps": total_frames / dt_rust,
        "rust_only_us_per_batch": dt_rust * 1e6 / steps,
        "e2e_gpu_tps": (steps * n) / dt_gpu,
        "e2e_gpu_fps": gpu_frames / dt_gpu,
        "e2e_gpu_us_per_batch": dt_gpu * 1e6 / steps,
        "action_repeat": rep,
    }


def evaluate_all_anchors(
    env: ballance_rl.BallanceVecEnv,
    model: BallanceActorCritic,
    device: torch.device,
    eval_steps: int = 256,
    action_repeat: int = 4,
) -> dict[str, float]:
    """Deterministic closed-loop evaluation starting from EVERY RSI anchor."""
    n_anchors = env.num_anchors
    n_envs = env.num_envs
    old_auto = True
    old_rep = env.action_repeat
    env.set_auto_reset(False)
    env.set_action_repeat(action_repeat)
    env.set_episode_max_steps(eval_steps)
    model.eval()

    survived_full = 0
    finished_cnt = 0
    dead_cnt = 0
    missed_cnt = 0
    off_track_cnt = 0
    steps_survived_list: list[int] = []
    arc_gained_list: list[float] = []
    frames_ahead_list: list[float] = []

    anchor_meta = env.anchor_info()
    anchor_arcs = anchor_meta["arc_len"]

    for start in range(0, n_anchors, n_envs):
        batch_ids = list(range(start, min(start + n_envs, n_anchors)))
        valid_n = len(batch_ids)
        padded = np.array(
            batch_ids + [0] * (n_envs - valid_n), dtype=np.int64
        )
        obs, _ = env.reset(padded)
        done = np.zeros(n_envs, dtype=bool)
        steps_alive = np.zeros(n_envs, dtype=np.int32)
        end_arc = np.array(
            [anchor_arcs[aid] for aid in padded], dtype=np.float32
        )
        end_ahead = np.zeros(n_envs, dtype=np.float32)
        end_fin = np.zeros(n_envs, dtype=bool)
        end_dead = np.zeros(n_envs, dtype=bool)
        end_miss = np.zeros(n_envs, dtype=bool)
        end_off = np.zeros(n_envs, dtype=bool)

        for _ in range(eval_steps):
            if np.all(done[:valid_n]):
                break
            obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
            acts = model.act_greedy(obs_t).to(torch.uint8).cpu().numpy()
            obs, _, term, trunc, info = env.step(acts)
            active = ~done
            steps_alive[active] += 1
            newly_done = active & (term | trunc)
            # Update latest metrics for active slots
            end_arc[active] = info["progress_arc"][active]
            end_ahead[active] = info["frames_ahead"][active]
            end_fin[newly_done] |= info["finished"][newly_done]
            end_dead[newly_done] |= info["dead"][newly_done]
            end_miss[newly_done] |= info["missed_pickup"][newly_done]
            end_off[newly_done] |= info["off_track"][newly_done]
            done |= newly_done

        for i in range(valid_n):
            aid = batch_ids[i]
            steps_survived_list.append(int(steps_alive[i]))
            arc_gained_list.append(float(end_arc[i] - anchor_arcs[aid]))
            frames_ahead_list.append(float(end_ahead[i]))
            if end_fin[i]:
                finished_cnt += 1
                survived_full += 1
            elif end_dead[i]:
                dead_cnt += 1
            elif end_miss[i]:
                missed_cnt += 1
            elif end_off[i]:
                off_track_cnt += 1
            else:
                survived_full += 1

    env.set_auto_reset(old_auto)
    env.set_action_repeat(old_rep)

    return {
        "anchors": n_anchors,
        "survival_rate": survived_full / n_anchors,
        "finished": finished_cnt,
        "dead": dead_cnt,
        "missed_pickup": missed_cnt,
        "off_track": off_track_cnt,
        "mean_steps_survived": float(np.mean(steps_survived_list)),
        "mean_arc_gained": float(np.mean(arc_gained_list)),
        "mean_frames_ahead": float(np.mean(frames_ahead_list)),
    }


def evaluate_full_level(
    env: ballance_rl.BallanceVecEnv,
    model: BallanceActorCritic,
    device: torch.device,
    action_repeat: int = 2,
    export_path: str | None = None,
) -> dict[str, float | bool | int]:
    """Attempt a closed-loop full-level rollout from anchor 0 (frame 935)."""
    old_rep = env.action_repeat
    env.set_auto_reset(False)
    env.set_action_repeat(action_repeat)
    max_steps = 30000 // action_repeat
    env.set_episode_max_steps(max_steps)
    model.eval()

    ids = np.zeros(env.num_envs, dtype=np.int64)
    obs, _ = env.reset(ids)
    recorded_actions: list[int] = []
    finished = False
    dead = False
    missed = False
    off_track = False
    frames_used = 0
    final_arc = 0.0
    final_ahead = 0.0

    for _ in range(max_steps):
        obs_t = torch.from_numpy(obs[:1]).to(device)
        act0 = int(model.act_greedy(obs_t).item())
        recorded_actions.append(act0)
        acts = np.full(env.num_envs, act0, dtype=np.uint8)
        obs, _, term, trunc, info = env.step(acts)
        frames_used += int(info["frames_executed"][0])
        final_arc = float(info["progress_arc"][0])
        final_ahead = float(info["frames_ahead"][0])
        if term[0] or trunc[0]:
            finished = bool(info["finished"][0])
            dead = bool(info["dead"][0])
            missed = bool(info["missed_pickup"][0])
            off_track = bool(info["off_track"][0])
            break

    if export_path and finished:
        env.export_tas(
            0,
            np.array(recorded_actions, dtype=np.uint8),
            export_path,
            action_repeat=action_repeat,
        )

    env.set_auto_reset(True)
    env.set_action_repeat(old_rep)
    return {
        "finished": finished,
        "dead": dead,
        "missed_pickup": missed,
        "off_track": off_track,
        "frames_used": frames_used,
        "progress_pct": 100.0 * final_arc / max(env.total_arc_len, 1.0),
        "frames_ahead": final_ahead,
    }


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--num-envs", type=int, default=64)
    ap.add_argument("--threads", type=int, default=16)
    ap.add_argument("--action-repeat", type=int, default=4)
    ap.add_argument("--anchor-stride", type=int, default=192)
    ap.add_argument("--epochs", type=int, default=40)
    ap.add_argument("--batch-size", type=int, default=1024)
    ap.add_argument("--lr", type=float, default=1e-3)
    ap.add_argument("--hidden-dim", type=int, default=256)
    ap.add_argument("--blocks", type=int, default=3)
    ap.add_argument("--obs-noise", type=float, default=0.02)
    ap.add_argument("--ref-free", action="store_true", default=False)
    ap.add_argument("--seed-tas", type=str, default="results/tas-search/level01/HS01-4741.tas")
    ap.add_argument("--extra-tas", type=str, nargs="*", default=[])
    ap.add_argument("--only-extra", action="store_true", default=False, help="Use only --seed-tas and --extra-tas (skip legacy HS01-4741/4740 experts)")
    ap.add_argument("--skip-bench", action="store_true", default=False)
    ap.add_argument("--out", type=str, default="rl/checkpoints/bc_hs01.pt")
    args = ap.parse_args()

    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    print(f"[setup] device={device} ({torch.cuda.get_device_name(0) if device.type == 'cuda' else 'cpu'})")

    t0 = time.perf_counter()
    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=args.num_envs,
        threads=args.threads,
        action_repeat=args.action_repeat,
        anchor_stride=args.anchor_stride,
        episode_max_steps=512,
        off_track_limit=30.0,
        enforce_pickups=True,
        auto_reset=True,
        instant_extra_rewards=True,
        seed=42,
    )
    print(
        f"[env] initialized in {time.perf_counter() - t0:.2f}s | "
        f"num_envs={env.num_envs}, threads={args.threads}, obs_dim={env.obs_dim}, "
        f"anchors={env.num_anchors}, pickups={env.num_pickups}, "
        f"ref_frames={env.ref_counter_active_frame}..{env.ref_finish_frame}, "
        f"arc={env.total_arc_len:.1f}"
    )

    model = BallanceActorCritic(
        obs_dim=env.obs_dim,
        num_actions=env.num_actions,
        hidden_dim=args.hidden_dim,
        num_blocks=args.blocks,
    ).to(device)
    if args.ref_free:
        model.enable_reference_free_actor()
        print("[model] Reference-Free Actor ENABLED (obs[16:37] and obs[51] masked out for Actor!)")
    n_params = sum(p.numel() for p in model.parameters())
    print(f"[model] BallanceActorCritic params={n_params:,}")

    # 1. Throughput benchmark (optional)
    bench = {}
    if not args.skip_bench:
        bench = bench_vec_env(env, model, device, steps=400)
        print(
            f"[bench] Rust-only PyO3: {bench['rust_only_tps']:,.0f} trans/s "
            f"({bench['rust_only_fps']:,.0f} engine fps, {bench['rust_only_us_per_batch']:.1f} us/batch)"
        )
        print(
            f"[bench] E2E Rust+GPU : {bench['e2e_gpu_tps']:,.0f} trans/s "
            f"({bench['e2e_gpu_fps']:,.0f} engine fps, {bench['e2e_gpu_us_per_batch']:.1f} us/batch)"
        )

    # 2. Extract BC dataset directly in Rust from expert trajectories
    if args.only_extra:
        expert_paths = [args.seed_tas] + [p for p in args.extra_tas if (ROOT_DIR / p).exists()]
    else:
        expert_paths = discover_expert_tas() + [p for p in args.extra_tas if (ROOT_DIR / p).exists()]
    print(f"[bc] extracting dataset from {len(expert_paths)} expert trajectories:")
    for p in expert_paths:
        print(f"     - {p}")
    t0 = time.perf_counter()
    obs_np, act_np, frame_np, weight_np = env.extract_bc_dataset(
        expert_paths, stride=1, transition_weight=2.0
    )
    print(
        f"[bc] extracted {len(act_np):,} frames in {time.perf_counter() - t0:.2f}s | "
        f"obs={obs_np.shape}, action histogram={np.bincount(act_np, minlength=9).tolist()}"
    )

    # Move full dataset to RTX 4090 VRAM (~35 MB!) for ultra-fast GPU training
    obs_all = torch.from_numpy(obs_np).to(device)
    act_all = torch.from_numpy(act_np.astype(np.int64)).to(device)
    w_all = torch.from_numpy(weight_np).to(device)

    # Train/val split (95% / 5% stratified-ish random split)
    gen = torch.Generator(device=device).manual_seed(42)
    perm = torch.randperm(len(act_all), generator=gen, device=device)
    val_n = max(2048, len(act_all) // 20)
    val_idx = perm[:val_n]
    train_idx = perm[val_n:]

    mean = obs_all[train_idx].mean(dim=0)
    std = obs_all[train_idx].std(dim=0).clamp(min=1e-3)
    model.set_obs_stats(mean, std)

    opt = torch.optim.AdamW(model.actor_parameters(), lr=args.lr, weight_decay=1e-4)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=args.epochs, eta_min=3e-5)

    t_train = time.perf_counter()
    n_train = len(train_idx)
    best_val_acc = 0.0
    best_state = None

    for epoch in range(1, args.epochs + 1):
        model.train()
        order = train_idx[torch.randperm(n_train, generator=gen, device=device)]
        loss_sum = 0.0
        correct = 0
        for start in range(0, n_train, args.batch_size):
            idx = order[start : start + args.batch_size]
            xb = obs_all[idx].clone()
            if args.obs_noise > 0.0:
                xb = xb + torch.randn_like(xb) * (args.obs_noise * std)
            # Prevent copycat shortcut at 264 Hz: randomly drop prev_action one-hot [59:68] on 50% of samples
            drop_mask = torch.rand(len(idx), 1, device=device) < 0.5
            xb[:, 59:68] = xb[:, 59:68].masked_fill(drop_mask, 0.0)
            yb = act_all[idx]
            wb = w_all[idx]

            logits = model.actor_logits(xb)
            per_sample = F.cross_entropy(logits, yb, reduction="none", label_smoothing=0.02)
            loss = (per_sample * wb).mean()

            opt.zero_grad(set_to_none=True)
            loss.backward()
            torch.nn.utils.clip_grad_norm_(model.actor_parameters(), 1.0)
            opt.step()

            loss_sum += float(loss.item()) * len(idx)
            correct += int((logits.argmax(dim=-1) == yb).sum().item())
        sched.step()

        if epoch == 1 or epoch % 5 == 0 or epoch == args.epochs:
            model.eval()
            with torch.inference_mode():
                vlogits = model.actor_logits(obs_all[val_idx])
                vloss = float(F.cross_entropy(vlogits, act_all[val_idx]).item())
                vacc = float((vlogits.argmax(dim=-1) == act_all[val_idx]).float().mean().item())
            if vacc >= best_val_acc:
                best_val_acc = vacc
                best_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
            print(
                f"  epoch {epoch:02d}/{args.epochs} | train_loss={loss_sum/n_train:.4f} "
                f"train_acc={100*correct/n_train:.2f}% | val_loss={vloss:.4f} val_acc={100*vacc:.2f}%"
            )

    print(f"[bc] finished training in {time.perf_counter() - t_train:.2f}s | best_val_acc={100*best_val_acc:.2f}%")
    if best_state is not None:
        model.load_state_dict(best_state)

    # 3. Closed-loop evaluation across ALL RSI anchors (repeat=4 & repeat=2)
    for rep in (4, 2):
        steps = 256 if rep == 4 else 512  # ~3.88 seconds closed-loop horizon (~1024 engine frames)
        res = evaluate_all_anchors(env, model, device, eval_steps=steps, action_repeat=rep)
        print(
            f"[eval RSI all {res['anchors']} anchors, repeat={rep}, horizon={steps*rep}f (~{steps*rep/264:.2f}s)] "
            f"survival={100*res['survival_rate']:.1f}% | fin={res['finished']} dead={res['dead']} "
            f"miss={res['missed_pickup']} off={res['off_track']} | "
            f"mean_alive={res['mean_steps_survived']:.1f}/{steps} steps | "
            f"mean_arc={res['mean_arc_gained']:.1f} | mean_ahead={res['mean_frames_ahead']:+.1f}f"
        )

    # 4. Full-level closed-loop rollout from anchor 0 (frame 935)
    for rep in (4, 2, 1):
        out_tas = f"rl/checkpoints/bc_full_r{rep}.tas"
        full = evaluate_full_level(env, model, device, action_repeat=rep, export_path=out_tas)
        print(
            f"[eval FULL LEVEL repeat={rep}] finished={full['finished']} progress={full['progress_pct']:.1f}% "
            f"frames={full['frames_used']} ahead={full['frames_ahead']:+.1f}f "
            f"(dead={full['dead']}, miss={full['missed_pickup']}, off={full['off_track']})"
        )

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "model_state_dict": model.state_dict(),
            "obs_dim": env.obs_dim,
            "num_actions": env.num_actions,
            "hidden_dim": args.hidden_dim,
            "num_blocks": args.blocks,
            "best_val_acc": best_val_acc,
            "bench": bench,
            "expert_paths": expert_paths,
        },
        out_path,
    )
    print(f"[save] wrote BC checkpoint to {out_path}")


if __name__ == "__main__":
    main()
