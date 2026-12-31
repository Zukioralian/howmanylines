#!/usr/bin/env python3
"""Run the howmanylines scanner over programs.toml and store new snapshots.

Snapshots land in data/<program>/<date>-<commit>.json, the same layout the
server reads. A snapshot whose commit is already stored is skipped, so
re-runs only add history when a program actually changed.

Scopes mirror the server schedule: "commit" programs are small, "daily"
ones are large, "weekly" ones are huge. "auto" scans commit+daily every
day and adds weekly on Sundays (UTC).
"""
import argparse
import datetime
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def parse_programs(text):
    programs = []
    for block in text.split("[[program]]")[1:]:
        name = re.search(r'name\s*=\s*"([^"]+)"', block).group(1)
        update = re.search(r'update\s*=\s*"([^"]+)"', block).group(1)
        programs.append((name, update, "[[program]]" + block))
    return programs


def select(programs, scope):
    if scope == "all":
        return programs
    if scope == "commit":
        return [p for p in programs if p[1] == "commit"]
    # auto
    classes = {"commit", "daily"}
    if datetime.datetime.now(datetime.timezone.utc).weekday() == 6:
        classes.add("weekly")
    return [p for p in programs if p[1] in classes]


def store(snapshots):
    added = skipped = 0
    for snap in snapshots:
        directory = ROOT / "data" / snap["project"]
        directory.mkdir(parents=True, exist_ok=True)
        if any(directory.glob(f"*-{snap['commit']}.json")):
            skipped += 1
            continue
        path = directory / f"{snap['date']:020d}-{snap['commit']}.json"
        path.write_text(json.dumps(snap, ensure_ascii=False, separators=(",", ":")))
        added += 1
        print(f"{snap['project']}: stored {snap['commit'][:12]}")
    return added, skipped


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--scope", choices=["auto", "commit", "all"], default="auto")
    parser.add_argument("--scanner", default=str(ROOT / "target/release/howmanylines"))
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    programs = parse_programs((ROOT / "programs.toml").read_text())
    chosen = select(programs, args.scope)
    print(f"scope={args.scope}: {len(chosen)} of {len(programs)} programs")
    if args.dry_run:
        for name, update, _ in chosen:
            print(f"{update}\t{name}")
        return 0

    with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as tmp:
        tmp.write("\n".join(block for _, _, block in chosen))
        selected = tmp.name

    run = subprocess.run(
        [args.scanner, "scan", "--list", selected],
        capture_output=True, text=True,
    )
    if run.stderr:
        print(run.stderr, file=sys.stderr)
    try:
        snapshots = json.loads(run.stdout)
    except json.JSONDecodeError:
        print("scanner produced no JSON array", file=sys.stderr)
        return 1
    added, skipped = store(snapshots)
    failed = len(chosen) - len(snapshots)
    print(f"snapshots: {len(snapshots)} ok, {failed} failed, {added} new, {skipped} unchanged")
    if failed:
        print(f"::warning::{failed} program scans failed, see log above")
    return 0 if snapshots else 1


if __name__ == "__main__":
    sys.exit(main())
