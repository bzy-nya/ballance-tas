#!/usr/bin/env python3
"""132 Hz Parity-Preserving Direct-to-Finish Tail Optimizer (tail_goal_evo_132hz.py).

Unlike 9D mid-level splicing (which forces exact 9D rail-matching at an intermediate frame),
from any frame `start` in the final ~6,000f (Wood Tower + Final Descent) straight to
`OnLevelFinish`, there is ZERO intermediate 9D constraint!
We optimize a smooth, continuous sub-frame finish objective using `branch_probe` at 300k+ FPS:
  1. Require all pickups (`lives >= 7`, `energy >= 3241`) with soft penalties so macro cuts
     can still evolve back onto the pickup.
  2. Primary objective: exact integer `finish` frame (strictly lower = NEW WR!).
  3. Continuous sub-frame tie-breaker: along-track progress `dot(pos(limit) - goal_pos, v_hat)`
     at `limit = best_fin + 8` (since the ball keeps rolling smoothly past the finish trigger,
     this acts as a 100%-linear sub-frame finish clock!).
  4. Uses multi-scale 132 Hz pair-aligned mutations (local edge slides, pair shifts/deletions,
     and macro turn shifts) with zero parity breakage.
  5. Immediately verifies every `finish < best_fin` candidate via `search_replay rules` and
     saves a complete WR `.tas`!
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


def mutate_tail(parent: list[int], rng: random.Random, radius: int) -> list[int]:
    """132 Hz pair-aligned mutation with both fine edge slides and macro turn shifts."""
    cand = list(parent)
    n = (len(cand) // 2) * 2
    if n < 16:
        return cand
    # Either focus on a random local 1200f sub-window (70%) or edit anywhere (30%)
    if rng.random() < 0.70 and n > 1400:
        lo = rng.randrange(0, n - 1200, 2)
        hi = min(n, lo + 1200)
    else:
        lo, hi = 0, n

    edges = [i for i in range(max(2, lo), hi, 2) if cand[i] != cand[i - 2]]
    n_mut = rng.choice((1, 1, 1, 2, 2, 3))
    max_p = max(2, radius // 2)

    for _ in range(n_mut):
        r = rng.random()
        if r < 0.55 and edges:
            # Slide a direction-change edge by +/- 2..radius frames
            edge = rng.choice(edges)
            delta = rng.choice((-1, 1)) * rng.randint(1, min(6, max_p) if rng.random() < 0.7 else max_p) * 2
            other = min(hi, max(lo, edge + delta))
            a, b = (other, edge) if other < edge else (edge, other)
            if b > a:
                fill = cand[edge] if other < edge else cand[edge - 2]
                for idx in range(a, b):
                    cand[idx] = fill
        elif r < 0.76:
            # Short direction pulse (2..16f)
            a = rng.randrange(lo, hi, 2)
            dur = rng.choice((1, 1, 2, 2, 3, 4, 6, 8)) * 2
            b = min(hi, a + dur)
            d = rng.choice(s9.DIRECTIONS)
            for idx in range(a, b):
                cand[idx] = d
        elif r < 0.90:
            # Pull a downstream block earlier by k_sh (2..12f) — compresses a straight/turn!
            k_sh = rng.choice((2, 2, 4, 4, 6, 8))
            hi_p1 = hi - k_sh - 20
            if hi_p1 > lo:
                p1 = rng.randrange(lo, hi_p1, 2)
                p2 = min(hi, p1 + rng.randrange(40, max(42, min(1600, hi - p1)), 2))
                if p1 + k_sh < p2 <= hi:
                    span_len = p2 - p1 - k_sh
                    cand[p1 : p1 + span_len] = cand[p1 + k_sh : p2]
        else:
            # Delay a block by k_sh (2..8f) — widens a turn entry!
            k_sh = rng.choice((2, 2, 4, 6))
            hi_p1 = hi - k_sh - 20
            if hi_p1 > lo:
                p1 = rng.randrange(lo, hi_p1, 2)
                p2 = min(hi, p1 + rng.randrange(40, max(42, min(1200, hi - p1)), 2))
                if p1 + k_sh < p2 <= hi:
                    val = cand[p1]
                    span_len = p2 - p1 - k_sh
                    cand[p1 + k_sh : p2] = cand[p1 : p1 + span_len]
                    for idx in range(p1, p1 + k_sh):
                        cand[idx] = val
    return cand


def main() -> None:
    os.chdir(s9.ROOT)
    ap = argparse.ArgumentParser()
    ap.add_argument("seed", type=Path)
    ap.add_argument("output", type=Path)
    ap.add_argument("--start", type=int, default=18501, help="Movie frame to start tail optimization")
    ap.add_argument("--edit-end", type=int, default=0, help="Optional hard cap on edit_end (must be <= best_fin-2 to prevent post-finish gaming)")
    ap.add_argument("--rounds", type=int, default=400)
    ap.add_argument("--batch", type=int, default=256)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--pop-size", type=int, default=24)
    ap.add_argument("--radius", type=int, default=40)
    ap.add_argument("--seed-rng", type=int, default=99701)
    args = ap.parse_args()

    seed_path = args.seed.resolve()
    out_path = args.output.resolve()
    target = Path(os.environ.get("CARGO_TARGET_DIR", s9.ROOT / "target"))
    probe_bin = (s9.ROOT / target / "release/examples/branch_probe").resolve()
    replay_bin = (s9.ROOT / target / "release/examples/search_replay").resolve()
    rng = random.Random(args.seed_rng)

    base_payload = s9.unpack_movie(seed_path)

    with TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        cur_seed = tmp_dir / "cur_seed.tas"
        tmp_tas = tmp_dir / "verify.tas"
        cur_seed.write_bytes(s9.pack_movie(base_payload))

        ver = subprocess.Popen(
            [str(replay_bin), "rules", "--instant-extra-rewards"],
            cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )
        try:
            v0 = s9.verify_full(ver, tmp_tas, base_payload)
            best_fin = int(v0["finish"])
            best_score = int(v0["score"])
            live_par = s9.detect_live_parity(probe_bin, seed_path, base_payload, 2000, best_fin)
            n_total = len(base_payload) // s9.FRAME.size
            start = args.start if (args.start % 2 == live_par) else (args.start + 1)
            edit_end = best_fin - 2
            if args.edit_end > 0:
                edit_end = min(edit_end, args.edit_end)
            if (edit_end - start) % 2 == 1:
                edit_end -= 1
            limit = min(n_total - 2, best_fin + 6)

            print(
                f"[tail-goal-evo] seed={seed_path.name} fin={best_fin} (active={best_fin-935}f, vs 4741: {best_fin-935-23749:+d}f) "
                f"score={best_score} live_par={live_par} | edit={start}..{edit_end} (span={edit_end-start}f) limit={limit}",
                flush=True,
            )

            proc = subprocess.Popen(
                [str(probe_bin), str(cur_seed), str(start), "--instant-extra-rewards", "--threads", str(args.threads)],
                cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )
            if proc.stdout.readline().strip() != "READY":
                raise RuntimeError("branch_probe failed")

            try:
                # Reference goal pose at `limit`
                proc.stdin.write(json.dumps([{"ranges": [], "limit": limit, "pose": True}]) + "\n")
                proc.stdin.flush()
                r0 = json.loads(proc.stdout.readline())
                b0 = r0["ball"]
                gp = b0["position"]
                gv = b0["velocity"]
                g_spd = max(1e-6, math.sqrt(sum(x * x for x in gv)))
                g_vhat = [x / g_spd for x in gv]
                g_fp_m = g_spd / 264.0  # meters per frame at finish!

                base_dirs = s9.canonicalize_pairs(s9.extract_dirs(base_payload, start, edit_end))

                def eval_tail(res: dict) -> tuple[float, int | None, float] | None:
                    if res.get("game_over") or not res.get("ball"):
                        return None
                    lives = int(res.get("lives", 0))
                    energy = int(res.get("energy", 0))
                    # Must keep all 7 lives and all 15 pickups (energy >= 3241 at finish)
                    if lives < 7 or energy < 3230:
                        return None
                    p = res["ball"]["position"]
                    along_m = sum((p[i] - gp[i]) * g_vhat[i] for i in range(3))
                    along_f = along_m / g_fp_m
                    fin = res.get("finish")
                    if fin is not None:
                        fin_i = int(fin)
                        # Effective continuous finish frame (lower is better!)
                        # e.g. fin=24591, along_f=+0.6 -> eff=24590.4!
                        eff = float(fin_i) - 0.15 * along_f
                        if energy < 3241:
                            eff += 2.0 * (3241 - energy)
                        return (eff, fin_i, along_f)
                    # Did not finish by `limit`, score by distance to goal
                    d_goal = math.sqrt(sum((p[i] - gp[i]) ** 2 for i in range(3)))
                    eff = float(limit) + 5.0 + d_goal * 4.0
                    if energy < 3241:
                        eff += 2.0 * (3241 - energy)
                    return (eff, None, along_f)

                sc0 = eval_tail(r0)
                assert sc0 is not None
                pop: list[tuple[float, int | None, float, list[int]]] = [(sc0[0], sc0[1], sc0[2], list(base_dirs))]
                seen: set[bytes] = {bytes(base_dirs)}
                best_eff, _, best_af, best_dirs = pop[0]
                t0 = time.perf_counter()

                for rd in range(args.rounds):
                    cands: list[list[int]] = []
                    reqs: list[dict] = []
                    tries = 0
                    while len(cands) < args.batch and tries < args.batch * 3:
                        tries += 1
                        p_idx = rng.randrange(0, max(1, len(pop) // 2)) if rng.random() < 0.70 else rng.randrange(0, len(pop))
                        p_dirs = pop[p_idx][3]
                        if len(pop) >= 2 and rng.random() < 0.20:
                            p2_dirs = pop[rng.randrange(0, len(pop))][3]
                            cx = rng.randrange(2, len(base_dirs) - 2, 2)
                            c_base = p_dirs[:cx] + p2_dirs[cx:]
                        else:
                            c_base = p_dirs
                        c = mutate_tail(c_base, rng, args.radius)
                        fp = bytes(c)
                        if fp in seen:
                            continue
                        seen.add(fp)
                        cands.append(c)
                        reqs.append({"ranges": s9.dirs_to_ranges(base_dirs, c, start), "limit": limit, "pose": True})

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
                            [str(probe_bin), str(cur_seed), str(start), "--instant-extra-rewards", "--threads", str(args.threads)],
                            cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                        )
                        if proc.stdout.readline().strip() != "READY":
                            break
                        continue

                    ok = 0
                    for c, ln in zip(cands, lines):
                        r = json.loads(ln)
                        sc = eval_tail(r)
                        if sc is None:
                            continue
                        ok += 1
                        eff, fin_i, af = sc
                        if eff < pop[-1][0] or len(pop) < args.pop_size:
                            pop.append((eff, fin_i, af, c))
                            pop.sort(key=lambda x: x[0])
                            if len(pop) > args.pop_size:
                                pop.pop()
                            if eff < best_eff - 1e-5:
                                best_eff, best_af, best_dirs = eff, af, c
                        if fin_i is not None and fin_i < best_fin:
                            cand_payload = s9.splice_movie(base_payload, start, edit_end, c)
                            vr = s9.verify_full(ver, tmp_tas, cand_payload)
                            if s9.is_valid_wr(vr, best_fin, best_score):
                                best_fin = int(vr["finish"])
                                best_score = int(vr["score"])
                                base_payload = cand_payload
                                out_path.write_bytes(s9.pack_movie(cand_payload))
                                print(
                                    f"  *** [TAIL-GOAL DIRECT WR WIN!! rd={rd:03d}] finish={best_fin} "
                                    f"(active={best_fin-935}f, vs 4741: {best_fin-935-23749:+d}f!) "
                                    f"score={best_score} sr_ms={vr['sr_ms']:.3f} [SAVED {out_path.name}] ***",
                                    flush=True,
                                )

                    if rd == 0 or (rd + 1) % 15 == 0 or rd == args.rounds - 1:
                        dt = time.perf_counter() - t0
                        fps = ((rd + 1) * args.batch * len(base_dirs)) / max(1e-6, dt)
                        print(
                            f"  [rd={rd:03d}/{args.rounds}] {fps:8,.0f} fps | ok={ok:3d}/{len(cands)} | "
                            f"best_fin={best_fin} eff={best_eff:.3f} along={best_af:+.2f}f [{dt:.1f}s]",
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
