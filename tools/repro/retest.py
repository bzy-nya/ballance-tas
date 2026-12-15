"""Serial fresh verification against the same measured Player CSVs as the v38 report."""
from pathlib import Path
import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
import psutil
from compare_trace import FIELDS, compare

ROOT = Path(__file__).resolve().parent

def read_hash(p):
    with p.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def verify(p, expected):
    if read_hash(p) != expected:
        raise ValueError(f"File hash mismatch: {p}")

def resolve_local(root, name):
    file = (root / name).resolve()
    if not file.is_relative_to(root):
        raise ValueError(f"Path outside the workspace: {file}")
    return file

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("cases", nargs="*", help="Case names or group/name from results.csv, default all completed cases")
    ap.add_argument("--group", choices=["main", "recent", "course", "full", "settlement", "experiments"])
    ap.add_argument("--cpu", type=int, default=psutil.Process().cpu_affinity()[0])
    ap.add_argument("--workspace", type=Path, required=True)
    ap.add_argument("--assets", type=Path, default=ROOT.parents[1])
    ap.add_argument("--binary", type=Path, default=ROOT.parents[1] / "target/fast/hs13_trace.exe")
    ap.add_argument("--archive-only", action="store_true", help="Only check input and original CSV hashes")
    ap.add_argument("--manifest", type=Path, required=True, help="Path to the local validation.json case manifest")
    args = ap.parse_args()
    psutil.Process().cpu_affinity([args.cpu])
    doc = json.loads(args.manifest.read_text(encoding="utf-8"))
    group = [r for r in doc["cases"] if not args.group or r["group"] == args.group]
    names = set(args.cases)
    selected = []
    for r in group:
        alias = r["group"] + "/" + r["name"]
        if not names or r["name"] in names or alias in names:
            selected.append(r)
    missing = names - {r["name"] for r in selected} - {r["group"] + "/" + r["name"] for r in selected}
    if missing or not selected:
        ap.error(f"No selected cases or unknown names: {sorted(missing)}")
    root = args.workspace.resolve()
    for name in ["resource.pack","shared.pack",*[f"Level_{n:02}.pack" for n in sorted({x["level"] for x in selected})]]:
        verify(args.assets/"assets/runtime"/name, doc["runtime_files"][name])
    passed = 0
    for r in selected:
        key = r["group"] + "/" + r["name"]
        tas = resolve_local(root,r["movie"])
        native = resolve_local(root,r["ref"])
        verify(tas,r["input_sha"])
        verify(native,r["native_sha"])
        if args.archive_only:
            print(key,"input + Player CSV verified",flush=True)
            passed += 1
            continue
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "output.csv"
            subprocess.run([args.binary.resolve(),tas,path,str(r["limit"]),str(r["level"])],
                           cwd=args.assets, check=True, timeout=300)
            match = read_hash(path) == r["trace_sha"]
            actual = compare(native,path)
            if r["group"] == "settlement":
                with path.open("rb") as f:
                    f.seek(-min(4096,path.stat().st_size),2)
                    if b"OnPreEndLevel" not in f.readlines()[-1]:
                        raise ValueError(f"Settlement not complete: {key}")
        ok = (not actual["event_differences"] and actual["last_common_frame"]==r["last"]
              and all(actual[k]["different"]==actual[k]["missing"]==0 and
                      actual[k]["samples"]==r["samples"][k] for k in FIELDS))
        if ok:
            passed += 1
            print(key, "PASS", r["last"], "CSV identical" if match else "CSV changed", flush=True)
        else:
            print(key, "FAIL", json.dumps(actual), flush=True)
    print(f"{passed}/{len(selected)} passed")
    return int(passed!=len(selected))

if __name__=="__main__":
    sys.exit(main())
