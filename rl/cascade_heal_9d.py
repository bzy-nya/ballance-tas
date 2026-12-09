#!/usr/bin/env python3
"""Rolling 9D Rail-Locked Cascade Healer (cascade_heal_9d.py).

Takes ANY K-frame-faster (K even!) spliced candidate `cand_tas` that matches `orig_tas` at
movie frame `splice_t` (cand @ splice_t - K == orig @ splice_t) and walks it all the way to
`OnLevelFinish` at `orig_finish - K` with ZERO (0.00f) downstream frame loss:
  1. Verifies full movie via `search_replay rules`. If it finishes -> DONE (Instant New WR!).
  2. Otherwise probes `cand` vs `orig` every 200f downstream from `cur_t` to locate the exact
     bifurcation point `T_div` where `dp` first exceeds `0.20u` (or ball dies).
  3. Runs a fast 132 Hz `k_del = 0` 9D heal on `[cur_t - K .. T_heal - K]` targeting `orig(T_heal)`
     (typically 300..900f right before `T_div`), driving `dp -> 0.001u, dv -> 0.03` in ~15 seconds!
  4. Commits the healed chunk, advances `cur_t = T_heal`, and repeats until `OnLevelFinish`!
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


def find_divergence(
    probe_bin: Path,
    orig_tas: Path,
    cur_tas: Path,
    cur_t_orig: int,
    k_del: int,
    orig_fin: int,
    threads: int,
) -> tuple[int, float, int]:
    """Scan downstream from cur_t_orig (in 2400f horizons) to find the exact bifurcation point."""
    def run_lims(tas: Path, s0: int, lims: list[int]) -> list[dict]:
        for attempt in range(3):
            p = subprocess.Popen(
                [str(probe_bin), str(tas), str(s0), "--instant-extra-rewards", "--threads", str(threads)],
                cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )
            if p.stdout.readline().strip() == "READY":
                p.stdin.write(json.dumps([{"ranges": [], "limit": l, "pose": True} for l in lims], separators=(",", ":")) + "\n")
                p.stdin.flush()
                res = [json.loads(p.stdout.readline()) for _ in lims]
                p.stdin.close(); p.wait(); p.stdout.close()
                return res
            p.kill()
            p.wait()
            time.sleep(0.5 * (attempt + 1))
        raise RuntimeError("branch_probe failed in find_divergence after 3 retries")

    last_good = cur_t_orig + 200
    last_good_dp = 0.0
    win_start = cur_t_orig
    while win_start < orig_fin - 20:
        win_end = min(orig_fin - 20, win_start + 2400)
        lims_o = list(range(win_start + 200, win_end + 1, 200))
        if not lims_o or lims_o[-1] < win_end:
            lims_o.append(win_end)
        lims_o = [l if (l % 2 == cur_t_orig % 2) else (l - 1) for l in lims_o]
        lims_c = [l - k_del for l in lims_o]
        ra_list = run_lims(orig_tas, cur_t_orig, lims_o)
        rb_list = run_lims(cur_tas, cur_t_orig - k_del, lims_c)
        for to, ra, rb in zip(lims_o, ra_list, rb_list):
            if rb.get("game_over") or not rb.get("ball") or not ra.get("ball"):
                return last_good, last_good_dp, to
            if int(rb.get("lives", 0)) < int(ra.get("lives", 0)) or int(rb.get("energy", 0)) < int(ra.get("energy", 0)) - 25:
                return last_good, last_good_dp, to
            pa, pb = ra["ball"]["position"], rb["ball"]["position"]
            dp = math.sqrt(sum((pa[i] - pb[i]) ** 2 for i in range(3)))
            if dp > 0.35:
                return last_good, last_good_dp, to
            last_good = to
            last_good_dp = dp
        if win_end >= orig_fin - 20:
            break
        win_start = win_end
    return last_good, last_good_dp, orig_fin


def heal_chunk_always_return_best(
    cur_tas: Path,
    cur_payload: bytes,
    orig_tas: Path,
    orig_fin: int,
    orig_score: int,
    out_path: Path,
    probe_bin: Path,
    verifier_proc,
    tmp_tas: Path,
    s0_orig: int,
    tb_orig: int,
    k_del: int,
    rounds: int,
    batch: int,
    threads: int,
    pop_size: int,
    rng: random.Random,
) -> tuple[bytes, float, float, float, bool, int, int]:
    """Run k_del=0 9D heal on [s0_orig - k_del .. tb_orig - k_del] -> orig(tb_orig) and ALWAYS return best healed payload!"""
    s0_c = s0_orig - k_del
    tb_c = tb_orig - k_del

    p_ref = subprocess.Popen(
        [str(probe_bin), str(orig_tas), str(s0_orig), "--instant-extra-rewards", "--threads", "2"],
        cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    if p_ref.stdout.readline().strip() != "READY":
        p_ref.kill(); raise RuntimeError("orig probe failed")
    p_ref.stdin.write(json.dumps([{"ranges": [], "limit": tb_orig, "pose": True}]) + "\n")
    p_ref.stdin.flush()
    tgt = json.loads(p_ref.stdout.readline())
    p_ref.stdin.close(); p_ref.wait(); p_ref.stdout.close()
    tb = tgt["ball"]
    tp, tv, tw = tb["position"], tb["velocity"], tb["angular_velocity"]
    t_spd = math.sqrt(tv[0] * tv[0] + tv[1] * tv[1] + tv[2] * tv[2])
    t_lives, t_energy, t_sector = int(tgt.get("lives", 0)), int(tgt.get("energy", 0)), int(tgt.get("sector", 0))

    proc = subprocess.Popen(
        [str(probe_bin), str(cur_tas), str(s0_c), "--instant-extra-rewards", "--threads", str(threads)],
        cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    if proc.stdout.readline().strip() != "READY":
        proc.kill(); raise RuntimeError("cand probe failed")

    try:
        base_dirs = s9.canonicalize_pairs(s9.extract_dirs(cur_payload, s0_c, tb_c))

        def eval_h(res: dict) -> tuple[float, float, float]:
            if res.get("game_over") or not res.get("ball"):
                return (999.0, 99.0, 99.0)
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
            dp = math.sqrt(sum((p[i] - tp[i]) ** 2 for i in range(3)))
            dv = math.sqrt(sum((v[i] - tv[i]) ** 2 for i in range(3)))
            dw = math.sqrt(sum((w[i] - tw[i]) ** 2 for i in range(3)))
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
            lag_pen = 1.5 * lag_m + 0.12 * lag_f + (0.60 * (lag_f - 0.8) if lag_f > 0.8 else 0.0)
            if tb_orig >= 22400:
                return (pen + dp + lag_pen + 0.45 * dv + 0.45 * spd_def + 0.40 * dw, dp, dv)
            return (pen + dp + lag_pen + 0.30 * dv + 0.35 * spd_def + 0.06 * dw, dp, dv)

        proc.stdin.write(json.dumps([{"ranges": [], "limit": tb_c, "pose": True}]) + "\n")
        proc.stdin.flush()
        sc0 = eval_h(json.loads(proc.stdout.readline()))
        pop = [(sc0[0], sc0[1], sc0[2], list(base_dirs))]
        seen = {bytes(base_dirs)}
        best_l, best_dp, best_dv, best_dirs = pop[0]
        print(f"  [chunk {s0_c}..{tb_c} -> wr({tb_orig})] init L9D={best_l:.4f} (dp={best_dp:.4f}u dv={best_dv:.3f})", flush=True)

        t0 = time.perf_counter()
        stale = 0
        for rd in range(rounds):
            cands, reqs = [], []
            tries = 0
            while len(cands) < batch and tries < batch * 3:
                tries += 1
                p_dirs = pop[rng.randrange(0, max(1, len(pop) // 2))][3] if rng.random() < 0.75 else pop[rng.randrange(0, len(pop))][3]
                try:
                    c = s9.mutate_9d(p_dirs, rng, best_l < 0.06, 24)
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
                    [str(probe_bin), str(cur_tas), str(s0_c), "--instant-extra-rewards", "--threads", str(threads)],
                    cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                )
                if proc.stdout.readline().strip() != "READY":
                    break
                continue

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
            stale = 0 if improved else (stale + 1)

            if improved and (best_l < 0.08 or (tb_orig >= 21500 and best_l < 1.5)):
                hp = s9.splice_movie(cur_payload, s0_c, tb_c, best_dirs)
                vr = s9.verify_full(verifier_proc, tmp_tas, hp)
                if s9.is_valid_wr(vr, orig_fin, orig_score):
                    out_path.write_bytes(s9.pack_movie(hp))
                    nf, ns = int(vr["finish"]), int(vr["score"])
                    print(
                        f"  *** [CASCADE HEAL WR WIN!! rd={rd:02d}] L9D={best_l:.4f} -> "
                        f"finish={nf} (active={nf-935}f, vs 4741: {nf-935-23749:+d}f!) score={ns} sr_ms={vr['sr_ms']:.3f} [SAVED {out_path.name}] ***",
                        flush=True,
                    )
                    return hp, best_l, best_dp, best_dv, True, nf, ns
            es_hi = 0.010 if tb_orig >= 23000 else 0.020
            es_st = 0.022 if tb_orig >= 23000 else 0.045
            if best_l < es_hi or (stale >= 12 and best_l < es_st):
                break
        dt = time.perf_counter() - t0
        print(f"  [chunk done {dt:.1f}s] best L9D={best_l:.4f} (dp={best_dp:.4f}u dv={best_dv:.3f})", flush=True)
        best_p = s9.splice_movie(cur_payload, s0_c, tb_c, best_dirs)
        return best_p, best_l, best_dp, best_dv, False, orig_fin, orig_score
    finally:
        try:
            proc.stdin.close(); proc.wait(); proc.stdout.close()
        except Exception:
            pass


def main() -> None:
    os.chdir(s9.ROOT)
    ap = argparse.ArgumentParser()
    ap.add_argument("orig_tas", type=Path)
    ap.add_argument("cand_tas", type=Path)
    ap.add_argument("out_tas", type=Path)
    ap.add_argument("--splice-t", type=int, required=True, help="Original movie frame where cand matches orig (-k_del earlier)")
    ap.add_argument("--k-del", type=int, default=2)
    ap.add_argument("--rounds", type=int, default=45)
    ap.add_argument("--batch", type=int, default=512)
    ap.add_argument("--threads", type=int, default=5)
    ap.add_argument("--max-steps", type=int, default=35)
    ap.add_argument("--seed", type=int, default=99501)
    args = ap.parse_args()

    orig_tas = args.orig_tas.resolve()
    cand_tas = args.cand_tas.resolve()
    out_tas = args.out_tas.resolve()
    target = Path(os.environ.get("CARGO_TARGET_DIR", s9.ROOT / "target"))
    probe_bin = (s9.ROOT / target / "release/examples/branch_probe").resolve()
    replay_bin = (s9.ROOT / target / "release/examples/search_replay").resolve()
    rng = random.Random(args.seed)

    cur_payload = s9.unpack_movie(cand_tas)
    with TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        cur_tas = tmp_dir / "cur.tas"
        tmp_tas = tmp_dir / "verify.tas"
        cur_tas.write_bytes(s9.pack_movie(cur_payload))

        ver = subprocess.Popen(
            [str(replay_bin), "rules", "--instant-extra-rewards"],
            cwd=s9.ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )
        try:
            b0 = s9.verify_full(ver, tmp_tas, s9.unpack_movie(orig_tas))
            orig_fin, orig_score = int(b0["finish"]), int(b0["score"])
            print(f"[cascade-heal] orig={orig_tas.name} fin={orig_fin} | cand={cand_tas.name} splice_t={args.splice_t} k_del={args.k_del}", flush=True)

            # Check if already finishes
            vr0 = s9.verify_full(ver, tmp_tas, cur_payload)
            if s9.is_valid_wr(vr0, orig_fin, orig_score):
                out_tas.write_bytes(s9.pack_movie(cur_payload))
                print(f"ALREADY FINISHES! fin={vr0['finish']} [SAVED {out_tas.name}]", flush=True)
                return

            cur_t = args.splice_t
            ckpt_tas = out_tas.with_suffix(".ckpt.tas")
            for step in range(1, args.max_steps + 1):
                cur_tas.write_bytes(s9.pack_movie(cur_payload))
                t_good, dp_good, t_div = find_divergence(probe_bin, orig_tas, cur_tas, cur_t, args.k_del, orig_fin, args.threads)
                # Pick heal window ending near t_good (at most 1000f past cur_t, or right before t_div!)
                s0 = max(args.splice_t - 200, t_good - 700)
                if s0 % 2 != cur_t % 2:
                    s0 -= 1
                tb = min(orig_fin - 20, max(cur_t + 160, t_good))
                # Never target mid-air / mid-bounce on the 17381..17640 Paper Ball triple-bounce dual-rail ski-jump!
                if 17360 <= tb <= 17840:
                    tb = 17941
                    s0 = min(s0, 16601)
                if tb % 2 != cur_t % 2:
                    tb -= 1
                if s0 % 2 != cur_t % 2:
                    s0 -= 1
                print(f"\n[STEP {step}/{args.max_steps}] cur_t={cur_t} -> last_good={t_good} (dp={dp_good:.3f}u), div@{t_div} | healing [{s0-args.k_del}..{tb-args.k_del}] -> wr({tb})", flush=True)
                new_p, bl, bdp, bdv, won, nf, ns = heal_chunk_always_return_best(
                    cur_tas, cur_payload, orig_tas, orig_fin, orig_score, out_tas,
                    probe_bin, ver, tmp_tas, s0, tb, args.k_del,
                    args.rounds, args.batch, args.threads, 20, rng,
                )
                if won:
                    return
                if bl < 0.11:
                    cur_payload = new_p
                    cur_t = tb
                else:
                    # Try widening s0 further back (captures ramp takeoffs / corners before bifurcation!)
                    s0_wide = max(args.splice_t - 400, s0 - 450)
                    if s0_wide % 2 != cur_t % 2:
                        s0_wide -= 1
                    best_p, best_bl, best_tb = new_p, bl, tb
                    if s0_wide < s0 and bl > 0.10:
                        print(f"  [widen-back retry] healing [{s0_wide-args.k_del}..{tb-args.k_del}] -> wr({tb}) (2x rounds)", flush=True)
                        nw_p, nw_bl, _, _, nw_won, _, _ = heal_chunk_always_return_best(
                            cur_tas, cur_payload, orig_tas, orig_fin, orig_score, out_tas,
                            probe_bin, ver, tmp_tas, s0_wide, tb, args.k_del,
                            int(args.rounds * 1.8), args.batch, args.threads, 24, rng,
                        )
                        if nw_won:
                            return
                        if nw_bl < best_bl:
                            best_p, best_bl, best_tb = nw_p, nw_bl, tb
                    if best_bl >= 0.08:
                        s0_fb = max(args.splice_t - 400, cur_t - 360)
                        if s0_fb % 2 != cur_t % 2:
                            s0_fb -= 1
                        tb2 = min(orig_fin - 20, cur_t + 160)
                        if tb2 % 2 != cur_t % 2:
                            tb2 -= 1
                        if tb2 != tb:
                            print(f"  [fallback short step] healing [{s0_fb-args.k_del}..{tb2-args.k_del}] -> wr({tb2})", flush=True)
                            new_p2, bl2, _, _, won2, _, _ = heal_chunk_always_return_best(
                                cur_tas, cur_payload, orig_tas, orig_fin, orig_score, out_tas,
                                probe_bin, ver, tmp_tas, s0_fb, tb2, args.k_del,
                                args.rounds, args.batch, args.threads, 20, rng,
                            )
                            if won2:
                                return
                            if bl2 < best_bl:
                                best_p, best_bl, best_tb = new_p2, bl2, tb2
                    print(f"  [commit best bl={best_bl:.4f}] advancing to {best_tb}", flush=True)
                    cur_payload = best_p
                    cur_t = best_tb
                ckpt_tas.write_bytes(s9.pack_movie(cur_payload))
                if cur_t >= orig_fin - 40:
                    vr_end = s9.verify_full(ver, tmp_tas, cur_payload)
                    print(f"[END REACHED] vr={vr_end}", flush=True)
                    if s9.is_valid_wr(vr_end, orig_fin, orig_score):
                        out_tas.write_bytes(s9.pack_movie(cur_payload))
                        print(f"  *** [CASCADE HEAL FINAL WR WIN!!] fin={vr_end['finish']} [SAVED {out_tas.name}] ***", flush=True)
                    break
        finally:
            ver.stdin.close(); ver.wait(); ver.stdout.close()


if __name__ == "__main__":
    main()
