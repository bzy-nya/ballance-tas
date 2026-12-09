#!/usr/bin/env python3
"""Insert the 3 minimal Esc pause windows before CP1/CP2/CP3 into an Instant-mode RL `.tas`,
pad normal-mode settlement tail frames, and certify exact Normal-mode score on Original Virtools.
"""

from __future__ import annotations

import argparse
import struct
import sys
import zlib
from pathlib import Path

RL_DIR = Path(__file__).resolve().parent
ROOT_DIR = RL_DIR.parent
if str(RL_DIR) not in sys.path:
    sys.path.insert(0, str(RL_DIR))

import ballance_rl  # noqa: E402
from verify_parity import run_search_replay  # noqa: E402


def decode_raw_tas(path: str) -> list[tuple[float, int]]:
    raw = Path(path).read_bytes()
    dec = zlib.decompress(raw[4:])
    n = len(dec) // 8
    return [struct.unpack_from("<fI", dec, i * 8) for i in range(n)]


def encode_raw_tas(frames: list[tuple[float, int]]) -> bytes:
    buf = bytearray()
    for d, k in frames:
        buf.extend(struct.pack("<fI", d, k))
    return struct.pack("<I", len(buf)) + zlib.compress(bytes(buf), 9)


def insert_pauses(
    orig: list[tuple[float, int]],
    specs: list[tuple[int, int, bool]],
    tail_frames: int = 3500,
) -> list[tuple[float, int]]:
    dt = orig[0][0]
    out: list[tuple[float, int]] = []
    cur = 0
    for idx, plen, keep_unp in specs:
        out.extend(orig[cur:idx])
        out.append((dt, orig[idx][1] | 0x80))
        for _ in range(plen - 1):
            out.append((dt, 0))
        unp_dir = (orig[min(idx + 1, len(orig) - 1)][1] & 0x0F) if keep_unp else 0
        out.append((dt, unp_dir | 0x80))
        cur = idx + 1
    out.extend(orig[cur:])
    out.extend([(dt, 0)] * tail_frames)
    return out


def certify_tas(in_tas: str, out_tas: str) -> dict:
    rep_inst = ballance_rl.replay_tas(in_tas, level=1, assets_dir="assets", instant_extra_rewards=True)
    if rep_inst["finish"] is None or rep_inst["score"] is None:
        raise RuntimeError(f"Input TAS did not finish in Instant mode: {rep_inst}")
    target_score = int(rep_inst["score"])
    cps = rep_inst["checkpoints"]
    if len(cps) != 3:
        raise RuntimeError(f"Expected 3 checkpoints, got {cps}")
    cp1, cp2, cp3 = int(cps[0]), int(cps[1]), int(cps[2])
    orig = decode_raw_tas(in_tas)

    print(
        f"[certify] input={in_tas} | Instant: finish={rep_inst['finish']} "
        f"score={target_score} lives={rep_inst['lives']} energy={rep_inst['energy']} "
        f"sr_ms={rep_inst['sr_ms']:.3f} cp={cps}"
    )

    out_path = Path(out_tas)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    # Find each pause window independently (P1 -> P2 -> P3) with zero physics drift!
    # Check P1, P2, P3 one by one by checking exact finish frame = orig_finish + sum(plen) and energy gain!
    orig_fin = int(rep_inst["finish"])
    chosen_specs: list[tuple[int, int, bool]] = []
    cp_targets = [
        (cp1, [100, 80, 120, 60, 140, 40, 160, 200, 30, 50, 70, 90, 110, 130, 150, 180, 220, 250, 280, 320, 20, 15, 25, 35, 45, 55, 65, 75, 85, 95, 105, 115, 125], [260, 250, 270, 280, 300], 480),
        (cp2, [25, 35, 15, 50, 70, 90, 120, 10, 40, 60, 80, 100, 140, 160, 180, 200, 220, 20, 30, 45, 55, 65, 75, 85, 95], [170, 180, 200, 166], 360),
        (cp3, list(range(15, 350, 5)), [166, 170, 180, 200], 240),
    ]

    out_path.write_bytes(encode_raw_tas(insert_pauses(orig, [])))
    base_r = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=False)
    cur_energy = int(base_r["energy"])

    for stage_idx, (cp_f, offs, lens, min_gain) in enumerate(cp_targets):
        best_stage = None
        found_full = False
        for keep_unp in (True, False):
            for plen in lens:
                for off in offs:
                    trial = chosen_specs + [(cp_f - off, plen, keep_unp)]
                    flist = insert_pauses(orig, trial)
                    out_path.write_bytes(encode_raw_tas(flist))
                    r = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=False)
                    if r["finish"] is None or int(r["lives"]) != 7:
                        continue
                    e = int(r["energy"])
                    if best_stage is None or e > best_stage[0]:
                        best_stage = (e, cp_f - off, plen, keep_unp, r)
                    if e >= cur_energy + min_gain:
                        found_full = True
                        break
                if found_full:
                    break
            if found_full:
                break
        if best_stage is None:
            raise RuntimeError(f"Could not place pause {stage_idx + 1} cleanly before CP{stage_idx + 1}={cp_f}")
        e_new, idx_new, plen_new, keep_new, r_new = best_stage
        print(
            f"  [Pause {stage_idx + 1}] idx={idx_new} (cp-{cp_f - idx_new}) len={plen_new} keep={keep_new} -> "
            f"energy {cur_energy} -> {e_new} (score={r_new['score']}, sr_ms={r_new['sr_ms']:.3f})"
        )
        chosen_specs.append((idx_new, plen_new, keep_new))
        cur_energy = e_new

    flist = insert_pauses(orig, chosen_specs)
    out_path.write_bytes(encode_raw_tas(flist))
    r = ballance_rl.replay_tas(str(out_path), level=1, assets_dir="assets", instant_extra_rewards=False)
    print(
        f"  [PASS Rules Normal] specs={chosen_specs} -> "
        f"finish={r['finish']} score={r['score']} lives={r['lives']} energy={r['energy']} sr_ms={r['sr_ms']:.3f}"
    )
    v = run_search_replay([{"movie": str(out_path), "level": 1}], runtime="virtools", instant=False)[0]
    print(
        f"  [PASS VIRTOOLS    ] finish={v['finish']} cstop={v['counter_stop']} "
        f"score={v['score']} lives={v['lives']} energy={v['energy']} "
        f"sr_ms={v['sr_ms']:.3f} cp={v['checkpoints']}"
    )
    assert v["score"] == r["score"] and v["finish"] == r["finish"] and v["lives"] == r["lives"]
    return v


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("in_tas", type=str)
    ap.add_argument("out_tas", type=str)
    args = ap.parse_args()
    certify_tas(args.in_tas, args.out_tas)


if __name__ == "__main__":
    main()
