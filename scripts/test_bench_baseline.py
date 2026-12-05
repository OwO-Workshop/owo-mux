#!/usr/bin/env python3
"""Unit tests for scripts/bench_baseline.py (run: python3 -I scripts/test_bench_baseline.py)."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import bench_baseline as bb  # noqa: E402

PMSET_NOMINAL = """Note: No thermal warning level has been recorded
Note: No performance warning level has been recorded
Note: No CPU power status has been recorded
"""
PMSET_SPEED_LIMITED = """2026-12-05 10:00:00 -0800 CPU Power notify
\tCPU_Scheduler_Limit \t= 100
\tCPU_Available_CPUs \t= 10
\tCPU_Speed_Limit \t= 72
"""
PMSET_FULL_SPEED = PMSET_SPEED_LIMITED.replace("= 72", "= 100")
PMSET_WARNING = "Thermal warning level set to 2.\n"


def metric(p50: float, unit: str = "us") -> dict:
    return {"unit": unit, "samples": 100, "p50": p50, "p95": p50 * 1.2, "p99": p50 * 1.5, "min": p50, "max": p50 * 2, "mad": 0.1}


def doc(metrics: dict, recorded_at: str) -> dict:
    return {"schema": bb.SCHEMA, "recorded_at": recorded_at, "metrics": metrics}


class MachineClassTest(unittest.TestCase):
    def test_apple_silicon_variants(self):
        self.assertEqual(bb.machine_class("Apple M4"), "m-series-m4")
        self.assertEqual(bb.machine_class("Apple M4 Pro"), "m-series-m4-pro")
        self.assertEqual(bb.machine_class("Apple M1 Max\n"), "m-series-m1-max")

    def test_non_apple_falls_back_to_slug(self):
        self.assertEqual(bb.machine_class("Intel(R) Core(TM) i9"), "intel-r-core-tm-i9")

    def test_empty_brand_is_an_error(self):
        with self.assertRaises(ValueError):
            bb.machine_class("  ")


class ThermalStateTest(unittest.TestCase):
    def test_nominal_outputs(self):
        self.assertEqual(bb.thermal_state(PMSET_NOMINAL), "nominal")
        self.assertEqual(bb.thermal_state(PMSET_FULL_SPEED), "nominal")
        self.assertEqual(bb.thermal_state("Thermal warning level set to 0.\n"), "nominal")

    def test_throttled_outputs(self):
        self.assertEqual(bb.thermal_state(PMSET_SPEED_LIMITED), "throttled")
        self.assertEqual(bb.thermal_state(PMSET_WARNING), "throttled")
        self.assertEqual(bb.thermal_state("CPU_Scheduler_Limit = 50\n"), "throttled")


class OverallThermalTest(unittest.TestCase):
    def test_pmset_or_process_info_throttling_wins(self):
        cool = {"a": {"thermal_state": "nominal"}, "b": {"thermal_state": "fair"}}
        self.assertEqual(bb.overall_thermal("nominal", "nominal", cool), "nominal")
        self.assertEqual(bb.overall_thermal("throttled", "nominal", cool), "throttled")
        self.assertEqual(bb.overall_thermal("nominal", "throttled", cool), "throttled")
        hot = {**cool, "c": {"thermal_state": "serious"}}
        self.assertEqual(bb.overall_thermal("nominal", "nominal", hot), "throttled")


class MergeTest(unittest.TestCase):
    def test_folds_lines_by_id(self):
        lines = "\n".join(json.dumps({"id": i, **metric(1.0)}) for i in ("a/x", "b/y")) + "\n\n"
        out = bb.merge(lines, {"commit": "abc"})
        self.assertEqual(out["schema"], bb.SCHEMA)
        self.assertEqual(out["commit"], "abc")
        self.assertEqual(sorted(out["metrics"]), ["a/x", "b/y"])
        self.assertNotIn("id", out["metrics"]["a/x"])

    def test_rejects_bad_input(self):
        for bad in ("", "not json\n", json.dumps({"p50": 1.0}), json.dumps({"id": "a", "p50": "x"})):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                bb.merge(bad, {})
        dup = json.dumps({"id": "a", **metric(1.0)})
        with self.assertRaises(ValueError):
            bb.merge(f"{dup}\n{dup}\n", {})


class CompareTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = pathlib.Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, name: str, content: dict) -> pathlib.Path:
        path = self.dir / name
        path.write_text(json.dumps(content), encoding="utf-8")
        return path

    def run_compare(self, current: dict) -> tuple[int, str]:
        current_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(current_tmp.cleanup)
        current_path = pathlib.Path(current_tmp.name) / "current.json"
        current_path.write_text(json.dumps(current), encoding="utf-8")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = bb.main(["compare", "--baseline-dir", str(self.dir), "--current", str(current_path)])
        return code, err.getvalue()

    def test_flags_only_regressions_beyond_ten_percent(self):
        base = doc({"fast": metric(100.0), "edge": metric(100.0), "better": metric(100.0), "gone": metric(1.0)}, "2026-12-01T00:00:00Z")
        cur = doc({"fast": metric(111.0), "edge": metric(110.0), "better": metric(50.0), "new": metric(9.0)}, "2026-12-05T00:00:00Z")
        self.assertEqual(bb.regressions(base, cur, 0.10), [("fast", 100.0, 111.0, 1.11)])

    def test_unit_mismatch_timer_noise_and_unknown_units_are_skipped(self):
        base = doc({"a": metric(100.0, "ms"), "z": metric(0.0), "tick": metric(0.041), "ns": metric(900.0, "ns"), "odd": metric(5.0, "MiB/s")}, "t")
        cur = doc({"a": metric(500.0, "us"), "z": metric(5.0), "tick": metric(0.083), "ns": metric(2000.0, "ns"), "odd": metric(50.0, "MiB/s")}, "t")
        self.assertEqual(bb.regressions(base, cur, 0.10), [])

    def test_latest_baseline_wins_and_other_schemas_are_ignored(self):
        self.write("old.json", doc({"m": metric(10.0)}, "2026-12-01T00:00:00Z"))
        self.write("new.json", doc({"m": metric(100.0)}, "2026-12-03T00:00:00Z"))
        self.write("future.json", {**doc({"m": metric(1.0)}, "2026-12-04T00:00:00Z"), "schema": bb.SCHEMA + 1})
        found = bb.latest_baseline(self.dir)
        self.assertIsNotNone(found)
        self.assertEqual(found[0].name, "new.json")

    def test_compare_exit_codes(self):
        code, err = self.run_compare(doc({"m": metric(1.0)}, "t"))
        self.assertEqual(code, bb.EXIT_NO_BASELINE)
        self.assertIn("no baseline", err)

        self.write("base.json", doc({"m": metric(100.0)}, "2026-12-03T00:00:00Z"))
        code, err = self.run_compare(doc({"m": metric(105.0)}, "t"))
        self.assertEqual(code, 0)
        self.assertIn("0 of 1 metrics", err)

        code, err = self.run_compare(doc({"m": metric(125.0)}, "t"))
        self.assertEqual(code, bb.EXIT_REGRESSION)
        self.assertIn("m p50 100.000 -> 125.000 (+25.0%)", err)

    def test_corrupt_baseline_is_a_usage_error(self):
        for name, body in (("bad.json", "{not json"), ("list.json", "[1, 2]")):
            with self.subTest(name=name):
                path = self.dir / name
                path.write_text(body, encoding="utf-8")
                code, err = self.run_compare(doc({"m": metric(1.0)}, "t"))
                self.assertEqual(code, bb.EXIT_USAGE)
                self.assertIn(name, err)
                path.unlink()

    def test_corrupt_current_is_a_usage_error(self):
        self.write("base.json", doc({"m": metric(100.0)}, "t"))
        code, err = self.run_compare({"schema": 1})
        self.assertEqual(code, bb.EXIT_USAGE)
        self.assertIn("error:", err)


if __name__ == "__main__":
    unittest.main()
