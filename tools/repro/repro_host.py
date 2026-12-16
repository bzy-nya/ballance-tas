"""Host-specific setup for the replay diagnostics."""
import os
from pathlib import Path


def fast_binary(name):
    filename = name + ".exe" if os.name == "nt" else name
    return Path(__file__).resolve().parents[2] / "target" / "fast" / filename


def pin_cpu(cpu):
    """Keep the original single-core setup for the Windows reference player."""
    if os.name == "nt":
        import psutil

        process = psutil.Process()
        process.cpu_affinity([process.cpu_affinity()[0] if cpu is None else cpu])
    elif cpu is not None:
        if not hasattr(os, "sched_setaffinity"):
            raise SystemExit("--cpu is unavailable on this platform")
        os.sched_setaffinity(0, {cpu})
