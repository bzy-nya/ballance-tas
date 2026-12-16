"""Compare a TrajectoryLogger export and the Rust CSV on identical input indices."""
from itertools import zip_longest
from pathlib import Path
import argparse
import csv
import json
import math
import struct

FIELDS = ("scene", "velocity", "angular", "energy", "lives")
VECTORS = (("scene", "pos", "scene"), ("velocity", "vel", "vel"),
           ("angular", "ang_vel", "ang_vel"))


def vec(row, prefix):
    xyz = [float(row[f"{prefix}_{c}"]) for c in "xyz"]
    if all(map(math.isfinite, xyz)):
        return struct.unpack("<3f", struct.pack("<3f", *xyz))
    return None


def compare(native, rust, start=None):
    stats = {k: dict(samples=0, different=0, missing=0, first=None, last=None)
             for k in FIELDS}
    events = []
    mismatches = []
    last = None
    extra = [0, 0]
    game_over = None
    finished = False

    def sample(key, frame, original, other):
        if original is None:
            return
        s = stats[key]
        if other is None:
            s["missing"] += 1
            s.setdefault("first_missing", frame)
            return
        s["samples"] += 1
        if other != original:
            if s["first"] is None:
                s.update(first=frame, native=original, rust=other)
            s["last"] = frame
            s["different"] += 1
            if isinstance(original, tuple):
                s["max_distance"] = max(s.get("max_distance", 0.0), math.dist(original, other))

    with native.open(encoding="utf-8-sig", newline="") as f, rust.open(
            encoding="utf-8-sig", newline="") as g:
        a, b = csv.DictReader(f), csv.DictReader(g)
        for raw, sim in zip_longest(a, b):
            if raw is None:
                extra[1] = 1 + sum(1 for _ in b)
                break
            if sim is None:
                extra[0] = 1 + sum(1 for _ in a)
                break
            i = int(raw["tas_frame0"])
            if i != int(sim["frame"]) or (last is not None and i != last + 1):
                raise ValueError(f"Non-contiguous or unequal input indices at {i}")
            last = i
            left, right = raw["event"].split("|"), sim["events"].split("|")
            if "start_level" in left:
                events.append([i, "start_level"])
            if ("start_level" in left) != ("OnStartLevel" in right):
                mismatches.append([i, "start_level"])
            if start is None and raw["ball_present"] == "1" and raw["physics_object_index"] != "-1":
                start = i
            if start is None or i < start:
                continue
            sample("energy", i, int(raw["energy_points"]), int(sim["energy"]))
            sample("lives", i, int(raw["energy_lives"]), int(sim["lives"]))
            if raw["ball_present"] == "1":
                for key, na, rb in VECTORS:
                    sample(key, i, vec(raw, na), vec(sim, rb))
            for name, label in (("pause", "OnPauseLevel"),
                                ("unpause", "OnUnpauseLevel"),
                                ("checkpoint_pre", "OnPreCheckpointReached"),
                                ("level_finish", "OnLevelFinish"),
                                ("checkpoint_post", "OnPostCheckpointReached")):
                if name in left:
                    events.append([i, name])
                if (name in left) != (label in right):
                    mismatches.append([i, name])
            if "ball_off" in left:
                events.append([i, "ball_off"])
            # Before the goal, the runtime exposes a fall via Counter inactive.
            # The finish script also stops the timer, without a fall. Keep any
            # explicit BallOff event observable in either phase.
            finished |= "OnLevelFinish" in right
            falls = "OnBallOff" in right or (not finished and "OnCounterInactive" in right)
            if ("ball_off" in left) != falls:
                mismatches.append([i, "ball_off"])
            if "OnGameOver" in right:
                game_over = i
                if int(raw["energy_lives"]) != 0:
                    mismatches.append([i, "OnGameOver"])
    if last is None or start is None or not stats["scene"]["samples"]:
        raise ValueError("No common gameplay frames")
    return dict(start=start, last_common_frame=last, unpaired_rows=extra, events=events,
                rust_game_over=game_over, event_differences=mismatches, **stats)


def status(report):
    if report["event_differences"] or any(
            report[k]["different"] or report[k]["missing"] for k in FIELDS):
        return 1
    return 2 if any(report["unpaired_rows"]) else 0


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("native", type=Path)
    ap.add_argument("rust", type=Path)
    ap.add_argument("--start", type=int)
    ap.add_argument("--report-only", action="store_true", help="Print JSON and leave exit codes to the caller")
    args = ap.parse_args()
    result = compare(args.native, args.rust, args.start)
    print(json.dumps(result, indent=2))
    if not args.report_only:
        raise SystemExit(status(result))
