#!/usr/bin/env python3
"""Search steering and input timing at several scales throughout a fixed-FPS HS01 run."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
from tempfile import TemporaryDirectory

from level01 import ROOT, FRAME, DIRECTIONS, Worker, apply_edit, key, pack_movie, unpack_movie


EXAMPLES = ROOT / Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "release/examples"


class Branches:
    def __init__(self, stack, jobs, seed, directory, *, prefix=0, instant=True, executable=None):
        command = [executable or EXAMPLES / "branch_probe", seed, str(prefix)]
        if instant:
            command.append("--instant-extra-rewards")
        self.pool = stack.enter_context(ThreadPoolExecutor(jobs))

        def start(_):
            worker = Worker(command, directory)
            stack.callback(worker.close)
            if worker.process.stdout.readline().strip() != "READY":
                raise RuntimeError("could not cache the initial state")
            return worker

        self.workers = list(self.pool.map(start, range(jobs)))

    def advance(self, start, ranges=()):
        def advance_one(worker):
            worker.process.stdin.write(json.dumps({"advance": start, "ranges": ranges}) + "\n")
            worker.process.stdin.flush()
            if worker.process.stdout.readline().strip() != "READY":
                raise RuntimeError("could not advance the cached prefix")
        list(self.pool.map(advance_one, self.workers))

    def batch(self, requests):
        if not requests:
            return []
        n = len(self.workers)

        def run(item):
            i, worker = item
            return worker.batch(requests[i::n])
        groups = list(self.pool.map(run, enumerate(self.workers)))
        return [groups[i % n][i // n] for i in range(len(requests))]


def distance(actual, target):
    if not actual.get("ball") or not target.get("ball"):
        return math.inf
    if (actual["sector"], actual["lives"]) != (target["sector"], target["lives"]):
        return math.inf
    if abs(actual["energy"] - target["energy"]) > 4:
        return math.inf
    return sum(weight * math.dist(actual["ball"][name], target["ball"][name])
               for name, weight in (("position", 1), ("velocity", .32), ("angular_velocity", .08)))


def decode_change(seed, spec):
    (a, b), edits = spec
    movie = seed
    for edit in edits:
        movie = apply_edit(movie, edit)
    return movie[:a * FRAME.size] + movie[b * FRAME.size:]


def request(spec, end, pose=True):
    cut, edits = spec
    return {"omit": [cut], "ranges": edits, "limit": end, "pose": pose}


def diverse(rows, count):
    # Keep different savings and trajectories alive across a flat fitness surface.
    rows = sorted(rows, key=lambda item: item[0])
    bands = {}
    cells = set()
    for delta, spec in rows:
        gain = spec[0][1] - spec[0][0]
        cell = (gain, round(delta, 5))
        if math.isfinite(delta) and cell not in cells:
            cells.add(cell)
            bands.setdefault(gain, []).append((delta, spec))
    # Compare perturbations within the same time budget before mixing them.
    selected = []
    for level in range(count):
        remaining = [band[level] for band in bands.values() if level < len(band)]
        if not remaining:
            break
        selected.extend(sorted(remaining, key=lambda item: item[0])[:count-len(selected)])
        if len(selected) == count:
            break
    return selected


def combine_scales(branches, logs, raw, base, verify, directory, output, rng, budget):
    """Join fine and coarse steering edits, retest the coupled physics, then replay."""
    nframes = len(raw) // FRAME.size
    finish = base["finish"] + 1
    best = base["score"], -base["sr_ms"]
    pauses = pause_intervals(raw)
    fingerprint = hashlib.sha256(raw).hexdigest()
    pools = []
    for log in logs:
        data = []
        for line in log.read_text().splitlines():
            row = json.loads(line)
            if row["seed_frames_sha256"] != fingerprint:
                raise ValueError(f"{log} was produced from a different seed")
            for residual, (cut, edits) in row["joins"]:
                if not valid_cut(raw, cut, pauses):
                    continue
                data.append((row["start"], row["end"], residual, tuple(cut), tuple(map(tuple, edits))))
        pools.append(data)
    if len(pools) < 2 or not all(pools):
        raise ValueError("two nonempty window searches are required for combination")
    # Early cuts change later contact states. Each proposal runs on one
    # continuous simulation with both sets of controls applied at their original indices.
    report = []
    for sector, (start, end) in enumerate(zip([934, *(i+1 for i in base["checkpoints"])],
                                             [*(i+1 for i in base["checkpoints"]), finish]), 1):
        branches.advance(start)
        first = [s for s in pools[0] if start <= s[0] and s[1] <= end]
        if not first:
            continue
        cases, seen = [], set()
        for _ in range(budget * 25):
            left = rng.choice(first)
            tail = [s for s in pools[1] if left[1] <= s[0] and
                    (s[0] < left[1]+1800 or rng.random() < .02)]
            if not tail:
                continue
            right = rng.choice(tail)
            cuts = (left[3], right[3])
            edits = left[4] + right[4]
            if (cuts, edits) in seen:
                continue
            seen.add((cuts, edits))
            cases.append((cuts, edits, min(finish, right[1]+260)))
            if len(cases) == budget:
                break
        anchors = sorted(set(a for _, _, a in cases))
        refs = dict(zip(anchors, branches.batch([{"ranges": [], "limit": a, "pose": True}
                                                 for a in anchors])))
        results = branches.batch([{"omit": c, "ranges": e, "limit": a, "pose": True}
                                  for c, e, a in cases])
        survivors = sorted(((distance(r, refs[a]), c, e) for (c, e, a), r in zip(cases, results)),
                           key=lambda item: item[0])
        # Retest a sample from the whole population as well as promising joins.
        finalists = [(c,e) for error,c,e in survivors[:48] if math.isfinite(error)]
        finalists += [(c,e) for c,e,_ in rng.sample(cases, min(24,len(cases)))]
        finalists = list(dict.fromkeys(finalists))
        terminal = branches.batch([{"omit": c, "ranges": e, "limit": min(nframes,finish+120)}
                                   for c,e in finalists])
        for (cuts, edits), result in zip(finalists,terminal):
            if result.get("score") is None or (result["score"], -result["sr_ms"]) <= best:
                continue
            movie = raw
            for edit in edits:
                movie = apply_edit(movie,edit)
            for a,b in reversed(cuts):
                movie = movie[:a*FRAME.size] + movie[b*FRAME.size:]
            best = publish(movie, result, verify, directory, output)
        report.append({"sector":sector, "combined":len(cases), "full":len(finalists),
                       "finished":sum(r.get("finish") is not None for r in terminal), "best":best})
        print(json.dumps(report[-1]),flush=True)
    (output/"combinations.json").write_text(json.dumps(report,indent=2)+"\n")


def valid_cut(raw, cut, pauses):
    a, b = cut
    return (
        0 <= a < b <= len(raw) // FRAME.size
        and not any(key(raw, i) & ~15 for i in range(a, b))
        and not any(a < end and start < b for start, end in pauses)
    )


def pause_intervals(raw):
    edges = []
    previous = False
    for i in range(len(raw)//FRAME.size):
        held = bool(key(raw,i) & 128)
        if held and not previous:
            edges.append(i)
        previous = held
    if len(edges) % 2:
        edges.append(len(raw)//FRAME.size)
    return list(zip(edges[::2], edges[1::2]))


def publish(raw, result, verify, directory, output):
    candidate = directory / "candidate.tas"
    candidate.write_bytes(pack_movie(raw))
    replay = verify.replay(candidate)
    if any(replay.get(k) != result[k] for k in ("score", "finish", "sr_ms", "lives", "energy")):
        raise RuntimeError("branch did not match the full ballance-runtime replay")
    path = output / f'HS01-{replay["score"]}-{replay["finish"]}.tas'
    path.write_bytes(candidate.read_bytes())
    print(json.dumps({"winner": str(path), "replay": replay}), flush=True)
    return replay["score"], -replay["sr_ms"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("seed", type=Path)
    parser.add_argument("output_dir", type=Path)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    parser.add_argument("--window", type=int, default=520)
    parser.add_argument("--batch", type=int, default=240)
    parser.add_argument("--generations", type=int, default=3)
    parser.add_argument("--combine", type=Path, nargs=2, metavar=("FINE_LOG","COARSE_LOG"))
    parser.add_argument("--random-seed", type=int, default=4742)
    args = parser.parse_args()
    if min(args.jobs, args.batch, args.generations) < 1 or args.window < 64:
        parser.error("positive search budget and window >=64 required")
    seed = args.seed.resolve()
    raw = unpack_movie(seed)
    fixed_delta = struct.pack("<f", 1000 / 264)
    if any(raw[i:i+4] != fixed_delta for i in range(0, len(raw), FRAME.size)):
        parser.error("seed must use fixed 264 FPS")
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=True)
    subprocess.run(["cargo", "build", "--release", "-p", "ballance-tas", "--example", "branch_probe",
                    "--example", "search_replay"], cwd=ROOT, check=True)
    rng = random.Random(args.random_seed)
    with TemporaryDirectory() as temp, ExitStack() as stack:
        directory = Path(temp)
        verify = Worker([EXAMPLES / "search_replay", "rules", "--instant-extra-rewards"], directory)
        stack.callback(verify.close)
        base = verify.replay(seed)
        if base.get("score") is None:
            raise RuntimeError(f"seed did not finish in ballance-runtime: {base}")
        finish = base["finish"] + 1
        nframes = len(raw) // FRAME.size
        best = (base["score"], -base["sr_ms"])
        # Checkpoint boundaries and overlapping windows prevent long sections from
        # monopolizing the search budget. The first playable input is 934 in Env_A.
        bounds = [934, *(i + 1 for i in base["checkpoints"]), finish]
        p = Branches(stack, args.jobs, seed, directory)
        if args.combine:
            combine_scales(p, args.combine, raw, base, verify, directory, output, rng, args.batch)
            return
        pause_frames = {i for a,b in pause_intervals(raw) for i in range(a,b+1)}
        fingerprint = hashlib.sha256(raw).hexdigest()
        windows = []
        for sector, (left, right) in enumerate(zip(bounds, bounds[1:]), 1):
            count = max(1, math.ceil((right-left) / args.window))
            for i in range(count):
                first = left + (right-left)*i//count
                last = left + (right-left)*(i+1)//count
                windows.append((sector, max(934, first - args.window//4), last))
        log = stack.enter_context((output / "windows.jsonl").open("x"))
        for sector, start, end in windows:
            p.advance(start)
            anchor = min(finish, end + 29)
            next_anchor = min(finish, anchor + args.window)
            reference, downstream = p.batch([{"ranges": [], "pose": True, "limit": lim}
                                            for lim in (anchor, next_anchor)])
            directions = [key(raw, i) & 15 for i in range(start, end)]
            edges = [i + start for i in range(1, len(directions)) if directions[i] != directions[i-1]]
            protected = {i for i in range(start, end) if key(raw, i) & ~15 or i in pause_frames}
            seen, survivors = set(), []
            local_count = 0
            for generation in range(args.generations):
                candidates = []
                for _ in range(args.batch * 12):
                    gain = rng.choice((1, 2, 4, 8, 16, 24, 42, 64))
                    if generation and survivors and rng.random() < .82:
                        _, (cut, edits) = rng.choice(survivors)
                        a, b = cut
                        gain = b - a
                        edits = list(edits)
                        if rng.random() < .35:
                            a += rng.randrange(-18, 19)
                    else:
                        a = rng.choice(edges) if edges and rng.random() < .55 else rng.randrange(start, end)
                        a -= rng.randrange(gain + 1)
                        edits = []
                    a = max(start, min(end - gain, a))
                    if end - start <= gain or any(a <= i < a + gain for i in protected):
                        continue
                    if generation or rng.random() < .55:
                        t = rng.choice(edges) if edges and rng.random() < .65 else rng.randrange(start, end)
                        width = rng.choice((2, 6, 16, 48, 96))
                        u = max(start, t - rng.randrange(width))
                        v = min(end, u + rng.randint(1, width))
                        direction = rng.choice(DIRECTIONS)
                        if t in edges and rng.random() < .6:
                            direction = key(raw, t - rng.randrange(2)) & 15
                        edits.append((u, v, direction))
                    spec = (a, a + gain), tuple(edits)
                    if spec not in seen:
                        seen.add(spec)
                        candidates.append(spec)
                    if len(candidates) >= args.batch:
                        break
                results = p.batch([request(spec, anchor) for spec in candidates])
                local_count += len(results)
                survivors = diverse(survivors + [(distance(o, reference), s)
                                    for o, s in zip(results, candidates)], 36)
            continuations = p.batch([request(s, next_anchor) for _, s in survivors])
            joins = diverse([(distance(o, downstream), spec) for o, (_, spec)
                            in zip(continuations, survivors)], 12)
            # Always test local leaders to the actual finish, including branches
            # which reached a later milestone at a different absolute input.
            finalists = list(dict.fromkeys([s for _, s in joins] + [s for _, s in survivors[:4]]))
            terminal = p.batch([request(s, min(nframes, finish+120), False) for s in finalists])
            for s, result in zip(finalists, terminal):
                if result.get("score") is None or (result["score"], -result["sr_ms"]) <= best:
                    continue
                best = publish(decode_change(raw,s), result, verify, directory, output)
            row = {"seed_frames_sha256": fingerprint, "sector": sector, "start": start, "end": end, "local": local_count,
                   "continued": len(continuations), "full": len(finalists),
                   "finishes": sum(o.get("finish") is not None for o in terminal),
                   "joins": joins, "best": best}
            print(json.dumps(row), file=log, flush=True)


if __name__ == "__main__":
    main()
