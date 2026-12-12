//! Gate this repository's release train on the report, not just the CLI exit.
//! The CLI can successfully report a failed or inconclusive assessment.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use sha2::{Digest, Sha256};

use super::{EXPECTED_PUBLISHABLE_PACKAGES, ReleaseIdentity, validate_identity};

#[derive(Deserialize, PartialEq)]
struct Outcome {
    status: String,
    publication_performed: bool,
}

#[derive(Deserialize, PartialEq)]
struct Registry {
    name: String,
    api_base: String,
    index_base: Option<String>,
}

#[derive(Deserialize, PartialEq)]
struct Plan {
    schema_version: String,
    outcome: Outcome,
    plan_id: String,
    registry: Registry,
    publishable_count: usize,
    packages: Vec<Planned>,
}

#[derive(Deserialize, PartialEq)]
struct Planned {
    order: usize,
    name: String,
    version: String,
    dependencies: Vec<String>,
}

#[derive(Deserialize)]
struct Report {
    schema_version: String,
    outcome: Outcome,
    plan_id: String,
    finishability: String,
    token_detected: bool,
    dry_run_output: String,
    failed_checks: Vec<IgnoredAny>,
    gaps: Vec<IgnoredAny>,
    packages: Vec<Checked>,
}

#[derive(Deserialize)]
struct Checked {
    name: String,
    version: String,
    ownership_verified: bool,
    dry_run_passed: bool,
    dry_run_output: String,
    is_new_crate: bool,
    already_published: bool,
}

fn read<T: DeserializeOwned>(directory: &Path, name: &str) -> Result<T> {
    let bytes = fs::read(directory.join(name)).with_context(|| format!("cannot read {name}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("invalid {name}"))
}

fn approved_plan(directory: &Path) -> Result<Plan> {
    let identity: ReleaseIdentity = read(directory, "release-identity.json")?;
    let plan: Plan = read(directory, "plan.txt")?;
    validate_identity(&identity)?;

    ensure!(
        plan.schema_version == "shipper.plan.v1"
            && plan.plan_id.len() == 64
            && plan.plan_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            && plan.registry.name == identity.registry
            && plan.registry.api_base == "https://crates.io"
            && matches!(
                plan.registry.index_base.as_deref(),
                None | Some("https://index.crates.io")
            )
            && plan.outcome.status == "planned"
            && !plan.outcome.publication_performed,
        "expected an approved, non-publishing crates.io plan"
    );
    let mut remaining: BTreeSet<_> = EXPECTED_PUBLISHABLE_PACKAGES.iter().copied().collect();
    ensure!(
        plan.publishable_count == remaining.len() && plan.packages.len() == remaining.len(),
        "release plan package count differs from the approved workspace"
    );
    // Match shipper-core's compute_plan_id. A consistently reordered plan
    // and preflight must not borrow a different train's durable identity.
    let mut digest = Sha256::new();
    digest.update(plan.registry.api_base.as_bytes());
    digest.update(b"\n");
    for (index, planned) in plan.packages.iter().enumerate() {
        ensure!(
            planned.order == index + 1
                && remaining.remove(planned.name.as_str())
                && planned.version == identity.approved_version,
            "release plan contains an invalid position, name or version"
        );
        digest.update(format!("{}@{}\n", planned.name, planned.version));
    }
    ensure!(
        plan.plan_id == hex::encode(digest.finalize()),
        "plan ID does not bind the approved registry and package order"
    );
    Ok(plan)
}

pub(crate) fn verify_plan(directory: &Path) -> Result<()> {
    let plan = approved_plan(directory)?;
    println!(
        "Verified crates.io plan for {} packages",
        plan.publishable_count
    );
    Ok(())
}

pub(crate) fn verify(directory: &Path, current_plan: Option<&Path>) -> Result<()> {
    let plan = approved_plan(directory)?;
    if let Some(path) = current_plan {
        // Paths and human-readable ordering explanations vary across runners.
        // The package sequence and workspace dependency edges must agree.
        let current: Plan = serde_json::from_slice(&fs::read(path)?)
            .context("invalid plan from the approved checkout")?;
        ensure!(
            current == plan,
            "retained plan differs from the approved checkout"
        );
    }
    let report: Report = read(directory, "preflight.json")?;
    ensure!(
        report.schema_version == "shipper.preflight.v1"
            && report.plan_id == plan.plan_id
            && report.outcome.status == "proven"
            && !report.outcome.publication_performed
            && report.finishability == "proven"
            && report.token_detected
            && report.failed_checks.is_empty()
            && report.gaps.is_empty(),
        "preflight did not prove the current plan. Inspect preflight.json before proceeding"
    );

    ensure!(
        report.packages.len() == plan.publishable_count
            && report
                .dry_run_output
                .starts_with("workspace dry-run: exit_code=0;"),
        "expected a complete report and successful workspace dry run"
    );
    for (planned, checked) in plan.packages.iter().zip(&report.packages) {
        ensure!(
            checked.name == planned.name && checked.version == planned.version,
            "preflight package identity or order differs from the approved train"
        );
        ensure!(
            checked.dry_run_output == report.dry_run_output,
            "inconsistent workspace dry-run evidence for {}",
            planned.name
        );
        ensure!(
            checked.ownership_verified && checked.dry_run_passed && !checked.is_new_crate,
            "missing dry-run or existing-crate ownership evidence for {}",
            planned.name
        );
        ensure!(
            !checked.already_published,
            "version already published for {}. Inspect the prior release before recovery",
            planned.name
        );
    }

    // A skipped workspace dry-run can still leave per-package checks true.
    let evidence = fs::read_to_string(directory.join("preflight_workspace_verify.txt"))
        .context("workspace dry-run evidence is missing")?;
    ensure!(
        evidence.lines().next() == Some("workspace dry-run: exit_code=0"),
        "workspace dry-run did not succeed"
    );
    println!(
        "Release preflight verified for all {} planned updates",
        plan.publishable_count
    );
    Ok(())
}
