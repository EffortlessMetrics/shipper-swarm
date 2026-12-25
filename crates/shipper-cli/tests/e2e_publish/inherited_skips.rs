//! A missing inherited version must stop the invocation before the next
//! package gets an attempt. Use the real CLI and a refusing Cargo adapter.
use super::*;

#[test]
#[serial_test::serial]
fn inherited_skip_preserves_a_nonempty_legacy_scope_only_with_its_own_markers() -> Result<()> {
    let registry = TestRegistry::new(vec![200, 200, 404, 200, 200, 200], 6, "{}");
    let fixture = ScopeFixture::new(&registry.base_url, true)?;
    // Keep an untouched pending predecessor before the selected suffix.
    let root = fixture.workspace.path();
    write_file(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"aardvark\", \"alpha\", \"beta\"]\nresolver = \"2\"\n",
    );
    write_file(
        &root.join("aardvark/Cargo.toml"),
        "[package]\nname = \"aardvark\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&root.join("aardvark/src/lib.rs"), "pub fn aardvark() {}\n");
    for args in [
        ["--resume-from", "beta", "publish"],
        ["--resume-from", "alpha", "resume"],
    ] {
        let first = fixture
            .command(false, true)
            .args(["--max-attempts", "0"])
            .args(args)
            .output()?;
        ensure!(first.status.code() == Some(2), "{first:?}");
    }
    let dir = &fixture.state_dir;
    let summary = dir.join("receipt.json");
    let path = dir.join("events.jsonl");
    let current = fs::read_to_string(&path)?;
    // The 0.4 sequential writer omitted already-terminal selected rows,
    // even after pending work. It did emit the matching skip marker.
    let legacy = current
        .split_inclusive('\n')
        .filter(|line| !line.contains("registry_policy_applied"))
        .collect::<String>();
    let mut receipt = fixture.read("receipt.json")?;
    let mut rows = receipt["packages"].as_array().unwrap().clone();
    ensure!(rows.len() == 2 && rows[1]["name"] == "beta" && rows[0]["state"]["state"] == "pending");
    rows.pop();
    receipt["packages"] = serde_json::Value::Array(rows);
    receipt["environment"]["shipper_version"] = "0.4.0".into();
    let explicit = serde_json::to_vec(&receipt)?;
    receipt.as_object_mut().unwrap().remove("execution_result");
    let bytes = serde_json::to_vec(&receipt)?;
    for (case, journal, raw) in [
        ("modern header", current, &bytes),
        ("explicit result", legacy.clone(), &explicit),
        (
            "wrong count",
            legacy.replace("\"package_count\":3", "\"package_count\":4"),
            &bytes,
        ),
        (
            "missing marker",
            legacy
                .split_inclusive('\n')
                .filter(|s| !s.contains("resume: state already skipped"))
                .collect(),
            &bytes,
        ),
    ] {
        fs::write(&path, &journal)?;
        fs::write(&summary, raw)?;
        let state = fs::read(dir.join("state.json"))?;
        ensure!(
            fixture.status()?["outcome"]["status"] == "evidence_disagreement",
            "{case}"
        );
        let denied = fixture
            .command(false, true)
            .args(["--max-attempts", "0", "resume"])
            .output()?;
        ensure!(
            denied.status.code() == Some(1) && denied.stdout.is_empty(),
            "{case}"
        );
        let error: serde_json::Value = serde_json::from_slice(&denied.stderr)?;
        ensure!(error["category"] == "state_conflict", "{case}");
        ensure!(fs::read(&summary)? == *raw && fs::read_to_string(&path)? == journal);
        ensure!(fs::read(dir.join("state.json"))? == state);
    }
    fs::write(&path, &legacy)?;
    fs::write(&summary, &bytes)?;
    let status = fixture.status()?;
    ensure!(
        status["outcome"]["status"] == "terminal"
            && status["outcome"]["execution_result"] == "partial_failure",
        "legacy partial receipt was rejected"
    );
    let recovery = fixture
        .command(false, true)
        .args(["--max-attempts", "0", "resume"])
        .output()?;
    ensure!(recovery.status.success(), "{recovery:?}");
    ensure!(fs::read_to_string(&path)?.starts_with(&legacy));
    ensure!(
        fixture.read("receipt.json")?["packages"]
            .as_array()
            .unwrap()
            .len()
            == 3
    );
    fixture.assert_no_publish();
    let alpha = "/api/v1/crates/alpha/0.1.0";
    let beta = "/api/v1/crates/beta/0.1.0";
    let prefix = "/api/v1/crates/aardvark/0.1.0";
    ensure!(registry.join() == [beta, beta, alpha, beta, prefix, alpha]);
    Ok(())
}

#[test]
#[serial_test::serial]
fn inherited_skip_blocks_then_recovers_without_replacing_evidence_on_refusal() -> Result<()> {
    for (parallel, dependency, target) in [
        (false, true, "alpha"),
        (true, true, "alpha"),
        // A parallel target includes the whole level, even an earlier sibling.
        (true, false, "beta"),
    ] {
        let registry = TestRegistry::new(vec![200, 404, 404, 503, 200, 200], 6, "{}");
        let fixture = ScopeFixture::new(&registry.base_url, dependency)?;
        // Seed in deterministic order, then allow either scheduler on resume.
        let first = fixture
            .command(false, true)
            .args(["--max-attempts", "0", "publish"])
            .output()?;
        ensure!(first.status.code() == Some(2), "{first:?}");
        let dir = &fixture.state_dir;
        let snapshot = || -> Result<_> {
            Ok([
                fs::read(dir.join("events.jsonl"))?,
                fs::read(dir.join("state.json"))?,
                fs::read(dir.join("receipt.json"))?,
            ])
        };
        let saved = snapshot()?;
        let status = fixture.status()?;
        ensure!(status["outcome"]["execution_result"] == "partial_failure");
        for json in [true, false] {
            let mut command = fixture.command(parallel, json);
            if !json {
                command.args(["--resume-from", target]);
            }
            let refused = command.args(["--max-attempts", "1", "resume"]).output()?;
            ensure!(refused.status.code() == Some(1), "{refused:?}");
            let error = std::str::from_utf8(&refused.stderr)?;
            ensure!(
                error.contains("alpha@0.1.0") && !error.contains("fixture-token"),
                "{error}"
            );
            if json {
                ensure!(refused.stdout.is_empty());
                let report: serde_json::Value = serde_json::from_str(error)?;
                ensure!(
                    report["category"] == "state_conflict"
                        && report["safe_to_resume"]["value"] == false
                );
                ensure!(report["next_action"]["kind"] == "inspect_events");
                ensure!(report["next_action"].get("command").is_none());
            } else {
                ensure!(error.contains("inconclusive") && error.contains("Safe to resume: no"));
            }
            ensure!(snapshot()? == saved);
            fixture.assert_no_publish();
        }

        let recovered = fixture
            .command(parallel, true)
            .args(["--max-attempts", "0", "resume"])
            .output()?;
        ensure!(recovered.status.success(), "{recovered:?}");
        let result: serde_json::Value = serde_json::from_slice(&recovered.stdout)?;
        ensure!(result["execution_result"] == "success" && result["skipped"] == 2);
        ensure!(result["outcome"]["next_action"]["kind"] == "none_complete");
        ensure!(snapshot()?[0].starts_with(&saved[0]));
        let history = fs::read_dir(dir)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("receipt.prior.")
            })
            .map(|entry| fs::read(entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        ensure!(history == [saved[2].clone()]);
        fixture.assert_no_publish();
        let alpha = "/api/v1/crates/alpha/0.1.0";
        let beta = "/api/v1/crates/beta/0.1.0";
        ensure!(registry.join() == [alpha, beta, alpha, alpha, alpha, beta]);
    }
    Ok(())
}
