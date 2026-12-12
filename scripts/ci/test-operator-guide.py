#!/usr/bin/env python3
"""Execute the documented preflight/publish boundary with a fake CLI.

The shell and jq are the actual guide snippets. Reports are protocol fixtures;
the Rust CLI-consumer tests separately exercise real producers. No registry,
credential exchange, Cargo upload or hosted artifact action runs here.
"""

import copy
import json
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
GUIDE = ROOT / "docs/how-to/run-in-github-actions.md"


def step(name):
    section = GUIDE.read_text().split("## Minimal workflow\n", 1)[1]
    workflow = section.split("```yaml\n", 1)[1].split("\n```", 1)[0]
    block = workflow.split("      - name: " + name + "\n", 1)[1]
    block = block.split("\n      - ", 1)[0]
    script = block.split("        run: |\n", 1)[1]
    return textwrap.dedent(script)


def fixtures():
    packages = [dict(order=i + 1, name=name, version="1.0.0")
                for i, name in enumerate(("core", "app"))]
    plan = dict(schema_version="shipper.plan.v1", plan_id="a" * 64,
                outcome=dict(status="planned", publication_performed=False),
                packages=packages, publishable_count=2)
    evidence = "workspace dry-run: exit_code=0; sidecar=fixture; stderr_tail_summary=[]"
    report = dict(schema_version="shipper.preflight.v1", plan_id=plan["plan_id"],
                  outcome=dict(status="not_proven", publication_performed=False),
                  finishability="not_proven", token_detected=True,
                  dry_run_output=evidence, failed_checks=[],
                  proofs=[dict(id="local_dry_run", status="passed", packages=["core@1.0.0", "app@1.0.0"]),
                          dict(id="owners_query", status="completed", packages=["core@1.0.0", "app@1.0.0"])],
                  gaps=[dict(id="ownership_unverified", status="not_proven",
                             packages=["core@1.0.0", "app@1.0.0"])],
                  packages=[dict(name=p["name"], version=p["version"],
                                 ownership_verified=False, owners_query_status="passed",
                                 dry_run_passed=True, dry_run_status="passed",
                                 dry_run_output=evidence, is_new_crate=False,
                                 already_published=False) for p in packages])
    return plan, report


class OperatorGate(unittest.TestCase):
    def execute(self, report=None, plan=None, policy="public_owners_unverified",
                producer_exit=0, raw=None):
        default_plan, default_report = fixtures()
        plan = default_plan if plan is None else plan
        report = default_report if report is None else report
        with tempfile.TemporaryDirectory(prefix="shipper-guide-") as directory:
            root = Path(directory)
            (root / "bin").mkdir()
            (root / ".shipper").mkdir()
            (root / ".shipper/plan.txt").write_text(json.dumps(plan))
            (root / "fixture.json").write_text(json.dumps(report) if raw is None else raw)
            cli = root / "bin/shipper"
            cli.write_text("""#!/bin/sh
case "$1" in
  preflight) cat "$FIXTURE_REPORT"; exit "$FIXTURE_EXIT" ;;
  publish) printf '%s\n' publish >> "$EFFECT_LEDGER" ;;
  *) exit 99 ;;
esac
""")
            cli.chmod(0o755)
            env = dict(os.environ, PATH=str(root / "bin") + os.pathsep + os.environ["PATH"],
                       SHIPPER_STATE_DIR="./.shipper", FIXTURE_REPORT=str(root / "fixture.json"),
                       FIXTURE_EXIT=str(producer_exit), EFFECT_LEDGER=str(root / "effects"))
            env.pop("PREFLIGHT_AUTHORITY_POLICY", None)
            if policy is not None:
                env["PREFLIGHT_AUTHORITY_POLICY"] = policy
            script = step("Preflight") + "\n" + step("Publish crates from fresh evidence")
            result = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
                                    cwd=root, env=env, capture_output=True, timeout=10)
            effects = (root / "effects").read_text() if (root / "effects").exists() else ""
            retained = (root / ".shipper/preflight.json").read_text()
            return result, effects, retained

    def assert_refused(self, **kwargs):
        result, effects, _ = self.execute(**kwargs)
        self.assertNotEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "", "refused assessment reached publication")

    def test_narrow_approved_gap_keeps_the_report_honest(self):
        result, effects, retained = self.execute()
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "publish\n")
        self.assertEqual(json.loads(retained)["finishability"], "not_proven")

    def test_default_and_unknown_policies_refuse_the_gap(self):
        for policy in (None, "", "require_proven", "allow_unknown", "Proven"):
            with self.subTest(policy=policy):
                self.assert_refused(policy=policy)

    def test_proven_protocol_positive_is_separate_from_gap_policy(self):
        _, report = fixtures()
        report["finishability"] = report["outcome"]["status"] = "proven"
        report["gaps"] = []
        for package in report["packages"]:
            package["ownership_verified"] = True
        result, effects, _ = self.execute(report=report, policy=None)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(effects, "publish\n")
        self.assert_refused(report=report)

    def test_errors_and_malformed_reports_never_reach_publish(self):
        self.assert_refused(producer_exit=2)
        for raw in ("", "{", "null", "[]", "{}", "{}\n{}", "false"):
            with self.subTest(raw=raw):
                self.assert_refused(raw=raw)

    def test_unexecuted_checks_cannot_satisfy_the_proven_policy(self):
        for field, value in (("dry_run_status", "skipped"), ("dry_run_status", "unknown"),
                             ("owners_query_status", "unknown"), ("owners_query_status", None)):
            with self.subTest(field=field, value=value):
                _, report = fixtures()
                report["finishability"] = report["outcome"]["status"] = "proven"
                report["gaps"] = []
                for package in report["packages"]:
                    package["ownership_verified"] = True
                report["packages"][1][field] = value
                self.assert_refused(report=report, policy="require_proven")

    def test_identity_and_assessment_refusals(self):
        mutations = {
            "wrong_schema": lambda r: r.update(schema_version="unknown"),
            "wrong_plan": lambda r: r.update(plan_id="b" * 64),
            "missing_token": lambda r: r.update(token_detected=False),
            "wrong_finishability": lambda r: r.update(finishability="proven"),
            "wrong_outcome": lambda r: r["outcome"].update(status="failed"),
            "publication_claim": lambda r: r["outcome"].update(publication_performed=True),
            "failed_check": lambda r: r.update(failed_checks=[dict(id="local_dry_run", status="failed")]),
            "wrong_workspace_output": lambda r: r.update(dry_run_output="workspace dry-run skipped"),
            "empty_packages": lambda r: r.update(packages=[]),
            "wrong_order": lambda r: r["packages"].reverse(),
            "missing_package": lambda r: r["packages"].pop(),
            "extra_package": lambda r: r["packages"].append(copy.deepcopy(r["packages"][0])),
            "missing_gap": lambda r: r.update(gaps=[]),
            "extra_gap": lambda r: r["gaps"].append(dict(id="auth_unknown")),
            "wrong_gap": lambda r: r["gaps"][0].update(id="verification_skipped"),
            "wrong_gap_status": lambda r: r["gaps"][0].update(status="passed"),
            "partial_gap": lambda r: r["gaps"][0]["packages"].pop(),
            "foreign_gap": lambda r: r["gaps"][0].update(packages=["other@1.0.0", "app@1.0.0"]),
        }
        for name, mutate in mutations.items():
            with self.subTest(name=name):
                _, report = fixtures()
                mutate(report)
                self.assert_refused(report=report)

    def test_package_factual_status_and_identity_refusals(self):
        for field, value in (
            ("name", "other"), ("version", "2.0.0"),
            ("dry_run_status", "skipped"), ("dry_run_status", "unknown"),
            ("dry_run_status", "not_applicable"), ("dry_run_status", "failed"),
            ("dry_run_status", None), ("dry_run_passed", False),
            ("dry_run_output", "another transcript"),
            ("owners_query_status", "skipped"), ("owners_query_status", "unknown"),
            ("owners_query_status", "failed"), ("owners_query_status", None),
            ("ownership_verified", True), ("is_new_crate", True),
            ("already_published", True),
        ):
            with self.subTest(field=field, value=value):
                _, report = fixtures()
                report["packages"][1][field] = value
                self.assert_refused(report=report)
        for field in ("dry_run_status", "owners_query_status"):
            _, report = fixtures()
            del report["packages"][1][field]
            self.assert_refused(report=report)

    def test_later_package_failure_prevents_every_upload(self):
        _, report = fixtures()
        report["packages"][1].update(dry_run_status="failed", dry_run_passed=False)
        report["finishability"] = report["outcome"]["status"] = "failed"
        report["failed_checks"] = [dict(id="local_dry_run", status="failed", packages=["app@1.0.0"])]
        self.assert_refused(report=report)

    def test_missing_partial_and_contradictory_proofs_refuse_publication(self):
        for identity in ("local_dry_run", "owners_query"):
            for mutation in ("missing", "duplicate", "status", "packages"):
                with self.subTest(identity=identity, mutation=mutation):
                    _, report = fixtures()
                    item = next(p for p in report["proofs"] if p["id"] == identity)
                    if mutation == "missing":
                        report["proofs"].remove(item)
                    elif mutation == "duplicate":
                        report["proofs"].append(copy.deepcopy(item))
                    elif mutation == "status":
                        item["status"] = "failed"
                    else:
                        item["packages"].reverse()
                    self.assert_refused(report=report)
        _, report = fixtures()
        report["proofs"].append(dict(id="local_dry_run_partial", status="partial", packages=["core@1.0.0"]))
        self.assert_refused(report=report)
        del report["proofs"]
        self.assert_refused(report=report)

    def test_plan_refusals(self):
        for field, value in (("schema_version", "unknown"), ("plan_id", ""),
                             ("publishable_count", 1), ("packages", [])):
            with self.subTest(field=field):
                plan, _ = fixtures()
                plan[field] = value
                self.assert_refused(plan=plan)
        plan, _ = fixtures()
        plan["outcome"]["publication_performed"] = True
        self.assert_refused(plan=plan)


if __name__ == "__main__":
    unittest.main()
