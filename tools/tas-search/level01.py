#!/usr/bin/env python3
"""Hill-climb Level_01 steering inputs and save each verified personal best."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import struct
import subprocess
from tempfile import NamedTemporaryFile, TemporaryDirectory
import threading
import time
import zlib


ROOT = Path(__file__).resolve().parents[2]
FRAME = struct.Struct("<fI")
WORD = struct.Struct("<I")
DIRECTIONS = (1, 2, 4, 8, 5, 6, 9, 10)


def unpack_movie(path):
    data = path.read_bytes()
    payload = zlib.decompress(data[4:])
    if len(payload) != WORD.unpack_from(data)[0] or len(payload) % FRAME.size:
        raise ValueError(f"invalid TAS payload in {path}")
    return payload


def pack_movie(payload):
    return WORD.pack(len(payload)) + zlib.compress(payload, 6)


def key(payload, index):
    return WORD.unpack_from(payload, index * FRAME.size + 4)[0]


def mutate(payload, edges, first, last, radius, rng):
    if edges and rng.random() < 0.7:
        edge = rng.choice(edges)
        other = min(last, max(first, edge + rng.choice((-1, 1)) * rng.randint(1, radius)))
        a, b = sorted((edge, other))
        direction = key(payload, edge if other < edge else edge - 1) & 15
    else:
        a = rng.randrange(first, last)
        b = min(last, a + rng.randint(1, radius))
        direction = rng.choice(DIRECTIONS)
    return (a, b, direction)


def apply_edit(payload, edit):
    result = bytearray(payload)
    a, b, direction = edit
    for i in range(a, b):
        # Preserve the exact delta bytes and all non-directional buttons.
        result[i * FRAME.size + 4] = (result[i * FRAME.size + 4] & 0xF0) | direction
    return bytes(result)


class Worker:
    def __init__(self, command, directory):
        self.path = directory / f"worker-{threading.get_ident()}.tas"
        self.process = subprocess.Popen(
            command, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, env={**os.environ, "RAYON_NUM_THREADS": "1"},
        )

    def batch(self, requests):
        self.process.stdin.write(json.dumps(requests, separators=(",", ":")) + "\n")
        self.process.stdin.flush()
        return [self.read() for _ in requests]

    def read(self):
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"worker exited with {self.process.poll()}")
        return json.loads(line)

    def replay(self, movie, **options):
        self.process.stdin.write(json.dumps({"movie": str(movie), **options}) + "\n")
        self.process.stdin.flush()
        return self.read()

    def close(self):
        self.process.stdin.close()
        self.process.wait()
        self.process.stdout.close()


def rank(result, category):
    if result.get("counter_stop") is None or (category == "hs" and result.get("score") is None):
        return None
    score = result["score"] if category == "hs" else 0
    return (score, -result["sr_ms"], -result["finish"])


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("category", choices=("hs", "sr"))
    ap.add_argument("seed", type=Path)
    ap.add_argument("output", type=Path)
    ap.add_argument("--start", type=int, required=True, help="first editable input, zero based")
    ap.add_argument("--end", type=int, help="exclusive upper bound, defaults to seed finish")
    ap.add_argument("--rounds", type=int, default=10)
    ap.add_argument("--batch", type=int, default=512)
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    ap.add_argument("--limit", type=int, help="maximum inputs per branch, including the prefix")
    ap.add_argument("--radius", type=int, default=32, help="maximum edit length in frames")
    ap.add_argument("--random-seed", type=int, default=1)
    ap.add_argument("--instant-extra-rewards", action="store_true")
    args = ap.parse_args()
    if min(args.rounds, args.batch, args.jobs, args.radius) <= 0:
        ap.error("rounds, batch, jobs and radius must be positive")
    seed, output = args.seed.resolve(), args.output.resolve()
    if output.exists() or seed == output:
        ap.error("choose a new output path to preserve existing recordings")
    subprocess.run(
        ["cargo", "build", "--release", "-p", "ballance-tas", "--example", "search_replay",
         "--example", "branch_probe"],
        cwd=ROOT, check=True,
    )
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    examples = (ROOT / target / "release/examples").resolve()
    flags = ["--instant-extra-rewards"] if args.instant_extra_rewards else []
    rng = random.Random(args.random_seed)
    best = unpack_movie(seed)
    fixed_delta = struct.pack("<f", 1000 / 264)
    if any(best[i:i + 4] != fixed_delta for i in range(0, len(best), FRAME.size)):
        ap.error("the Level_01 seed must use fixed 264 FPS")
    committed_edits = []
    workers = []
    local = threading.local()
    with TemporaryDirectory() as temp:
        directory = Path(temp)
        verifier = Worker([examples / "search_replay", "rules", *flags], directory)

        def evaluate(block):
            if not hasattr(local, "worker"):
                worker = Worker([examples / "branch_probe", seed, str(args.start), *flags], directory)
                workers.append(worker)
                if worker.process.stdout.readline().strip() != "READY":
                    raise RuntimeError("branch worker failed during prefix replay")
                local.worker = worker
            return local.worker.batch([{"ranges": [*committed_edits, edit], "limit": args.limit}
                                       for edit in block])

        try:
            baseline = verifier.replay(seed)
            best_rank = rank(baseline, args.category)
            if best_rank is None:
                ap.error(f"seed did not finish: {baseline}")
            last = min(args.end if args.end is not None else baseline["finish"] + 1,
                       len(best) // FRAME.size)
            if not 0 <= args.start < last:
                ap.error("the editable interval must contain at least one input")
            if args.limit is not None and not last <= args.limit <= len(best) // FRAME.size:
                ap.error("branch limit must include the editable interval and fit in the recording")
            print(json.dumps({"baseline": baseline, "jobs": args.jobs}), flush=True)
            with ThreadPoolExecutor(args.jobs) as pool:
                for index in range(args.rounds):
                    edges = [i for i in range(max(1, args.start), last)
                             if (key(best, i) & 15) != (key(best, i - 1) & 15)]
                    edits = dict.fromkeys(mutate(best, edges, args.start, last, args.radius, rng)
                                          for _ in range(args.batch))
                    edits = [edit for edit in edits if any(
                        (key(best, i) & 15) != edit[2] for i in range(edit[0], edit[1]))]
                    block_size = max(1, min(12, (len(edits) + 2 * args.jobs - 1) // (2 * args.jobs)))
                    blocks = [edits[i:i + block_size] for i in range(0, len(edits), block_size)]
                    start_time = time.monotonic()
                    results = [r for group in pool.map(evaluate, blocks) for r in group]
                    elapsed = time.monotonic() - start_time
                    failures = [r["error"] for r in results if "error" in r]
                    steps = sum(r.get("steps", 0) for r in results)
                    print(json.dumps({"round": index, "candidates": len(edits), "errors": len(failures),
                                      "steps": steps, "seconds": elapsed,
                                      "frames_per_second": round(steps / elapsed)}), flush=True)
                    if failures and len(failures) == len(results):
                        raise RuntimeError(f"every branch failed: {failures[0]}")
                    winners = [(value, edit, r) for edit, r in zip(edits, results)
                               if (value := rank(r, args.category)) is not None and value > best_rank]
                    if not winners:
                        continue
                    winner_rank, edit, result = max(winners, key=lambda entry: entry[0])
                    candidate = apply_edit(best, edit)
                    verifier.path.write_bytes(pack_movie(candidate))
                    verified = verifier.replay(verifier.path)
                    if any(verified.get(k) != result[k] for k in
                           ("finish", "score", "sr_ms", "energy", "lives")):
                        raise RuntimeError("prefix branch differs from independent full replay")
                    output.parent.mkdir(parents=True, exist_ok=True)
                    with NamedTemporaryFile(dir=output.parent, delete=False) as saved:
                        saved.write(verifier.path.read_bytes())
                    Path(saved.name).replace(output)
                    best, best_rank = candidate, winner_rank
                    committed_edits.append(edit)
                    print(json.dumps({"round": index, "best": verified, "edit": edit}), flush=True)
        finally:
            verifier.close()
            for worker in workers:
                worker.close()

if __name__ == "__main__":
    main()
