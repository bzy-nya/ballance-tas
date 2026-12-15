"""Compare BML+ SR and HS samples with the output of score_trace.exe."""
import csv
import math

COLUMNS = (("sr_score", "sr_ms"), ("hs_score", "hs"),
           ("energy_points", "energy"), ("energy_lives", "lives"))


def compare(native_csv, simulator_csv, start, end):
    report = {
        sim: dict(samples=0, missing=0, different=0, first=None, max_difference=0)
        for _, sim in COLUMNS
    }
    with native_csv.open(encoding="utf-8-sig", newline="") as a, simulator_csv.open(
        encoding="utf-8-sig", newline=""
    ) as b:
        source = csv.DictReader(a)
        other = csv.DictReader(b)
        for index in range(end + 1):
            left, right = next(source, None), next(other, None)
            if left is None or right is None:
                raise ValueError(f"Incomplete score trace at frame {index}")
            if int(next(iter(left.values()))) != index or int(right["frame"]) != index:
                raise ValueError(f"Non-contiguous score trace at frame {index}")
            if index < start:
                continue
            for native_col, sim_col in COLUMNS:
                expected = float(left[native_col])
                actual = float(right[sim_col])
                field = report[sim_col]
                if not math.isfinite(expected):
                    continue
                if not math.isfinite(actual):
                    field["missing"] += 1
                    actual = None
                else:
                    field["samples"] += 1
                    field["max_difference"] = max(field["max_difference"], abs(expected - actual))
                    if actual != expected:
                        field["different"] += 1
                if expected != actual and field["first"] is None:
                    field["first"] = dict(frame=index, native=expected, simulator=actual)
                field["last_sample"] = dict(frame=index, native=expected, simulator=actual)
    return report


def matches(stats):
    return all(x["samples"] > 0 and x["different"] == 0 and x["missing"] == 0 for x in stats.values())
