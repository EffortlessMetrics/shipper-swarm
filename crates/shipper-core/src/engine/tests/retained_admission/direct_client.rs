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

#[test]
#[serial]
fn direct_parallel_preserves_the_clients_sparse_index_and_cache() -> Result<()> {
    let index = r#"{"name":"demo","vers":"0.1.0"}"#;
    for alias in [false, true] {
        let mut fixture = Fixture::new(true, false);
        let server = spawn_registry_server(
            std::collections::BTreeMap::from([(
                "/de/mo/demo".to_owned(),
                vec![(200, index.to_owned())],
            )]),
            1,
        );
        fixture.ws = planned_workspace(&fixture.ws.workspace_root, server.base_url.clone());
        let mut registry = fixture.ws.plan.registry.clone();
        if alias {
            registry.index_base = Some(format!("sparse+{}/", server.base_url));
        }
        let cache = fixture.ws.workspace_root.join("custom-cache");
        let client = test_registry_client(registry)?.with_cache_dir(cache.clone());
        let mut opts = fixture.opts.clone();
        opts.readiness.enabled = true;
        opts.readiness.method = crate::types::ReadinessMethod::Index;
        opts.registry_policies.clear();
        let mut supplied = init_state(&fixture.ws, &fixture.ws.workspace_root.join("seed"))?;
        let publish = |opts: &RuntimeOptions, supplied: &mut ExecutionState| {
            fixture.with_cargo("71", || {
                parallel::run_publish_parallel(
                    &fixture.ws,
                    opts,
                    supplied,
                    &fixture.state_dir,
                    &client,
                    &mut CollectingReporter::default(),
                )
            })
        };
        if alias {
            // Different spellings require policy validation for both URLs.
            // Trust configured on the client alone cannot establish that.
            let before = fixture.snapshot()?;
            let error = publish(&opts, &mut supplied)
                .expect_err("the runtime has not opted into loopback normalization");
            ensure!(is_publish_admission_error(&error), "{error:#}");
            ensure!(format!("{error:#}").contains("registry client"));
            ensure!(server.seen.lock().unwrap().is_empty());
            ensure!(!cache.exists() && fixture.snapshot()? == before);
            opts.registry_policies
                .clone_from(&fixture.opts.registry_policies);
        }
        let receipts = publish(&opts, &mut supplied)?;
        ensure!(receipts.len() == 1 && receipts[0].attempts == 0);
        ensure!(matches!(receipts[0].state, PackageState::Skipped { .. }));
        ensure!(fixture.cargo_calls() == 0 && fixture.registry.hits() == 0);
        ensure!(fs::read_to_string(cache.join("de/mo/demo"))? == index);
        ensure!(!fixture.state_dir.join("cache").exists());
        ensure!(server.seen.lock().unwrap().as_slice() == ["/de/mo/demo"]);
        server.join();
    }
    Ok(())
}
