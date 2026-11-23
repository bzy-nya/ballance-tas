#!/usr/bin/env python3
"""Search a fixed HS01 segment inside successively wider reference-trajectory bounds."""
import argparse
from contextlib import ExitStack, contextmanager
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import struct
from tempfile import TemporaryDirectory
import time

from level01 import DIRECTIONS, FRAME, ROOT, Worker, key, pack_movie, unpack_movie
from segments import Branches, EXAMPLES


def compact(obj):
    return json.dumps(obj, separators=(",", ":"), allow_nan=False)


def digest(data):
    return hashlib.sha256(data).hexdigest()


PROGRAMS = ("branch_probe", "search_replay")


def environment(examples, include_guest=True):
    assets = ROOT / "assets/runtime"
    files = [*(examples / name for name in PROGRAMS),
             assets / "Level_01.pack", assets / "Level_01.rules.json", *sorted(assets.glob("Shared_*.pack"))]
    result = {p.name: digest(p.read_bytes()) for p in files}
    if include_guest:
        guest = hashlib.sha256()
        for p in sorted((ROOT / "assets").rglob("*")):
            if p.suffix.lower() in {".tdb", ".avi", ".wav", ".bmp", ".tga", ".txt"} and p.is_file():
                guest.update(str(p.relative_to(ROOT / "assets")).encode() + b"\0")
                guest.update(hashlib.sha256(p.read_bytes()).digest())
        result["guest_files"] = guest.hexdigest()
    return result


def pin_runtime(archive_path, manifest, source=EXAMPLES):
    key = digest(b"".join(bytes.fromhex(manifest[name]) for name in PROGRAMS))
    pinned = archive_path.parent / ".runtime" / key
    pinned.mkdir(parents=True, exist_ok=True)
    for name in PROGRAMS:
        dest = pinned / name
        if not dest.exists():
            with TemporaryDirectory(dir=pinned) as working:
                candidate = Path(working) / name
                shutil.copy2(source / name, candidate)
                if digest(candidate.read_bytes()) != manifest[name]:
                    raise ValueError(f"{name} changed while saving the search runtime")
                try:
                    os.link(candidate, dest)
                except FileExistsError:
                    pass
    return pinned


def fixed_movie(path):
    movie = unpack_movie(path)
    delta = struct.pack("<f", 1000 / 264)
    if not movie or any(movie[i:i + 4] != delta for i in range(0, len(movie), FRAME.size)):
        raise ValueError(f"{path} must be a fixed 264 FPS recording")
    return movie


def directions(movie):
    return bytes(value & 15 for value in movie[4::FRAME.size])


def ranges(keys, base, start):
    result = []
    for i, value in enumerate(keys, start):
        if value == base[i]:
            continue
        if result and result[-1][1] == i and result[-1][2] == value:
            result[-1][1] += 1
        else:
            result.append([i, i + 1, value])
    return result


def variants(base, reference, phase, guides, first, middle):
    # Include both the seed's steering and the reference at this branch's progress.
    start = round(phase) + 1
    yield base
    aligned = reference[start:start + len(base)]
    if len(aligned) == len(base):
        yield aligned
    for guide in guides:
        for j in {first, start, max(0, start - 2), start + 2}:
            action = guide[j:j + len(base)]
            if len(action) == len(base):
                yield action
    for length in sorted({min(2, len(base)), max(1, len(base) // 3), len(base)}):
        starts = {0, len(base) - length}
        if middle:
            starts.add((len(base) - length) // 2)
        for begin in sorted(starts):
            for direction in (0, *DIRECTIONS):
                yield base[:begin] + bytes([direction]) * length + base[begin + length:]


def receipt(row):
    return {k: row[k] for k in ("ball", "sector", "energy", "lives", "sr_ms", "witness")}


def probe_once(directory, movie, prefix, *, examples=EXAMPLES, **options):
    worker = Worker([examples / "branch_probe", movie, str(prefix)], directory)
    try:
        if worker.process.stdout.readline().strip() != "READY":
            raise RuntimeError("could not initialize ballance-runtime")
        result, = worker.batch([{"ranges": [], "pose": True, **options}])
        if "error" in result:
            raise RuntimeError(result["error"])
        return result
    finally:
        worker.close()


def mix(a, b, u):
    return [x + (y - x) * u for x, y in zip(a, b)]


class Reference:
    """Project onto a local, ordered polyline. All progress values are raw input indices."""
    def __init__(self, trace, config):
        self.c = config
        self.first = trace[0][0]
        self.last = trace[-1][0]
        if [r[0] for r in trace] != list(range(self.first, self.last + 1)):
            raise ValueError("incomplete reference trace")
        self.rows = trace
        self.segments = {}
        for left, right in zip(trace, trace[1:]):
            a, b = left[1], right[1]
            if not a or not b or (left[2], left[5]) != (right[2], right[5]):
                continue
            p = a["position"]
            dx, dy, dz = (y - x for x, y in zip(p, b["position"]))
            length2 = dx * dx + dy * dy + dz * dz
            self.segments[left[0]] = (p, dx, dy, dz, length2)

    def align(self, row, previous, *, root=False):
        t, ball, sector, energy, lives, kind = row
        if ball is None:
            return None
        c = self.c
        expected = t + c["offset"] if root else previous + 1
        low = max(self.first, t + c["offset"] - c["phase_band"])
        high = min(self.last, t + c["offset"] + c["phase_band"])
        if not root:
            low = max(low, previous)
            high = min(high, previous + c["phase_step"])
        if low > high:
            return None
        x, y, z = ball["position"]
        best = None
        for i in range(max(self.first, math.ceil(low) - 1), min(math.floor(high), self.last - 1) + 1):
            segment = self.segments.get(i)
            if segment is None:
                continue
            p, dx, dy, dz, length2 = segment
            a, b = self.rows[i - self.first:i - self.first + 2]
            if sector != a[2] or kind != a[5]:
                continue
            fraction = (((x-p[0])*dx + (y-p[1])*dy + (z-p[2])*dz) / length2
                        if length2 else expected - i)
            lo, hi = max(low, i), min(high, i+1)
            if c.get("discrete_rewards"):
                # The known payout belongs to the right endpoint, not to the
                # open interval before it. A branch can wait on its own side
                # of that boundary until the real reward arrives.
                if lives != b[4] or energy < b[3] - c["energy_slack"]:
                    hi = min(hi, math.nextafter(float(i+1), float(i)))
                if lives != a[4] or energy < a[3] - c["energy_slack"]:
                    lo = max(lo, i+1)
                if lo > hi:
                    continue
                phase = min(hi, max(lo, i + fraction))
                u = phase - i
            else:
                u = min(1, high-i, max(0, low-i, fraction))
                phase = i + u
                inventory = b if u == 1 else a
                if lives != inventory[4] or energy < inventory[3] - c["energy_slack"]:
                    continue
            distance2 = (x-p[0]-u*dx)**2 + (y-p[1]-u*dy)**2 + (z-p[2]-u*dz)**2
            # Select the closest geometric projection. Velocity and continuity
            # resolve near ties at rebounds, crossings and duplicated physics poses.
            velocity = mix(a[1]["velocity"], b[1]["velocity"], u)
            dv = math.dist(ball["velocity"], velocity)
            cost = distance2 + (.035 * dv)**2 + (.004 * (phase-expected))**2
            if best is None or cost < best[0]:
                best = (cost, phase, distance2, dv, a[1], b[1], u)
        if best is None:
            return None
        _, phase, distance2, dv, a, b, u = best
        spin = ball["angular_velocity"]
        if spin is None or a["angular_velocity"] is None or b["angular_velocity"] is None:
            if spin != a["angular_velocity"] or spin != b["angular_velocity"]:
                return None
            dw = 0.0
        else:
            dw = math.dist(spin, mix(a["angular_velocity"], b["angular_velocity"], u))
        error = max(math.sqrt(distance2) / c["position"], dv / c["velocity"], dw / c["spin"])
        return phase, error

    def follow(self, trace, phase, peak):
        for row in trace:
            state = self.align(row, phase)
            if state is None:
                return None
            phase, error = state
            peak = max(peak, error)
            if peak > self.c["widths"][-1]:
                return None
        return phase, peak, error


SCHEMA = """
CREATE TABLE archive(config TEXT NOT NULL, seed BLOB NOT NULL, ref_keys BLOB NOT NULL,
                     reference_trace TEXT NOT NULL, manifest TEXT NOT NULL, round INTEGER NOT NULL);
CREATE TABLE nodes(id INTEGER PRIMARY KEY, parent INTEGER REFERENCES nodes(id), t INTEGER NOT NULL,
                   edit BLOB NOT NULL, hash BLOB UNIQUE NOT NULL, phase REAL NOT NULL,
                   peak REAL NOT NULL, priority REAL NOT NULL, receipt TEXT NOT NULL, status TEXT NOT NULL);
CREATE INDEX frontier ON nodes(status, priority, t DESC, id);
CREATE INDEX envelopes ON nodes(status, peak);
CREATE TABLE guides(keys BLOB PRIMARY KEY);
CREATE TABLE cells(node INTEGER PRIMARY KEY, label TEXT NOT NULL);
CREATE INDEX cell_members ON cells(label);
CREATE TABLE visits(label TEXT PRIMARY KEY, times INTEGER NOT NULL);
CREATE TABLE rounds(round INTEGER PRIMARY KEY, expanded INTEGER DEFAULT 0, trials INTEGER DEFAULT 0,
                    steps INTEGER DEFAULT 0, seconds REAL DEFAULT 0);
CREATE TABLE checks(node INTEGER PRIMARY KEY REFERENCES nodes(id), result TEXT NOT NULL);
"""


def state_path(db, node):
    # Reverse parent links only; no inexact merging of similar ball poses.
    chunks = []
    while node["parent"] is not None:
        chunks.append(node["edit"])
        node = db.execute("SELECT * FROM nodes WHERE id=?", (node["parent"],)).fetchone()
    return b"".join(reversed(chunks))


def materialize(movie, start, edits):
    data = bytearray(movie)
    for i, value in enumerate(edits, start):
        ix = FRAME.size * i + 4
        data[ix] = data[ix] & 0xf0 | value
    return pack_movie(data)


def parse_gate(spec):
    name, value = spec.split("=")
    if name not in ("x", "y", "z") or not math.isfinite(float(value)):
        raise ValueError("gate must be x=VALUE, y=VALUE or z=VALUE")
    return {"axis": "xyz".index(name), "value": float(value)}


def init(args):
    seed = fixed_movie(args.seed)
    ref = fixed_movie(args.reference)
    start, target = args.start, args.target_input
    widths = [float(v) for v in args.widths.split(",")]
    if not widths or widths != sorted(set(widths)) or not all(math.isfinite(w) and w > 0 for w in widths):
        raise ValueError("widths must be finite, positive and strictly increasing")
    first = max(0, start - 1 + args.offset - args.phase_band)
    if not (1 <= start <= len(seed) // FRAME.size and first < target < len(ref) // FRAME.size
            and start <= target - args.gain):
        raise ValueError("invalid root, reference target or required gain")
    if min(args.block, args.phase_band, args.phase_step) < 1 or min(args.per_width, args.gain, args.energy_slack) < 0:
        raise ValueError("invalid search limits")
    if not all(math.isfinite(v) and v > 0 for v in (args.position, args.velocity, args.spin, args.weight)):
        raise ValueError("distance scales and heuristic weight must be finite and positive")
    # Partial recordings may supply the prefix. A fixed index shift extends them
    # from the reference, retaining every delta, pause bit and reward-handling input.
    if len(seed) < len(ref) and len(seed) // FRAME.size <= target:
        join = len(seed) // FRAME.size + args.offset
        if not 0 <= join < len(ref) // FRAME.size:
            raise ValueError("reference suffix lies outside the recording")
        base = seed + ref[FRAME.size * join:]
    else:
        base = seed
    if len(base) // FRAME.size <= target:
        raise ValueError("seed needs inputs through the target")
    cfg = {k: getattr(args, k) for k in ("start", "offset", "phase_band", "phase_step", "gain", "block",
           "per_width", "position", "velocity", "spin", "weight", "energy_slack", "min_score")}
    cfg.update(version=1, target=target, widths=widths, gate=parse_gate(args.gate) if args.gate else None,
               bodies=args.body or [], seed_sha256=digest(seed), reference_sha256=digest(ref),
               diversity=args.diversity, rollouts=True, forecast=args.forecast, lookahead=args.lookahead,
               merge_tail=True, middle_pulse=True, discrete_rewards=True, rank_phase=args.rank_phase)
    if args.lookahead < 0:
        raise ValueError("lookahead must be nonnegative")
    if not math.isfinite(args.diversity) or args.diversity < 0:
        raise ValueError("diversity cost must be finite and nonnegative")
    guides = [fixed_movie(p) for p in args.guide or []]
    cfg["guide_sha256"] = [digest(guide) for guide in guides]
    manifest = environment(EXAMPLES)
    with TemporaryDirectory() as temp:
        directory = Path(temp)
        ref_row = probe_once(directory, args.reference.resolve(), first, limit=target+1, trace_from=first,
                             stop_at_finish=True)
        trace = ref_row["trace"]
        if not trace or trace[-1][0] != target or not trace[-1][1]:
            raise ValueError("reference did not reach target with a visible ball")
        if cfg["gate"]:
            gate = cfg["gate"]
            axis, value = gate["axis"], gate["value"]
            gate["sign"] = 1 if trace[-2][1]["position"][axis] < value else -1
            if any((r[1]["position"][axis]-value)*gate["sign"] >= 0 for r in trace[:-1] if r[1]) or (
                (trace[-1][1]["position"][axis]-value)*gate["sign"] < 0):
                raise ValueError("target must be the first reference crossing of this gate in the window")
        elif ref_row["finish"] != target:
            raise ValueError("target must equal the reference OnLevelFinish input")
        if cfg["gate"] and cfg["min_score"] is not None:
            raise ValueError("minimum settled score applies to a finish search")
        fp = directory / "seed.tas"
        fp.write_bytes(pack_movie(base))
        origin = probe_once(directory, fp, start-1, limit=start, trace_from=start-1,
                            witness=True, witness_bodies=cfg["bodies"])
        if cfg["gate"]:
            g = cfg["gate"]
            if (origin["ball"]["position"][g["axis"]] - g["value"]) * g["sign"] >= 0:
                raise ValueError("seed root already crossed target")
        alignment = Reference(trace, cfg).align(origin["trace"][-1], None, root=True)
        if alignment is None or alignment[1] > widths[-1]:
            raise ValueError(f"root is outside the reference corridor: {alignment}")
    args.db.parent.mkdir(parents=True, exist_ok=True)
    pin_runtime(args.db, manifest)
    # Publish a complete archive without overwriting an existing run.
    with TemporaryDirectory(dir=args.db.parent) as temporary:
        path = Path(temporary) / "archive.sqlite"
        db = sqlite3.connect(path)
        try:
            db.executescript(SCHEMA)
            db.execute("INSERT INTO archive VALUES(?,?,?,?,?,0)",
                       (compact(cfg), pack_movie(base), directions(ref), compact(trace), compact(manifest)))
            phase, peak = alignment
            db.execute("INSERT INTO nodes VALUES(NULL,NULL,?,?,?,?,?,?,?,?)",
                       (start-1, b"", hashlib.sha256(base[:start*FRAME.size]).digest(),
                        phase, peak, 0, compact(receipt(origin)), "open"))
            db.executemany("INSERT INTO rounds(round) VALUES(?)", ((i,) for i in range(len(widths))))
            db.executemany("INSERT OR IGNORE INTO guides VALUES(?)", ((directions(guide),) for guide in guides))
            db.commit()
        finally:
            db.close()
        os.link(path, args.db)
    print(compact({"root_input": start-1, "reference_phase": phase, "root_error": peak,
                   "target_input": target, "deadline": target - args.gain, "widths": widths}))


def archive(path, *, verify=True):
    db = sqlite3.connect(path.resolve().as_uri() + "?mode=rw", uri=True)
    db.row_factory = sqlite3.Row
    header = db.execute("SELECT * FROM archive").fetchone()
    cfg = json.loads(header["config"])
    examples = EXAMPLES
    if verify:
        manifest = json.loads(header["manifest"])
        examples = pin_runtime(path, manifest)
    if cfg["version"] != 1 or (verify and environment(examples, "guest_files" in manifest) != manifest):
        db.close()
        raise ValueError("archive version, runtime binaries or Level_01 assets differ")
    return db, header, cfg, examples


@contextmanager
def writer(db_path):
    with db_path.with_suffix(db_path.suffix + ".lock").open("a+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def siblings(branches, parent, edits, requests):
    def group(item):
        i, worker = item
        trials = requests[i::len(branches.workers)]
        if not trials:
            return []
        worker.process.stdin.write(compact({"prefix": parent, "ranges": edits, "siblings": trials}) + "\n")
        worker.process.stdin.flush()
        return [worker.read() for _ in trials]
    groups = list(branches.pool.map(group, enumerate(branches.workers)))
    return [groups[i % len(groups)][i // len(groups)] for i in range(len(requests))]


def replay(directory, movie, *, examples=EXAMPLES, **options):
    worker = Worker([examples / "search_replay", "rules"], directory)
    try:
        out = worker.replay(movie, **options)
        if "error" in out:
            raise RuntimeError(out["error"])
        return out
    finally:
        worker.close()


def cell(t, row):
    ball = row["ball"]
    if ball is None:
        return compact([t, None])
    parts = [round(z * k) for field, k in (("position", 12), ("velocity", 3), ("angular_velocity", 1))
             for z in ball[field] or ()]
    contacts = sorted({(p[0], p[1]) for p in row["witness"]["contacts"]})
    return compact([t, row["energy"], row["lives"], row["sector"], parts, contacts])


def verify_node(db, header, cfg, node, directory, examples, *, full=False):
    path = directory / "restored.tas"
    movie = path_from_blob(directory, header["seed"])
    path.write_bytes(materialize(movie, cfg["start"], state_path(db, node)))
    options = dict(limit=node["t"] + 1, witness=True, witness_bodies=cfg["bodies"], stop_at_finish=True,
                   trace_from=max(0, node["t"] - 1))
    cold = probe_once(directory, path, 0, examples=examples, **options)
    if receipt(cold) != json.loads(node["receipt"]):
        raise RuntimeError(f"cold restore of node {node['id']} disagrees with its saved physics witness")
    # A fresh independent rules replay checks the same input boundary and, at
    # the finish, waits for the score settlement callback.
    at = replay(directory, path, examples=examples, limit=node["t"]+1, pose=True)
    for field in ("ball", "sector", "energy", "lives", "sr_ms"):
        if at[field] != cold[field]:
            raise RuntimeError(f"independent replay differs in {field}")
    result = {"node": node["id"], "input": node["t"], "reference_phase": node["phase"],
              "peak_error": node["peak"], "energy": at["energy"], "lives": at["lives"],
              "physics_witness_matches": True}
    if cfg["gate"] and node["status"] in ("terminal", "solved"):
        gate = cfg["gate"]
        a, b = [(r[1]["position"][gate["axis"]] - gate["value"]) * gate["sign"] for r in cold["trace"]]
        if not a < 0 <= b:
            raise RuntimeError("cold replay did not cross the gate on the saved input")
        result["gate_input"] = node["t"]
    if full:
        result["full"] = replay(directory, path, examples=examples)
    return result


def path_from_blob(directory, blob):
    path = directory / "root.tas"
    if not path.exists():
        path.write_bytes(blob)
    return unpack_movie(path)


def checkout(db, header, cfg, node, output, directory, examples):
    if node["status"] not in ("open", "expanded"):
        raise ValueError("choose an intermediate node with inputs left to search")
    checked = verify_node(db, header, cfg, node, directory, examples)
    base = path_from_blob(directory, header["seed"])
    movie = materialize(base, cfg["start"], state_path(db, node))
    cfg = {**cfg, "start": node["t"] + 1,
           "checkout": {"parent_hash": bytes(node["hash"]).hex(), "input": node["t"]}}
    output.parent.mkdir(parents=True, exist_ok=True)
    pin_runtime(output, json.loads(header["manifest"]), examples)
    with TemporaryDirectory(dir=output.parent) as temporary:
        path = Path(temporary) / "checkout.sqlite"
        new = sqlite3.connect(path)
        try:
            new.executescript(SCHEMA)
            new.execute("INSERT INTO archive VALUES(?,?,?,?,?,0)",
                        (compact(cfg), movie, header["ref_keys"], header["reference_trace"], header["manifest"]))
            new.execute("INSERT INTO nodes VALUES(NULL,NULL,?,?,?,?,?,?,?,?)",
                        (node["t"], b"", node["hash"], node["phase"], node["peak"], 0, node["receipt"], "open"))
            new.executemany("INSERT INTO rounds(round) VALUES(?)", ((i,) for i in range(len(cfg["widths"]))))
            if cfg.get("guide_sha256"):
                new.executemany("INSERT INTO guides VALUES(?)", db.execute("SELECT keys FROM guides ORDER BY rowid"))
            new.commit()
        finally:
            new.close()
        os.link(path, output)
    return checked


def run(args):
    if args.jobs < 1 or args.nodes < 1:
        raise ValueError("jobs and node budget must be positive")
    with writer(args.db), ExitStack() as stack:
        db, header, c, examples = archive(args.db)
        stack.callback(db.close)
        directory = Path(stack.enter_context(TemporaryDirectory()))
        base = directions(path_from_blob(directory, header["seed"]))
        ref = Reference(json.loads(header["reference_trace"]), c)
        branches = Branches(stack, args.jobs, directory / "root.tas", directory,
                            prefix=c["start"], instant=False, executable=examples / "branch_probe")
        root = db.execute("SELECT receipt FROM nodes WHERE parent IS NULL").fetchone()
        restored, = branches.batch([{"ranges": [], "limit": c["start"], "pose": True, "witness": True,
                                     "witness_bodies": c["bodies"]}])
        if receipt(restored) != json.loads(root["receipt"]):
            raise RuntimeError("runtime state at the restored search root differs from its witness")
        guides = [r[0] for r in db.execute("SELECT keys FROM guides ORDER BY rowid")] if c.get("guide_sha256") else []
        diversity = c.get("diversity", 0)
        rounds = c["widths"]
        round_no = header["round"]
        deadline = c["target"] - c["gain"]
        target = ref.rows[-1]
        completed = 0
        while True:
            width = rounds[round_no]
            choice = db.execute("SELECT * FROM nodes WHERE status IN ('terminal','solved') AND peak<=? "
                                "ORDER BY t, priority, id LIMIT 1", (width,)).fetchone()
            if choice:
                if choice["status"] == "solved":
                    print(db.execute("SELECT result FROM checks WHERE node=?", (choice["id"],)).fetchone()[0])
                    break
                result = verify_node(db, header, c, choice, directory, examples, full=c["gate"] is None)
                success = True
                if c["gate"] is None:
                    full = result["full"]
                    success = (full["finish"] == choice["t"] and full["counter_stop"] is not None
                               and full["score"] is not None and full["score"] >= (c["min_score"] or 0))
                with db:
                    db.execute("INSERT INTO checks VALUES(?,?)", (choice["id"], compact(result)))
                    db.execute("UPDATE nodes SET status=? WHERE id=?", ("solved" if success else "rejected", choice["id"]))
                print(compact({"qualified": success, "width": width, **result}), flush=True)
                if success:
                    break
                continue
            if completed == args.nodes:
                break
            parent = db.execute("SELECT * FROM nodes WHERE status='open' AND peak<=? "
                                "ORDER BY priority,t DESC,id LIMIT 1", (width,)).fetchone()
            nexp = db.execute("SELECT expanded FROM rounds WHERE round=?", (round_no,)).fetchone()[0]
            budget = c["per_width"] and nexp >= c["per_width"] and round_no + 1 < len(rounds)
            if parent is None or budget:
                if round_no + 1 == len(rounds):
                    print(compact({"frontier_exhausted": True, "width": width}), flush=True)
                    break
                round_no += 1
                with db:
                    db.execute("UPDATE archive SET round=?", (round_no,))
                print(compact({"width": rounds[round_no], "reason": "round_budget" if budget else "frontier_exhausted"}), flush=True)
                continue
            begin = time.monotonic()
            first = parent["t"] + 1
            end = min(first + c["block"], deadline+1)
            if c.get("merge_tail") and deadline + 1 - end <= c["block"] // 2:
                end = deadline + 1
            actions = list(variants(base[first:end], header["ref_keys"], parent["phase"], guides, first,
                                    c.get("middle_pulse", False)))
            continuations = {}
            if c.get("rollouts") and end <= deadline:
                # Try full suffixes as additional edges to the same fixed target.
                length = deadline + 1 - first
                actions.append(base[first:deadline+1])
                for donor in (header["ref_keys"], *guides):
                    for i in {first, round(parent["phase"]) + 1}:
                        if 0 <= i <= len(donor)-length:
                            actions.append(donor[i:i+length])
                if c.get("forecast") or c.get("lookahead"):
                    horizon = deadline + 1 if c.get("forecast") else min(deadline+1, end + c["lookahead"])
                    for action in list(dict.fromkeys(actions)):
                        if len(action) == end - first:
                            continuations[action] = action + base[end:horizon]
                    actions.extend(continuations.values())
            actions = list(dict.fromkeys(actions))
            options = {"trace_from": first, "pose": True, "witness": True,
                       "witness_bodies": c["bodies"], "stop_at_finish": True, "stop_at_gate": c["gate"]}
            queries = [dict(options, limit=first + len(action), ranges=ranges(action, base, first)) for action in actions]
            if first == c["start"]:
                rows = branches.batch(queries)
            else:
                shared = ranges(state_path(db, parent), base, c["start"])
                rows = siblings(branches, first, shared, queries)
            accepted = []
            labels = []
            measurements = {}
            simulated_until = {}
            for action, row in zip(actions, rows):
                if "error" in row:
                    raise RuntimeError(row["error"])
                trace = row["trace"]
                if not trace:
                    raise RuntimeError("missing branch measurements")
                measurements[action] = ref.follow(trace, parent["phase"], parent["peak"])
                simulated_until[action] = trace[-1][0]
            for action, row in zip(actions, rows):
                trace = row["trace"]
                aligned = measurements[action]
                if aligned is None:
                    continue
                t, phase = trace[-1][0], aligned[0]
                peak, error = aligned[1:]
                reached = row.get("gate") is not None if c["gate"] else row["finish"] is not None
                status = "open"
                if reached:
                    if (row["energy"] < target[3] or row["lives"] != target[4]
                            or row["sector"] != target[2] or row["witness"]["kind"] != target[5]):
                        continue
                    status = "terminal"
                elif t == deadline or row["finish"] is not None or t+1 != first + len(action):
                    status = "leaf"
                edit = action[:t+1-first]
                ident = hashlib.sha256(parent["hash"] + edit).digest()
                g = t - (c["start"] - 1)
                clock_order = c.get("rank_phase") == "clock"
                h = max(0, c["target"] - (t if clock_order else phase))
                priority = g + c["weight"]*h + error
                if action in continuations:
                    extension = continuations[action]
                    prediction = measurements[extension]
                    at = simulated_until[extension]
                    delay = (c["phase_band"] if prediction is None else
                             c["target"] - (at if clock_order else prediction[0]) - (deadline - at))
                    priority += 2 * max(0, delay)
                if diversity and status == "open":
                    label = cell(t, row)
                    count = db.execute("SELECT times FROM visits WHERE label=?", (label,)).fetchone()
                    priority += diversity * (count[0] if count else 0)
                    labels.append((label, ident))
                accepted.append((parent["id"], t, edit, ident, phase, peak, priority, compact(receipt(row)), status))
            elapsed = time.monotonic() - begin
            steps = sum(row["steps"] for row in rows)
            # A stopped process retries the entire unfinished parent on restart.
            with db:
                db.executemany("INSERT INTO nodes(parent,t,edit,hash,phase,peak,priority,receipt,status) "
                               "VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(hash) DO NOTHING", accepted)
                if diversity:
                    db.executemany("INSERT OR IGNORE INTO cells(node,label) SELECT id,? FROM nodes WHERE hash=?", labels)
                    label = db.execute("SELECT label FROM cells WHERE node=?", (parent["id"],)).fetchone()
                    if label:
                        db.execute("INSERT INTO visits VALUES(?,1) ON CONFLICT(label) DO UPDATE SET times=times+1", (label[0],))
                        db.execute("UPDATE nodes SET priority=priority+? WHERE status='open' AND id IN "
                                   "(SELECT node FROM cells WHERE label=?)", (diversity, label[0]))
                db.execute("UPDATE nodes SET status='expanded' WHERE id=?", (parent["id"],))
                db.execute("UPDATE rounds SET expanded=expanded+1,trials=trials+?,steps=steps+?,seconds=seconds+? "
                           "WHERE round=?", (len(rows), steps, elapsed, round_no))
            completed += 1
        print(compact(stats(db, c)), flush=True)


def stats(db, c):
    counts = dict(db.execute("SELECT status,count(*) FROM nodes GROUP BY status"))
    rounds = []
    for r in db.execute("SELECT * FROM rounds WHERE expanded>0"):
        rounds.append({"width": c["widths"][r["round"]], "parents": r["expanded"], "trials": r["trials"],
                       "frames": r["steps"], "edge_frames_per_s": round(r["steps"]/r["seconds"])})
    leaders = [dict(r) for r in db.execute("SELECT id,t AS input,round(phase,3) AS phase,round(peak,3) AS error,"
                                           "status FROM nodes WHERE status IN ('open','solved') "
                                           "ORDER BY (status='solved') DESC,phase DESC,priority,id LIMIT 3")]
    current = db.execute("SELECT round FROM archive").fetchone()[0]
    return {"root_input": c["start"]-1, "target_input": c["target"], "deadline": c["target"]-c["gain"],
            "current_width": c["widths"][current], "counts": counts, "rounds": rounds, "nodes": leaders}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    subs = p.add_subparsers(dest="command", required=True)
    ip = subs.add_parser("init")
    ip.add_argument("db", type=Path)
    ip.add_argument("seed", type=Path)
    ip.add_argument("reference", type=Path)
    ip.add_argument("--start", type=int, required=True, help="first editable input, zero based")
    ip.add_argument("--target-input", type=int, required=True, help="reference crossing or OnLevelFinish input")
    ip.add_argument("--gate", help="spatial target such as z=-480; omit to target OnLevelFinish")
    ip.add_argument("--min-score", type=int, help="require full normal score settlement on a finish search")
    ip.add_argument("--gain", type=int, default=1, help="minimum raw inputs to gain at the fixed target")
    ip.add_argument("--widths", default=".5,1,2,4")
    ip.add_argument("--per-width", type=int, default=0, help="parent budget before widening; 0 drains each frontier")
    ip.add_argument("--offset", type=int, default=0, help="approximate initial lead in reference inputs")
    ip.add_argument("--phase-band", type=int, default=48)
    ip.add_argument("--phase-step", type=int, default=5)
    ip.add_argument("--position", type=float, default=.5)
    ip.add_argument("--velocity", type=float, default=2)
    ip.add_argument("--spin", type=float, default=5)
    ip.add_argument("--energy-slack", type=int, default=1, help="fixed in-flight energy tolerance; zero slack at target")
    ip.add_argument("--weight", type=float, default=1.3)
    ip.add_argument("--rank-phase", choices=("interpolated", "clock"), default="interpolated",
                    help="use the raw input clock as a control experiment for queue ranking")
    ip.add_argument("--block", type=int, default=24)
    ip.add_argument("--body", type=int, action="append", help="moving body ID to include in the restore witness")
    ip.add_argument("--guide", type=Path, action="append", help="additional fixed 264 FPS movie providing steering actions")
    ip.add_argument("--diversity", type=float, default=6, help="priority penalty per prior expansion of a similar pose")
    preview = ip.add_mutually_exclusive_group()
    preview.add_argument("--forecast", action="store_true", help="preview the seed steering through the deadline")
    preview.add_argument("--lookahead", type=int, default=0, help="preview this many real inputs, then project again")
    rp = subs.add_parser("run")
    rp.add_argument("db", type=Path)
    rp.add_argument("--nodes", type=int, default=256, help="expand this many additional parents")
    rp.add_argument("--jobs", type=int, default=2)
    for sub in ("verify", "export", "checkout", "status"):
        parser = subs.add_parser(sub)
        parser.add_argument("db", type=Path)
        if sub != "status":
            parser.add_argument("node", type=int)
        if sub == "verify":
            parser.add_argument("--full", action="store_true")
        if sub in ("export", "checkout"):
            parser.add_argument("output", type=Path)
        if sub == "export":
            parser.add_argument("--prefix-only", action="store_true")
    args = p.parse_args()
    if args.command == "init":
        return init(args)
    if not args.db.is_file():
        p.error("search archive does not exist")
    if args.command == "run":
        return run(args)
    db, header, cfg, examples = archive(args.db, verify=args.command in ("verify", "checkout"))
    try:
        if args.command == "status":
            print(compact(stats(db, cfg)))
            return
        node = db.execute("SELECT * FROM nodes WHERE id=?", (args.node,)).fetchone()
        if node is None:
            p.error("unknown node")
        with TemporaryDirectory() as temp:
            directory = Path(temp)
            if args.command == "verify":
                print(compact(verify_node(db, header, cfg, node, directory, examples, full=args.full)))
            elif args.command == "checkout":
                print(compact(checkout(db, header, cfg, node, args.output, directory, examples)))
            else:
                movie = path_from_blob(directory, header["seed"])
                if args.prefix_only:
                    movie = movie[:(node["t"]+1)*FRAME.size]
                payload = materialize(movie, cfg["start"], state_path(db, node))
                with args.output.open("xb") as output:
                    output.write(payload)
    finally:
        db.close()


if __name__ == "__main__":
    main()
