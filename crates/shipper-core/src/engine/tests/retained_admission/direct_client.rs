use super::*;
use fixtures::AdmissionRegistry;

#[test]
#[serial]
fn direct_parallel_rejects_a_client_for_another_registry_before_admission() -> Result<()> {
    for retained in [false, true] {
        let fixture = Fixture::new(true, false);
        let other = AdmissionRegistry::new();
        // A wrong-client probe would skip the package based on another registry's answer.
        other.respond_with(&[200]);
        let mut supplied = if retained {
            fixture.seed_stop()?
        } else {
            // Model a caller with an initial projection but no durable execution.
            let seed = fixture.ws.workspace_root.join("seed");
            init_state(&fixture.ws, &seed)?
        };
        let before = serde_json::to_value(&supplied)?;
        let disk = fixture.snapshot()?;
        let calls = fixture.cargo_calls();
        let hits = fixture.registry.hits();
        let mut opts = fixture.opts.clone();
        opts.max_attempts = 2;
        opts.webhook.url = fixture.registry.url.clone();
        for field in ["authority", "name", "api", "index"] {
            let mut registry = fixture.ws.plan.registry.clone();
            match field {
                "authority" => {
                    registry.api_base = other.url.clone();
                    registry.index_base = Some(other.url.clone());
                }
                "name" => registry.name = "other".into(),
                "api" => registry.api_base.push_str("/other"),
                "index" => registry.index_base = Some(format!("{}/other", fixture.registry.url)),
                _ => unreachable!(),
            }
            let client = test_registry_client(registry)?;
            for force in [false, true] {
                opts.force = force;
                opts.force_resume = force;
                let mut reporter = CollectingReporter::default();
                let error = fixture
                    .with_cargo("71", || {
                        parallel::run_publish_parallel(
                            &fixture.ws,
                            &opts,
                            &mut supplied,
                            &fixture.state_dir,
                            &client,
                            &mut reporter,
                        )
                    })
                    .err()
                    .with_context(|| format!("accepted registry client {field} drift"))?;
                ensure!(is_publish_admission_error(&error), "{error:#}");
                let detail = format!("{error:#}");
                ensure!(detail.contains("registry client"), "{detail}");
                ensure!(!detail.contains(&fixture.registry.url) && !detail.contains(&other.url));
                ensure!(fixture.snapshot()? == disk && serde_json::to_value(&supplied)? == before);
                ensure!(fixture.registry.hits() == hits && other.hits() == 0);
                ensure!(fixture.cargo_calls() == calls);
                ensure!(
                    reporter.infos.is_empty()
                        && reporter.warns.is_empty()
                        && reporter.errors.is_empty()
                );
            }
        }
        // Restoring an equivalent client (including Cargo's sparse spelling)
        // must preserve the original target and allow a visible-version skip.
        let mut registry = fixture.ws.plan.registry.clone();
        registry.index_base = Some(format!("sparse+{}/", fixture.registry.url));
        let client = test_registry_client(registry)?;
        fixture.registry.respond_with(&[200]);
        let mut opts = fixture.opts.clone();
        opts.max_attempts = 2;
        let receipts = fixture.with_cargo("71", || {
            parallel::run_publish_parallel(
                &fixture.ws,
                &opts,
                &mut supplied,
                &fixture.state_dir,
                &client,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(receipts.len() == 1);
        ensure!(fixture.registry.hits() == hits + 1 && other.hits() == 0);
        ensure!(fixture.cargo_calls() == calls);
    }
    Ok(())
}
