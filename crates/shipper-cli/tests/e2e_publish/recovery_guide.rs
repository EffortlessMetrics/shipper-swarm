//! Exercise the recovery guide through the same readers an operator uses.

use super::{Context, Result, checkout, fs, shipper_cmd, tempdir};
use shipper_core::state::events::events_path;
use shipper_core::state::execution_state::{
    CURRENT_RECEIPT_VERSION, CURRENT_STATE_VERSION, load_state, receipt_path, state_path,
};
use shipper_core::state::rebuild::{StateRebuildOptions, rebuild_state_from_events};
use shipper_core::types::{ExecutionResult, PackageState, Receipt};

fn example<'a>(guide: &'a str, heading: &str) -> &'a str {
    let section = guide.split_once(heading).expect("guide section").1;
    let section = section.split("\n##").next().expect("section body");
    let body = section.split_once("```json\n").expect("JSON example").1;
    body.split_once("```").expect("closed JSON example").0
}

#[test]
#[cfg_attr(shipper_packaged, ignore = "needs repository failure modes guide")]
#[serial_test::serial]
fn documented_state_and_event_log_agree_on_the_upload() -> Result<()> {
    let guide = checkout::fixture("docs/failure-modes.md");
    let state = example(&guide, "## State file format");
    let events = example(&guide, "### Event log");
    let dir = tempdir()?;
    let journal = events_path(dir.path());
    fs::write(state_path(dir.path()), state)?;
    fs::write(&journal, events)?;
    let saved = load_state(dir.path())?.context("documented state")?;
    assert_eq!(saved.state_version, CURRENT_STATE_VERSION);
    assert_eq!(
        serde_json::to_value(&saved)?,
        serde_json::from_str::<serde_json::Value>(state)?,
        "unknown or omitted fields in the current state example"
    );

    let output = shipper_cmd()
        .current_dir(dir.path())
        .args(["inspect-events", "--format", "json", "--state-dir"])
        .arg(dir.path())
        .assert()
        .success();
    let lines = |text: &str| {
        text.lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<serde_json::Result<Vec<_>>>()
    };
    assert_eq!(
        lines(std::str::from_utf8(&output.get_output().stdout)?)?,
        lines(events)?
    );

    // The excerpt covers the first package. A pending dependent has no events yet.
    let replay =
        rebuild_state_from_events(&journal, StateRebuildOptions::new(saved.registry.clone()))?;
    assert_eq!(replay.plan_id, saved.plan_id);
    assert_eq!(saved.packages.len(), 2);
    assert_eq!(saved.attempt_history.len(), 1);
    assert_eq!(replay.packages.len(), 1, "{:?}", replay.packages.keys());
    let key = "my-core@0.3.0";
    let progress = &replay.packages[key];
    assert_eq!(progress.state, PackageState::Published);
    assert_eq!(progress.attempts, 1);
    assert_eq!(
        serde_json::to_value(progress)?,
        serde_json::to_value(&saved.packages[key])?
    );
    assert_eq!(replay.attempt_history, saved.attempt_history);
    assert_eq!(saved.packages["my-cli@0.3.0"].state, PackageState::Pending);
    assert_eq!(fs::read_to_string(journal)?, events);
    assert_eq!(fs::read_to_string(state_path(dir.path()))?, state);
    Ok(())
}

#[test]
#[cfg_attr(shipper_packaged, ignore = "needs repository state files reference")]
#[serial_test::serial]
fn documented_receipt_reports_success_without_a_new_upload() -> Result<()> {
    let guide = checkout::fixture("docs/reference/state-files.md");
    let text = example(&guide, "### `receipt.json`");
    let dir = tempdir()?;
    let path = receipt_path(dir.path());
    fs::write(&path, text)?;
    let output = shipper_cmd()
        .current_dir(dir.path())
        .args(["inspect-receipt", "--format", "json", "--state-dir"])
        .arg(dir.path())
        .assert()
        .success();
    let receipt: Receipt = serde_json::from_slice(&output.get_output().stdout)?;
    assert_eq!(
        serde_json::to_value(&receipt)?,
        serde_json::from_str::<serde_json::Value>(text)?
    );
    assert_eq!(receipt.receipt_version, CURRENT_RECEIPT_VERSION);
    assert_eq!(receipt.execution_result, ExecutionResult::Success);
    assert_eq!(receipt.packages.len(), 1);
    let package = &receipt.packages[0];
    assert!(
        matches!(&package.state, PackageState::Skipped { reason } if reason == "already published")
    );
    assert_eq!(package.attempts, 0);
    assert!(package.evidence.attempts.is_empty());
    assert_eq!(fs::read_to_string(path)?, text);
    Ok(())
}
