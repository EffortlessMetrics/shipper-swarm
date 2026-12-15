//! Validate the workspace configuration guide through the real CLI and runtime.

use std::fs;

use assert_cmd::Command;
use tempfile::tempdir;

#[test]
#[serial_test::serial]
fn configuration_reference_examples_validate_and_apply() {
    let guide = include_str!("../../../docs/configuration.md").replace("\r\n", "\n");
    let td = tempdir().unwrap();
    let path = td.path().join("example.toml");
    let mut checked_retry = false;
    let mut checked_rehearsal = false;
    let mut checked_webhook = false;
    for block in guide.split("```toml\n").skip(1) {
        let (example, _) = block.split_once("\n```").expect("closed TOML example");
        fs::write(&path, example).unwrap();
        Command::new(assert_cmd::cargo::cargo_bin!("shipper-cli"))
            .current_dir(td.path())
            .args(["config", "validate", "--quiet", "--path"])
            .arg(&path)
            .assert()
            .success()
            .stdout("")
            .stderr("");

        // Valid TOML can still select a preset or contain ignored settings.
        let config = shipper_config::ShipperConfig::load_from_file(&path).unwrap();
        let options = config.build_runtime_options(Default::default());
        let has_table = |header| example.lines().any(|line| line.trim() == header);
        if has_table("[retry]") {
            assert_eq!(options.max_attempts, config.retry.max_attempts);
            assert_eq!(options.max_delay, config.retry.max_delay);
            checked_retry |= options.max_attempts == 3;
        }
        if has_table("[rehearsal]") {
            assert_eq!(options.rehearsal_registry.as_deref(), Some("staging"));
            checked_rehearsal = true;
        }
        if has_table("[webhook]") {
            assert_eq!(options.webhook.timeout_secs, 10);
            assert!(options.webhook.url.is_empty());
            checked_webhook = true;
        }
    }
    assert!(checked_retry, "missing retry migration example");
    assert!(checked_rehearsal, "missing rehearsal example");
    assert!(checked_webhook, "missing webhook example");
}
