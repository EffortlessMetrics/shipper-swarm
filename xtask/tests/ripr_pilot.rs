//! Run the actual advisory command in an isolated checkout. No installed ripr required.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const PILOT: &str = "target/ripr/pilot";
const REPORT: &str = "target/policy/ripr-report.json";

fn run(root: &Path, path: &Path, mode: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["ripr-pr", "--timeout-ms", "450000"])
        .current_dir(root)
        .env("PATH", path)
        .env("PILOT_TEST_MODE", mode)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result = root.join(PILOT).join("shipper-result.json");
    serde_json::from_slice(&fs::read(result).unwrap()).unwrap()
}

fn assert_no_projection(root: &Path) {
    assert!(!root.join(REPORT).exists());
    assert!(!root.join(REPORT).with_extension("md").exists());
}

#[test]
fn unavailable_clears_only_generated_files() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let pilot = root.join(PILOT);
    fs::create_dir_all(&pilot).unwrap();
    fs::create_dir_all(root.join("target/policy")).unwrap();
    for name in [
        "pilot-summary.json",
        "pilot-summary.md",
        "repo-exposure.json",
        "repo-exposure.md",
        "agent-seam-packets.json",
        "shipper-result.json",
        "after.repo-exposure.json",
    ] {
        fs::write(pilot.join(name), "old").unwrap();
    }
    for name in [
        REPORT,
        "target/policy/ripr-report.md",
        "target/policy/other.md",
    ] {
        fs::write(root.join(name), "old").unwrap();
    }
    let result = run(root, root, "");
    assert_eq!(result["outcome"], "unavailable");
    assert!(result["exit_code"].is_null());
    assert_no_projection(root);
    assert_eq!(fs::read_dir(&pilot).unwrap().count(), 2);
    assert_eq!(
        fs::read_to_string(pilot.join("after.repo-exposure.json")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(root.join("target/policy/other.md")).unwrap(),
        "old"
    );
}

#[cfg(unix)]
mod with_tool {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn install(root: &Path) {
        let executable = root.join("ripr");
        fs::write(&executable, r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then echo 'ripr 0.5.0'; exit 0; fi
[ "$*" = 'pilot --root . --timeout-ms 450000' ] || exit 3
case "$PILOT_TEST_MODE" in
    no_output) exit 0 ;;
    cancelled) kill -TERM "$$" ;;
esac
for f in fixture/*; do
    if [ "$PILOT_TEST_MODE" = missing ] && [ "$f" = fixture/repo-exposure.md ]; then continue; fi
    /bin/cp "$f" target/ripr/pilot/
done
case "$PILOT_TEST_MODE" in
    error) exit 2 ;;
    malformed) echo '{' > target/ripr/pilot/pilot-summary.json ;;
    empty) : > target/ripr/pilot/pilot-summary.md ;;
    wrong_packets) echo '{"schema_version":"0.3","scope":"repo","packets_total":0,"packets":[]}' > target/ripr/pilot/agent-seam-packets.json ;;
    timeout) echo '{"schema_version":"0.2","tool":"ripr","scope":"repo","status":"partial","reason":"timeout","timeout_ms":450000}' > target/ripr/pilot/pilot-summary.json ;;
esac
"#).unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn fixture(root: &Path, findings: bool) {
        let dir = root.join("fixture");
        fs::create_dir_all(&dir).unwrap();
        let mut outputs = json!({});
        for (stem, extensions) in [
            ("pilot-summary", &["json", "md"][..]),
            ("repo-exposure", &["json", "md"][..]),
            ("agent-seam-packets", &["json"][..]),
        ] {
            for ext in extensions {
                outputs[format!("{}_{ext}", stem.replace('-', "_"))] =
                    json!(format!("{PILOT}/{stem}.{ext}"));
            }
        }
        let ids = if findings {
            json!([{"seam_id":"abc"}])
        } else {
            json!([])
        };
        let n = usize::from(findings);
        let summary = json!({
            "schema_version":"0.2", "tool":"ripr", "scope":"repo", "status":"complete",
            "root":".", "mode":"draft", "timeout_ms":450000, "max_seams":5,
            "config":{"state":"missing","path":null}, "outputs":outputs,
            "outputs_written":outputs.as_object().unwrap().keys().collect::<Vec<_>>(),
            "actionable_seams_total":n, "top_actionable_seams":ids
        });
        // Opaque seams still receive a packet despite being ineligible for a badge.
        let exposure = json!({
            "schema_version":"0.3", "scope":"repo",
            "metrics":{"seams_total":1, "headline_eligible":0, "opaque":n},
            "seams":[{"seam_id":"abc", "headline_eligible":false,
                      "grip_class":if findings {"opaque"} else {"strongly_gripped"}}]
        });
        let packets =
            json!({"schema_version":"0.3","scope":"repo","packets_total":n,"packets":ids});
        for (name, body) in [
            ("pilot-summary", summary),
            ("repo-exposure", exposure),
            ("agent-seam-packets", packets),
        ] {
            fs::write(dir.join(format!("{name}.json")), body.to_string()).unwrap();
        }
        fs::write(dir.join("pilot-summary.md"), format!("# RIPR Pilot Summary\n\n## What Was Inspected\n\n- Status: `complete`\n- Root: `.`\n- Mode: `draft`\n- Timeout: 450000 ms\n- Config: missing; using built-in defaults\n- Actionable seams: {n} total, showing up to 5\n")).unwrap();
        fs::write(dir.join("repo-exposure.md"), "# ripr repo exposure report\n\nSchema version: 0.3\nScope: repo\n\n## Summary\n\n| Class | Count |\n| --- | --- |\n| seams_total | 1 |\n| headline_eligible | 0 |\n").unwrap();
    }

    #[test]
    fn contradictory_reports_do_not_count_as_clean() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        install(root);
        let mut false_passes = Vec::new();
        for (name, before, after) in [
            ("repo-exposure.json", "strongly_gripped", "ungripped"),
            ("repo-exposure.json", "strongly_gripped", "unrecognised"),
            ("pilot-summary.md", "0 total", "2 total"),
            ("pilot-summary.md", "`complete`", "`partial`"),
            ("repo-exposure.md", "seams_total | 1", "seams_total | 2"),
            ("pilot-summary.json", "450000", "30000"),
            ("pilot-summary.json", "repo_exposure_md", "unknown_key"),
        ] {
            fixture(root, false);
            let path = root.join("fixture").join(name);
            let body = fs::read_to_string(&path).unwrap();
            assert!(body.contains(before));
            fs::write(path, body.replace(before, after)).unwrap();
            if run(root, root, "clean")["outcome"] != "partial" {
                false_passes.push(after);
            } else {
                assert_no_projection(root);
            }
        }
        assert!(
            false_passes.is_empty(),
            "accepted inconsistent reports {false_passes:?}"
        );
    }

    #[test]
    fn refuses_redirected_directories_and_concurrent_writers() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        fs::create_dir_all(root.join("target/ripr")).unwrap();
        let policy = root.join("target/policy");
        fs::create_dir(&policy).unwrap();
        fs::write(root.join(REPORT), "keep").unwrap();
        let refused = || {
            let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
                .arg("ripr-pr")
                .current_dir(root)
                .env("PATH", root)
                .output()
                .unwrap();
            assert!(!output.status.success(), "{output:?}");
            assert_eq!(fs::read_to_string(root.join(REPORT)).unwrap(), "keep");
        };
        let lock = fs::File::create(root.join("target/ripr/.pilot.lock")).unwrap();
        lock.try_lock().unwrap();
        refused();
        drop(lock);
        fs::remove_dir(root.join(PILOT)).unwrap();
        std::os::unix::fs::symlink(&policy, root.join(PILOT)).unwrap();
        refused();
    }

    #[test]
    fn hosted_cache_setup_is_limited_to_a_fresh_classification_directory() {
        let workflow = include_str!("../../.github/workflows/ripr.yml");
        let (_, block) = workflow
            .split_once(
                "      - name: Skip the disposable RIPR classification cache\n        run: |\n",
            )
            .unwrap();
        let (script, _) = block.split_once("\n\n").unwrap();
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let cache = root.join("target/ripr/cache/repo-seam-facts");
        let prepare = || {
            Command::new("bash")
                .args(["--noprofile", "--norc", "-c", script])
                .current_dir(root)
                .output()
                .unwrap()
        };
        // Root can write a mode-0555 directory. The hosted runner must refuse that case.
        let output = prepare();
        assert!(cache.is_dir());
        assert_eq!(
            fs::metadata(&cache).unwrap().permissions().mode() & 0o222,
            0
        );
        assert_eq!(
            output.status.success(),
            fs::File::create_new(cache.join("probe")).is_err()
        );
        fs::create_dir(root.join("target/ripr/cache/repo-file-facts")).unwrap();
        fs::create_dir(root.join(PILOT)).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
        let sentinel = cache.join("local");
        fs::write(&sentinel, "untouched").unwrap();
        assert!(!prepare().status.success());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
        assert_eq!(
            fs::metadata(cache).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn hosted_check_rejects_changes_after_analysis() {
        let workflow = include_str!("../../.github/workflows/ripr.yml");
        let (_, script) = workflow
            .split_once("          python3 -I - <<'PY'\n")
            .unwrap();
        let (script, _) = script.split_once("\n          PY\n").unwrap();
        let script = script
            .lines()
            .map(|line| line.strip_prefix("          ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        install(root);
        fixture(root, true);
        let result = root.join(PILOT).join("shipper-result.json");
        let summary = root.join("job-summary");
        let verify = |expected| {
            let output = Command::new("python3")
                .args(["-I", "-c", &script])
                .current_dir(root)
                .env("PILOT_VERSION", "0.5.0")
                .env("GITHUB_STEP_SUMMARY", &summary)
                .output()
                .unwrap();
            assert_eq!(output.status.success(), expected, "{output:?}");
        };
        let original = run(root, root, "findings");
        verify(true);
        assert!(
            fs::read_to_string(&summary)
                .unwrap()
                .contains("1 actionable")
        );
        for (key, replacement) in [
            ("exit_code", json!(2)),
            ("exit_code", json!(false)),
            ("schema_version", json!(true)),
            ("actionable_seams_total", json!(true)),
            ("outcome", json!("completed_clean")),
            ("actionable_seams_total", json!(4)),
            ("tool_version", json!("ripr 0.4.0")),
            ("args", json!(["pilot", "--base", "changed"])),
        ] {
            let mut edited = original.clone();
            edited[key] = replacement;
            fs::write(&result, edited.to_string()).unwrap();
            verify(false);
        }
        fs::write(&result, original.to_string()).unwrap();
        for path in [
            root.join(REPORT),
            root.join(PILOT).join("agent-seam-packets.json"),
        ] {
            let mut bytes = fs::read(&path).unwrap();
            bytes[0] ^= 1;
            fs::write(&path, &bytes).unwrap();
            verify(false);
            bytes[0] ^= 1;
            fs::write(&path, bytes).unwrap();
        }
        verify(true);
        run(root, root, "timeout");
        verify(false);
        fixture(root, false);
        run(root, root, "clean");
        verify(true);
    }

    #[test]
    fn projects_only_this_runs_complete_output() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        install(root);
        fixture(root, false);
        let clean = run(root, root, "clean");
        assert_eq!(clean["outcome"], "completed_clean");
        assert_eq!(clean["actionable_seams_total"], 0);
        fixture(root, true);
        let findings = run(root, root, "findings");
        assert_eq!(findings["outcome"], "completed_with_findings");
        assert_eq!(findings["actionable_seams_total"], 1);
        assert_eq!(findings["exit_code"], 0);
        assert_eq!(findings["tool_version"], "ripr 0.5.0");
        for ext in ["json", "md"] {
            let name = format!("pilot-summary.{ext}");
            let native = fs::read(root.join(PILOT).join(&name)).unwrap();
            assert_eq!(
                fs::read(root.join(REPORT).with_extension(ext)).unwrap(),
                native
            );
            use sha2::{Digest, Sha256};
            assert_eq!(
                findings["files"][name]["sha256"],
                hex::encode(Sha256::digest(native))
            );
        }
        for (mode, outcome) in [
            ("error", "failed"),
            ("no_output", "partial"),
            ("missing", "partial"),
            ("malformed", "partial"),
            ("empty", "partial"),
            ("wrong_packets", "partial"),
            ("timeout", "timed_out"),
            ("cancelled", "cancelled"),
        ] {
            let result = run(root, root, mode);
            assert_eq!(result["outcome"], outcome, "{mode}");
            assert!(result["actionable_seams_total"].is_null());
            if mode == "error" {
                assert_eq!(result["exit_code"], 2);
            }
            if mode == "timeout" {
                assert_eq!(result["exit_code"], 0);
                assert!(root.join(PILOT).join("pilot-summary.json").exists());
            }
            assert_no_projection(root);
        }
    }
}
