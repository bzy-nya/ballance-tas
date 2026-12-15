"""Read-only checks for the CK ID reference setup. Does not run the game or load game modules."""
from pathlib import Path
import argparse
import hashlib
import json
import re
import sys
import psutil

ROOT = Path(__file__).resolve().parent
ASSETS = ROOT.parents[1]


def sha256(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def check(source, assets, logger, level=None, root=ROOT):
    expected = json.loads((root / "environment.json").read_text(encoding="utf-8"))
    issues, notes = [], []
    checked = 0

    def compare(path, sha):
        nonlocal checked
        if not path.is_file():
            issues.append(f"Missing {path}")
        elif sha256(path) != sha:
            issues.append(f"Different file contents in {path}")
        else:
            checked += 1

    for name, sha in expected["original"].items():
        if level and name.startswith("3D Entities/Level/Level_") and not name.endswith(f"_{level:02}.NMO"):
            continue
        compare(source / name, sha)
    for name, sha in expected["runtime_files"].items():
        if level and name.startswith("Level_") and name != f"Level_{level:02}.pack":
            continue
        compare(assets / "assets/runtime" / name, sha)
    compare(logger, expected["native_files"]["TrajectoryLogger.bmodp"])
    mods = source / "ModLoader"
    allowed = {name.lower() for name in expected["native_files"] if name.endswith(".bmodp")}
    for mod in (mods / "Mods").rglob("*"):
        if mod.is_file() and mod.suffix.lower() in (".bmod", ".bmodp", ".zip") and mod.name.lower() not in allowed:
            notes.append(f"Additional mod {mod.name} may affect object IDs or playback")
    checks = {"BallanceContactStabilizer": {"Enabled": "1"},
              "TASSupport": {"Enable": "1", "Record": "0", "ShowKeysGui": "0", "ShowInfoGui": "0",
                             "ExitOnFinish": "1", "AutoLoadTAS": "Trial", "Transcript": "0"}}
    for mod, settings in checks.items():
        cfg = mods / "Configs" / (mod + ".cfg")
        if not cfg.is_file():
            issues.append(f"Missing {cfg}")
            continue
        lines = cfg.read_text(encoding="utf-8-sig", errors="replace")
        for key, value in settings.items():
            actual = re.findall(r"(?m)^[ \t]*[IBSK][ \t]+" + key + r"[ \t]+(\S+)", lines)
            if actual != [value]:
                issues.append(f"{mod} expected {key} {value}, found {actual}")
        if mod == "TASSupport":
            for key in ("SkipRenderUntil", "AutoLoadLevel", "ExitOnDead"):
                if len(re.findall(r"(?m)^[ \t]*[IB][ \t]+" + key + r" \d+\s*$", lines)) != 1:
                    issues.append(f"{mod} does not have one numeric {key} entry")
    return {"version": expected["version"], "level": level, "passed": not issues and not notes,
            "verified_files": checked, "problems": issues, "warnings": notes}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cpu", type=int, default=psutil.Process().cpu_affinity()[0])
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--assets", type=Path, default=ASSETS)
    p.add_argument("--logger", type=Path, required=True)
    p.add_argument("--level", type=int, choices=range(1, 14))
    a = p.parse_args()
    psutil.Process().cpu_affinity([a.cpu])
    result = check(a.source, a.assets, a.logger, a.level)
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else (1 if result["problems"] else 2)


if __name__ == "__main__":
    sys.exit(main())
