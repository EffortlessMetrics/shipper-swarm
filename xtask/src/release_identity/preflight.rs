//! Gate this repository's release train on the report, not just the CLI exit.
//! The CLI can successfully report a failed or inconclusive assessment.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};

use super::{EXPECTED_PUBLISHABLE_PACKAGES, ReleaseIdentity, validate_identity};

#[derive(Deserialize)]
struct Outcome {
    status: String,
    publication_performed: bool,
}

#[derive(Deserialize)]
struct Registry {
    name: String,
    api_base: String,
    index_base: Option<String>,
}

#[derive(Deserialize)]
struct Plan {
    schema_version: String,
    outcome: Outcome,
    plan_id: String,
    registry: Registry,
    publishable_count: usize,
    packages: Vec<Planned>,
}

#[derive(Deserialize)]
struct Planned {
    order: usize,
    name: String,
    version: String,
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
    proofs: Vec<EvidenceItem>,
    gaps: Vec<EvidenceItem>,
    packages: Vec<Checked>,
}

#[derive(Deserialize)]
struct EvidenceItem {
    id: String,
    status: String,
    packages: Vec<String>,
}

#[derive(Deserialize)]
struct Checked {
    name: String,
    version: String,
    ownership_verified: bool,
    owners_query_status: String,
    dry_run_passed: bool,
    dry_run_status: String,
    dry_run_output: String,
    is_new_crate: bool,
    already_published: bool,
}

fn read<T: DeserializeOwned>(directory: &Path, name: &str) -> Result<T> {
    let bytes = fs::read(directory.join(name)).with_context(|| format!("cannot read {name}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("invalid {name}"))
}

fn approved_plan(directory: &Path) -> Result<(Plan, ReleaseIdentity)> {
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
    for (index, planned) in plan.packages.iter().enumerate() {
        ensure!(
            planned.order == index + 1
                && remaining.remove(planned.name.as_str())
                && planned.version == identity.approved_version,
            "release plan contains an invalid position, name or version"
        );
    }
    Ok((plan, identity))
}

pub(crate) fn verify_plan(directory: &Path) -> Result<()> {
    let (plan, _) = approved_plan(directory)?;
    println!(
        "Verified crates.io plan for {} packages",
        plan.publishable_count
    );
    Ok(())
}

pub(crate) fn verify(directory: &Path) -> Result<()> {
    let (plan, identity) = approved_plan(directory)?;
    let report: Report = read(directory, "preflight.json")?;
    ensure!(
        report.schema_version == "shipper.preflight.v1"
            && report.plan_id == plan.plan_id
            && report.outcome.status == report.finishability
            && !report.outcome.publication_performed
            && report.token_detected
            && report.failed_checks.is_empty(),
        "preflight did not satisfy the current plan. Inspect preflight.json before proceeding"
    );

    let packages = plan
        .packages
        .iter()
        .map(|p| format!("{}@{}", p.name, p.version))
        .collect::<Vec<_>>();
    let authority_gap = identity.preflight_authority_policy == "public_owners_unverified"
        && report.finishability == "not_proven"
        && report.gaps.len() == 1
        && exact_evidence(
            &report.gaps,
            "ownership_unverified",
            "not_proven",
            &packages,
        );
    let proven = identity.preflight_authority_policy == "require_proven"
        && report.finishability == "proven"
        && report.gaps.is_empty();
    ensure!(
        proven || authority_gap,
        "preflight authority gap has no matching protected approval, or contains other gaps"
    );
    ensure!(
        exact_evidence(&report.proofs, "local_dry_run", "passed", &packages)
            && !report
                .proofs
                .iter()
                .any(|item| item.id == "local_dry_run_partial")
            && (!authority_gap
                || exact_evidence(&report.proofs, "owners_query", "completed", &packages)),
        "missing or contradictory preflight check evidence"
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
            checked.dry_run_passed
                && checked.dry_run_status == "passed"
                && !checked.is_new_crate
                && checked.owners_query_status == "passed"
                && checked.ownership_verified != authority_gap,
            "missing dry-run or existing-crate evidence for {}",
            planned.name
        );
        ensure!(
            !checked.already_published,
            "version already published for {}. Inspect the prior release before recovery",
            planned.name
        );
    }

    // Require the actual workspace transcript as well as typed per-package status.
    let evidence = fs::read_to_string(directory.join("preflight_workspace_verify.txt"))
        .context("workspace dry-run evidence is missing")?;
    ensure!(
        evidence.lines().next() == Some("workspace dry-run: exit_code=0"),
        "workspace dry-run did not succeed"
    );
    println!(
        "Release preflight accepted for all {} planned updates; authority policy: {}",
        plan.publishable_count, identity.preflight_authority_policy
    );
    Ok(())
}

fn exact_evidence(items: &[EvidenceItem], id: &str, status: &str, packages: &[String]) -> bool {
    let mut matching = items.iter().filter(|item| item.id == id);
    matches!(matching.next(), Some(item) if item.status == status && item.packages == packages)
        && matching.next().is_none()
}
