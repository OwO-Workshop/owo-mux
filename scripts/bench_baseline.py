#!/usr/bin/env python3
"""Pure helpers behind scripts/bench.sh: machine class, thermal state, result merge, regression compare.

Bench binaries append one JSON line per metric to $OWO_BENCH_JSON (see
crates/owo-mux-app/benches/common/mod.rs). `merge` folds those lines into one result
file; `compare` checks a result against the newest full baseline of the same machine class.
Every metric is a latency, so lower is better.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys

SCHEMA = 1
DEFAULT_THRESHOLD = 0.10
EXIT_REGRESSION = 1
EXIT_USAGE = 2


def machine_class(brand: str) -> str:
    """Maps `sysctl machdep.cpu.brand_string` to a baseline key, e.g. `Apple M4 Pro` -> `m-series-m4-pro`."""
    slug = re.sub(r"[^a-z0-9]+", "-", brand.strip().lower()).strip("-")
    if not slug:
        raise ValueError("empty CPU brand string")
    match = re.fullmatch(r"apple-(m\d.*)", slug)
    return f"m-series-{match.group(1)}" if match else slug


def thermal_state(pmset_output: str) -> str:
    """Returns `throttled` when `pmset -g therm` reports a speed/scheduler limit or warning level, else `nominal`."""
    for key, value in re.findall(r"(CPU_Speed_Limit|CPU_Scheduler_Limit)\s*=\s*(\d+)", pmset_output):
        if int(value) < 100:
            return "throttled"
    for value in re.findall(r"warning level\s*(?:set to|=|:)\s*(\d+)", pmset_output, re.IGNORECASE):
        if int(value) > 0:
            return "throttled"
    return "nominal"


def merge(jsonl_text: str, meta: dict) -> dict:
    """Folds bench JSON lines into one result document keyed by metric id."""
    metrics = {}
    for number, line in enumerate(jsonl_text.splitlines(), start=1):
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError as err:
            raise ValueError(f"bench JSON line {number} is not JSON: {err}") from err
        metric_id = record.pop("id", None)
        if not isinstance(metric_id, str) or not isinstance(record.get("p50"), (int, float)):
            raise ValueError(f"bench JSON line {number} lacks a string id or numeric p50")
        if metric_id in metrics:
            raise ValueError(f"duplicate metric id {metric_id!r}")
        metrics[metric_id] = record
    if not metrics:
        raise ValueError("benches recorded no metrics")
    return {"schema": SCHEMA, **meta, "metrics": metrics}


def latest_baseline(baseline_dir: pathlib.Path) -> tuple[pathlib.Path, dict] | None:
    """Newest full (non-quick) baseline in `baseline_dir` by `recorded_at`, or None."""
    candidates = []
    for path in sorted(baseline_dir.glob("*.json")):
        doc = json.loads(path.read_text(encoding="utf-8"))
        if doc.get("schema") == SCHEMA and not doc.get("quick"):
            candidates.append((doc.get("recorded_at", ""), path, doc))
    if not candidates:
        return None
    _, path, doc = max(candidates, key=lambda c: (c[0], c[1].name))
    return path, doc


def regressions(baseline: dict, current: dict, threshold: float) -> list[tuple[str, float, float, float]]:
    """`(id, baseline_p50, current_p50, ratio)` for shared metrics whose p50 grew by more than `threshold`."""
    found = []
    for metric_id, cur in sorted(current["metrics"].items()):
        base = baseline["metrics"].get(metric_id)
        if base is None or base.get("unit") != cur.get("unit") or base["p50"] <= 0:
            continue
        ratio = cur["p50"] / base["p50"]
        if ratio > 1.0 + threshold:
            found.append((metric_id, base["p50"], cur["p50"], ratio))
    return found


def cmd_machine_class(args: argparse.Namespace) -> int:
    print(machine_class(args.brand))
    return 0


def cmd_thermal(_args: argparse.Namespace) -> int:
    print(thermal_state(sys.stdin.read()))
    return 0


def cmd_merge(args: argparse.Namespace) -> int:
    meta = {
        "commit": args.commit,
        "recorded_at": args.recorded_at,
        "machine_class": args.machine_class,
        "quick": args.quick,
        "thermal_state": {"before": args.thermal_before, "after": args.thermal_after},
    }
    doc = merge(pathlib.Path(args.jsonl).read_text(encoding="utf-8"), meta)
    pathlib.Path(args.out).write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return 0


def cmd_compare(args: argparse.Namespace) -> int:
    current = json.loads(pathlib.Path(args.current).read_text(encoding="utf-8"))
    found = latest_baseline(pathlib.Path(args.baseline_dir))
    if found is None:
        print(f"bench gate: no baseline in {args.baseline_dir}; run ./scripts/bench.sh to record one", file=sys.stderr)
        return 0
    path, baseline = found
    shared = sorted(set(baseline["metrics"]) & set(current["metrics"]))
    worse = regressions(baseline, current, args.threshold)
    for metric_id, base, cur, ratio in worse:
        print(f"bench gate: {metric_id} p50 {base:.3f} -> {cur:.3f} (+{(ratio - 1) * 100:.1f}%)", file=sys.stderr)
    print(
        f"bench gate: {len(worse)} of {len(shared)} metrics >{args.threshold * 100:.0f}% worse than {path.name}",
        file=sys.stderr,
    )
    return EXIT_REGRESSION if worse else 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("machine-class")
    p.add_argument("brand")
    p.set_defaults(func=cmd_machine_class)

    p = sub.add_parser("thermal")
    p.set_defaults(func=cmd_thermal)

    p = sub.add_parser("merge")
    p.add_argument("--jsonl", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--commit", required=True)
    p.add_argument("--recorded-at", required=True)
    p.add_argument("--machine-class", required=True)
    p.add_argument("--thermal-before", required=True)
    p.add_argument("--thermal-after", required=True)
    p.add_argument("--quick", action="store_true")
    p.set_defaults(func=cmd_merge)

    p = sub.add_parser("compare")
    p.add_argument("--baseline-dir", required=True)
    p.add_argument("--current", required=True)
    p.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD)
    p.set_defaults(func=cmd_compare)

    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except (OSError, ValueError, KeyError) as err:
        print(f"error: {err}", file=sys.stderr)
        return EXIT_USAGE


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
