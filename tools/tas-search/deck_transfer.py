#!/usr/bin/env python3
"""Transfer Level_01 steering between the two deck impacts at fixed 264 FPS."""
import argparse
import itertools
import json
import os
import struct
import time
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

import numpy as np

from level01 import Worker, pack_movie, rank, unpack_movie
from segments import Branches, EXAMPLES


def frames(movie, *, fixed_264):
    data = np.frombuffer(unpack_movie(movie), dtype="<u4").reshape(-1, 2)
    expected = struct.unpack("<I", struct.pack("<f", 1000 / 264))[0]
    delta = data[:, 0].view("<f4")
    if not len(data) or not np.all(np.isfinite(delta) & (delta > 0)):
        raise ValueError(f"{movie} has missing or invalid frame intervals")
    if fixed_264 and not np.all(data[:, 0] == expected):
        raise ValueError(f"{movie} does not use fixed 264 FPS")
    return data


def landing_inputs(worker, movie, *, require_stop):
    result = worker.replay(movie)
    finish = result.get("finish")
    if finish is None:
        raise ValueError(f"{movie} did not finish")
    if require_stop and result.get("counter_stop") is None:
        raise ValueError(f"{movie} ended before its counter stopped")
    trace = worker.replay(movie, limit=finish + 1,
                          contact_window=[max(0, finish - 250), finish])
    # The first contact at the bow faces the incoming ball. The subsequent two
    # impacts are on the nearly level deck, then on the slope into the goal.
    landings = []
    for row in trace["contact_trace"]:
        for name, _, point, normal, _ in row["impacts"]:
            if name != "PE_Balloon_Platform":
                continue
            if not landings and 723 <= point[0] < 727 and normal[1] > .95:
                landings.append(row["input"])
            elif len(landings) == 1 and point[0] >= 727 and normal[1] > .75:
                landings.append(row["input"])
    if len(landings) != 2:
        raise ValueError(f"could not identify both deck impacts in {movie}")
    return result, landings


def direction_ranges(first, original, candidate):
    changed = np.where(original == candidate, -1, candidate)
    edges = np.r_[0, np.flatnonzero(np.diff(changed)) + 1, len(changed)]
    return [[first + int(a), first + int(b), int(changed[a])]
            for a, b in zip(edges, edges[1:]) if changed[a] >= 0]


def search(seed, donor, output, category, jobs, radius, rounds):
    seed_frames = frames(seed, fixed_264=True)
    donor_frames = frames(donor, fixed_264=False)
    with ExitStack() as stack:
        work = Path(stack.enter_context(TemporaryDirectory()))
        verifier = Worker([EXAMPLES / "search_replay", "rules"], work)
        stack.callback(verifier.close)
        baseline, (first, second) = landing_inputs(verifier, seed, require_stop=True)
        _, (donor_first, donor_second) = landing_inputs(verifier, donor, require_stop=False)
        best = rank(baseline, category)
        if best is None:
            raise ValueError("seed recording ends before ordinary settlement")
        prefix = max(0, first - 18)
        end = min(len(seed_frames), baseline["finish"] + 1)
        inputs = np.arange(prefix, end)
        original = (seed_frames[prefix:end, 1] & 15).astype(int)
        donor_buttons = (donor_frames[:, 1] & 15).astype(int)
        pool = Branches(stack, jobs, seed, work, prefix=prefix, instant=False)
        best_result = baseline
        winner = None
        seen = set()
        pending = []
        started = time.perf_counter()
        num_steps = 0
        approaches = {}
        # At this input, a small gain normally leaves the ball approaching the goal.
        probe_limit = baseline["finish"] - 2

        def evaluate():
            nonlocal best, best_result, winner, num_steps
            # All edits occur on the final deck after the rewards. An earlier
            # finish merits a replay from input zero through normal settlement.
            requests = [dict(ranges=edits, stop_at_finish=True, limit=end)
                        for edits, _ in pending]
            probes = pool.batch([dict(ranges=edits, limit=probe_limit, relative_to_body=49068)
                                 for edits, _ in pending])
            for (_, candidate), trial, probe in zip(pending, pool.batch(requests), probes):
                if "error" in trial:
                    raise RuntimeError(trial["error"])
                if "error" in probe:
                    raise RuntimeError(probe["error"])
                num_steps += trial["steps"] + probe["steps"]
                relative = probe["relative_position"]
                if relative is not None:
                    distance = float(np.linalg.norm(relative))
                    lateral_bin = round(relative[2] / .04)
                    if lateral_bin not in approaches or distance < approaches[lateral_bin][0]:
                        approaches[lateral_bin] = (distance, candidate)
                if trial["finish"] is None or trial["finish"] >= best_result["finish"]:
                    continue
                tape = seed_frames.copy()
                tape[prefix:end, 1] = (tape[prefix:end, 1] & 0xfffffff0) | candidate.astype("<u4")
                file = work / "trial.tas"
                file.write_bytes(pack_movie(tape.tobytes()))
                checked = verifier.replay(file)
                checked_rank = rank(checked, category)
                if checked_rank is not None and checked_rank > best:
                    best, best_result, winner = checked_rank, checked, file.read_bytes()
            pending.clear()

        def enqueue(candidate):
            key = candidate.astype("u1").tobytes()
            if key not in seen:
                seen.add(key)
                pending.append((direction_ranges(prefix, original, candidate), candidate))
                if len(pending) == 96:
                    evaluate()

        donor_inputs = np.arange(len(donor_frames))
        donor_times = np.cumsum(donor_frames[:, 0].view("<f4"), dtype=float)
        seed_interval = float(seed_frames[0, 0].view("<f4"))
        seed_elapsed = (inputs - first) * seed_interval
        interval = (second - first) * seed_interval
        offsets = range(-radius, radius + 1, 2)
        for entrance, exit_offset in itertools.product(offsets, repeat=2):
            anchor_times = donor_times[[donor_first, donor_second]] + seed_interval * np.array([entrance, exit_offset])
            if anchor_times[1] <= anchor_times[0]:
                continue
            mapped_times = np.interp(seed_elapsed, [0, interval], anchor_times)
            mapped_times += np.minimum(seed_elapsed, 0) + np.maximum(seed_elapsed - interval, 0)
            mapped = np.rint(np.interp(mapped_times, donor_times, donor_inputs)).astype(int)
            borrowed = donor_buttons[mapped]
            for start in [first - 18, first - 8, first - 3, first - 1, first, first + 4, second - 6]:
                for axis in [12, 3, 15]:
                    candidate = original.copy()
                    active = inputs >= start
                    candidate[active] = (original[active] & (15 ^ axis)) | (borrowed[active] & axis)
                    enqueue(candidate)
        if pending:
            evaluate()

        for _ in range(rounds):
            # A donor can hit the same face with different sideways speed.
            # Refit the lateral key on either side of each impact, retaining
            # the forward input and using both impacts as timing anchors.
            parents = [keys for _, keys in sorted(approaches.values(), key=lambda item: item[0])[:6]]
            for parent in parents:
                for impact in [first, second]:
                    for lead, duration, steering in itertools.product(
                            [-12, -6, -2, 0, 3, 8], [2, 5, 10, 18, 28], [0, 4, 8]):
                        left = max(prefix, impact + lead) - prefix
                        right = min(end, impact + lead + duration) - prefix
                        if right <= left:
                            continue
                        candidate = parent.copy()
                        candidate[left:right] = (candidate[left:right] & 3) | steering
                        enqueue(candidate)
            if pending:
                evaluate()
        if winner is not None:
            output.write_bytes(winner)
        return {"seed_impacts": [first, second], "donor_impacts": [donor_first, donor_second],
                "candidates": len(seen), "simulated_inputs": num_steps,
                "branch_inputs_per_second": round(num_steps / (time.perf_counter() - started)),
                "baseline": baseline, "best": best_result, "saved": winner is not None}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("seed", type=Path)
    parser.add_argument("donor", type=Path)
    parser.add_argument("output", type=Path, help="save a verified improvement here")
    parser.add_argument("--category", required=True, choices=["hs", "sr"])
    parser.add_argument("--jobs", type=int, default=min(6, os.cpu_count() or 1))
    parser.add_argument("--radius", type=int, default=12, help="maximum anchor offset in inputs")
    parser.add_argument("--rounds", type=int, default=2,
                        help="rounds of lateral corrections near the two deck impacts")
    args = parser.parse_args()
    if args.radius < 0 or args.rounds < 0 or args.jobs < 1:
        parser.error("radius and rounds must be nonnegative, and jobs must be positive")
    print(json.dumps(search(args.seed.resolve(), args.donor.resolve(), args.output.resolve(),
                            args.category, args.jobs, args.radius, args.rounds), ensure_ascii=False))
