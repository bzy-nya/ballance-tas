"""Create a new source tree at the pinned Git commit, apply the patch and build serially."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
from io import BytesIO

from repro_host import pin_cpu

BASE = "25384f93de3c2b680fa62d6397e30717149b8acf"
ROOTS = [
    "Cargo.toml", "Cargo.lock", "README.md", "ballance-core", "ballance-tas",
    "ballance-runtime", "ballance-player", "ballance-client", "ballance-physics",
    "virtools-runtime", "tools/search", "tools/transfer",
]


def checked_inputs(release):
    info = json.loads((release / "validation.json").read_text(encoding="utf-8"))
    if info["base"] != BASE:
        raise ValueError("The verification report names a different upstream commit")
    files = {}
    for name, expected in info["build_files"].items():
        if name != "physics.patch" and not name.endswith(".rs"):
            continue
        if Path(name).name != name:
            raise ValueError(f"Invalid release file name {name}")
        path = release / name
        raw = path.read_bytes()
        if hashlib.sha256(raw).hexdigest() != expected:
            raise ValueError(f"Release hash mismatch for {name}")
        files[name] = raw
    if "physics.patch" not in files or "hs13_trace.rs" not in files:
        raise ValueError("Patch or trace source missing")
    return files


def upstream_files(source):
    # With a partial clone, "git archive" can request non-source blobs even
    # when the pathspec excludes fixtures and assets. Read only named blobs.
    env = dict(os.environ, GIT_NO_LAZY_FETCH="1", GIT_NO_REPLACE_OBJECTS="1")
    git = ["git", "--no-lazy-fetch", "-C", source]
    commit = subprocess.check_output(
        [*git, "rev-parse", BASE + "^{commit}"], text=True, env=env
    ).strip()
    if commit != BASE:
        raise ValueError("The local repository does not contain the pinned upstream commit")
    tree = subprocess.check_output([*git, "ls-tree", "-rz", BASE, "--", *ROOTS], env=env)
    entries = []
    for record in tree.rstrip(b"\0").split(b"\0"):
        meta, name = record.split(b"\t", 1)
        mode, kind, oid = meta.split()
        rel = Path(name.decode("utf-8"))
        if kind != b"blob" or mode not in (b"100644", b"100755") or rel.anchor or ".." in rel.parts:
            raise ValueError(f"Unexpected source entry {name!r}")
        entries.append((rel, oid))
    request = b"".join(oid + b"\n" for _, oid in entries)
    result = BytesIO(subprocess.check_output([*git, "cat-file", "--batch"], input=request, env=env))
    files = {}
    for path, oid in entries:
        row = result.readline().split()
        if len(row) != 3 or row[:2] != [oid, b"blob"]:
            raise FileNotFoundError(f"Source blob missing locally for {path} at {BASE}")
        data = result.read(int(row[2]))
        sha = hashlib.sha1(b"blob " + row[2] + b"\0" + data).hexdigest().encode()
        if result.read(1) != b"\n" or sha != oid or path in files:
            raise ValueError(f"Git blob check failed: {path}")
        files[path] = data
    if result.read(1) or Path("Cargo.toml") not in files:
        raise ValueError("Incomplete source tree")
    return files


def prepare(source, destination, files):
    if destination.exists():
        raise FileExistsError(f"Choose a new output directory: {destination}")
    originals = upstream_files(source)
    destination.mkdir(parents=True, exist_ok=False)
    for rel, data in originals.items():
        target = destination / rel
        target.parent.mkdir(exist_ok=True, parents=True)
        with target.open("xb") as f:
            f.write(data)
    env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(destination.parent))
    for extra in (["--check"], []):
        subprocess.run(
            ["git", "apply", "--no-index", "--whitespace=error", *extra, "-"],
            cwd=destination, check=True, env=env, input=files["physics.patch"],
        )
    for name, data in files.items():
        if name.endswith(".rs"):
            path = destination / "tools/search/src/bin" / name
            with path.open("xb") as output:
                output.write(data)


def compile_tools(destination, files, offline=True):
    bins = ["hs13_trace", "search_replay"]
    bins += [Path(p).stem for p in sorted(files) if p.endswith(".rs") and p != "hs13_trace.rs"]
    args = ["cargo", "build", "--locked"]
    if offline:
        args.append("--offline")
    args += ["-j", "1", "--profile", "fast", "--features", "x87-native,physics-trace",
             "-p", "ballance-search"]
    for binary in bins:
        args += ["--bin", binary]
    env = dict(os.environ, CARGO_PROFILE_FAST_OPT_LEVEL="2", CARGO_PROFILE_FAST_CODEGEN_UNITS="8",
               CARGO_BUILD_JOBS="1", RUSTFLAGS="-Clink-arg=/cgthreads:1", RAYON_NUM_THREADS="1",
               RUSTUP_IO_THREADS="1")
    print(" ".join(args), flush=True)
    subprocess.run(args, cwd=destination, env=env, check=True)
    for name in bins:
        if not (destination / "target/fast" / (name + ".exe")).is_file():
            raise RuntimeError(f"Output missing for {name}")
    print(f"Built {len(bins)} executables in {destination / 'target/fast'}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="Local upstream Git checkout containing the pinned commit")
    parser.add_argument("output", type=Path, help="New directory for the patched source tree")
    parser.add_argument("--cpu", type=int, help="Run on one available logical CPU")
    parser.add_argument("--source-only", action="store_true", help="Apply the patch without compiling")
    parser.add_argument("--allow-download", action="store_true", help="Allow Cargo to obtain missing dependencies")
    parser.add_argument("--release", type=Path, required=True, help="Local v38 patch bundle including validation.json")
    args = parser.parse_args()
    if os.name != "nt" and not args.source_only:
        parser.error("The v38 build requires MSVC on Windows. Use --source-only to extract the source.")
    pin_cpu(args.cpu)
    files = checked_inputs(args.release)
    out = args.output.resolve()
    prepare(args.repo.resolve(strict=True), out, files)
    print(f"Prepared source at {BASE} with the verified patch", flush=True)
    if not args.source_only:
        compile_tools(out, files, not args.allow_download)


if __name__ == "__main__":
    main()
