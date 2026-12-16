"""Strict comparison of CK world transforms from a full native log and the two binary dumps."""
import argparse
import csv
import json
import math
from pathlib import Path
import struct

NAMES = ("ball", "cam_mf", "cam_pos", "cam_orient", "cam_orient_ref", "cam_target", "ingame_cam")
MAT = struct.Struct("<16f")


def compare(native, pose_file, camera_file, start, last):
    if start > last or start < 0:
        raise ValueError("Invalid frame interval")
    count = last + 1
    for path, matrices in ((pose_file, 1), (camera_file, 6)):
        if path.stat().st_size != count * matrices * MAT.size:
            raise ValueError(f"Unexpected length of {path}")
    report = {key: dict(samples=0, different=0, missing=0) for key in NAMES}
    with native.open(encoding="utf-8-sig", newline="") as f, pose_file.open("rb") as ball, camera_file.open("rb") as cameras:
        rows = csv.reader(f)
        header = next(rows)
        offsets = {}
        for name in NAMES:
            fields = [f"{name}_matrix_{i}{j}" for i in range(4) for j in range(4)]
            offset = header.index(fields[0])
            if header[offset:offset+16] != fields:
                raise ValueError(f"Expected a full native matrix for {name}")
            offsets[name] = offset
        index = header.index("tas_frame0")
        present = header.index("ball_present")
        ball.seek(start * MAT.size)
        cameras.seek(start * MAT.size * 6)
        for frame in range(count):
            row = next(rows, None)
            if row is None or int(row[index]) != frame:
                raise ValueError(f"Missing or discontinuous native frame {frame}")
            if frame < start:
                continue
            for name, offset in offsets.items():
                stream = ball if name == "ball" else cameras
                actual = MAT.unpack(stream.read(MAT.size))
                if name == "ball" and row[present] != "1":
                    continue
                expected = MAT.unpack(MAT.pack(*map(float, row[offset:offset+16])))
                record = report[name]
                if not all(map(math.isfinite, expected + actual)):
                    record["missing"] += 1
                    record.setdefault("first_missing", frame)
                    continue
                record["samples"] += 1
                if actual != expected:
                    record["different"] += 1
                    if "first" not in record:
                        k = next(k for k in range(16) if actual[k] != expected[k])
                        record["first"] = dict(frame=frame, row=k//4, column=k%4, native=expected[k], rust=actual[k])
                    record["last"] = frame
                    record["max_abs"] = max(record.get("max_abs", 0), max(abs(x-y) for x, y in zip(actual, expected)))
    return report


def matches(report):
    return all(r["samples"] and not r["different"] and not r["missing"] for r in report.values())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native", type=Path)
    parser.add_argument("pose", type=Path)
    parser.add_argument("cameras", type=Path)
    parser.add_argument("start", type=int)
    parser.add_argument("last", type=int)
    args = parser.parse_args()
    result = compare(args.native, args.pose, args.cameras, args.start, args.last)
    print(json.dumps(result, indent=2))
    raise SystemExit(0 if matches(result) else 1)
