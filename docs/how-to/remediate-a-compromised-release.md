# How-to: Remediate a Compromised Release

You shipped a release. Later you discover that one or more crates in that
release are compromised: a CVE, a leaked token in a debug impl, a broken build
artifact. You need to contain new resolves, publish clean successors, and keep
an audit trail that explains what happened.

This guide uses Shipper's current proof-backed remediation boundary:

- `shipper remediate --dry-run` writes a reviewable
  `.shipper/remediation-plan.json` artifact.
- `shipper remediate --execute-plan` executes only the reviewed containment
  yanks recorded in that artifact.
- Fix-forward remains an operator step: Shipper suggests successor versions,
  but does not edit manifests or publish replacements for you.
- Live crates.io remediation is an operator action. PR CI proves the guarded
  execution path with fake Cargo and mock surfaces, not live registry yanks.

> **Containment is not undo.** `cargo yank` prevents new resolves for a
> version; it does not invalidate existing `Cargo.lock` pins or remove already
> downloaded bytes. Existing consumers still need a clean successor and a
> `cargo update`.

## Prerequisites

- A `receipt.json` from the compromised release, usually
  `.shipper/receipt.json`.
- The crate name and version where the compromise starts.
- An incident reason from a CVE, audit report, security ticket, or operator
  note.
- Registry credentials only if you choose to execute yanks. The dry-run plan
  only needs the receipt and workspace context.

## Step 1 - Generate a Remediation Plan

Start with a dry run. This is the safest default because it creates the
evidence artifact before any irreversible registry action:

```bash
shipper remediate --dry-run \
  --from-receipt .shipper/receipt.json \
  --crate my-lib \
  --target-version 0.3.0 \
  --reason "CVE-2026-0001: token leak via Debug impl"
```

This writes:

```text
.shipper/remediation-plan.json
```

The plan records:

- source receipt path
- target crate and version
- affected packages
- reverse-topological yank order
- fix-forward suggestions
- risk notes
- command sequence for reviewed containment

No yanks, manifest edits, or publishes happen during `--dry-run`. The durable
artifact also redacts the operator-supplied reason text and uses a placeholder
in generated commands, so incident details do not leak into uploaded evidence
unless you deliberately record them elsewhere.

## Step 2 - Review the Plan

Inspect `.shipper/remediation-plan.json` before execution. At minimum, confirm:

- `source_receipt` points at the compromised release receipt.
- `target.crate` and `target.version` match the bad crate version.
- `affected_packages` covers the expected downstream crates.
- `yank_order` is dependents-first.
- `fix_forward_suggestions` is publish-directional.
- `risk_notes` match the current support boundary.
- `command_sequence` describes the same packages. Treat it as review material.
  The executor reads `yank_order` and uses the selected registry. Do not run
  the placeholder commands as a script.

Keep the plan with the incident record. It is the evidence object that explains
which containment action was reviewed.

## Step 3 - Execute Containment, If Approved

Confirm the registry name, Cargo configuration and permission to yank each
version. The command starts immediately without a confirmation prompt.
For a reviewed crates.io plan, run

```bash
shipper remediate --registry crates-io --execute-plan .shipper/remediation-plan.json
```

This command consumes the reviewed artifact and runs only the recorded yank
steps. It does not edit manifests, publish fix-forward successors, or invent new
commands. It halts on the first failed yank and records `PackageYanked` event
evidence.

An unusable event-log destination stops the command before Cargo starts. If
event persistence fails after Cargo has run, the command stops the remaining
plan and returns a nonzero incomplete-evidence error even with `--quiet`.
Preserve the available files and reconcile the observed Cargo result with the
registry before taking another containment action. A local write failure does
not establish that the registry effect failed.
Execution accepts `--format text`; `--format json` is rejected before any effect.
Use JSON with `remediate --dry-run` to inspect the planning artifact.

Select the same single registry recorded in the reviewed artifact, for example
`shipper --registry private remediate --execute-plan .shipper/remediation-plan.json`.
The legacy `[registry]` configuration also supplies this target; an explicit
`--registry` overrides it. A mismatch is refused before any yank or evidence
write. `yank` and `remediate` reject `--registries` and `--all-registries`.
Cargo receives the selected registry explicitly, including `crates-io` when
that is the target, regardless of Cargo's configured default.

When using `--manifest-path` from another directory, Cargo runs in the selected
workspace and relative state paths resolve there. An absolute `--state-dir`
is used unchanged. Give `--plan` and `--execute-plan` a path accessible from the
caller's directory; guarded remediation still accepts only the reviewed file
in the effective state directory.

The planning commands `plan-yank` and `fix-forward` also use that state
directory for their default receipt. An explicit `--from-receipt` path is
resolved from the caller's directory unless absolute.

For a one-off operator action you can still use the lower-level primitive:

```bash
shipper yank \
  --registry crates-io \
  --crate my-lib \
  --version 0.3.0 \
  --reason "CVE-2026-0001: token leak via Debug impl" \
  --mark-compromised
```

Direct yanks and yank plans can record the reason verbatim in terminal
output, events and receipt annotations. Use a non-sensitive incident ID.
Use this direct path only when you intentionally want to combine live yank
execution with receipt annotation for a known crate version. Prefer the
dry-run plan when the compromise may affect multiple workspace crates.

`--mark-compromised` checks that the receipt belongs to the selected registry and
contains the package entry before the yank, then rechecks and amends the receipt
after recording the event.
If that amendment fails, the command returns nonzero while retaining the
recorded yank event. Repair the receipt from retained evidence rather than
repeating the yank to retry a local annotation.

## Step 4 - Plan the Fix-Forward

After `remediate --execute-plan`, review `fix_forward_suggestions` in
the approved `.shipper/remediation-plan.json`. The command records yank
events and leaves the receipt unchanged. Do not repeat a yank to add a
receipt annotation.

If the receipt already has entries marked compromised, for example from
a direct `yank --mark-compromised`, you can also use the receipt-based
`fix-forward` command.

```bash
shipper fix-forward --from-receipt .shipper/receipt.json
```

A review line for a published package marked compromised looks like this.

```text
  1. my-lib: 0.3.0 -> 0.3.0-next
```

`-next` is a placeholder. Choose an appropriate, unused release version
such as `0.3.1` after checking the registry. An empty result means the receipt
has no matching published entries. Check the original incident plan and
receipt. Never repeat a yank or hand-edit the receipt to populate this list.

`fix-forward` is planning only. It does not edit `Cargo.toml` and does not
invoke `shipper publish`.

The operator steps are:

1. Bump the compromised crate to a clean successor version.
2. Bump any workspace crate that should travel with it.
3. Commit the version changes as part of the incident trail.
4. Run the normal Shipper release path.

## Step 5 - Publish the Clean Successors

Keep the incident evidence intact. Resolve any active or interrupted
release first. Once containment is complete, use a clean checkout of the
reviewed successor commit with its own fresh state directory. Commit
`/.shipper/` in the root `.gitignore`. The incident state belongs to the
old plan. A standalone preflight does not retire it.

```bash
shipper plan
shipper preflight --preflight-only
```

Confirm the new plan, registry and `PROVEN` verdict. In 0.5, a completed
preflight can exit `0` even if the verdict is `FAILED` or `NOT PROVEN`.
Obtain explicit release approval before running `shipper publish`.

Shipper's publish engine handles topological order, retry/backoff, ambiguous
outcome reconciliation, state, events, and receipts. See the
[release runbook](../release-runbook.md) for the production-release checklist.

The new receipt records the successor versions. Downstream users still need to
upgrade their lockfiles to the clean chain.

## Optional: Generate a Yank Plan Without `remediate`

Use `plan-yank` to review the affected versions from the matching workspace
and receipt. The default includes all published entries. `--starting-crate`
restricts the list to that crate and its transitive dependents using the
current workspace graph. `--compromised-only` selects entries already marked
compromised. Check which yanks have already happened before planning any more.

```bash
shipper plan-yank --registry private --starting-crate core-lib
```

Numbered text is for review only. Never pipe it into a shell. For a private
registry, save the JSON to a new file and check that the command succeeded.

```bash
shipper plan-yank --registry private --starting-crate core-lib \
  --reason INC-42 --format json > yank-plan.json
```

Review `registry`, `plan_id`, every reason and the dependents-first order in
`entries`. The registry in the plan comes from the receipt. Verify it against
the selected registry and Cargo configuration. Only after explicit approval,
execute the reviewed file using the matching single registry.

```bash
shipper yank --registry private --plan yank-plan.json
```

This runs immediately and records results in `events.jsonl`. A failure
can follow successful yanks. Check the registry and events before further
action. `--plan` does not mark receipt entries compromised. Keep this file
separate from the `remediation-plan.json` used by `remediate --execute-plan`.

## Worked Example

Scenario: you released `core@0.3.0` and `app@0.3.0` as a linked workspace.
Later you discover `core@0.3.0` leaks a credential. `app@0.3.0` is not bad on
its own, but it depends on the bad `core`, so it may need containment and a
clean successor.

```bash
# 1. Generate the reviewed plan.
shipper remediate --dry-run \
  --from-receipt .shipper/receipt.json \
  --crate core \
  --target-version 0.3.0 \
  --reason "CVE-2026-0001"

# 2. Review .shipper/remediation-plan.json.
```

After explicit approval of the recorded containment steps, execute the plan.

```bash
shipper remediate --registry crates-io --execute-plan .shipper/remediation-plan.json
```

Review the successor suggestions from that same plan.

```bash
jq '.fix_forward_suggestions[] | {name, current_version, suggested_successor}' \
  .shipper/remediation-plan.json
```

For this example, update `core` and `app` to `0.3.1` and adjust their
dependency requirements as needed. Commit and review the changes.
Complete the checks and approval in step 5 before publishing.
After successful containment and publication:

- `core@0.3.0` is contained if its reviewed yank step succeeded.
- `app@0.3.0` is contained if the plan included and executed it.
- Verify that both `core@0.3.1` and `app@0.3.1` are visible on the registry.
- Existing users run `cargo update -p core -p app` to move to the clean chain.

## What Remediation Does Not Cover

- **Lockfile invalidation.** Yanking does not force downstream lockfiles to
  update.
- **Automatic version bumping.** Shipper suggests fix-forward versions; you edit
  manifests and commit the changes.
- **Automatic successor publishing.** Shipper does not publish clean successors
  from a remediation plan.
- **Consumer notifications.** Publish RustSec advisories, release notes, or
  other disclosure material through your normal security process.
- **Live-registry proof in PR CI.** The guarded execution tests use fake Cargo
  and mock surfaces. Live crates.io yanks remain an explicit operator action.

## See Also

- [Inspect state, events, and receipts](inspect-state-and-receipts.md) -
  understand the audit trail that remediation commands read and write.
- [Release runbook](../release-runbook.md) - the standard publish procedure for
  Step 5.
- [Receipt-driven remediation spec](../specs/SHIPPER-SPEC-0008-receipt-driven-remediation.md) -
  support boundary and proof map.
- [Remediate pillar on the roadmap](../../ROADMAP.md) - where this fits in
  Shipper's release-closure model.
