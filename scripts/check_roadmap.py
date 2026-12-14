#!/usr/bin/env python3
"""Roadmap verification entrypoint for OA-160 (items 1..10).

Runs real Rust tests and offline replay evaluations for each roadmap area,
failing non-zero if a target is missing, 0 tests execute, or any check fails.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEST_SUMMARY_RE = re.compile(
    r"test result:\s+(\w+)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored"
)


def run_cmd(cmd: list[str], require_cargo_tests: bool = False) -> str:
    print(f"+ {' '.join(cmd)}", flush=True)
    proc = subprocess.run(
        cmd,
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    print(proc.stdout, end="", flush=True)
    if proc.returncode != 0:
        raise RuntimeError(f"command failed with exit code {proc.returncode}: {' '.join(cmd)}")
    if require_cargo_tests:
        matches = TEST_SUMMARY_RE.findall(proc.stdout)
        if not matches:
            raise RuntimeError(f"no cargo test summary found for: {' '.join(cmd)}")
        total_passed = sum(int(m[1]) for m in matches)
        total_failed = sum(int(m[2]) for m in matches)
        if total_failed > 0:
            raise RuntimeError(f"{total_failed} test(s) failed for: {' '.join(cmd)}")
        if total_passed == 0:
            raise RuntimeError(f"0 tests executed for: {' '.join(cmd)}")
        print(f"  -> verified {total_passed} passed test(s), 0 failed", flush=True)
    return proc.stdout


def check_replay() -> None:
    run_cmd(
        [
            "cargo",
            "run",
            "--locked",
            "--bin",
            "ontology_bench",
            "--",
            "--schema-robustness",
            "--check",
            "--repro-check",
        ]
    )
    run_cmd(
        [
            "cargo",
            "test",
            "--locked",
            "--test",
            "docs_sync",
            "docs_quote_the_recorded_schema_robustness_results",
        ],
        require_cargo_tests=True,
    )


def check_evidence() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_evidence_"],
        require_cargo_tests=True,
    )
    run_cmd(
        ["cargo", "test", "--locked", "--lib", "pipeline::validator::tests"],
        require_cargo_tests=True,
    )


def check_schema() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_schema_"],
        require_cargo_tests=True,
    )
    report_path = ROOT / "docs" / "schema-robustness.json"
    if not report_path.exists():
        raise RuntimeError("docs/schema-robustness.json is missing")
    data = json.loads(report_path.read_text(encoding="utf-8"))
    canon = next((v for v in data["variants"] if v["id"] == "canonical"), None)
    if canon is None:
        raise RuntimeError("canonical row missing from docs/schema-robustness.json")
    rel = canon["relations"]
    print(
        f"Schema canonical relation metrics: P={rel['precision']:.3f} R={rel['recall']:.3f} "
        f"F1={rel['f1']:.3f} (TP={rel['tp']}, FP={rel['fp']}, FN={rel['fn']}; "
        f"worst_share={data['relation_f1']['worst_share_of_canonical'] * 100:.1f}%)",
        flush=True,
    )


def check_routing() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_routing_"],
        require_cargo_tests=True,
    )


def check_constraints() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_constraints_"],
        require_cargo_tests=True,
    )
    run_cmd(
        ["cargo", "test", "--locked", "--lib", "ontologybench::tests"],
        require_cargo_tests=True,
    )


def check_bundle() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_bundle_"],
        require_cargo_tests=True,
    )


def check_semantics() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_semantics_"],
        require_cargo_tests=True,
    )


def check_inference() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_inference_"],
        require_cargo_tests=True,
    )


def check_formats() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_formats_"],
        require_cargo_tests=True,
    )
    run_cmd(
        ["cargo", "test", "--locked", "--test", "schema_rules"],
        require_cargo_tests=True,
    )


def check_strategies() -> None:
    run_cmd(
        ["cargo", "test", "--locked", "--test", "roadmap_10", "roadmap_strategies_"],
        require_cargo_tests=True,
    )


CHECKS = {
    "replay": check_replay,
    "evidence": check_evidence,
    "schema": check_schema,
    "routing": check_routing,
    "constraints": check_constraints,
    "bundle": check_bundle,
    "semantics": check_semantics,
    "inference": check_inference,
    "formats": check_formats,
    "strategies": check_strategies,
}


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print(
            f"Usage: {argv[0]} <{'|'.join(CHECKS.keys())}|all>",
            file=sys.stderr,
        )
        return 2
    targets = list(CHECKS.keys()) if argv[1] == "all" else argv[1:]
    for t in targets:
        if t not in CHECKS:
            print(f"error: unknown roadmap check '{t}'", file=sys.stderr)
            return 2
    for t in targets:
        print(f"=== roadmap check: {t} ===", flush=True)
        try:
            CHECKS[t]()
        except Exception as exc:
            print(f"FAIL [{t}]: {exc}", file=sys.stderr)
            return 1
    print("ALL REQUESTED ROADMAP CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
