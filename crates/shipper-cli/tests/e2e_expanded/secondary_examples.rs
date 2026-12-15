//! Exercise the examples printed by the real CLI. Never evaluate help as shell code.

use super::*;
use serial_test::serial;
use std::time::Duration;

fn help(command: &str) -> String {
    let output = shipper_cmd()
        .args(command.split_ascii_whitespace())
        .arg("--help")
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{command}"
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn secondary_help_shows_examples_and_scopes_global_flags() {
    for command in [
        "ci",
        "ci github-actions",
        "ci gitlab",
        "ci circleci",
        "ci azure-devops",
        "config",
        "config init",
        "config validate",
        "completion",
        "clean",
        "rehearse",
        "inspect-events",
        "inspect-receipt",
        "plan-yank",
        "yank",
        "fix-forward",
        "remediate",
    ] {
        let text = help(command);
        let prefix = format!("shipper {command}");
        assert!(
            text.lines().any(|line| {
                let line = line.trim_start();
                line.strip_prefix("Example: ")
                    .unwrap_or(line)
                    .starts_with(&prefix)
            }),
            "missing example for {command}: {text}"
        );
        for flag in [
            "--force-resume",
            "--webhook-secret",
            "--max-concurrent",
            "--retry-jitter",
        ] {
            assert!(!text.contains(flag), "irrelevant {flag} in {command}");
        }
        // Hiding inherited options from help must not remove parser support.
        shipper_cmd()
            .args(command.split_ascii_whitespace())
            .args(["--force-resume", "--help"])
            .assert()
            .success();
    }
    assert!(help("yank").contains("no confirmation prompt"));
    assert!(help("remediate").contains("without prompting"));
    assert!(!help("plan-yank").contains("through `sh`"));
    assert!(help("clean").contains("reconciliation.json"));
    assert!(!help("config init").contains("--manifest-path"));
    assert!(help("config validate").contains("--allow-loopback"));
}

// Pin the example and invoke exactly those arguments, with any stdout
// redirection handled in the fixture. No shell, real registry or stdin needed.
fn example(root: &Path, line: &str) -> Command {
    let (args, _) = line.split_once(" > ").unwrap_or((line, ""));
    let command = args.split_ascii_whitespace().next().unwrap();
    assert!(
        help(command)
            .lines()
            .any(|l| l.trim() == format!("shipper {line}")),
        "{line}"
    );
    let mut cmd = shipper_cmd();
    cmd.current_dir(root)
        .timeout(Duration::from_secs(15))
        .env("CARGO_NET_OFFLINE", "true")
        .args(args.split_ascii_whitespace());
    cmd
}

#[test]
#[serial]
fn secondary_examples_review_before_fake_containment() {
    for mode in ["direct", "plan", "remediate"] {
        let td = tempdir().unwrap();
        let root = td.path();
        create_multi_crate_workspace(root);
        let state = root.join(".shipper");
        let receipt = state.join("receipt.json");
        write_remediation_receipt(&receipt);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        value["registry"]["name"] = "private".into();
        fs::write(&receipt, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        let before = fs::read(&receipt).unwrap();
        let log = root.join("calls.log");
        let cargo = write_fake_yank_cargo(root, false);
        let run = |line| {
            let output = example(root, line)
                .env("SHIPPER_CARGO_BIN", &cargo)
                .env("SHIPPER_FAKE_CARGO_LOG", &log)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{line}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };

        let execute = match mode {
            "direct" => "yank --registry private --crate core-lib --version 0.2.0 --reason INC-42",
            "plan" => {
                let text = run("plan-yank --registry private --starting-crate core-lib");
                assert!(text.contains("review only") && text.contains("1. top-app@0.4.0"));
                let json = run(
                    "plan-yank --registry private --starting-crate core-lib --reason INC-42 --format json > yank-plan.json",
                );
                let plan: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(plan["registry"], "private");
                assert_eq!(plan["entries"][0]["name"], "top-app");
                fs::write(root.join("yank-plan.json"), json).unwrap();
                "yank --registry private --plan yank-plan.json"
            }
            "remediate" => {
                let text = run(
                    "remediate --registry private --dry-run --crate core-lib --target-version 0.2.0 --reason INC-42",
                );
                assert!(text.contains("registry: private") && text.contains("1. top-app@0.4.0"));
                assert!(state.join("remediation-plan.json").is_file());
                "remediate --registry private --execute-plan .shipper/remediation-plan.json"
            }
            _ => unreachable!(),
        };
        let text = run("fix-forward --from-receipt .shipper/receipt.json");
        assert!(text.contains("placeholders") && text.contains("core-lib: 0.2.0 -> 0.2.0-next"));
        let plan: serde_json::Value =
            serde_json::from_str(&run("fix-forward --format json")).unwrap();
        assert_eq!(plan["steps"][0]["suggested_successor"], "0.2.0-next");
        assert!(!log.exists() && !state.join("events.jsonl").exists());
        assert_eq!(fs::read(&receipt).unwrap(), before);
        assert!(run(execute).is_empty());
        let calls = fs::read_to_string(&log).unwrap();
        let mut expected = vec!["yank core-lib --version=0.2.0 --registry private"];
        if mode != "direct" {
            expected.insert(0, "yank top-app --version=0.4.0 --registry private");
        }
        assert_eq!(calls.lines().collect::<Vec<_>>(), expected);
        assert_eq!(
            read_jsonl(&state.join("events.jsonl")).len(),
            expected.len()
        );
        assert_eq!(fs::read(&receipt).unwrap(), before);
    }
}

#[test]
#[serial]
fn secondary_examples_setup_and_cleanup() {
    let td = tempdir().unwrap();
    let root = td.path();
    example(root, "config init --output release.toml")
        .assert()
        .success();
    example(root, "config validate --path release.toml")
        .assert()
        .success();
    example(root, "completion bash")
        .assert()
        .success()
        .stdout(contains("complete"));
    let steps = example(root, "ci github-actions > shipper-release-steps.yml")
        .output()
        .unwrap();
    assert!(steps.status.success());
    let yaml: yaml_serde::Value = yaml_serde::from_slice(&steps.stdout).unwrap();
    assert!(yaml.is_sequence());
    assert!(!root.join("shipper-release-steps.yml").exists());

    create_multi_crate_workspace(root);
    let state = root.join(".shipper");
    for dir in [&state, &state.join("private")] {
        write_remediation_receipt(&dir.join("receipt.json"));
        write_file(&dir.join("reconciliation.json"), "{}");
        write_file(&dir.join("events.jsonl"), "");
        write_file(&dir.join("preflight-only-test.events.jsonl"), "");
    }
    example(root, "clean --keep-receipt").assert().success();
    for dir in [&state, &state.join("private")] {
        assert!(dir.join("receipt.json").exists() && dir.join("reconciliation.json").exists());
        assert!(
            !dir.join("events.jsonl").exists()
                && !dir.join("preflight-only-test.events.jsonl").exists()
        );
    }
}
