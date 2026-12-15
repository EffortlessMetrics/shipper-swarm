use std::path::Path;

use shipper_types::PublishPolicy;
use tempfile::tempdir;

use shipper_config::ShipperConfig;

#[test]
fn default_toml_template_is_loadable_via_file_api() {
    let td = tempdir().expect("tempdir");
    let path = td.path().join(".shipper.toml");

    std::fs::write(&path, ShipperConfig::default_toml_template()).expect("write config template");

    let loaded = ShipperConfig::load_from_file(Path::new(&path)).expect("load template");
    assert_eq!(loaded.retry.max_attempts, 6);
    assert_eq!(loaded.output.lines, 50);
    assert_eq!(loaded.policy.mode, PublishPolicy::Safe);
}

#[test]
fn build_runtime_options_can_merge_cli_and_file_defaults_without_panic() {
    let config = ShipperConfig::default();
    let overrides = shipper_config::CliOverrides {
        output_lines: Some(99),
        ..Default::default()
    };

    let options = config.build_runtime_options(overrides);
    assert_eq!(options.output_lines, 99);
    assert!(!options.no_verify);
}

#[test]
#[serial_test::serial]
fn jitter_settings_require_finite_fractions_at_the_validation_boundary() {
    let td = tempdir().unwrap();
    let path = td.path().join(".shipper.toml");
    for (table, key) in [("retry", "jitter"), ("readiness", "jitter_factor")] {
        for value in ["nan", "+nan", "-nan", "inf", "-inf", "-0.01", "1.01"] {
            std::fs::write(&path, format!("[{table}]\n{key} = {value}\n")).unwrap();
            // Diagnostic loading can still inspect values before validation.
            let config = ShipperConfig::load_from_file_for_diagnostics(&path).unwrap();
            let message = format!("{table}.{key} must be between 0.0 and 1.0");
            assert_eq!(config.validate().unwrap_err().to_string(), message);
            let error = ShipperConfig::load_from_file(&path).unwrap_err();
            assert!(
                format!("{error:#}").contains(&message),
                "{value}: {error:#}"
            );
        }
        for value in ["0.0", "0.5", "1.0"] {
            std::fs::write(&path, format!("[{table}]\n{key} = {value}\n")).unwrap();
            ShipperConfig::load_from_file(&path).expect("inclusive jitter range");
        }
    }
}
