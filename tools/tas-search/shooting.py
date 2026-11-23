#!/usr/bin/env python3
"""Optimize a fixed-264-FPS HS01 steering window with ballance-runtime.

Build branch_probe and search_replay in release mode first. rejoin matches an
exit pose after a tick cut. finish compares real finish callbacks for every
candidate. arrival uses distance to the ship and optionally audits that filter.
"""
import argparse
from contextlib import ExitStack
from itertools import islice, product
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time

import numpy as np

from level01 import FRAME, Worker, pack_movie, rank, unpack_movie
from segments import Branches, EXAMPLES, decode_change, pause_intervals, valid_cut


class Steering:
    """Move groups of consecutive steering transitions on each axis together."""
    def __init__(self, raw, start, end, gain, groups):
        self.start = start
        self.cut = (end - gain, end)
        self.keys = np.array([k & 15 for _, k in FRAME.iter_unpack(
            raw[start * FRAME.size:self.cut[0] * FRAME.size])])
        self.axes = []
        self.dimension = 0
        for mask in (3, 12):
            values = self.keys & mask
            edges = np.flatnonzero(np.diff(values)) + 1
            count = min(len(edges), groups)
            if count:
                labels = np.arange(len(edges)) * count // len(edges) + self.dimension
                self.axes.append((edges, labels, values))
                self.dimension += count

    def ranges(self, offsets):
        directions = self.keys.copy()
        for edges, labels, values in self.axes:
            # Keep transition order even when two opposite corrections meet.
            shifted = np.maximum.accumulate(np.clip(edges + offsets[labels], 1, len(values)))
            indices = np.searchsorted(shifted, np.arange(len(values)), side="right")
            directions ^= values ^ values[np.r_[0, edges]][indices]
        edited = np.where(directions != self.keys, directions, -1)
        splits = np.r_[0, np.flatnonzero(np.diff(edited)) + 1, len(edited)]
        return tuple((self.start + int(a), self.start + int(b), int(edited[a]))
                     for a, b in zip(splits, splits[1:]) if edited[a] >= 0)


class LinkedSteering:
    """Give the approach and its downstream correction independent timing controls."""
    def __init__(self, approach, exit_line):
        self.approach = approach
        self.exit_line = exit_line
        self.dimension = approach.dimension + exit_line.dimension
        self.cut = exit_line.cut

    def ranges(self, offsets):
        split = self.approach.dimension
        return self.approach.ranges(offsets[:split]) + self.exit_line.ranges(offsets[split:])


class RecordedSteering:
    """Switch whole steering corrections at gaps where two complete movies agree."""
    def __init__(self, raw, donor, start, end, gap):
        window = slice(start * FRAME.size, end * FRAME.size)
        base = list(FRAME.iter_unpack(raw[window]))
        other = list(FRAME.iter_unpack(donor[window]))
        if len(base) != len(other) or any(t != u or (a ^ b) & ~15
                                          for (t, a), (u, b) in zip(base, other)):
            raise ValueError("donor clock or special keys disagree in the steering window")
        chunks = []
        previous = None
        for i, ((_, a), (_, b)) in enumerate(zip(base, other), start):
            if a == b:
                continue
            if previous is None or i - previous > gap:
                chunks.append([])
            chunk = chunks[-1]
            if chunk and chunk[-1][1:] == (i, b & 15):
                chunk[-1] = (chunk[-1][0], i + 1, b & 15)
            else:
                chunk.append((i, i + 1, b & 15))
            previous = i
        self.chunks = chunks
        self.dimension = len(chunks)
        self.cut = (end, end)

    def ranges(self, offsets):
        return tuple(r for enabled, chunk in zip(offsets, self.chunks) if enabled for r in chunk)


def residual(result, target):
    if (not result.get("ball") or not target.get("ball") or result["sector"] != target["sector"]
            or result["lives"] != target["lives"] or abs(result["energy"] - target["energy"]) > 1):
        return None
    components = []
    for k, weight in (("position", 1), ("velocity", .32), ("angular_velocity", .08)):
        left, right = result["ball"][k], target["ball"][k]
        if left is None and right is None:
            continue
        if left is None or right is None:
            return None
        components.append((np.array(left) - right) * weight)
    return np.concatenate(components)


def error(row):
    return np.linalg.norm(row) if row is not None else float("inf")


def search(method, args, steering, probe, targets, baseline, verify, raw, directory):
    rng = np.random.default_rng(args.random_seed)
    dim = steering.dimension
    zero = np.zeros(dim, dtype=int)
    rows = {}
    steps = 0
    started = time.monotonic()
    arrival = args.objective in ("arrival", "finish")
    checkpoint = args.objective == "checkpoint"
    marker = "gate" if args.gate else "checkpoint"
    direct = args.objective == "finish" or checkpoint
    events = {}
    # Limits are original input counts, inclusive finish indices are simulated ticks.
    goal = (targets[0][marker] if checkpoint else baseline["finish"]) - args.deadline_gain
    sample = args.witness if direct else (goal + 1 + args.gain if arrival else args.end)
    cuts = [steering.cut] if args.gain else []
    def rollout(edits, end, pose, stop=False):
        result = probe.batch([dict(ranges=e, omit=cuts, limit=end, pose=pose,
                                  stop_at_finish=stop and not checkpoint,
                                  stop_at_checkpoint=stop and checkpoint,
                                  gate_after_checkpoint=args.gate if stop and checkpoint else None,
                                  relative_to_body=49068 if arrival and pose else None)
                             for e in edits])
        for obs in result:
            if "error" in obs:
                raise RuntimeError(obs["error"])
        return result

    def evaluate(vectors):
        nonlocal steps
        pending = {}
        for vector in vectors:
            edits = steering.ranges(vector)
            if edits not in rows:
                pending[edits] = vector
        for (edits, vector), obs in zip(pending.items(), rollout(pending, sample, True, direct)):
            steps += obs["steps"]
            if checkpoint:
                frame = obs[marker]
                delta = residual(obs, targets[0]) if frame is not None else None
                if args.gate and delta is not None:
                    ref = targets[0]
                    if (obs["checkpoint"] > ref["checkpoint"]
                            or obs["checkpoint_resources"] != ref["checkpoint_resources"]
                            or abs(obs["ball"]["position"][1] - ref["ball"]["position"][1]) > 1):
                        delta = None
                events[edits] = frame if delta is not None else None
                loss = (np.array([max(0, frame - goal), .05 * error(delta)])
                        if delta is not None else None)
            elif direct:
                events[edits] = obs["finish"]
                if obs["finish"] is None:
                    offset = obs["relative_position"]
                    distance = np.linalg.norm(offset) if offset is not None else 1000.
                    loss = np.array([args.witness - args.gain - goal + distance])
                else:
                    loss = np.array([float(max(0, obs["finish"] - goal))])
            elif arrival:
                # The ship origin is a continuous proxy. Only the event establishes arrival.
                offset = obs["relative_position"]
                loss = None if offset is None else np.array(offset)
                if obs["finish"] is not None:
                    loss = np.zeros(3)
            else:
                loss = residual(obs, targets[0])
            rows[edits] = (vector, loss)

    evaluate([zero])
    center = zero
    recorded = isinstance(steering, RecordedSteering)
    exact_domain = None
    if method == "exact":
        values = (0, 1) if recorded else range(-args.radius, args.radius + 1)
        exact_domain = len(values) ** dim
        if exact_domain > args.rounds * args.batch + 1:
            raise ValueError(f"{exact_domain} combinations exceed the specified probe budget")
        combinations = product(values, repeat=dim)
        while group := tuple(islice(combinations, args.batch)):
            evaluate(np.array(v) for v in group)
    for turn in range(0 if method == "exact" else args.rounds):
        target_count = len(rows) + args.batch
        if recorded:
            target_count = min(target_count, 2 ** dim)
            if target_count == len(rows):
                break
        if method == "beam":
            # Start with individual changes, then try adding or removing one
            # correction on each of the most promising physically replayed movies.
            proposals = {}
            for parent, _ in sorted(rows.values(), key=lambda row: error(row[1]))[:args.batch]:
                for i in rng.permutation(dim):
                    v = parent.copy()
                    v[i] ^= 1
                    edits = steering.ranges(v)
                    if edits not in rows:
                        proposals[edits] = v
                    if len(rows) + len(proposals) >= target_count:
                        break
                if len(rows) + len(proposals) >= target_count:
                    break
            evaluate(proposals.values())
        probes = []
        h = max(1, args.radius // (2 + turn))
        if method == "fit":
            for axis in np.eye(dim, dtype=int):
                probes.append([np.clip(center + sign * h * axis, -args.radius, args.radius)
                               for sign in (-1, 1)])
            evaluate([v for pair in probes for v in pair])
            base = rows[steering.ranges(center)][1]
            if base is not None:
                columns = []
                for i, (lo, hi) in enumerate(probes):
                    left, right = (rows[steering.ranges(v)][1] for v in (lo, hi))
                    # One-sided estimates still work near a missed pickup or a boundary.
                    if left is None:
                        left, lo = base, center
                    if right is None:
                        right, hi = base, center
                    columns.append((right - left) / max(1, hi[i] - lo[i]))
                jac = np.array(columns).T
                damping = max(1e-6, np.linalg.norm(jac) * .025)
                delta = np.linalg.lstsq(np.vstack([jac, np.eye(dim) * damping]),
                                        np.r_[-base, np.zeros(dim)], rcond=None)[0]
                delta = np.clip(delta, -args.radius, args.radius)
                proposals = [np.clip(np.rint(center + alpha * delta).astype(int),
                                     -args.radius, args.radius) for alpha in (.5, 1., 1.5)]
                evaluate(proposals)
        if method == "paired":
            # Give each approach several chances at recovery. Recombine the best
            # controls from previous rounds, and keep changing both sides of the join.
            split = steering.approach.dimension
            elites = sorted(rows.values(), key=lambda row: error(row[1]))[:4]
            proposals = {}
            for attempt in range(100):
                if len(proposals) >= args.batch:
                    break
                parent = elites[attempt % len(elites)][0]
                radius = max(1, args.radius // (1 + turn // 2))
                approach = np.clip(parent[:split] + rng.integers(-radius, radius + 1, split),
                                   -args.radius, args.radius)
                for j in range(4):
                    tail = elites[j % len(elites)][0][split:].copy()
                    if j:
                        tail += rng.integers(-radius, radius + 1, dim - split)
                    v = np.r_[approach, np.clip(tail, -args.radius, args.radius)]
                    edits = steering.ranges(v)
                    if edits not in rows and len(proposals) < args.batch:
                        proposals[edits] = v
            evaluate(proposals.values())
        # Both methods hill-climb with the same representation and actual probe quota.
        pending = {}
        for _ in range(2000):
            if len(pending) + len(rows) >= target_count:
                break
            if recorded:
                v = rng.integers(0, 2, dim)
            else:
                v = np.clip(center + rng.integers(-args.radius, args.radius + 1, dim),
                            -args.radius, args.radius)
            edits = steering.ranges(v)
            if edits not in rows:
                pending[edits] = v
        evaluate(pending.values())
        if len(rows) != target_count:
            raise ValueError("insufficient distinct steering edits for the requested budget")
        center = min(rows.values(), key=lambda item: error(item[1]))[0]

    shortlist = sorted((e for e in rows if rows[e][1] is not None),
                       key=lambda e: error(rows[e][1]))[:args.witnesses]
    witnesses = [] if direct else rollout(shortlist, args.witness, True, arrival)
    audit = None
    if args.audit_arrival:
        discarded = [e for e in rows if e not in shortlist]
        checked = rollout(discarded, args.witness, False, True)
        observed = [o["finish"] for o in witnesses + checked if o["finish"] is not None]
        selected = [o["finish"] for o in witnesses if o["finish"] is not None]
        audit = dict(extra_steps=sum(o["steps"] for o in checked), extra_trials=len(checked),
                     fastest_all=min(observed, default=None), fastest_shortlist=min(selected, default=None))
    if direct:
        held = [(frame, e) for e, frame in events.items() if frame is not None]
        held.sort(key=lambda item: (item[0], error(rows[item[1]][1])))
    elif arrival:
        held = sorted((obs["finish"] if obs["finish"] is not None else float("inf"), e)
                      for e, obs in zip(shortlist, witnesses))
    else:
        held = sorted((error(residual(obs, targets[1])), e) for e, obs in zip(shortlist, witnesses))
    finalists = [e for loss, e in held[:args.finals] if np.isfinite(loss)]
    repaired = None
    if args.reference and args.objective == "rejoin" and finalists:
        edits = finalists[0]
        path = args.output / f"{args.seed.stem}-{method}-witness-{args.witness}.tas"
        path.write_bytes(pack_movie(decode_change(raw, (steering.cut, edits))))
        obs = verify.replay(path, limit=args.witness - args.gain, pose=True)
        loss = error(residual(obs, targets[1]))
        if not np.isclose(loss, held[0][0]):
            raise RuntimeError("witness did not match replay from zero")
        repaired = dict(movie=str(path), error=float(loss), checkpoints=obs["checkpoints"],
                        energy=obs["energy"], lives=obs["lives"])
    checkpoint_result = None
    if checkpoint and held:
        frame, edits = held[0]
        trial = directory / "checkpoint.tas"
        trial.write_bytes(pack_movie(decode_change(raw, (steering.cut, edits))))
        confirmed = verify.replay(trial, limit=frame + 1, pose=True)
        if args.gate:
            axis, value, sign = (args.gate[k] for k in ("axis", "value", "sign"))
            before = verify.replay(trial, limit=frame, pose=True)
            if not ((before["ball"]["position"][axis] - value) * sign < 0
                    <= (confirmed["ball"]["position"][axis] - value) * sign):
                raise RuntimeError("gate did not match replay from zero")
        elif confirmed["checkpoints"][-1] != frame:
            raise RuntimeError("checkpoint did not match replay from zero")
        checkpoint_result = {k: confirmed[k] for k in ("checkpoints", "energy", "lives", "ball")}
        if args.gate:
            checkpoint_result["gate_input"] = frame
        if frame < targets[0][marker]:
            path = args.output / f"{args.seed.stem}-{method}-{marker}-{frame}.tas"
            path.write_bytes(trial.read_bytes())
            checkpoint_result["movie"] = str(path)
    terminal = rollout(finalists, len(raw) // FRAME.size, False)
    full = [(rank(obs, "hs"), obs, edits) for obs, edits in zip(terminal, finalists)
            if rank(obs, "hs") is not None]
    saved = None
    best = None
    if full:
        _, best, edits = max(full, key=lambda item: item[0])
        movie = directory / "candidate.tas"
        movie.write_bytes(pack_movie(decode_change(raw, (steering.cut, edits))))
        replay = verify.replay(movie)
        fields = ("finish", "counter_stop", "sr_ms", "score", "energy", "lives")
        if any(replay[k] != best[k] for k in fields):
            raise RuntimeError("full replay disagreed with cached branch")
        if rank(replay, "hs") > rank(baseline, "hs"):
            saved = args.output / f"{args.seed.stem}-{args.start}-{method}-{replay['finish']}.tas"
            saved.write_bytes(movie.read_bytes())
    return dict(method=method, dimensions=dim, enumerated_combinations=exact_domain,
                short=len(rows), short_steps=steps, witnesses=len(witnesses),
                witness_steps=sum(o["steps"] for o in witnesses), finals=len(finalists),
                suffix_steps=sum(o["steps"] for o in terminal), finished=len(full),
                improved=sum(r > rank(baseline, "hs") for r, _, _ in full),
                witness_metric=(marker + "_input" if checkpoint else
                                ("finish_input" if arrival else "weighted_state_error")),
                best_witness_value=float(held[0][0]) if held and np.isfinite(held[0][0]) else None,
                checkpoint=checkpoint_result, repaired=repaired, audit=audit, best=best,
                verified_from_zero=bool(full), saved=str(saved) if saved else None,
                seconds=round(time.monotonic() - started, 3))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("seed", type=Path)
    p.add_argument("output", type=Path)
    for name in ("start", "end", "witness"):
        p.add_argument("--" + name, required=True, type=int)
    for name, default in (("gain", 2), ("groups", 4), ("radius", 5), ("rounds", 3),
                          ("batch", 24), ("witnesses", 12), ("finals", 6),
                          ("jobs", 4), ("random-seed", 1)):
        p.add_argument("--" + name, type=int, default=default)
    p.add_argument("--method", choices=("fit", "random", "paired", "beam", "exact", "both"), default="both",
                   help="both compares beam (donor), paired (split) or fit against random")
    p.add_argument("--donor", type=Path, help="complete recording with aligned approach timing")
    p.add_argument("--gap", type=int, default=24, help="gap between donor correction groups")
    p.add_argument("--split", type=int, help="first input of the downstream correction window")
    p.add_argument("--prefix", type=int, help="cache before a checkpoint preceding the editable window")
    p.add_argument("--approach-end", type=int, help="end of the first window when a pause separates the two")
    p.add_argument("--gate", nargs=3, metavar=("AXIS", "VALUE", "SIGN"),
                   help="rank the next physical crossing after the checkpoint, e.g. z -770 -1")
    p.add_argument("--reference", type=Path, help="complete reference when repairing an unfinished branch")
    p.add_argument("--reference-offset", type=int, default=0,
                   help="reference input minus branch input at a corresponding state")
    p.add_argument("--objective", choices=("rejoin", "arrival", "finish", "checkpoint"), default="rejoin")
    p.add_argument("--audit-arrival", action="store_true", help="measure finish of every discarded candidate")
    p.add_argument("--deadline-gain", type=int, default=3, help="target ticks ahead of seed finish")
    args = p.parse_args()
    if args.gate:
        axis, value, sign = args.gate
        if args.objective != "checkpoint" or axis not in ("x", "y", "z") or sign not in ("-1", "1"):
            p.error("a signed axis gate requires the checkpoint objective")
        args.gate = dict(axis="xyz".index(axis), value=float(value), sign=int(sign))
    if args.audit_arrival and args.objective != "arrival":
        p.error("auditing the distance shortlist requires --objective arrival")
    args.seed = args.seed.resolve()
    prefix = args.start if args.prefix is None else args.prefix
    if not 0 <= prefix <= args.start:
        p.error("cached prefix must be between zero and the first editable input")
    raw = unpack_movie(args.seed)
    editable = [(args.start, args.end)]
    if args.approach_end is not None:
        if args.split is None or not args.start < args.approach_end <= args.split:
            p.error("approach end must be after the start and at or before the split")
        editable = [(args.start, args.approach_end), (args.split, args.end)]
    pauses = pause_intervals(raw)
    if ({dt for dt, _ in FRAME.iter_unpack(raw)} != {FRAME.unpack(FRAME.pack(1000 / 264, 0))[0]}
            or not 0 <= args.gain < args.end - args.start
            or not args.end < args.witness < len(raw) // FRAME.size
            or not all(valid_cut(raw, w, pauses) for w in editable)):
        p.error("choose an unpaused direction-only window in a fixed 264 FPS seed")
    if min(args.groups, args.radius, args.rounds, args.jobs, args.finals, args.witnesses) < 1:
        p.error("search sizes must be positive")
    if args.donor:
        if (args.split is not None or args.gain or args.gap < 1
                or args.method not in ("both", "beam", "exact", "random")):
            p.error("donor search requires gain 0 and beam, exact or random methods")
        steering = RecordedSteering(raw, unpack_movie(args.donor), args.start, args.end, args.gap)
    elif args.method == "beam":
        p.error("beam search needs a donor")
    elif args.split is not None:
        if not args.start < args.split < args.end - args.gain:
            p.error("split must be inside the retained steering window")
        approach = Steering(raw, args.start, args.approach_end or args.split, 0, args.groups)
        exit_line = Steering(raw, args.split, args.end, args.gain, args.groups)
        if not min(approach.dimension, exit_line.dimension):
            p.error("each side of the split needs steering transitions")
        steering = LinkedSteering(approach, exit_line)
    else:
        if args.method == "paired":
            p.error("paired search needs a split input")
        steering = Steering(raw, args.start, args.end, args.gain, args.groups)
    primary = "beam" if args.donor else ("paired" if args.split is not None else "fit")
    methods = (primary, "random") if args.method == "both" else (args.method,)
    if not steering.dimension or args.batch < 1 or ("fit" in methods and args.batch < 2 * steering.dimension + 3):
        p.error("window needs steering transitions and sufficient batch size for the method")
    args.output.mkdir(exist_ok=True, parents=True)
    with TemporaryDirectory() as temp, ExitStack() as stack:
        directory = Path(temp)
        verify = Worker([EXAMPLES / "search_replay", "rules"], directory)
        stack.callback(verify.close)
        reference = (args.reference or args.seed).resolve()
        if reference != args.seed and {t for t, _ in FRAME.iter_unpack(unpack_movie(reference))} != {
                FRAME.unpack_from(raw)[0]}:
            p.error("reference must use the same fixed clock as the seed")
        baseline = verify.replay(reference)
        if rank(baseline, "hs") is None:
            p.error("reference needs a settled score")
        if args.objective in ("arrival", "finish"):
            sample = baseline["finish"] - args.deadline_gain + 1 + args.gain
            if args.deadline_gain < 1 or not args.end <= sample < args.witness:
                p.error("arrival deadline must follow steering and precede the witness")
        elif baseline["finish"] <= args.witness:
            p.error("rejoin needs a witness before seed finish")
        probe = Branches(stack, args.jobs, args.seed, directory, prefix=prefix, instant=False)
        targets = ()
        if args.objective == "rejoin":
            targets = [verify.replay(reference, limit=end + args.reference_offset, pose=True)
                       for end in (args.end, args.witness)]
        if args.gate:
            ref_probe = probe if reference == args.seed else Branches(
                stack, 1, reference, directory, prefix=prefix + args.reference_offset, instant=False)
            targets = ref_probe.batch([dict(ranges=[], limit=args.witness + args.reference_offset,
                                            pose=True, stop_at_checkpoint=True, gate_after_checkpoint=args.gate)])
            if targets[0]["gate"] is None or targets[0]["gate"] < args.end + args.reference_offset:
                p.error("choose a gate crossed by the reference after steering and before the witness")
        elif args.objective == "checkpoint":
            checkpoints = [c for c in baseline["checkpoints"] if c >= prefix + args.reference_offset]
            if not checkpoints or not args.end <= checkpoints[0] - args.reference_offset < args.witness:
                p.error("choose a window before the next reference checkpoint and a witness after it")
            target = verify.replay(reference, limit=checkpoints[0] + 1, pose=True)
            target["checkpoint"] = checkpoints[0]
            targets = [target]
        report = dict(settings={k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
                      baseline=baseline, methods=[])
        if args.objective == "checkpoint":
            report["reference_event"] = targets[0]
        for method in methods:
            row = search(method, args, steering, probe, targets, baseline, verify, raw, directory)
            report["methods"].append(row)
            print(json.dumps(row), flush=True)
        (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
