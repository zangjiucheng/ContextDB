#!/usr/bin/env python3
"""Run ADR 0019's downgrade golden against a real v0.4.1 ctx binary.

Prepare fresh control/gc/compact stores with the p11_gate_data example;
the latter two have no kernel commit after their format-6 fixture.
"""
import argparse
import hashlib
import json
import subprocess
from datetime import datetime, timezone
from pathlib import Path


def snapshot(root):
    return {
        str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
        for sub in ("keys", "gc", "blobs", "log")
        for p in sorted((root / sub).rglob("*"))
        if p.is_file()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old-ctx", required=True, type=Path)
    parser.add_argument("--fixtures", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    binary = args.old_ctx.resolve(strict=True)
    version = subprocess.check_output([binary, "--version"], text=True).strip()
    if version != "ctx 0.4.1":
        raise SystemExit(f"expected ctx 0.4.1, got {version!r}")
    report = {
        "utc": datetime.now(timezone.utc).isoformat(),
        "binary_version": version,
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "cases": [],
    }
    for name in ("control", "gc", "compact"):
        root = (args.fixtures / name).resolve(strict=True)
        before = snapshot(root)
        result = subprocess.run(
            [binary, "replay", root], capture_output=True, text=True, timeout=30
        )
        after = snapshot(root)
        output = result.stdout + result.stderr
        passed = (
            result.returncode == 0
            if name == "control"
            else result.returncode != 0
            and "FormatTooNew(7)" in output
            and before == after
        )
        report["cases"].append(
            {
                "case": name,
                "exit_code": result.returncode,
                "output": output,
                "before": before,
                "after": after,
                "passed": passed,
            }
        )
        print(f"{name}: exit={result.returncode}, passed={passed}")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    if not all(case["passed"] for case in report["cases"]):
        raise SystemExit("downgrade golden failed; see report")


if __name__ == "__main__":
    main()
