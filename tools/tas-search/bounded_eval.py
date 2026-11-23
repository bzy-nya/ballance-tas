#!/usr/bin/env python3
"""Measure how well the reference-phase estimate ranks real, unchanged-suffix replays."""
import argparse
from contextlib import ExitStack
import json
import math
from pathlib import Path
import random
from statistics import median
from tempfile import TemporaryDirectory

from bounded import Reference, archive, compact, directions, path_from_blob, ranges, state_path
from segments import Branches


def ranks(values):
    order = sorted(range(len(values)), key=values.__getitem__)
    result = [0.] * len(values)
    i = 0
    while i < len(order):
        j = i + 1
        while j < len(order) and values[order[j]] == values[order[i]]:
            j += 1
        for k in range(i, j):
            result[order[k]] = (i + j - 1) / 2
        i = j
    return result


def correlation(x, y):
    if len(x) < 2:
        return None
    a, b = ranks(x), ranks(y)
    center = (len(x) - 1) / 2
    denom = math.sqrt(sum((v-center)**2 for v in a) * sum((v-center)**2 for v in b))
    return round(sum((u-center)*(v-center) for u, v in zip(a, b)) / denom, 3) if denom else None


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("db", type=Path)
    p.add_argument("inputs", nargs="+", type=int)
    p.add_argument("--count", type=int, default=100)
    p.add_argument("--extra", type=int, default=200, help="replay this far past the reference event to measure misses")
    p.add_argument("--jobs", type=int, default=2)
    p.add_argument("--seed", type=int, default=264)
    p.add_argument("--lookahead", type=int, default=0, help="also reproject after this many real inputs")
    args = p.parse_args()
    if min(args.jobs, args.count, args.extra) <= 0:
        p.error("jobs, count and extra must be positive")
    rng = random.Random(args.seed)
    with ExitStack() as stack:
        db, header, c, examples = archive(args.db)
        stack.callback(db.close)
        directory = Path(stack.enter_context(TemporaryDirectory()))
        keys = directions(path_from_blob(directory, header["seed"]))
        source = directory / "root.tas"
        workers = Branches(stack, args.jobs, source, directory, prefix=c["start"], instant=False,
                           executable=examples / "branch_probe")
        ref = Reference(json.loads(header["reference_trace"]), c)
        goal = ref.rows[-1]
        for t in args.inputs:
            # Draw without looking at rankings, arrival times or which nodes were expanded.
            unique = {}
            for n in db.execute("SELECT * FROM nodes WHERE t=? AND status IN ('open','expanded') ORDER BY id", (t,)):
                unique.setdefault(n["receipt"], n)
            sample = rng.sample(list(unique.values()), min(args.count, len(unique)))
            if not sample:
                p.error(f"no intermediate nodes at {t}")
            opts = {"limit": min(len(keys), c["target"] + args.extra + 1), "pose": True,
                    "stop_at_finish": True, "stop_at_gate": c["gate"]}
            if args.lookahead:
                opts["trace_from"] = t + 1
            queries = [dict(opts, ranges=ranges(state_path(db, n), keys, c["start"])) for n in sample]
            rows = workers.batch(queries)
            measured = []
            ahead = []
            for n, r in zip(sample, rows):
                if "error" in r:
                    raise RuntimeError(r["error"])
                at = r.get("gate") if c["gate"] else r["finish"]
                # Later arrivals can have paid further timer debits. Exclude missing
                # pickups or lives, with one point per elapsed second plus one for phase.
                if at is not None and (r["sector"] == goal[2] and r["lives"] == goal[4]
                        and r["energy"] >= goal[3] - math.ceil(max(0, at-c["target"]) / 264) - 1):
                    measured.append((c["target"]-n["phase"], at-t, n["id"], at))
                    if args.lookahead and at > t + args.lookahead:
                        phase = n["phase"]
                        for row in r["trace"][:args.lookahead]:
                            state = ref.align(row, phase)
                            if state is None:
                                break
                            phase = state[0]
                        else:
                            ahead.append((c["target"] - phase + args.lookahead, at-t, c["target"]-n["phase"]))
            if not measured:
                print(compact({"input": t, "tested": len(sample), "arrivals": 0}), flush=True)
                continue
            est, actual, _, arrivals = zip(*measured)
            best = sorted(measured)[:max(1, len(measured)//10)]
            report = {"input": t, "tested": len(sample), "arrivals": len(measured),
                           "spearman": correlation(est, actual),
                           "projected_mae": round(sum(abs(a-b) for a,b in zip(est,actual))/len(est), 2),
                           "same_input_mae": round(sum(abs(c["target"]-t-b) for b in actual)/len(est), 2),
                           "median_arrival": median(arrivals), "top_tenth_median_arrival": median(v[3] for v in best),
                           "fastest": min(arrivals), "fastest_node": min(measured, key=lambda x:x[1])[2]}
            if ahead:
                future, observed, initial = zip(*ahead)
                report["lookahead"] = {"inputs": args.lookahead, "matched": len(ahead),
                                       "before": correlation(initial, observed), "after": correlation(future, observed)}
            print(compact(report), flush=True)


if __name__ == "__main__":
    main()
