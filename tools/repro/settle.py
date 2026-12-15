"""Report the score at PreEndLevel. Only extend recordings that already reached the goal."""
import argparse
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import zlib

import psutil

ROOT = Path(__file__).resolve().parent


def play(movie, n, level, trace, assets, binary):
    subprocess.run([binary, movie, trace, str(n), str(level)], cwd=assets, check=True,
                   timeout=300, env=dict(os.environ, RAYON_NUM_THREADS="1"))
    result = dict(finish=None, counter_stop=None, pre_end=None, game_over=None, score=None)
    with trace.open(encoding="utf-8", newline="") as f:
        for i, row in enumerate(csv.DictReader(f)):
            if int(row["frame"]) != i:
                raise ValueError("Non-contiguous replay")
            for event in row["events"].split("|"):
                if event == "OnLevelFinish" and result["finish"] is None:
                    result["finish"] = i
                    result["finish_sr_ms"] = float(row["sr_ms"])
                elif event == "OnCounterInactive" and result["finish"] is not None:
                    if result["counter_stop"] is None:
                        result["counter_stop"] = i
                elif event == "OnPreEndLevel" and result["counter_stop"] is not None:
                    result.update(pre_end=i, score=int(row["hs"]) + level * 100)
                elif event == "OnGameOver":
                    result["game_over"] = i
    if i != n - 1 and result["pre_end"] is None and result["game_over"] is None:
        raise ValueError("Trace stopped before the last input")
    result.update(last=i, energy=int(row["energy"]), lives=int(row["lives"]), sr_ms=float(row["sr_ms"]))
    return result


def evaluate(movie, level, assets, binary, extend=True):
    if not 1 <= level <= 13:
        raise ValueError("Level must be in 1..13")
    data = movie.read_bytes()
    size, = struct.unpack_from("<I", data)
    if not size or size % 8 or size > 64 * 1024 * 1024:
        raise ValueError("Expected between 1 and 8,388,608 TAS inputs")
    decoder = zlib.decompressobj()
    raw = decoder.decompress(data[4:], size + 1)
    if len(raw) != size or not decoder.eof:
        raise ValueError("Incorrect TAS size")
    n = size // 8
    report = dict(level=level, frames=n, sha256=hashlib.sha256(data).hexdigest())
    with tempfile.TemporaryDirectory(prefix="ballance-settle-") as tmp:
        base = Path(tmp)
        source = base / "input.tas"
        source.write_bytes(data)
        first = base / "original.csv"
        result = play(source, n, level, first, assets, binary)
        report["recorded"] = result
        if not extend or result["finish"] is None or result["pre_end"] is not None or result["game_over"] is not None:
            return report
        dt, = struct.unpack_from("<f", raw, size - 8)
        if not 3.0 <= dt <= 12.0:
            dt = 1000.0 / 240
        extra = min(8_388_608 - n, math.ceil(25_000 / dt))
        if extra <= 0:
            return report
        payload = raw + struct.pack("<fI", dt, 0) * extra
        extended = base / "temporary-tail.tas"
        extended.write_bytes(struct.pack("<I", len(payload)) + zlib.compress(payload))
        second = base / "tail.csv"
        completed = play(extended, n + extra, level, second, assets, binary)
        with first.open("rb") as original, second.open("rb") as other:
            if any(line != other.readline() for line in original):
                raise ValueError("Neutral tail changed the original prefix")
        end = completed["pre_end"]
        report.update(with_neutral_tail=completed,
                      neutral_frames_needed=end + 1 - n if end is not None else None,
                      neutral_dt_ms=struct.unpack("<f", struct.pack("<f", dt))[0])
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("movie", type=Path)
    parser.add_argument("--level", type=int, default=13)
    parser.add_argument("--cpu", type=int, default=psutil.Process().cpu_affinity()[0])
    parser.add_argument("--assets", type=Path, default=ROOT.parents[1])
    parser.add_argument("--binary", type=Path, default=ROOT.parents[1] / "target/fast/score_trace.exe")
    parser.add_argument("--recorded-only", action="store_true", help="Do not try a temporary neutral tail")
    a = parser.parse_args()
    psutil.Process().cpu_affinity([a.cpu])
    result = evaluate(a.movie.resolve(strict=True), a.level, a.assets.resolve(strict=True),
                      a.binary.resolve(strict=True), not a.recorded_only)
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
