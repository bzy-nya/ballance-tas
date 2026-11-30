#!/usr/bin/env bash
# Build maximum-throughput PGO + fat-LTO + native-CPU binaries for TAS search.
#
# Usage:
#   tools/build_pgo.sh [extra cargo flags, e.g. --features x87-native]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

EXTRA_ARGS=("$@")
PGO_DIR="${PGO_DIR:-$ROOT/target/pgo-data}"
PROFDATA="$PGO_DIR/merged.profdata"

find_llvm_profdata() {
    local sysroot
    sysroot="$(rustc --print sysroot)"
    local rustc_tool
    rustc_tool="$(find "$sysroot" -name 'llvm-profdata' -type f 2>/dev/null | head -n 1 || true)"
    if [[ -n "$rustc_tool" ]]; then
        echo "$rustc_tool"
        return 0
    fi
    if command -v llvm-profdata >/dev/null 2>&1; then
        command -v llvm-profdata
        return 0
    fi
    if command -v xcrun >/dev/null 2>&1; then
        xcrun --find llvm-profdata 2>/dev/null && return 0
    fi
    echo "error: llvm-profdata not found (install rustup component llvm-tools)" >&2
    return 1
}

LLVM_PROFDATA="$(find_llvm_profdata)"
echo "[pgo] using llvm-profdata: $LLVM_PROFDATA"

rm -rf "$PGO_DIR"
mkdir -p "$PGO_DIR"

echo "[pgo] step 1/3: building instrumented perf binaries..."
RUSTFLAGS="-C target-cpu=native -C profile-generate=$PGO_DIR" \
    cargo build --offline --profile perf -p ballance-tas \
    --example branch_probe --example search_replay \
    ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

echo "[pgo] step 2/3: collecting HS01 training profiles..."
python3 - "$ROOT" <<'PY'
import json, subprocess, sys
root = sys.argv[1]
# 1. Persistent search_replay rules (exercises cold level load + full 23,250-frame run)
p = subprocess.Popen(
    [f"{root}/target/perf/examples/search_replay", "rules"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1,
)
for _ in range(2):
    p.stdin.write(json.dumps({"movie": "fixtures/tas/HS01_6f53e941c213.tas"}) + "\n")
    p.stdin.flush()
    p.stdout.readline()
p.stdin.close()
p.wait(timeout=120)

# 2. branch_probe (exercises checkpoint capture, restore_checkpoint, SearchTracker, Rayon)
p = subprocess.Popen(
    [f"{root}/target/perf/examples/branch_probe", "fixtures/tas/HS01_6f53e941c213.tas", "4390", "--threads", "4"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1,
)
assert p.stdout.readline().strip() == "READY"
batch = [{"ranges": [], "limit": 23250} for _ in range(8)]
p.stdin.write(json.dumps(batch) + "\n")
p.stdin.flush()
for _ in range(8):
    p.stdout.readline()
p.stdin.close()
p.wait(timeout=120)
PY

"$LLVM_PROFDATA" merge -o "$PROFDATA" "$PGO_DIR"/*.profraw

echo "[pgo] step 3/3: rebuilding PGO-optimized perf binaries..."
RUSTFLAGS="-C target-cpu=native -C profile-use=$PROFDATA" \
    cargo build --offline --profile perf -p ballance-tas \
    --example branch_probe --example search_replay \
    ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

echo "[pgo] done! Binaries at:"
echo "  $ROOT/target/perf/examples/branch_probe"
echo "  $ROOT/target/perf/examples/search_replay"
