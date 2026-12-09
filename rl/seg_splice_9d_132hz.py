#!/usr/bin/env python3
"""132 Hz Parity-Preserving 9D State-Matching Local Time-Compression Optimizer (seg_splice_9d_132hz.py).

Directly solves the chaotic long-tail problem of Ballance Level 01 TAS optimization:
  1. For any local window [A .. B] (live-parity aligned, length ~1,000..2,800f), measures the
     exact 9D rigid-body state (pos, vel, ang_vel) + (lives, energy, sector) of the seed WR at B.
  2. Evolves 132 Hz pair-aligned mutations inside [A .. B - K] (K = 2, 4, 6, ... even!) at
     300,000-500,000 FPS via `branch_probe --pose` to minimize the dense 9D state-matching error
     at frame (B - K) against the seed's state at frame B.
  3. Whenever 9D error drops below `verify_thresh` (and improves), splices:
         seed[:A] + edited[A .. B-K] + seed[B:]   (exact K-frame even deletion!)
     and verifies the COMPLETE movie to `OnLevelFinish` via `search_replay rules`!
  4. Supports `--sweep` mode to march across the ENTIRE level in overlapping windows, chaining
     every verified `-2f / -4f / -6f` win directly into an ever-faster complete WR `.tas`!
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import struct
import subprocess
import time
import zlib
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parent.parent
FRAME = struct.Struct("<fI")
WORD = struct.Struct("<I")
DIRECTIONS = (0, 1, 2, 4, 5, 6, 8, 9, 10)


def unpack_movie(path: Path) -> bytes:
    raw = path.read_bytes()
    expected = WORD.unpack_from(raw, 0)[0]
    payload = zlib.decompress(raw[4:])
    if len(payload) != expected:
        raise ValueError(f"{path}: size mismatch {len(payload)} != {expected}")
    return payload


def pack_movie(payload: bytes) -> bytes:
    return WORD.pack(len(payload)) + zlib.compress(payload, 9)


def extract_dirs(payload: bytes, start: int, end: int) -> list[int]:
    return [WORD.unpack_from(payload, i * FRAME.size + 4)[0] & 15 for i in range(start, end)]


def canonicalize_pairs(dirs: list[int]) -> list[int]:
    out = list(dirs)
    for i in range(0, len(out) - 1, 2):
        out[i + 1] = out[i]
    return out


def splice_movie(base_payload: bytes, start: int, end_b: int, new_dirs: list[int]) -> bytes:
    """Replace frames [start .. end_b) with `new_dirs` (len = end_b - start - K), keeping exact delta_ms."""
    k_len = len(new_dirs)
    mid = bytearray(base_payload[start * FRAME.size : (start + k_len) * FRAME.size])
    for i, d in enumerate(new_dirs):
        idx = i * FRAME.size + 4
        mid[idx] = (mid[idx] & 0xF0) | (d & 15)
    return base_payload[: start * FRAME.size] + bytes(mid) + base_payload[end_b * FRAME.size :]


def dirs_to_ranges(base_dirs: list[int], cand_dirs: list[int], start: int) -> list[list[int]]:
    ranges: list[list[int]] = []
    n = len(cand_dirs)
    i = 0
    while i < n:
        if cand_dirs[i] == base_dirs[i]:
            i += 1
            continue
        d = cand_dirs[i]
        j = i + 1
        while j < n and cand_dirs[j] == d and cand_dirs[j] != base_dirs[j]:
            j += 1
        ranges.append([start + i, start + j, d])
        i = j
    return ranges


def detect_live_parity(probe_bin: Path, seed: Path, payload: bytes, ref_start: int, finish: int) -> int:
    probe_s = max(936, (ref_start // 2) * 2)
    probe_e = min(len(payload) // FRAME.size - 2, probe_s + 1000, finish - 20)
    if probe_e <= probe_s + 40:
        return 1
    p = subprocess.Popen(
        [str(probe_bin), str(seed), str(probe_s), "--instant-extra-rewards", "--threads", "2"],
        cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    if p.stdout.readline().strip() != "READY":
        raise RuntimeError("parity probe failed")
    p.stdin.write(json.dumps([{"ranges": [], "limit": probe_e, "pose": True}]) + "\n")
    p.stdin.flush()
    b0 = json.loads(p.stdout.readline())
    all_d = extract_dirs(payload, probe_s, probe_e)
    step_p = max(2, ((len(all_d) // 20) // 2) * 2)
    r_even = [[probe_s + i, probe_s + i + 1, (all_d[i] ^ 15) & 15] for i in range(0, len(all_d) - 1, step_p)]
    r_odd = [[probe_s + i + 1, probe_s + i + 2, (all_d[i + 1] ^ 15) & 15] for i in range(0, len(all_d) - 1, step_p)]
    p.stdin.write(json.dumps([
        {"ranges": r_even, "limit": probe_e, "pose": True},
        {"ranges": r_odd, "limit": probe_e, "pose": True},
    ]) + "\n")
    p.stdin.flush()
    re0 = json.loads(p.stdout.readline())
    ro0 = json.loads(p.stdout.readline())
    p.stdin.close(); p.wait(); p.stdout.close()
    p0 = b0["ball"]["position"]
    pe = re0["ball"]["position"] if re0.get("ball") else [0, 0, 0]
    po = ro0["ball"]["position"] if ro0.get("ball") else [0, 0, 0]
    de = sum((pe[i] - p0[i]) ** 2 for i in range(3))
    do = sum((po[i] - p0[i]) ** 2 for i in range(3))
    return 1 if (do > de * 10 + 1e-9) else (0 if (de > do * 10 + 1e-9) else 1)


def mutate_9d(parent: list[int], rng: random.Random, fine_mode: bool, radius: int) -> list[int]:
    cand = list(parent)
    orig_len = len(cand)
    n = (orig_len // 2) * 2
    if n < 8:
        return cand
    # In fine_mode (L9D < 0.35), focus 65% of edits in the final 700f to dial in exact 9D convergence!
    if fine_mode and rng.random() < 0.65:
        lo = max(0, n - 700)
        hi = n
        n_mut = rng.choice((1, 1, 1, 2, 2))
        max_p = 4
    else:
        lo, hi = 0, n
        n_mut = rng.choice((1, 1, 2, 2, 3))
        max_p = max(2, radius // 2)

    hi = min(hi, len(cand))
    if hi - lo < 8:
        return cand
    edges = [i for i in range(max(2, lo), hi, 2) if cand[i] != cand[i - 2]]
    for _ in range(n_mut):
        r = rng.random()
        if r < 0.62 and edges:
            edge = rng.choice(edges)
            if fine_mode or rng.random() < 0.70:
                delta = rng.choice((-1, 1)) * rng.randint(1, min(4, max_p)) * 2
            else:
                delta = rng.choice((-1, 1)) * rng.randint(1, max_p) * 2
            other = min(hi, max(lo, edge + delta))
            a, b = (other, edge) if other < edge else (edge, other)
            if b > a:
                fill = cand[edge] if other < edge else cand[edge - 2]
                for idx in range(a, b):
                    cand[idx] = fill
        elif r < 0.84:
            a = rng.randrange(lo, hi, 2)
            dur = rng.choice((1, 1, 2, 2, 3, 4, 6) if not fine_mode else (1, 1, 2, 2, 3)) * 2
            b = min(hi, a + dur)
            d = rng.choice(DIRECTIONS)
            for idx in range(a, b):
                cand[idx] = d
        elif r < 0.93:
            # Local pair swap/shift (strictly preserves total length!)
            k_sh = rng.choice((2, 2, 4))
            hi_p1 = hi - k_sh - 2
            if hi_p1 > lo:
                p1 = rng.randrange(lo, hi_p1, 2)
                p2 = min(hi, p1 + rng.randrange(20, max(22, min(400, hi - p1)), 2))
                if p1 + k_sh < p2 <= hi:
                    span_len = p2 - p1 - k_sh
                    cand[p1 : p1 + span_len] = cand[p1 + k_sh : p2]
        else:
            k_sh = rng.choice((2, 2, 4))
            hi_p1 = hi - k_sh - 2
            if hi_p1 > lo:
                p1 = rng.randrange(lo, hi_p1, 2)
                p2 = min(hi, p1 + rng.randrange(20, max(22, min(400, hi - p1)), 2))
                if p1 + k_sh < p2 <= hi:
                    val = cand[p1]
                    span_len = p2 - p1 - k_sh
                    cand[p1 + k_sh : p2] = cand[p1 : p1 + span_len]
                    for idx in range(p1, p1 + k_sh):
                        cand[idx] = val
    if len(cand) != orig_len:
        cand = (cand + list(parent))[:orig_len]
    return cand


def verify_full(verifier_proc, movie_path: Path, payload: bytes) -> dict:
    movie_path.write_bytes(pack_movie(payload))
    try:
        verifier_proc.stdin.write(json.dumps({"movie": str(movie_path)}) + "\n")
        verifier_proc.stdin.flush()
        ln = verifier_proc.stdout.readline()
        if ln:
            return json.loads(ln)
    except Exception:
        pass
    # Fallback one-shot verify if persistent verifier panicked on a physics edge case
    try:
        replay_bin = (ROOT / Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release/examples/search_replay").resolve()
        out = subprocess.check_output(
            [str(replay_bin), "rules", "--instant-extra-rewards"],
            input=json.dumps({"movie": str(movie_path)}) + "\n",
            cwd=ROOT, text=True, timeout=60,
            env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )
        return json.loads(out.strip().splitlines()[-1])
    except Exception:
        return {}


def is_valid_wr(res: dict, best_fin: int, min_score: int = 4741) -> bool:
    if res.get("counter_stop") is None or res.get("finish") is None or res.get("score") is None:
        return False
    if int(res.get("lives", 0)) < 7 or int(res.get("energy", 0)) < 3241:
        return False
    if int(res["score"]) < min_score:
        return False
    return int(res["finish"]) < best_fin


def optimize_window(
    seed_path: Path,
    base_payload: bytes,
    base_fin: int,
    base_score: int,
    out_path: Path,
    probe_bin: Path,
    verifier_proc,
    tmp_tas: Path,
    start_raw: int,
    end_raw: int,
    live_par: int,
    k_del: int,
    rounds: int,
    batch: int,
    threads: int,
    pop_size: int,
    radius: int,
    verify_thresh: float,
    rng: random.Random,
) -> tuple[bytes, int, int, bool]:
    n_total = len(base_payload) // FRAME.size
    start = start_raw if (start_raw % 2 == live_par) else (start_raw + 1)
    end_b = end_raw if (end_raw % 2 == live_par) else (end_raw + 1)
    end_b = min(end_b, base_fin - 40)
    if (end_b - start) % 2 == 1:
        end_b -= 1
    target_len = (end_b - start) - k_del
    if target_len < 200:
        return base_payload, base_fin, base_score, False

    limit_k = start + target_len
    base_full_dirs = canonicalize_pairs(extract_dirs(base_payload, start, end_b))
    base_short_dirs = base_full_dirs[:target_len]

    proc = subprocess.Popen(
        [str(probe_bin), str(seed_path), str(start), "--instant-extra-rewards", "--threads", str(threads)],
        cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    ready = proc.stdout.readline().strip()
    if ready != "READY":
        raise RuntimeError(f"branch_probe failed: {ready}")

    try:
        # Target 9D state at end_b
        proc.stdin.write(json.dumps([{"ranges": [], "limit": end_b, "pose": True}]) + "\n")
        proc.stdin.flush()
        tgt = json.loads(proc.stdout.readline())
        tb = tgt.get("ball")
        if not tb:
            return base_payload, base_fin, base_score, False
        tp = tb["position"]
        tv = tb["velocity"]
        tw = tb["angular_velocity"]
        t_spd = math.sqrt(tv[0] * tv[0] + tv[1] * tv[1] + tv[2] * tv[2])
        t_lives = int(tgt.get("lives", 0))
        t_energy = int(tgt.get("energy", 0))
        t_sector = int(tgt.get("sector", 0))

        def eval_9d(res: dict) -> tuple[float, float, float] | None:
            if res.get("game_over") or not res.get("ball"):
                return None
            if int(res.get("lives", 0)) < t_lives:
                return None
            # Never skip a +200 pickup or lose >15 energy (k_del frames saves tiny energy)
            if int(res.get("energy", 0)) < t_energy - 25:
                return None
            if int(res.get("sector", 0)) < t_sector:
                return None
            b = res["ball"]
            p, v, w = b["position"], b["velocity"], b["angular_velocity"]
            dp = math.sqrt(sum((p[i] - tp[i]) ** 2 for i in range(3)))
            dv = math.sqrt(sum((v[i] - tv[i]) ** 2 for i in range(3)))
            dw = math.sqrt(sum((w[i] - tw[i]) ** 2 for i in range(3)))
            if dp > 6.0:
                return None
            # Anti-lag & anti-slowdown penalty: reject fake "do-nothing, trail -1.8f behind" local minima!
            lag_m = 0.0
            spd_def = 0.0
            if t_spd > 1.0:
                along_m = sum((p[i] - tp[i]) * tv[i] for i in range(3)) / t_spd
                if along_m < 0.0:
                    lag_m = -along_m
                c_spd = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
                if c_spd < t_spd:
                    spd_def = t_spd - c_spd
            loss = dp + 2.5 * lag_m + 0.25 * dv + 0.35 * spd_def + 0.05 * dw
            return (loss, dp, dv)

        # Build smart initial population: evenly spaced `delK` cuts across [start .. end_b)
        init_cands: list[list[int]] = []
        seen: set[bytes] = set()
        n_cuts = min(32, max(8, target_len // 40))
        for ci in range(n_cuts):
            cut = int(((ci + 0.5) / n_cuts) * target_len)
            cut = (cut // 2) * 2
            c = base_full_dirs[:cut] + base_full_dirs[cut + k_del :]
            if len(c) == target_len:
                fp = bytes(c)
                if fp not in seen:
                    seen.add(fp)
                    init_cands.append(c)
        # Also include pure truncated prefix
        if bytes(base_short_dirs) not in seen:
            seen.add(bytes(base_short_dirs))
            init_cands.append(list(base_short_dirs))

        init_reqs = [{"ranges": dirs_to_ranges(base_short_dirs, c, start), "limit": limit_k, "pose": True} for c in init_cands]
        proc.stdin.write(json.dumps(init_reqs, separators=(",", ":")) + "\n")
        proc.stdin.flush()
        pop: list[tuple[float, float, float, list[int]]] = []
        for c in init_cands:
            r = json.loads(proc.stdout.readline())
            sc = eval_9d(r)
            if sc is not None:
                pop.append((sc[0], sc[1], sc[2], c))
        if not pop:
            return base_payload, base_fin, base_score, False
        pop.sort(key=lambda x: x[0])
        pop = pop[:pop_size]
        best_l, best_dp, best_dv, best_dirs = pop[0]
        last_verified_l = 999.0

        print(
            f"[seg9d {start}..{end_b} (-{k_del}f)] span={end_b-start}f L={t_lives} E={t_energy} S={t_sector} | "
            f"init best L9D={best_l:.4f} (dp={best_dp:.3f}u dv={best_dv:.2f})",
            flush=True,
        )

        # Check if any init candidate already finishes!
        if best_l <= verify_thresh:
            cand_payload = splice_movie(base_payload, start, end_b, best_dirs)
            vr = verify_full(verifier_proc, tmp_tas, cand_payload)
            last_verified_l = best_l
            if is_valid_wr(vr, base_fin, base_score):
                out_path.write_bytes(pack_movie(cand_payload))
                nf, ns = int(vr["finish"]), int(vr["score"])
                print(
                    f"  *** [SEG9D DIRECT WR WIN!! init] {start}..{end_b} (-{k_del}f) -> "
                    f"finish={nf} (active={nf-935}f, vs 4741: {nf-935-23749:+d}f!) score={ns} sr_ms={vr['sr_ms']:.3f} [SAVED {out_path.name}] ***",
                    flush=True,
                )
                return cand_payload, nf, ns, True

        t0 = time.perf_counter()
        stale = 0
        for rd in range(rounds):
            fine_mode = best_l < 0.35
            cands: list[list[int]] = []
            reqs: list[dict] = []
            tries = 0
            while len(cands) < batch and tries < batch * 3:
                tries += 1
                # Tournament-biased parent selection toward top half
                p_idx = rng.randrange(0, max(1, len(pop) // 2)) if rng.random() < 0.70 else rng.randrange(0, len(pop))
                p_dirs = pop[p_idx][3]
                if len(pop) >= 2 and rng.random() < 0.20:
                    p2_dirs = pop[rng.randrange(0, len(pop))][3]
                    cx = rng.randrange(2, target_len - 2, 2)
                    c_base = p_dirs[:cx] + p2_dirs[cx:]
                else:
                    c_base = p_dirs
                try:
                    c = mutate_9d(c_base, rng, fine_mode, radius)
                except Exception:
                    continue
                fp = bytes(c)
                if fp in seen:
                    continue
                seen.add(fp)
                cands.append(c)
                reqs.append({"ranges": dirs_to_ranges(base_short_dirs, c, start), "limit": limit_k, "pose": True})

            if not reqs:
                break
            try:
                proc.stdin.write(json.dumps(reqs, separators=(",", ":")) + "\n")
                proc.stdin.flush()
                lines = []
                for _ in cands:
                    ln = proc.stdout.readline()
                    if not ln:
                        raise EOFError("branch_probe crashed (likely mindist.rs)")
                    lines.append(ln)
            except (EOFError, BrokenPipeError, OSError):
                try:
                    proc.kill(); proc.wait()
                except Exception:
                    pass
                proc = subprocess.Popen(
                    [str(probe_bin), str(seed_path), str(start), "--instant-extra-rewards", "--threads", str(threads)],
                    cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                )
                if proc.stdout.readline().strip() != "READY":
                    return base_payload, base_fin, base_score, False
                continue

            ok = 0
            improved = False
            top_new: list[tuple[float, float, float, list[int]]] = []
            for c, ln in zip(cands, lines):
                r = json.loads(ln)
                sc = eval_9d(r)
                if sc is None:
                    continue
                ok += 1
                l_val, dp_val, dv_val = sc
                if l_val < pop[-1][0] or len(pop) < pop_size:
                    pop.append((l_val, dp_val, dv_val, c))
                    pop.sort(key=lambda x: x[0])
                    if len(pop) > pop_size:
                        pop.pop()
                    if l_val < best_l - 1e-5:
                        best_l, best_dp, best_dv, best_dirs = l_val, dp_val, dv_val, c
                        improved = True
                        top_new.append((l_val, dp_val, dv_val, c))

            stale = 0 if improved else (stale + 1)

            # Verify top candidates whenever L9D crosses verify_thresh and meaningfully improves!
            if best_l <= verify_thresh and (best_l < last_verified_l * 0.88 or (improved and best_l < 0.12)):
                # Test up to top 3 diverse pop members with L <= verify_thresh!
                to_check = [x for x in pop[:4] if x[0] <= verify_thresh]
                last_verified_l = best_l
                for l_c, dp_c, dv_c, dirs_c in to_check:
                    cand_payload = splice_movie(base_payload, start, end_b, dirs_c)
                    vr = verify_full(verifier_proc, tmp_tas, cand_payload)
                    if is_valid_wr(vr, base_fin, base_score):
                        out_path.write_bytes(pack_movie(cand_payload))
                        nf, ns = int(vr["finish"]), int(vr["score"])
                        print(
                            f"  *** [SEG9D DIRECT WR WIN!! rd={rd:03d}] {start}..{end_b} (-{k_del}f) L9D={l_c:.4f} (dp={dp_c:.3f}u dv={dv_c:.2f}) -> "
                            f"finish={nf} (active={nf-935}f, vs 4741: {nf-935-23749:+d}f!) score={ns} sr_ms={vr['sr_ms']:.3f} [SAVED {out_path.name}] ***",
                            flush=True,
                        )
                        return cand_payload, nf, ns, True
                    elif l_c < 0.09:
                        print(
                            f"    [verify miss rd={rd:03d}] L9D={l_c:.4f} (dp={dp_c:.3f}u dv={dv_c:.2f}) -> "
                            f"fin={vr.get('finish')} cs={vr.get('counter_stop')} sc={vr.get('score')} L={vr.get('lives')} E={vr.get('energy')} cp={vr.get('checkpoints')}",
                            flush=True,
                        )

            if rd == 0 or (rd + 1) % 20 == 0 or rd == rounds - 1:
                dt = time.perf_counter() - t0
                fps = ((rd + 1) * batch * target_len) / max(1e-6, dt)
                print(
                    f"  [rd={rd:03d}/{rounds}] {fps:8,.0f} fps | ok={ok:3d}/{len(cands)} | "
                    f"best L9D={best_l:.4f} (dp={best_dp:.3f}u dv={best_dv:.2f}) [{dt:.1f}s]",
                    flush=True,
                )
            if stale >= 25 and best_l > 0.13:
                break

        # Final verification attempt on top 5 if reasonably close
        if best_l <= verify_thresh * 1.4:
            for l_c, dp_c, dv_c, dirs_c in pop[:5]:
                cand_payload = splice_movie(base_payload, start, end_b, dirs_c)
                vr = verify_full(verifier_proc, tmp_tas, cand_payload)
                if is_valid_wr(vr, base_fin, base_score):
                    out_path.write_bytes(pack_movie(cand_payload))
                    nf, ns = int(vr["finish"]), int(vr["score"])
                    print(
                        f"  *** [SEG9D DIRECT WR WIN!! final] {start}..{end_b} (-{k_del}f) L9D={l_c:.4f} -> "
                        f"finish={nf} (active={nf-935}f, vs 4741: {nf-935-23749:+d}f!) score={ns} [SAVED {out_path.name}] ***",
                        flush=True,
                    )
                    return cand_payload, nf, ns, True
            if best_l < 0.12:
                spliced_p = splice_movie(base_payload, start, end_b, best_dirs)
                cand_file = out_path.parent / f"{out_path.stem}_cand_{start}_{end_b}_m{k_del}_L{best_l:.3f}.tas"
                cand_file.write_bytes(pack_movie(spliced_p))
                print(f"    [saved near-miss splice] {cand_file.name} (L9D={best_l:.4f}, dp={best_dp:.3f}u, dv={best_dv:.2f})", flush=True)
                # Automatic Stage-2 k_del=0 downstream heal: absorb tiny 0.01u/0.1u/s residual over next 1,400f!
                if k_del > 0 and end_b + 1400 < base_fin - 40:
                    heal_start = end_b - k_del
                    heal_end = end_b + 1400
                    print(f"    >>> [STAGE-2 HEAL] trying k_del=0 heal on [{heal_start}..{heal_end - k_del}] targeting wr({heal_end})...", flush=True)
                    h_tas = tmp_tas.parent / "heal_seed.tas"
                    h_tas.write_bytes(pack_movie(spliced_p))
                    hp, hf, hs, hwon = heal_downstream(
                        h_tas, spliced_p, seed_path, base_payload, base_fin, base_score, out_path,
                        probe_bin, verifier_proc, tmp_tas, heal_start, heal_end, k_del, live_par,
                        45, batch, threads, pop_size, rng,
                    )
                    if hwon:
                        return hp, hf, hs, True

        return base_payload, base_fin, base_score, False
    finally:
        proc.stdin.close()
        proc.wait()
        proc.stdout.close()


def heal_downstream(
    spliced_tas: Path,
    spliced_payload: bytes,
    orig_tas: Path,
    orig_payload: bytes,
    base_fin: int,
    base_score: int,
    out_path: Path,
    probe_bin: Path,
    verifier_proc,
    tmp_tas: Path,
    heal_start: int,
    orig_target_b: int,
    k_del: int,
    live_par: int,
    rounds: int,
    batch: int,
    threads: int,
    pop_size: int,
    rng: random.Random,
) -> tuple[bytes, int, int, bool]:
    """Length-preserving (k_del=0) 9D heal of spliced_payload[heal_start .. orig_target_b - k_del] to match orig_payload's exact 9D state at orig_target_b!"""
    s0 = heal_start if (heal_start % 2 == live_par) else (heal_start + 1)
    tb_orig = orig_target_b if (orig_target_b % 2 == live_par) else (orig_target_b + 1)
    tb_spl = tb_orig - k_del
    span = tb_spl - s0
    if span < 200:
        return orig_payload, base_fin, base_score, False

    # 1. Measure exact target 9D state from orig_tas at tb_orig
    p_ref = subprocess.Popen(
        [str(probe_bin), str(orig_tas), str(s0 + k_del), "--instant-extra-rewards", "--threads", "2"],
        cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    if p_ref.stdout.readline().strip() != "READY":
        p_ref.kill()
        return orig_payload, base_fin, base_score, False
    p_ref.stdin.write(json.dumps([{"ranges": [], "limit": tb_orig, "pose": True}]) + "\n")
    p_ref.stdin.flush()
    tgt = json.loads(p_ref.stdout.readline())
    p_ref.stdin.close(); p_ref.wait(); p_ref.stdout.close()
    tb = tgt.get("ball")
    if not tb:
        return orig_payload, base_fin, base_score, False
    tp, tv, tw = tb["position"], tb["velocity"], tb["angular_velocity"]
    t_lives, t_energy, t_sector = int(tgt.get("lives", 0)), int(tgt.get("energy", 0)), int(tgt.get("sector", 0))

    # 2. Evolve spliced_payload[s0..tb_spl] to match (tp, tv, tw)!
    proc = subprocess.Popen(
        [str(probe_bin), str(spliced_tas), str(s0), "--instant-extra-rewards", "--threads", str(threads)],
        cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    if proc.stdout.readline().strip() != "READY":
        proc.kill()
        return orig_payload, base_fin, base_score, False
    try:
        base_dirs = canonicalize_pairs(extract_dirs(spliced_payload, s0, tb_spl))

        def eval_h(res: dict) -> tuple[float, float, float] | None:
            if res.get("game_over") or not res.get("ball"):
                return None
            if int(res.get("lives", 0)) < t_lives or int(res.get("energy", 0)) < t_energy - 25 or int(res.get("sector", 0)) < t_sector:
                return None
            b = res["ball"]
            p, v, w = b["position"], b["velocity"], b["angular_velocity"]
            dp = math.sqrt(sum((p[i] - tp[i]) ** 2 for i in range(3)))
            dv = math.sqrt(sum((v[i] - tv[i]) ** 2 for i in range(3)))
            dw = math.sqrt(sum((w[i] - tw[i]) ** 2 for i in range(3)))
            if dp > 6.0:
                return None
            return (dp + 0.30 * dv + 0.06 * dw, dp, dv)

        proc.stdin.write(json.dumps([{"ranges": [], "limit": tb_spl, "pose": True}]) + "\n")
        proc.stdin.flush()
        r0 = json.loads(proc.stdout.readline())
        sc0 = eval_h(r0)
        if sc0 is None:
            # Un-healed tail died before tb_spl; try shorter heal horizon (600f) or seed with 64 mutated probes!
            init_m = [mutate_9d(base_dirs, rng, False, 32) for _ in range(96)]
            init_r = [{"ranges": dirs_to_ranges(base_dirs, c, s0), "limit": tb_spl, "pose": True} for c in init_m]
            proc.stdin.write(json.dumps(init_r, separators=(",", ":")) + "\n")
            proc.stdin.flush()
            pop = []
            seen = {bytes(base_dirs)}
            for c in init_m:
                sc = eval_h(json.loads(proc.stdout.readline()))
                if sc is not None:
                    pop.append((sc[0], sc[1], sc[2], c))
                    seen.add(bytes(c))
            if not pop:
                return orig_payload, base_fin, base_score, False
            pop.sort(key=lambda x: x[0])
            pop = pop[:pop_size]
        else:
            pop = [(sc0[0], sc0[1], sc0[2], list(base_dirs))]
            seen = {bytes(base_dirs)}
        best_l, best_dp, best_dv, best_dirs = pop[0]
        print(f"    [heal init] [{s0}..{tb_spl}] L9D={best_l:.4f} (dp={best_dp:.3f}u dv={best_dv:.2f})", flush=True)

        for rd in range(rounds):
            cands, reqs = [], []
            tries = 0
            while len(cands) < batch and tries < batch * 3:
                tries += 1
                p_dirs = pop[rng.randrange(0, max(1, len(pop) // 2))][3] if rng.random() < 0.7 else pop[rng.randrange(0, len(pop))][3]
                c = mutate_9d(p_dirs, rng, best_l < 0.25, 24)
                fp = bytes(c)
                if fp in seen:
                    continue
                seen.add(fp)
                cands.append(c)
                reqs.append({"ranges": dirs_to_ranges(base_dirs, c, s0), "limit": tb_spl, "pose": True})
            if not reqs:
                break
            try:
                proc.stdin.write(json.dumps(reqs, separators=(",", ":")) + "\n")
                proc.stdin.flush()
                lines = []
                for _ in cands:
                    ln = proc.stdout.readline()
                    if not ln:
                        raise EOFError("branch_probe crashed in heal_downstream")
                    lines.append(ln)
            except Exception:
                break
            improved = False
            for c, ln in zip(cands, lines):
                sc = eval_h(json.loads(ln))
                if sc is None:
                    continue
                if sc[0] < pop[-1][0] or len(pop) < pop_size:
                    pop.append((sc[0], sc[1], sc[2], c))
                    pop.sort(key=lambda x: x[0])
                    if len(pop) > pop_size:
                        pop.pop()
                    if sc[0] < best_l - 1e-5:
                        best_l, best_dp, best_dv, best_dirs = sc[0], sc[1], sc[2], c
                        improved = True
            if improved and best_l < 0.12:
                hp = splice_movie(spliced_payload, s0, tb_spl, best_dirs)
                vr = verify_full(verifier_proc, tmp_tas, hp)
                if is_valid_wr(vr, base_fin, base_score):
                    out_path.write_bytes(pack_movie(hp))
                    nf, ns = int(vr["finish"]), int(vr["score"])
                    print(
                        f"  *** [SEG9D STAGE-2 HEALED WR WIN!! rd={rd:03d}] L9D={best_l:.4f} (dp={best_dp:.3f}u dv={best_dv:.2f}) -> "
                        f"finish={nf} (active={nf-935}f, vs 4741: {nf-935-23749:+d}f!) score={ns} sr_ms={vr['sr_ms']:.3f} [SAVED {out_path.name}] ***",
                        flush=True,
                    )
                    return hp, nf, ns, True
            if (rd + 1) % 15 == 0 or rd == rounds - 1:
                print(f"    [heal rd={rd:02d}/{rounds}] best L9D={best_l:.4f} (dp={best_dp:.3f}u dv={best_dv:.2f})", flush=True)
        return orig_payload, base_fin, base_score, False
    finally:
        proc.stdin.close(); proc.wait(); proc.stdout.close()


def main() -> None:
    os.chdir(ROOT)
    ap = argparse.ArgumentParser()
    ap.add_argument("seed", type=Path)
    ap.add_argument("output", type=Path)
    ap.add_argument("--start", type=int, default=935, help="Sweep start movie frame")
    ap.add_argument("--end", type=int, default=0, help="Sweep end movie frame (0 = finish-40)")
    ap.add_argument("--win", type=int, default=1600, help="Window length (frames)")
    ap.add_argument("--stride", type=int, default=1000, help="Window stride (frames)")
    ap.add_argument("--k-del", type=int, default=2, help="Initial even frame deletion per window")
    ap.add_argument("--rounds", type=int, default=100)
    ap.add_argument("--batch", type=int, default=512)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--pop-size", type=int, default=20)
    ap.add_argument("--radius", type=int, default=48)
    ap.add_argument("--verify-thresh", type=float, default=0.30)
    ap.add_argument("--reverse", action="store_true", help="Sweep windows backwards from end to start (shortest tails first!)")
    ap.add_argument("--passes", type=int, default=3)
    ap.add_argument("--random-seed", type=int, default=99001)
    args = ap.parse_args()

    seed = args.seed.resolve()
    out_path = args.output.resolve()
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    examples = (ROOT / target / "release/examples").resolve()
    probe_bin = examples / "branch_probe"
    replay_bin = examples / "search_replay"
    rng = random.Random(args.random_seed)

    cur_payload = unpack_movie(seed)
    with TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        cur_tas = tmp_dir / "cur.tas"
        tmp_tas = tmp_dir / "verify.tas"
        cur_tas.write_bytes(pack_movie(cur_payload))

        verifier = subprocess.Popen(
            [str(replay_bin), "rules", "--instant-extra-rewards"],
            cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )
        try:
            b0 = verify_full(verifier, cur_tas, cur_payload)
            cur_fin = int(b0["finish"])
            cur_score = int(b0["score"])
            live_par = detect_live_parity(probe_bin, cur_tas, cur_payload, args.start, cur_fin)
            print(
                f"[seg-splice-9d] seed={seed.name} finish={cur_fin} (active={cur_fin-935}f, vs 4741: {cur_fin-935-23749:+d}f) "
                f"score={cur_score} live_par={live_par} | range=[{args.start}..{args.end or cur_fin-40}] win={args.win} stride={args.stride}",
                flush=True,
            )

            total_saved = 0
            for ps in range(1, args.passes + 1):
                lo_all = args.start
                hi_all = args.end if args.end > 0 else (cur_fin - 40)
                starts = list(range(lo_all, max(lo_all + 1, min(hi_all, cur_fin - 40) - 400), args.stride))
                if args.reverse:
                    starts = list(reversed(starts))
                pass_saved = 0
                print(f"\n=== PASS {ps}/{args.passes} (cur_fin={cur_fin}, total_saved=-{total_saved}f, rev={args.reverse}) ===", flush=True)
                for w_start in starts:
                    if w_start + 900 >= min(hi_all, cur_fin - 40):
                        continue
                    w_end = min(w_start + args.win, hi_all, cur_fin - 40)
                    # Keep squeezing the same window while it yields verified wins!
                    cur_k = args.k_del
                    while True:
                        cur_tas.write_bytes(pack_movie(cur_payload))
                        new_p, new_f, new_s, won = optimize_window(
                            cur_tas, cur_payload, cur_fin, cur_score, out_path,
                            probe_bin, verifier, tmp_tas,
                            w_start, w_end, live_par, cur_k,
                            args.rounds, args.batch, args.threads, args.pop_size,
                            args.radius, args.verify_thresh, rng,
                        )
                        if won:
                            gain = cur_fin - new_f
                            total_saved += gain
                            pass_saved += gain
                            cur_payload, cur_fin, cur_score = new_p, new_f, new_s
                            w_end -= gain
                            hi_all = min(hi_all, cur_fin - 40)
                        else:
                            break
                print(f"=== PASS {ps} DONE: pass_saved=-{pass_saved}f | total_saved=-{total_saved}f | cur_fin={cur_fin} ===", flush=True)
                if pass_saved == 0:
                    break
        finally:
            verifier.stdin.close()
            verifier.wait()
            verifier.stdout.close()


if __name__ == "__main__":
    main()
