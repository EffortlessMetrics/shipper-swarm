//! A missing inherited version must stop the invocation before the next
//! package gets an attempt. Use the real CLI and a refusing Cargo adapter.
use super::*;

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
