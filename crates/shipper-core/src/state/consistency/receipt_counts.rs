//! Validate a prior receipt before preserving or retiring its active name.
//! Direct parallel calls in earlier releases could leave a genuine receipt
//! in place even after another invocation had advanced the retry counters.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Result, ensure};
use shipper_types::{
    EventType, ExecutionResult, ExecutionState, PackageState, PublishEvent, Receipt, ReleasePlan,
};

use super::{retained_count_predates_journal, trusted_resume_skip, verify_receipt_attempt_counts};
use crate::state::events::EventLog;
use crate::state::rebuild::{StateRebuildOptions, rebuild_state_from_prefix};

/// The 0.4.0 sequential writer omitted terminal packages even inside its
/// selected scope. Only the old wire format can reach this check. Its own
/// execution must have marked each omission. verify_prefix independently
/// checks the historical dispositions and attempt counts.
pub(super) fn legacy_omissions(
    plan: &ReleasePlan,
    receipt: &Receipt,
    log: &EventLog,
    rows: &BTreeSet<(&String, &String)>,
) -> bool {
    let recorded = |p: &&shipper_types::PlannedPackage| rows.contains(&(&p.name, &p.version));
    if plan.plan_id != receipt.plan_id
        || plan.packages.iter().filter(recorded).count() != rows.len()
    {
        return false;
    }
    // A scoped invocation can leave an untouched nonterminal prefix.
    // From the first ordinary row onwards every omission needs a marker.
    let omitted: BTreeSet<_> = plan
        .packages
        .iter()
        .skip_while(|p| !recorded(p))
        .filter(|p| !recorded(p))
        .map(|p| format!("{}@{}", p.name, p.version))
        .collect();
    let mut matched = false;
    for batch in log.all_events().split_inclusive(|e| {
        matches!(
            e.event_type,
            EventType::ExecutionFinished { .. } | EventType::ExecutionStopped { .. }
        )
    }) {
        let Some(start) = batch
            .iter()
            .rposition(|e| matches!(e.event_type, EventType::ExecutionStarted))
        else {
            continue;
        };
        let Some([header, planned, auth, rest @ .., end]) = batch.get(start..) else {
            continue;
        };
        if header.timestamp != receipt.started_at
            || !matches!(&end.event_type, EventType::ExecutionFinished { result } if *result == receipt.execution_result)
        {
            continue;
        }
        if !matches!(&planned.event_type, EventType::PlanCreated { plan_id, package_count }
            if plan_id == &receipt.plan_id && *package_count == plan.packages.len())
            || !matches!(&auth.event_type, EventType::AuthEvidenceRecorded { evidence }
                if Some(evidence) == receipt.auth_evidence.as_ref())
        {
            return false;
        }
        let mut marked = BTreeSet::new();
        for event in rest {
            if matches!(
                event.event_type,
                EventType::RegistryPolicyApplied { .. } | EventType::PlanCreated { .. }
            ) {
                return false;
            }
            if omitted.contains(&event.package)
                && (!matches!(&event.event_type, EventType::PackageSkipped { reason }
                    if matches!(reason.as_str(), "resume: state already skipped" | "resume: state already published"))
                    || !marked.insert(&event.package))
            {
                return false;
            }
        }
        if marked.len() != omitted.len() {
            return false;
        }
        matched = true;
    }
    matched
}

pub(crate) fn verify_retained_receipt_counts(
    path: &Path,
    log: &EventLog,
    state: &ExecutionState,
    receipt: &Receipt,
) -> Result<()> {
    let events = log.all_events();
    let mut start = None;
    let mut plan = None;
    let mut completed = false;
    let mut matched = false;
    let mut newer_start = false;
    for (index, event) in events.iter().enumerate() {
        match &event.event_type {
            EventType::ExecutionStarted => {
                start = Some(event.timestamp);
                plan = None;
                newer_start = matched;
            }
            EventType::PlanCreated { plan_id, .. } => {
                plan = Some(plan_id);
            }
            EventType::ExecutionFinished { result } => {
                completed |= start.is_some() && plan.is_some();
                if start == Some(receipt.started_at)
                    && plan == Some(&receipt.plan_id)
                    && *result == receipt.execution_result
                {
                    // A clock can repeat, and receipt.finished_at is a separate
                    // sample. Every matching history must support the counts.
                    let (prefix, later) = events.split_at(index + 1);
                    verify_prefix(path, prefix, later, state, receipt)?;
                    matched = true;
                    newer_start = false;
                }
                plan = None;
                start = None;
            }
            EventType::ExecutionStopped { .. } => {
                plan = None;
                start = None;
            }
            _ => {}
        }
    }
    // A legacy log without a complete execution header can only use the
    // retained state. Never silently fall back when an execution is present.
    ensure!(
        !completed || matched,
        "receipt attempt count has no matching execution header"
    );
    // No historical header grants an exemption by itself. A current
    // receipt must also agree with the reserved state, even on partial runs.
    if !matched
        && state
            .packages
            .values()
            .any(|p| matches!(p.state, PackageState::Skipped { .. }))
    {
        // No historical completion explains an older receipt. The legacy
        // terminal exception must not bless a partial transfer merely
        // because every package still has zero attempts.
        let mut findings = Vec::new();
        super::verify_receipt_matches_state(state, receipt, &mut findings);
        // No execution here completed with this receipt. In particular,
        // a later unfinished replay cannot justify its missing rows.
        super::verify_receipt_coverage(&[], state, receipt, &mut findings);
        ensure!(findings.is_empty(), "{}", findings.join("\n"));
        if state.packages.values().all(|p| {
            matches!(
                p.state,
                PackageState::Published | PackageState::Skipped { .. }
            )
        }) {
            ensure!(
                receipt.execution_result == ExecutionResult::Success
                    && !receipt.packages.is_empty(),
                "terminal skips conflict with the retained receipt without a matching journal"
            );
        }
    } else if !newer_start {
        verify_receipt_attempt_counts(state, receipt)?;
    }
    Ok(())
}

fn verify_prefix(
    path: &Path,
    prefix: &[PublishEvent],
    later: &[PublishEvent],
    state: &ExecutionState,
    receipt: &Receipt,
) -> Result<()> {
    let rebuilt = rebuild_state_from_prefix(
        path,
        prefix,
        StateRebuildOptions::new(receipt.registry.clone()).with_fallback_plan_id(&receipt.plan_id),
    )?;
    if rebuilt
        .packages
        .values()
        .any(|p| matches!(p.state, PackageState::Skipped { .. }))
    {
        // An ordinary skip still needs a row. Only a trusted resume
        // marker in the receipt's own execution can explain its omission.
        let mut findings = Vec::new();
        super::verify_receipt_coverage(prefix, &rebuilt, receipt, &mut findings);
        ensure!(findings.is_empty(), "{}", findings.join("\n"));
    }
    for package in &receipt.packages {
        let key = format!("{}@{}", package.name, package.version);
        if let Some(row) = rebuilt.packages.get(&key) {
            ensure!(
                row.state == package.state
                    || matches!(&row.state, PackageState::Skipped { reason }
                    if trusted_resume_skip(&package.state, reason)),
                "{key} receipt attempt count has no matching historical disposition"
            );
        }
        let attempts = match rebuilt.packages.get(&key) {
            Some(progress)
                if progress.attempts == 0
                    && retained_count_predates_journal(prefix, &key, &package.state) =>
            {
                // Zero can mean that an earlier count was never recorded.
                // The already-admitted state is usable only if no subsequent
                // numbered attempt could have changed its counter.
                ensure!(
                    !later.iter().any(|event| event.package == key
                        && matches!(event.event_type, EventType::PackageAttempted { .. })),
                    "{key} receipt attempt count is unproven after a later numbered attempt"
                );
                state
                    .packages
                    .get(&key)
                    .ok_or_else(|| {
                        anyhow::anyhow!("{key} receipt attempt count has no retained state")
                    })?
                    .attempts
            }
            Some(progress) => progress.attempts,
            None if package.state == PackageState::Pending => 0,
            None => anyhow::bail!("{key} receipt attempt count has no matching package evidence"),
        };
        ensure!(
            package.attempts == attempts,
            "{key} receipt attempt count drift: receipt says {} but its history supports {attempts}",
            package.attempts
        );
    }
    Ok(())
}
