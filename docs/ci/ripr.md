# ripr — Static Mutation-Exposure Analysis

Use [ripr](https://github.com/EffortlessMetrics/ripr) to find behavior that
tests might miss. Start at the workspace root with the version used in CI.

```sh
cargo install ripr --locked --version 0.5.0
cargo xtask ripr-pr --timeout-ms 450000
```

Start with `target/ripr/pilot/shipper-result.json`. If the scan completed,
open `target/ripr/pilot/pilot-summary.md` for the top recommendations.
Check the affected code against your diff before deciding what to test.

## What ripr Does

`ripr` is **static mutation-exposure analysis**. The pinned 0.5.0 pilot checks whether tests could detect changes in the checked-out repository. Its report can include code untouched by the PR. Run mutation testing separately to execute concrete mutants.

During drafting, run `cargo xtask ripr-pr` locally to check the following.

```text
For this behavior, do the current tests include
an assertion or check that would catch the changed behavior?
```

Under the hood ripr uses the RIPR model — **Reachability**, **Infection**, **Propagation**, **Revealability** — to classify each probe's exposure evidence.

Use each tool to answer a different question.

| Tier | Question |
|---|---|
| **Coverage** | Did this code execute under the test suite? |
| **ripr** | Does the changed behavior appear exposed to a meaningful test oracle? |
| **Mutation testing** | Did the tests fail when a concrete mutant was run? |

## Advisory Status

`ripr` is advisory. Findings and analysis failures do not block a merge.

Suppressions for findings that are intentionally untested are receipted in `policy/ripr-suppressions.toml`. Each suppression requires a reason and an owner.

## When ripr Runs

The queue selects `ripr` when the reviewed PR changes any of these paths.

```
crates/**
xtask/**
Cargo.toml
Cargo.lock
ripr.toml
policy/ripr-suppressions.toml
.github/workflows/ripr.yml
```

It also runs on `workflow_dispatch`. Only verified same-repository PRs reach the queue.
The pilot runs on GitHub-hosted Ubuntu 24.04.
The job has 30 minutes for installation, analysis and artifact upload.

Cargo downloads and the pinned executable have separate caches. The tool
cache is keyed by Ubuntu image, architecture and version. A miss or version
mismatch builds from the tool's own lockfile. Every run checks the version,
analyzes the current checkout and compares both projections with the native
summary. After a version bump, a manual run on `main` can populate the
cache for subsequent groups. A cache miss needs no intervention.

The hosted runner performs one scan. It leaves the pinned tool's
`target/ripr/cache/repo-seam-facts` directory read-only to avoid cloning
and serializing several gigabytes of classifications that no later step
reads. RIPR computes the same report in memory. File-level caching and
all five native outputs stay enabled. A cache-store warning in a latency
trace is expected for that directory. Local runs keep RIPR's own cache
defaults.

The pilot analyzes the full checkout. `--base origin/main` is accepted for
compatibility and has no effect on the analysis. Compare a finding with the
actual patch before attributing it to the PR.

## Concurrency

A new run on the same ref cancels the previous analysis. A push to a PR does not start a job. Match the report to the group SHA under review.

## How to Read a ripr Report

The wrapper records the child result separately from its own advisory exit.
In GitHub Actions, check **Verify complete repository analysis** and the
`ripr-pr` artifact from the current run and attempt. The artifact keeps the
`ripr/` and `policy/` directories without their local `target/` prefix.
Retention is 30 days. A missing or expired artifact leaves no verifiable
report, even if the job is green.

| Outcome in `ripr/pilot/shipper-result.json` | What to do |
|---|---|
| `completed_clean` | The scan found zero actionable seams under the current policy. Continue with the normal tests. |
| `completed_with_findings` | Check `actionable_seams_total` and inspect `agent-seam-packets.json` for suggested tests. The count covers the whole checkout, including opaque seams. |
| `timed_out` | Retry with a larger `--timeout-ms`. The pinned tool can exit zero after writing a partial summary. |
| `partial` | Inspect the native files for missing, malformed or inconsistent output. Rerun with the pinned CLI. |
| `failed` | Inspect the tool diagnostic, exit code and `ripr.toml`. A nonzero exit cannot certify findings. |
| `cancelled` | The wrapper observed an interrupt or termination signal in the child. Run again. |
| `unavailable` | Check `ripr --version` and install the pinned CLI if needed. |

An interrupted wrapper or failed installation can leave no result at all.
Treat absence as unavailable. Local filesystem errors, redirected output
directories and a second concurrent wrapper can stop the command before it
writes a result. Resolve the error before using any files left on disk.

Each run clears just the previous result, five native pilot outputs and
two policy copies. Only a successful child with a complete repository
report can populate `target/policy/ripr-report.{json,md}`. The wrapper checks
the summary, the exposure and packet inventories, and both Markdown headers.
CI verifies the native sizes and SHA-256 digests against the result, then
compares both policy copies byte for byte. Partial native files stay available
for diagnosis. Each job must supply its own verified result.

Findings classify each probe's evidence via `[severity.findings]` in `ripr.toml`. The canonical severity assignments (out of the box):

| Finding shape | Default severity |
|---|---|
| `exposed` | `info` |
| `weakly_exposed` | `warning` |
| `reachable_unrevealed` | `warning` |
| `no_static_path` | `warning` |
| `infection_unknown` | `warning` |
| `propagation_unknown` | `note` |
| `static_unknown` | `note` |

ripr also classifies seam-level grip via `[severity.seams]` (off/info/warning/note across `weakly_gripped`, `ungripped`, `reachable_unrevealed`, etc.). The pilot's "Top recommendation" surfaces the highest-leverage seam first.

## When to Act on ripr Findings

**Act on `warning` findings in trust-critical crates first:** if the changed behavior is `weakly_exposed` or `reachable_unrevealed` and lives in `shipper-core`, `shipper-encrypt`, `shipper-output-sanitizer`, `shipper-cargo-failure`, `shipper-sparse-index`, or `shipper-registry`, write or strengthen the test, or add a suppression with justification.

**Consider acting on warnings elsewhere:** if a gap is small and a test is cheap to write, write it. If the path is covered by BDD or integration tests not visible to ripr, note this in the suppression receipt.

**`info` and `note` findings are advisory context.** They are not failures; review them when convenient.

## Triggering Targeted Mutation

If `ripr` raises a `warning`-level finding in a trust-critical crate that you want execution-backed confirmation for, add the `mutation` or `full-ci` label before the next queue entry. To check changed files locally, run `cargo xtask mutants-pr --changed --base origin/main` after fetching the base. Prioritize these trust-critical crates.

- `shipper-core` (publish, reconcile, readiness, state)
- `shipper-encrypt`
- `shipper-output-sanitizer`
- `shipper-cargo-failure`
- `shipper-sparse-index`
- `shipper-registry`

## ripr Configuration

`ripr.toml` at the workspace root carries the schema ripr 0.5.0 expects:

```toml
[analysis]
mode = "draft"
include_unchanged_tests = true

[oracles]
snapshot_strength = "medium"
mock_expectation_strength = "medium"
broad_error_strength = "weak"

[severity.findings]
# … per-finding severity per `ripr init --root . --dry-run` ...

[severity.seams]
# … per-seam-shape severity per `ripr init --root . --dry-run` ...

[suppressions]
path = "policy/ripr-suppressions.toml"
```

Regenerate the canonical defaults at any time with `ripr init --root . --dry-run` and reconcile against the live file. The only deliberate divergence Shipper carries is the `[suppressions].path` override (Shipper keeps suppressions in `policy/` for ledger consistency rather than ripr's default `.ripr/suppressions.toml`).

## Suppression Format

```toml
[[suppression]]
finding_id = "ripr-2026-001"
path = "crates/shipper-core/src/engine/execute_package.rs"
owner = "engine-team"
reason = "Covered by BDD publish_resume.feature scenarios not visible to ripr."
created = "2026-05-12"
review_after = "2026-08-12"
```

`finding_id`, `path`, `owner`, and `reason` are required by ripr. `created` and `review_after` are Shipper conventions added so suppressions age out in line with the rest of `policy/`.

## Weekly Mutation Scope

The [mutation workflow](../../.github/workflows/mutation.yml) runs on
Sundays at 04:00 UTC in the development repository. The weekly and manual
jobs exercise `shipper-duration`, `shipper-types` and `shipper-config`.
The label-selected queue job covers changed production Rust files against
the verified group base. See [test evidence lanes](test-evidence-lanes.md)
for budgets and interpretation.

## xtask Integration

```bash
# Run ripr's zero-config pilot against the current workspace.
cargo xtask ripr-pr

# Use CI's 450-second analysis budget and faster report hashing.
# The short command above uses ripr's default 30-second budget.
cargo --config profile.dev.package.sha2.opt-level=3 xtask ripr-pr --base origin/main --timeout-ms 450000

# Regenerate the public README badge endpoints.
cargo xtask repo-ripr-badge-artifacts
```

The Cargo override optimizes `sha2` for this invocation. It leaves the
workspace profiles unchanged. The wrapper runs `ripr pilot --root .`
in the current checkout. A missing
binary produces an install hint and an advisory success exit. For scripts,
read the recorded outcome before opening either policy copy.

Use `ripr pilot --help` to see the supported modes and output options.

## Repo Badges

The pilot and the public README badges (`ripr` and `ripr+`) both cover
the whole repository. The badges use a separate ready-mode check and count
headline-eligible seams. Opaque seams can contribute to the pilot total
without increasing the badge count. The pilot never updates the badges.

Both endpoint JSON files are committed to `badges/` and served via `raw.githubusercontent.com`:

| Path | Shields URL |
|---|---|
| `badges/ripr.json` | `https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/EffortlessMetrics/shipper/main/badges/ripr.json` |
| `badges/ripr-plus.json` | `https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/EffortlessMetrics/shipper/main/badges/ripr-plus.json` |

The schema is the standard Shields endpoint shape:

```json
{
  "schemaVersion": 1,
  "label": "ripr",
  "message": "<count>",
  "color": "<brightgreen|yellowgreen|orange|red>"
}
```

Regenerate with:

```bash
cargo xtask repo-ripr-badge-artifacts
```

The command requires `ripr` on PATH (unlike `cargo xtask ripr-pr` which is advisory-only locally). It runs `ripr check --root . --mode ready --format repo-exposure-json`, extracts `metrics.headline_eligible`, maps the count to a Shields color via thresholds `0 -> brightgreen`, `1..=99 -> yellowgreen`, `100..=999 -> orange`, `1000+ -> red`, and writes both endpoint files.

`ripr+` is upstream-aligned naming kept here for pairing. In the current implementation both badges project the same `headline_eligible` count; differentiating `ripr+` to add unsuppressed test-efficiency findings is upstream territory and deferred.

Refresh cadence is intentionally manual: run the command locally and commit the regenerated badges in their own PR. The badge is a repo health endpoint, not a PR tax.
