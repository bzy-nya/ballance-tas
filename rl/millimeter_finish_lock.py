#!/usr/bin/env python3
"""Sub-Millimeter 9D+Spin Finish Lock (millimeter_finish_lock.py).

Takes a -K frame candidate that is already close (1-20 cm) to `orig_tas` at `target_t`
(e.g., 23721 or 24121 — within 1 Lyapunov horizon of OnLevelFinish), evolves 132 Hz
pair-aligned edits in `[s0 .. target_t - K]` with NO premature early-stop and heavy
velocity + angular-velocity weights (`dp + 0.30*dv + 0.12*dw`), and splices
`orig_tas[target_t:]` directly to hit millimeter-sensitive finish bank shots at `orig_fin - K`!
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory

import seg_splice_9d_132hz as s9


def main() -> None:
    os.chdir(s9.ROOT)
    ap = argparse.ArgumentParser()
    ap.add_argument("orig_tas", type=Path)
    ap.add_argument("cand_tas", type=Path)
    ap.add_argument("out_tas", type=Path)
    ap.add_argument("--s0", type=int, required=True, help="Start frame in orig coordinates (edit starts at s0 - k_del)")
    ap.add_argument("--target-t", type=int, required=True, help="Target frame in orig coordinates")
    ap.add_argument("--k-del", type=int, default=2)
    ap.add_argument("--rounds", type=int, default=160)
    ap.add_argument("--batch", type=int, default=512)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--seed", type=int, default=99111)
    ap.add_argument("--goal-fin", type=int, default=0, help="Keep refining after first WR until finish <= goal_fin (0 = stop on first WR < orig_fin)")
    ap.add_argument("--no-lag-wall", action="store_true", default=False, help="Pure isotropic 9D millimeter lock without lag_f wall")
    ap.add_argument("--x-bias", type=float, default=0.0, help="Asymmetric x-offset in meters (e.g. -0.006 biases onto safe -x side of knife-edge rail)")
    ap.add_argument("--z-bias", type=float, default=0.0, help="Asymmetric z-offset in meters (e.g. -0.05 biases onto safe -z side of CP2 ramp)")
    args = ap.parse_args()

    orig_tas = args.orig_tas.resolve()
    cand_tas = args.cand_tas.resolve()
    out_tas = args.out_tas.resolve()
    target = Path(os.environ.get("CARGO_TARGET_DIR", s9.ROOT / "target"))
    probe_bin = (s9.ROOT / target / "release/examples/branch_probe").resolve()
    replay_bin = (s9.ROOT / target / "release/examples/search_replay").resolve()
    rng = random.Random(args.seed)

    orig_payload = s9.unpack_movie(orig_tas)
    cand_payload = s9.unpack_movie(cand_tas)
    F = s9.FRAME.size
    # Ensure tail after target_t - k_del is EXACTLY orig_payload[target_t:]!
    tb_c = args.target_t - args.k_del
    s0_c = args.s0 - args.k_del
    cand_payload = cand_payload[: tb_c * F] + orig_payload[args.target_t * F :]

    with TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        cur_tas = tmp_dir / "cur.tas"
        tmp_tas = tmp_dir / "verify.tas"
        cur_tas.write_bytes(s9.pack_movie(cand_payload))

        ver = subprocess.Popen(
            [str(replay_bin), "rules", "--instant-extra-rewards"],
            cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )
        try:
            b0 = s9.verify_full(ver, tmp_tas, orig_payload)
            orig_fin, orig_score = int(b0["finish"]), int(b0["score"])

            # Target 9D state from orig_tas
            p_ref = subprocess.Popen(
                [str(probe_bin), str(orig_tas), str(args.s0), "--instant-extra-rewards", "--threads", "2"],
                cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )
            assert p_ref.stdout.readline().strip() == "READY"
            p_ref.stdin.write(json.dumps([{"ranges": [], "limit": args.target_t, "pose": True}]) + "\n")
            p_ref.stdin.flush()
            tgt = json.loads(p_ref.stdout.readline())
            p_ref.stdin.close(); p_ref.wait(); p_ref.stdout.close()
            tb = tgt["ball"]
            tp_orig_x = tb["position"][0]
            tp_orig_z = tb["position"][2]
            tp = [tb["position"][0] + args.x_bias, tb["position"][1], tb["position"][2] + args.z_bias]
            tv, tw = tb["velocity"], tb["angular_velocity"]
            t_spd = math.sqrt(tv[0] * tv[0] + tv[1] * tv[1] + tv[2] * tv[2])
            t_lives, t_energy, t_sector = int(tgt.get("lives", 0)), int(tgt.get("energy", 0)), int(tgt.get("sector", 0))

            proc = subprocess.Popen(
                [str(probe_bin), str(cur_tas), str(s0_c), "--instant-extra-rewards", "--threads", str(args.threads)],
                cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )
            assert proc.stdout.readline().strip() == "READY"
            try:
                base_dirs = s9.canonicalize_pairs(s9.extract_dirs(cand_payload, s0_c, tb_c))

                def eval_mm(res: dict) -> tuple[float, float, float, float]:
                    if res.get("game_over") or not res.get("ball"):
                        return (999.0, 99.0, 99.0, 99.0)
                    pen = 0.0
                    dl = t_lives - int(res.get("lives", 0))
                    if dl > 0:
                        pen += 50.0 * dl
                    de = (t_energy - 25) - int(res.get("energy", 0))
                    if de > 0:
                        pen += 0.5 * de
                    ds = t_sector - int(res.get("sector", 0))
                    if ds > 0:
                        pen += 100.0 * ds
                    b = res["ball"]
                    p, v, w = b["position"], b["velocity"], b["angular_velocity"]
                    dp = math.dist(p, tp)
                    dv = math.dist(v, tv)
                    dw = math.dist(w, tw)
                    lag_m = 0.0
                    lag_f = 0.0
                    spd_def = 0.0
                    if t_spd > 1.0:
                        along_m = sum((p[i] - tp[i]) * tv[i] for i in range(3)) / t_spd
                        if along_m < 0.0:
                            lag_m = -along_m
                            lag_f = lag_m / max(0.015, t_spd / 264.0)
                        c_spd = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
                        if c_spd < t_spd:
                            spd_def = t_spd - c_spd
                    lag_pen = 0.0 if args.no_lag_wall else (1.5 * lag_m + 0.12 * lag_f + (0.60 * (lag_f - 0.8) if lag_f > 0.8 else 0.0))
                    x_wall = (6.0 * (p[0] - tp_orig_x)) if (args.x_bias < 0.0 and p[0] > tp_orig_x) else 0.0
                    z_wall = (6.0 * (p[2] - tp_orig_z)) if (args.z_bias < 0.0 and p[2] > tp_orig_z) else 0.0
                    w_dw = 0.35 if args.target_t >= 22400 else 0.12
                    return (pen + dp + x_wall + z_wall + lag_pen + 0.35 * dv + (0.0 if args.no_lag_wall else 0.35 * spd_def) + w_dw * dw, dp, dv, dw)

                proc.stdin.write(json.dumps([{"ranges": [], "limit": tb_c, "pose": True}]) + "\n")
                proc.stdin.flush()
                sc0 = eval_mm(json.loads(proc.stdout.readline()))
                pop = [(sc0[0], sc0[1], sc0[2], sc0[3], list(base_dirs))]
                seen = {bytes(base_dirs)}
                best_l, best_dp, best_dv, best_dw, best_dirs = pop[0]
                best_fin_seen = 999999
                best_wr_fin = orig_fin
                print(
                    f"[mm-lock] orig={orig_tas.name} fin={orig_fin} | [{s0_c}..{tb_c}] -> wr({args.target_t}) "
                    f"| init L={best_l:.5f} (dp={best_dp*100:.2f}cm dv={best_dv:.4f} dw={best_dw:.3f})",
                    flush=True,
                )

                t0 = time.perf_counter()
                for rd in range(args.rounds):
                    cands, reqs = [], []
                    tries = 0
                    while len(cands) < args.batch and tries < args.batch * 3:
                        tries += 1
                        p_dirs = pop[rng.randrange(0, max(1, len(pop) // 2))][4] if rng.random() < 0.75 else pop[rng.randrange(0, len(pop))][4]
                        try:
                            c = s9.mutate_9d(p_dirs, rng, (best_l < 0.10) and (rng.random() < 0.70), 24)
                        except Exception:
                            continue
                        fp = bytes(c)
                        if fp in seen:
                            continue
                        seen.add(fp)
                        cands.append(c)
                        reqs.append({"ranges": s9.dirs_to_ranges(base_dirs, c, s0_c), "limit": tb_c, "pose": True})
                    if not reqs:
                        break
                    try:
                        proc.stdin.write(json.dumps(reqs, separators=(",", ":")) + "\n")
                        proc.stdin.flush()
                        lines = []
                        for _ in cands:
                            ln = proc.stdout.readline()
                            if not ln:
                                raise EOFError("branch_probe crashed")
                            lines.append(ln)
                    except (EOFError, BrokenPipeError, OSError):
                        try:
                            proc.kill(); proc.wait()
                        except Exception:
                            pass
                        proc = subprocess.Popen(
                            [str(probe_bin), str(cur_tas), str(s0_c), "--instant-extra-rewards", "--threads", str(args.threads)],
                            cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                        )
                        if proc.stdout.readline().strip() != "READY":
                            break
                        continue

                    improved = False
                    for c, ln in zip(cands, lines):
                        sc = eval_mm(json.loads(ln))
                        if sc[0] < pop[-1][0] or len(pop) < 24:
                            pop.append((sc[0], sc[1], sc[2], sc[3], c))
                            pop.sort(key=lambda x: x[0])
                            if len(pop) > 24:
                                pop.pop()
                            if sc[0] < best_l - 1e-6:
                                best_l, best_dp, best_dv, best_dw, best_dirs = sc[0], sc[1], sc[2], sc[3], c
                                improved = True

                    if improved and best_dp < 0.18:
                        # Check top 5 diverse pop members!
                        for lc, dpc, dvc, dwc, dc in pop[:5]:
                            hp = s9.splice_movie(cand_payload, s0_c, tb_c, dc)
                            vr = s9.verify_full(ver, tmp_tas, hp)
                            nf = vr.get("finish")
                            if nf is not None and int(nf) < best_fin_seen:
                                best_fin_seen = int(nf)
                                print(
                                    f"    [verify rd={rd:03d}] L={lc:.5f} (dp={dpc*100:.2f}cm dv={dvc:.4f} dw={dwc:.3f}) -> "
                                    f"fin={nf} sc={vr.get('score')} L={vr.get('lives')} E={vr.get('energy')}",
                                    flush=True,
                                )
                            if s9.is_valid_wr(vr, best_wr_fin, orig_score):
                                best_wr_fin = int(nf)
                                out_tas.write_bytes(s9.pack_movie(hp))
                                print(
                                    f"  *** [MM-LOCK WR WIN!! rd={rd:03d}] L={lc:.5f} (dp={dpc*100:.2f}cm dv={dvc:.4f} dw={dwc:.3f}) -> "
                                    f"finish={nf} (active={int(nf)-935}f, vs 4741: {int(nf)-935-23749:+d}f!) score={vr['score']} "
                                    f"sr_ms={vr['sr_ms']:.3f} [SAVED {out_tas.name}] ***",
                                    flush=True,
                                )
                                if args.goal_fin <= 0 or best_wr_fin <= args.goal_fin:
                                    return

                    if rd == 0 or (rd + 1) % 15 == 0 or rd == args.rounds - 1:
                        dt = time.perf_counter() - t0
                        out_tas.with_suffix(".bestL.tas").write_bytes(
                            s9.pack_movie(s9.splice_movie(cand_payload, s0_c, tb_c, best_dirs))
                        )
                        print(
                            f"  [rd={rd:03d}/{args.rounds}] L={best_l:.5f} (dp={best_dp*100:.2f}cm dv={best_dv:.4f} dw={best_dw:.3f}) "
                            f"best_fin={best_fin_seen} [{dt:.1f}s]",
                            flush=True,
                        )
            finally:
                try:
                    proc.stdin.close(); proc.wait(); proc.stdout.close()
                except Exception:
                    pass
        finally:
            try:
                ver.stdin.close(); ver.wait(); ver.stdout.close()
            except Exception:
                pass


if __name__ == "__main__":
    main()
