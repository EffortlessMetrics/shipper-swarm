//! Preserve superseded receipts under the invocation lock.
//! Historical files never authorize recovery.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::state::{events, execution_state as state};
use crate::types::{
    EventType, ExecutionResult, ExecutionState, PackageState, Receipt, ReleasePlan, RuntimeOptions,
};

pub(super) enum PriorReceipt {
    Absent(PathBuf),
    Present {
        source: PathBuf,
        bytes: Vec<u8>,
        history: Option<PathBuf>,
    },
}

// Do not run local Cargo/rustc version probes to fill a legacy fingerprint
// during admission. This view is never written back or shown to the operator.
fn decode(bytes: &[u8]) -> Option<Receipt> {
    if let Ok(receipt) = serde_json::from_slice::<Receipt>(bytes) {
        return Some(receipt);
    }
    let mut legacy = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let fields = legacy.as_object_mut()?;
    let version = fields
        .entry("receipt_version")
        .or_insert_with(|| state::MINIMUM_SUPPORTED_VERSION.into());
    if version.as_str()? != state::MINIMUM_SUPPORTED_VERSION {
        return None;
    }
    fields.entry("environment").or_insert_with(|| {
        serde_json::json!({
            "shipper_version": "", "os": "", "arch": ""
        })
    });
    serde_json::from_value(legacy).ok()
}

// A prior explicit plan override may have produced a receipt under a
// different plan ID than the original execution snapshot. Require its
// own journal segment. A new force flag cannot establish this history.
fn matching_segment(dir: &Path, expected_plan: &str, completed: Option<&Receipt>) -> Result<bool> {
    let log = events::EventLog::read_from_file(&events::events_path(dir))
        .map_err(|_| anyhow::anyhow!("cannot verify the prior receipt against events"))?;
    let mut matches = false;
    let mut started = false;
    let mut planned = false;
    for event in log.all_events() {
        match &event.event_type {
            EventType::ExecutionStarted => {
                matches = false;
                started = completed.is_none_or(|r| event.timestamp == r.started_at);
                planned = false;
            }
            EventType::PlanCreated { plan_id, .. } => planned = started && plan_id == expected_plan,
            EventType::ExecutionFinished { result }
                if planned && completed.is_some_and(|r| *result == r.execution_result) =>
            {
                matches = true;
                started = false;
                planned = false;
            }
            EventType::ExecutionFinished { .. } | EventType::ExecutionStopped { .. } => {
                matches = false;
                started = false;
                planned = false;
            }
            _ => {}
        }
    }
    Ok(matches || (completed.is_none() && planned))
}

/// Earlier versions kept the first plan ID in state even after a forced
/// run began against a different plan. Require a matching segment of
/// the explicitly requested plan. Direct parallel calls leave the
/// segment open and may leave an older receipt for separate retention.
pub(super) fn verify_previous_override(
    dir: &Path,
    prior: &ExecutionState,
    report: &crate::types::ReconciliationReport,
    opts: &RuntimeOptions,
) -> Result<()> {
    let mut projected = prior.clone();
    projected.plan_id.clone_from(&report.plan_id);
    if matching_segment(dir, &report.plan_id, None)? {
        return crate::state::consistency::verify_unfinished_consistency(
            &events::events_path(dir),
            &projected,
            Some(report),
        )
        .context("cannot verify the unfinished plan override");
    }
    let source = state::receipt_path(dir);
    ensure!(
        fs::symlink_metadata(&source)?.is_file(),
        "expected a regular receipt file"
    );
    let receipt = decode(&fs::read(&source)?).context("cannot verify the prior plan override")?;
    ensure!(
        receipt.plan_id == report.plan_id
            && matching_segment(dir, &receipt.plan_id, Some(&receipt))?,
        "the earlier override lacks a matching finalized receipt and journal"
    );
    super::bootstrap::validate_same_registry(&prior.registry, &receipt.registry, opts)?;
    crate::state::consistency::verify_finalization_consistency(
        &events::events_path(dir),
        &projected,
        &receipt,
        Some(report),
    )
    .context("cannot verify the previous plan override")
}

impl PriorReceipt {
    pub(super) fn inspect(
        dir: &Path,
        retained: Option<&ExecutionState>,
        plan: &ReleasePlan,
        opts: &RuntimeOptions,
    ) -> Result<Self> {
        let source = state::receipt_path(dir);
        let metadata = match fs::symlink_metadata(&source) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Absent(source)),
            result => result.context("cannot inspect the existing receipt")?,
        };
        ensure!(metadata.is_file(), "expected a regular receipt file");
        let bytes = fs::read(&source).context("cannot read the existing receipt")?;
        let receipt = decode(&bytes)
            .context("cannot read the existing receipt. Preserve and inspect it before resuming")?;
        ensure!(
            state::validate_receipt_version(&receipt.receipt_version).is_ok(),
            "cannot resume with an unsupported receipt version"
        );
        let prior = retained.context("a receipt requires retained execution state")?;
        super::bootstrap::validate_same_registry(&prior.registry, &receipt.registry, opts)?;
        ensure!(
            receipt.plan_id == prior.plan_id
                || matching_segment(dir, &receipt.plan_id, Some(&receipt))?,
            "the prior receipt disagrees with the retained plan"
        );
        // Preserve a completed receipt through a failed skip on the same
        // plan. A direct parallel call can change the plan without writing
        // a new receipt, even when its selected packages are all terminal.
        if receipt.execution_result == ExecutionResult::Success
            && prior.plan_id == plan.plan_id
            && receipt.plan_id == plan.plan_id
            && plan.packages.iter().all(|package| {
                let key = crate::runtime::execution::pkg_key(&package.name, &package.version);
                prior.packages.get(&key).is_some_and(|p| {
                    matches!(
                        p.state,
                        PackageState::Published | PackageState::Skipped { .. }
                    )
                })
            })
        {
            return Ok(Self::Present {
                source,
                bytes,
                history: None,
            });
        }
        let digest = hex::encode(Sha256::digest(&bytes));
        let history = dir.join(format!("receipt.prior.{digest}.json"));
        ensure!(
            matches!(fs::symlink_metadata(&history), Err(error) if error.kind() == ErrorKind::NotFound),
            "cannot retain the prior receipt. Inspect the history path before resuming"
        );
        Ok(Self::Present {
            source,
            history: Some(history),
            bytes,
        })
    }

    /// No reporter callback or file check makes a subsequent rename safe
    /// against replacement. A hard link creates a new name exclusively.
    /// Never remove the active name until both names contain the exact
    /// inspected bytes. A failed link leaves the original receipt in place.
    pub(super) fn retain(self) -> Result<()> {
        let (source, bytes, history) = match self {
            Self::Absent(path) => {
                ensure!(
                    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound),
                    "a receipt appeared during preparation"
                );
                return Ok(());
            }
            Self::Present {
                source,
                bytes,
                history,
            } => (source, bytes, history),
        };
        let matches = |path: &Path| -> Result<bool> {
            Ok(fs::symlink_metadata(path)?.is_file() && fs::read(path)? == bytes)
        };
        ensure!(matches(&source)?, "the receipt changed during preparation");
        let Some(history) = history else {
            return Ok(());
        };
        fs::hard_link(&source, &history)
            .context("could not retain the prior receipt without overwriting history")?;
        state::fsync_parent_dir(&history);
        ensure!(
            matches(&history)? && matches(&source)?,
            "the receipt changed while retaining history"
        );
        fs::remove_file(&source).context("failed to retire the previous receipt")?;
        state::fsync_parent_dir(&source);
        Ok(())
    }
}
