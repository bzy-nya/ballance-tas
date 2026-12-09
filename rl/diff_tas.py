#!/usr/bin/env python3
"""Forensic segment-by-segment & pickup-by-pickup diff between two Level 01 TAS movies."""

from __future__ import annotations

import argparse
import os
import struct
import sys
import zlib
from pathlib import Path

import numpy as np

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402


def trace_movie(tas_path: str) -> dict:
    raw = Path(tas_path).read_bytes()
    dec = zlib.decompress(raw[4:])
    frames = [struct.unpack_from("<fI", dec, i * 8) for i in range(len(dec) // 8)]

    env = ballance_rl.BallanceVecEnv(
        assets_dir="assets",
        seed_tas=tas_path,
        num_envs=1,
        threads=1,
        action_repeat=1,
        anchor_stride=50000,
        auto_reset=False,
        instant_extra_rewards=True,
    )
    c_act = env.ref_counter_active_frame
    env.reset(np.array([0], dtype=np.int64))

    prev_sr = None
    prev_mask = 0
    prev_l = 3
    active_f = 0
    events: list[tuple[str, int, tuple[float, float, float], float]] = []
    hspds: list[tuple[int, float, tuple[float, float, float]]] = []
    pk_idx = 0

    rep = ballance_rl.replay_tas(tas_path, level=1, assets_dir="assets", instant_extra_rewards=True)
    cp_frames = {int(f): idx + 1 for idx, f in enumerate(rep["checkpoints"])}

    for mf in range(c_act + 1, len(frames)):
        k = frames[mf][1]
        fin, _, _ = env.step_raw_one_frame(np.array([k], dtype=np.uint32))
        st = env.env_states()[0]
        bm = env.slot_beam_metrics()
        sr = st["sr_ms"]
        if prev_sr is None:
            prev_sr = sr
        is_active = sr > prev_sr + 1e-6
        prev_sr = sr
        if is_active:
            active_f += 1

        pos = tuple(st["pos"]) if st["pos"] is not None else (0.0, 0.0, 0.0)
        vel = tuple(st["vel"]) if st["vel"] is not None else (0.0, 0.0, 0.0)
        hspd = float(np.hypot(vel[0], vel[2]))
        if is_active:
            hspds.append((active_f, hspd, pos))

        mask = int(bm["collected_mask"][0])
        l = int(st["lives"])
        if mask != prev_mask:
            pk_idx += (mask ^ prev_mask).bit_count()
            kind = "LIFE" if l > prev_l else "PNT "
            events.append((f"PK{pk_idx:02d}_{kind}", active_f, pos, hspd))
        if mf in cp_frames:
            events.append((f"CP{cp_frames[mf]}      ", active_f, pos, hspd))
        prev_mask, prev_l = mask, l

        if fin[0]:
            events.append(("FINISH   ", active_f, pos, hspd))
            break
    # Find largest 8-frame speed drops
    drops = []
    for i in range(8, len(hspds)):
        dv = hspds[i][1] - hspds[i - 8][1]
        if dv < -5.0:
            drops.append((dv, hspds[i][0], hspds[i - 8][1], hspds[i][1], hspds[i][2]))
    # Non-maximum suppression within 120 frames
    drops.sort(key=lambda x: x[0])
    top_drops = []
    for d in drops:
        if all(abs(d[1] - x[1]) > 120 for x in top_drops):
            top_drops.append(d)
        if len(top_drops) >= 12:
            break
    top_drops.sort(key=lambda x: x[1])

    return {
        "path": tas_path,
        "rep": rep,
        "active_finish": active_f,
        "events": events,
        "top_drops": top_drops,
    }


def main() -> None:
    os.chdir(ROOT_DIR)
    ap = argparse.ArgumentParser()
    ap.add_argument("cand", type=str)
    ap.add_argument("--ref", type=str, default="rl/checkpoints/rl_new_wr_4741.tas")
    ap.add_argument("--hs4741", type=str, default="results/tas-search/level01/HS01-4741.tas")
    args = ap.parse_args()

    tc = trace_movie(args.cand)
    tr = trace_movie(args.ref)
    th = trace_movie(args.hs4741)

    rc, rr, rh = tc["rep"], tr["rep"], th["rep"]
    print(f"=== CANDIDATE: {args.cand} ===")
    print(
        f"  Cand : active={tc['active_finish']}f  sr_ms={rc['sr_ms']:.3f}  score={rc['score']}  L={rc['lives']} E={rc['energy']}\n"
        f"  Ref  : active={tr['active_finish']}f  sr_ms={rr['sr_ms']:.3f}  score={rr['score']}  (cand vs ref : {tc['active_finish']-tr['active_finish']:+d}f)\n"
        f"  4741 : active={th['active_finish']}f  sr_ms={rh['sr_ms']:.3f}  score={rh['score']}  (cand vs 4741: {tc['active_finish']-th['active_finish']:+d}f)"
    )
    print("\n--- Split-by-Split (Active Frames; negative = CAND FASTER) ---")
    print(f"{'Event':<10} | {'Cand':>6} | {'Ref':>6} | {'dRef':>5} | {'segR':>5} | {'4741':>6} | {'d4741':>5} | {'segH':>5} | {'hspd':>5}")
    print("-" * 76)
    n = min(len(tc["events"]), len(tr["events"]), len(th["events"]))
    prev_dr = 0
    prev_dh = 0
    for i in range(n):
        ec, er, eh = tc["events"][i], tr["events"][i], th["events"][i]
        dr = ec[1] - er[1]
        dh = ec[1] - eh[1]
        print(
            f"{ec[0]:<10} | {ec[1]:6d} | {er[1]:6d} | {dr:+5d} | {dr-prev_dr:+5d} | "
            f"{eh[1]:6d} | {dh:+5d} | {dh-prev_dh:+5d} | {ec[3]:5.2f}"
        )
        prev_dr, prev_dh = dr, dh

    print("\n--- Top Remaining Speed Drops in Candidate (dv over 8f) ---")
    for dv, af, v0, v1, pos in tc["top_drops"]:
        print(f"  t={af:5d}f: hspd {v0:5.2f} -> {v1:5.2f} ({dv:+6.2f}) at ({pos[0]:6.1f}, {pos[1]:5.1f}, {pos[2]:6.1f})")


if __name__ == "__main__":
    main()
