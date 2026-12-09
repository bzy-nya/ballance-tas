#!/usr/bin/env python3
"""Pure Time-Optimal, Zero-ref_idx-Bias Single-Room PPO for Ballance Level 01.

Runs synchronous complete room episodes (`B=128` parallel envs from exact room-entry anchor `s0`):
  1. Disables pickup-order enforcement (`enforce_pickups=False`) & widens `off_track_limit=60.0`.
  2. ZERO `d_ref_idx` reward inside the room! Pure wall-clock time optimization:
       - `-0.025 * rep` per step
       - `+16.0` per room pickup collected (in ANY order!)
       - `+45.0 + 0.25 * (base_dur - cur_dur) + 0.45 * v_along - 2.5 * d_ref` upon exiting
         `exit_ref` with ALL room pickups collected and `dist <= exit_dist`!
  3. Exact full-episode GAE (`gamma=0.999`) with valid-step masking -> 100% exact credit
     assignment from room exit time all the way back to room entry!
  4. Harvests EVERY new fastest room trajectory live to `out_dir/best_room.npy` and uses
     Self-Imitation Learning (`SIL`) on the fastest verified room completions!
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from collections import deque
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from train_ppo import load_model, save_checkpoint  # noqa: E402


def popcount_u32(arr: np.ndarray) -> np.ndarray:
    x = arr.astype(np.uint32, copy=True)
    x = x - ((x >> 1) & 0x55555555)
    x = (x & 0x33333333) + ((x >> 2) & 0x33333333)
    return (((x + (x >> 4)) & 0x0F0F0F0F) * 0x01010101) >> 24


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("--init-ckpt", type=str, required=True)
    ap.add_argument("--seed-tas", type=str, required=True)
    ap.add_argument("--out-dir", type=str, required=True)
    ap.add_argument("--start-frame", type=int, required=True, help="Snapped to anchor_stride=200")
    ap.add_argument("--exit-ref", type=int, required=True)
    ap.add_argument("--exit-dist", type=float, default=1.4)
    ap.add_argument("--min-exit-v-ratio", type=float, default=0.88, help="Require v_along >= ratio * ref_v_along at exit_ref (blocks sideways exit-sphere diving!)")
    ap.add_argument("--max-exit-dv", type=float, default=99.0, help="Require ||vel - ref_vel|| <= max_exit_dv at exit_ref (blocks freefall/cliff diving!)")
    ap.add_argument("--max-exit-dy", type=float, default=99.0, help="Require |pos_y - ref_y| <= max_exit_dy at exit_ref (blocks falling off ledges!)")
    ap.add_argument("--max-drop-y", type=float, default=999.0)
    ap.add_argument("--anchor-stride", type=int, default=200)
    ap.add_argument("--num-envs", type=int, default=128)
    ap.add_argument("--threads", type=int, default=8)
    ap.add_argument("--action-repeat", type=int, default=2)
    ap.add_argument("--updates", type=int, default=250)
    ap.add_argument("--critic-warmup", type=int, default=10)
    ap.add_argument("--actor-lr", type=float, default=1.2e-4)
    ap.add_argument("--critic-lr", type=float, default=4e-4)
    ap.add_argument("--ent-start", type=float, default=0.030)
    ap.add_argument("--ent-end", type=float, default=0.002)
    ap.add_argument("--sil-coef", type=float, default=0.18)
    ap.add_argument("--seed-sil-ref", action="store_true", default=False, help="Pre-seed SIL buffer with wr/seed_tas actions until RL beats base_dur")
    ap.add_argument("--gamma", type=float, default=1.0)
    ap.add_argument("--gae-lambda", type=float, default=0.996)
    ap.add_argument("--clip-eps", type=float, default=0.15)
    ap.add_argument("--target-kl", type=float, default=0.012, help="Early-stop PPO epochs when approx_kl exceeds this")
    ap.add_argument("--epochs", type=int, default=2)
    ap.add_argument("--minibatches", type=int, default=8)
    ap.add_argument("--mb-size", type=int, default=8192, help="Fixed max minibatch size on GPU (keeps VRAM < 600 MiB & avoids overstepping!)")
    ap.add_argument("--gain-coef", type=float, default=0.50, help="Terminal reward per saved frame (base_dur - cur_frames)")
    ap.add_argument("--seed", type=int, default=55101)
    args = ap.parse_args()

    torch.manual_seed(args.seed)
    np.random.seed(args.seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    stride = args.anchor_stride
    anchor_idx = args.start_frame // stride
    s0 = anchor_idx * stride
    rep = args.action_repeat

    # Measure exact pickup masks at s0 and exit_ref
    env_ref = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        episode_max_steps=40000,
        enforce_pickups=False,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    base_acts = np.array(env_ref.ref_world_actions(), dtype=np.uint8)
    env_ref.reset(np.array([0], dtype=np.int64))
    fin_len = len(base_acts)
    start_mask = np.uint32(0)
    req_mask = np.uint32(0)
    all_pk = np.uint32((1 << env_ref.num_pickups) - 1)
    to_finish = args.exit_ref <= 0 or args.exit_ref >= len(base_acts) - 5
    ref_v_al = 0.0
    ref_vel = np.zeros(3, dtype=np.float32)
    for t in range(len(base_acts)):
        ob_r, _, _, _, inf = env_ref.step(np.array([base_acts[t]], dtype=np.uint8))
        cm = env_ref.slot_beam_metrics()
        if t + 1 == s0:
            start_mask = cm["collected_mask"][0]
        if (not to_finish) and t + 1 == args.exit_ref:
            req_mask = cm["collected_mask"][0]
            ref_v_al = float(ob_r[0, 12] * 20.0)
            ref_vel = (ob_r[0, 0:3] * 20.0).astype(np.float32)
        if inf["finished"][0]:
            fin_len = t + 1
            if to_finish:
                req_mask = all_pk
            break
    del env_ref
    min_exit_v = max(0.0, ref_v_al * args.min_exit_v_ratio) if (not to_finish and ref_v_al > 1.0) else -999.0
    base_acts = base_acts[:fin_len].copy()
    exit_ref = fin_len if to_finish else args.exit_ref
    base_dur = exit_ref - s0
    max_ep_frames = base_dur + 240
    max_steps = (max_ep_frames + rep - 1) // rep
    room_new_mask = req_mask & (~start_mask)
    n_room_pks = int(popcount_u32(np.array([room_new_mask], dtype=np.uint32))[0])

    B = args.num_envs
    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=args.seed_tas,
        num_envs=B,
        threads=args.threads,
        action_repeat=rep,
        anchor_stride=stride,
        episode_max_steps=max_steps + 20,
        off_track_limit=60.0,
        enforce_pickups=False,
        auto_reset=False,
        instant_extra_rewards=True,
        seed=args.seed,
    )
    if args.max_drop_y < 900.0:
        env.set_macro_skip_mode(400, 60.0, args.max_drop_y)

    model = load_model(args.init_ckpt, device)
    model.train()
    model_reffree = bool(float(model.actor_obs_mask[16].item()) < 0.5)
    print(
        f"[room-time-ppo] init={args.init_ckpt} (ref_free={model_reffree}) "
        f"room={s0}..{exit_ref} (base_dur={base_dur}f, room_pks={n_room_pks}) "
        f"B={B} rep={rep} max_steps={max_steps} threads={args.threads} upd={args.updates} "
        f"gamma={args.gamma} lam={args.gae_lambda} mb={args.mb_size}",
        flush=True,
    )

    actor_params, critic_params = [], []
    for n, p in model.named_parameters():
        if "critic" in n or "val" in n or "value" in n:
            critic_params.append(p)
        else:
            actor_params.append(p)
    opt = torch.optim.Adam(
        [
            {"params": actor_params, "lr": args.actor_lr},
            {"params": critic_params, "lr": args.critic_lr},
        ],
        eps=1e-5,
    )

    sil_obs_buf: deque[np.ndarray] = deque(maxlen=16384)
    sil_act_buf: deque[int] = deque(maxlen=16384)

    best_dur = 999999
    best_v = 0.0
    best_d = 99.0
    t_start = time.perf_counter()
    total_frames = 0

    obs0, _ = env.reset(np.full(B, anchor_idx, dtype=np.int64))
    obs_dim = obs0.shape[1]

    if args.seed_sil_ref:
        # Record 1 exact reference episode into SIL buffer so policy rapidly reaches 0f lag before surpassing base_dur!
        live_par = int(env.ref_counter_active_frame) % 2
        obs_r = obs0.copy()
        n_ref_steps = (base_dur + rep - 1) // rep
        for st_r in range(n_ref_steps):
            f_idx = min(len(base_acts) - 1, s0 + st_r * rep + (live_par if rep == 2 else 0))
            a_r = int(base_acts[f_idx])
            sil_obs_buf.append(obs_r[0].copy())
            sil_act_buf.append(a_r)
            obs_r, _, _, _, inf_r = env.step(np.full(B, a_r, dtype=np.uint8))
            if to_finish and inf_r["finished"][0]:
                break
        print(f"[room-time-ppo] pre-seeded SIL buffer with {len(sil_act_buf)} exact reference steps (base_dur={base_dur}f)", flush=True)

    for upd in range(1, args.updates + 1):
        t_u0 = time.perf_counter()
        frac = (upd - 1) / max(1, args.updates - 1)
        ent_coef = args.ent_start + (args.ent_end - args.ent_start) * frac
        is_warm = upd <= args.critic_warmup

        obs, _ = env.reset(np.full(B, anchor_idx, dtype=np.int64))
        buf_obs = np.zeros((max_steps, B, obs_dim), dtype=np.float32)
        buf_act = np.zeros((max_steps, B), dtype=np.int64)
        buf_logp = np.zeros((max_steps, B), dtype=np.float32)
        buf_val = np.zeros((max_steps, B), dtype=np.float32)
        buf_rew = np.zeros((max_steps, B), dtype=np.float32)
        buf_valid = np.zeros((max_steps, B), dtype=np.float32)
        buf_done = np.zeros((max_steps, B), dtype=np.float32)

        alive = np.ones(B, dtype=bool)
        ep_pk_cnt = np.zeros(B, dtype=np.int32)
        succ_durs: list[int] = []
        n_dead = 0
        n_to = 0
        T_actual = 0

        for step in range(max_steps):
            if not np.any(alive):
                break
            T_actual = step + 1
            obs_t = torch.from_numpy(obs).to(device, non_blocking=True)
            with torch.inference_mode():
                logits, val = model(obs_t)
                dist_cat = torch.distributions.Categorical(logits=logits)
                act_t = dist_cat.sample()
                # Slot 0 runs greedy eval every update!
                act_t[0] = logits[0].argmax()
                logp_t = dist_cat.log_prob(act_t)

            act_np = act_t.to(torch.uint8).cpu().numpy()
            buf_obs[step] = obs
            buf_act[step] = act_np
            buf_logp[step] = logp_t.cpu().numpy()
            buf_val[step] = val.cpu().numpy()
            buf_valid[step] = alive.astype(np.float32)

            next_obs, _, _, trunc, info = env.step(act_np)
            cur_frames = (step + 1) * rep
            total_frames += int(np.sum(alive)) * rep

            cm = env.slot_beam_metrics()
            cmask = cm["collected_mask"]
            pk_cnt = popcount_u32(cmask & room_new_mask).astype(np.int32)
            dpk = np.where(alive, np.maximum(0, pk_cnt - ep_pk_cnt), 0)
            ep_pk_cnt = np.where(alive, np.maximum(ep_pk_cnt, pk_cnt), ep_pk_cnt)
            ok_pk = (cmask & req_mask) == req_mask

            ridx = info["ref_idx"]
            d_ref = info["dist_to_ref"]
            v_al = next_obs[:, 12] * 20.0
            exit_dv = np.linalg.norm(next_obs[:, 0:3] * 20.0 - ref_vel, axis=1)
            exit_dy = np.abs(next_obs[:, 8] * 10.0)

            rew = np.where(alive, -0.025 * rep + 16.0 * dpk.astype(np.float32), 0.0).astype(np.float32)
            if to_finish:
                succ = alive & ok_pk & info["finished"] & (~info["dead"])
            else:
                succ = (
                    alive & ok_pk & (ridx >= exit_ref) & (d_ref <= args.exit_dist)
                    & (v_al >= min_exit_v) & (exit_dv <= args.max_exit_dv) & (exit_dy <= args.max_exit_dy)
                    & (~info["dead"])
                )
            dead = alive & (info["dead"] | info["off_track"])
            timeout = alive & (~succ) & (~dead) & ((step == max_steps - 1) | trunc)
            done = succ | dead | timeout

            if np.any(succ):
                gain = float(base_dur - cur_frames)
                # Cancel baseline step cost so completing at base_dur ALWAYS yields +45 + 16*pks (never inferior to early suicide!)
                succ_base = 0.025 * base_dur + 45.0
                rew[succ] += succ_base + args.gain_coef * gain + (0.0 if to_finish else (0.45 * v_al[succ] - 2.5 * d_ref[succ]))
                for i in np.where(succ)[0]:
                    succ_durs.append(cur_frames)
                    sil_thresh = min(best_dur, base_dur) if args.seed_sil_ref else best_dur
                    if cur_frames <= sil_thresh:
                        if cur_frames < sil_thresh:
                            sil_obs_buf.clear()
                            sil_act_buf.clear()
                        for st_h in range(step + 1):
                            sil_obs_buf.append(buf_obs[st_h, i].copy())
                            sil_act_buf.append(int(buf_act[st_h, i]))
                    if cur_frames < best_dur or (cur_frames == best_dur and v_al[i] > best_v + 0.2):
                        imp = cur_frames < best_dur
                        best_dur = cur_frames
                        best_v = float(v_al[i])
                        best_d = float(d_ref[i])
                        seq_264 = np.repeat(buf_act[: step + 1, i].astype(np.uint8), rep)
                        np.save(out_dir / "best_room.npy", seq_264)
                        save_checkpoint(
                            out_dir / "best.pt",
                            model,
                            {"best_dur": best_dur, "base_dur": base_dur, "reffree": model_reffree},
                        )
                        if to_finish and cur_frames < base_dur:
                            full_a = np.concatenate([base_acts[:s0], seq_264]).astype(np.uint8)
                            out_tas = str(out_dir / "best_full_wr.tas")
                            env.export_tas(0, full_a, out_tas, action_repeat=1)
                            print(
                                f"  *** [DIRECT FULL WR EXPORTED!] {out_tas} active={len(full_a)}f (vs 4741: {len(full_a)-23749:+d}f!) ***",
                                flush=True,
                            )
                        if imp:
                            print(
                                f"  *** [ROOM-TIME-PPO NEW BEST u={upd:03d}] dur={best_dur}f / base={base_dur}f "
                                f"(GAIN={base_dur - best_dur:+d}f!) v={best_v:.1f} d={best_d:.2f}u -> {out_dir}/best_room.npy ***",
                                flush=True,
                            )

            if np.any(dead):
                rew[dead] -= 45.0
                n_dead += int(np.sum(dead))
            if np.any(timeout):
                rew[timeout] -= 25.0 - 4.0 * ep_pk_cnt[timeout].astype(np.float32)
                n_to += int(np.sum(timeout))

            buf_rew[step] = rew
            buf_done[step] = done.astype(np.float32)
            alive &= ~done
            obs = next_obs

        # Compute exact full-episode GAE on valid steps
        adv = np.zeros((T_actual, B), dtype=np.float32)
        last_gae = np.zeros(B, dtype=np.float32)
        for t in reversed(range(T_actual)):
            next_v = buf_val[t + 1] if (t + 1 < T_actual) else np.zeros(B, dtype=np.float32)
            not_done = 1.0 - buf_done[t]
            delta = buf_rew[t] + args.gamma * next_v * not_done - buf_val[t]
            last_gae = np.where(buf_valid[t] > 0.5, delta + args.gamma * args.gae_lambda * not_done * last_gae, 0.0)
            adv[t] = last_gae
        ret = adv + buf_val[:T_actual]

        # Flatten valid transitions on CPU; stream <= mb_size batches to GPU (keeps VRAM < 400 MiB!)
        vmask = buf_valid[:T_actual] > 0.5
        f_obs = torch.from_numpy(buf_obs[:T_actual][vmask])
        f_act = torch.from_numpy(buf_act[:T_actual][vmask])
        f_logp = torch.from_numpy(buf_logp[:T_actual][vmask])
        f_adv = torch.from_numpy(adv[vmask])
        f_ret = torch.from_numpy(ret[vmask])
        f_adv = (f_adv - f_adv.mean()) / (f_adv.std() + 1e-8)

        N = f_obs.shape[0]
        mb_size = min(args.mb_size, max(256, N // args.minibatches))
        v_loss_sum = 0.0
        ent_sum = 0.0
        sil_sum = 0.0
        kl_sum = 0.0
        n_mb = 0

        # Pre-pack SIL buffer once per update (zero per-minibatch Python list/np.stack overhead!)
        has_sil = (not is_warm) and (args.sil_coef > 0.0) and (len(sil_act_buf) >= 128)
        cur_sr = len(succ_durs) / max(1, B)
        # Release the wr_m96 SIL anchor once the policy reliably solves the room (>=30% succ)
        # unless we already beat base_dur (in which case full SIL amplifies our new macro shortcut!).
        if best_dur < base_dur:
            sil_eff = args.sil_coef
        elif cur_sr >= 0.30:
            sil_eff = min(args.sil_coef, 0.02)
        else:
            sil_eff = args.sil_coef
        if has_sil:
            sil_obs_arr = torch.from_numpy(np.asarray(sil_obs_buf, dtype=np.float32))
            sil_act_arr = torch.tensor(list(sil_act_buf), dtype=torch.long)
            sil_n = len(sil_act_buf)

        kl_stop = False
        for _ in range(args.epochs):
            if kl_stop:
                break
            perm = torch.randperm(N)
            for start in range(0, N, mb_size):
                idx = perm[start : start + mb_size]
                mb_obs = f_obs[idx].to(device, non_blocking=True)
                mb_act = f_act[idx].to(device, non_blocking=True)
                mb_logp = f_logp[idx].to(device, non_blocking=True)
                mb_adv = f_adv[idx].to(device, non_blocking=True)
                mb_ret = f_ret[idx].to(device, non_blocking=True)

                logits, val = model(mb_obs)
                dist_c = torch.distributions.Categorical(logits=logits)
                new_logp = dist_c.log_prob(mb_act)
                ent = dist_c.entropy().mean()
                v_loss = 0.5 * F.mse_loss(val, mb_ret)

                if is_warm:
                    loss = v_loss
                    sil_l = torch.tensor(0.0, device=device)
                    approx_kl = 0.0
                else:
                    log_ratio = new_logp - mb_logp
                    ratio = torch.exp(log_ratio)
                    with torch.no_grad():
                        approx_kl = float(((ratio - 1.0) - log_ratio).mean().item())
                    if args.target_kl > 0.0 and approx_kl > 1.5 * args.target_kl:
                        kl_stop = True
                        break
                    surr1 = ratio * mb_adv
                    surr2 = torch.clamp(ratio, 1.0 - args.clip_eps, 1.0 + args.clip_eps) * mb_adv
                    pi_loss = -torch.min(surr1, surr2).mean()
                    sil_l = torch.tensor(0.0, device=device)
                    if has_sil and sil_eff > 0.0:
                        s_idx = torch.randint(0, sil_n, (min(1024, sil_n),))
                        so = sil_obs_arr[s_idx].to(device, non_blocking=True)
                        sa = sil_act_arr[s_idx].to(device, non_blocking=True)
                        sil_l = F.cross_entropy(model.actor_logits(so), sa)
                    loss = pi_loss + 0.5 * v_loss - ent_coef * ent + sil_eff * sil_l

                opt.zero_grad(set_to_none=True)
                loss.backward()
                # Separate actor/critic grad clipping so large critic v_loss never crushes actor grad!
                torch.nn.utils.clip_grad_norm_(actor_params, 0.5)
                torch.nn.utils.clip_grad_norm_(critic_params, 1.0)
                opt.step()
                v_loss_sum += float(v_loss.item())
                ent_sum += float(ent.item())
                sil_sum += float(sil_l.item())
                kl_sum += approx_kl
                n_mb += 1

        if upd == 1 or upd % 10 == 0 or upd == args.updates:
            fps = total_frames / max(1e-6, time.perf_counter() - t_start)
            sr = 100.0 * len(succ_durs) / B
            mean_g = (base_dur - float(np.mean(succ_durs))) if succ_durs else -999.0
            best_g = (base_dur - best_dur) if best_dur < 999999 else -999
            tag = "WARM" if is_warm else "PPO "
            print(
                f"[{tag} {upd:03d}/{args.updates}] {fps:6.0f} fps | succ={sr:5.1f}% (dead={n_dead} to={n_to}) | "
                f"mean_gain={mean_g:+6.1f}f best_gain={best_g:+4d}f | ent={ent_sum/max(1,n_mb):.3f} "
                f"vL={v_loss_sum/max(1,n_mb):.2f} kl={kl_sum/max(1,n_mb):.4f} sil={sil_sum/max(1,n_mb):.3f} (buf={len(sil_act_buf)})",
                flush=True,
            )

    save_checkpoint(
        out_dir / "final.pt",
        model,
        {"best_dur": best_dur, "base_dur": base_dur, "reffree": model_reffree},
    )
    print(
        f"[room-time-ppo DONE] best_dur={best_dur}f / base={base_dur}f (GAIN={base_dur - best_dur:+d}f) "
        f"in {time.perf_counter()-t_start:.1f}s -> {out_dir}",
        flush=True,
    )


if __name__ == "__main__":
    main()
