use super::*;

#[test]
#[serial]
fn inherited_skip_receipt_needs_its_own_omission_evidence_and_a_possible_scope() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = Fixture::new(parallel, true);
        let plan = &mut fixture.ws.plan;
        let mut last = plan.packages[0].clone();
        last.name = "last".into();
        plan.packages.push(last);
        plan.dependencies
            .insert("later-sibling".into(), vec!["demo".into()]);
        plan.dependencies
            .insert("last".into(), vec!["later-sibling".into()]);
        fixture.registry.respond_with(&[200, 200, 200]);
        let first = fixture.with_cargo("71", || {
            run_publish(
                &fixture.ws,
                &fixture.opts,
                &mut CollectingReporter::default(),
            )
        })?;
        ensure!(first.execution_result == ExecutionResult::Success && first.packages.len() == 3);
        let path = events::events_path(&fixture.state_dir);
        let summary = state::receipt_path(&fixture.state_dir);
        let ordinary = fs::read_to_string(&path)?;
        let mut calls = 0;
        let second = without_network(&fixture, &mut calls)?.receipt;
        let markers = fs::read_to_string(&path)?;
        without_network(&fixture, &mut calls)?;
        let next = fs::read_to_string(&path)?;
        let open = next
            .strip_prefix(&markers)
            .context("later replay")?
            .split_inclusive('\n')
            .take_while(|line| !line.contains("execution_finished"))
            .collect::<String>();
        ensure!(open.matches("package_skipped").count() == 3);
        for (receipt, history) in [(&first, &ordinary), (&second, &markers)] {
            for extra in ["", open.as_str()] {
                fs::write(&path, format!("{history}{extra}"))?;
                for case in ["first", "last", "interior", "duplicate", "empty"] {
                    if case == "first" && history == &markers {
                        // Indistinguishable from a legitimate scoped invocation.
                        continue;
                    }
                    let mut damaged = receipt.clone();
                    match case {
                        "first" => damaged.packages.retain(|p| p.name != "demo"),
                        "last" => damaged.packages.retain(|p| p.name != "last"),
                        "interior" => damaged.packages.retain(|p| p.name != "later-sibling"),
                        "duplicate" => damaged.packages.push(damaged.packages[0].clone()),
                        _ => damaged.packages.clear(),
                    }
                    fs::write(&summary, serde_json::to_vec(&damaged)?)?;
                    let before = fixture.snapshot()?;
                    let error = without_network(&fixture, &mut calls)
                        .err()
                        .with_context(|| format!("accepted {case} receipt"))?;
                    ensure!(is_publish_admission_error(&error), "{error:#}");
                    ensure!(fixture.snapshot()? == before);
                }
            }
        }
        fs::write(&path, markers)?;
        fs::write(&summary, serde_json::to_vec(&second)?)?;
        fixture.opts.resume_from = Some("last".into());
        let narrow = without_network(&fixture, &mut calls)?.receipt;
        ensure!(narrow.packages.len() == 1 && narrow.packages[0].name == "last");
        fixture.opts.resume_from = None;
        ensure!(
            without_network(&fixture, &mut calls)?
                .receipt
                .packages
                .len()
                == 3
        );
        ensure!(calls == 0 && fixture.registry.hits() == 3 && fixture.cargo_calls() == 0);
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_legacy_terminal_replay_can_be_interrupted_without_a_journal_gap() -> Result<()> {
    for parallel in [false, true] {
        let fixture = Fixture::new(parallel, true);
        let mut state = init_state(&fixture.ws, &fixture.state_dir)?;
        for package in state.packages.values_mut() {
            package.state = PackageState::Skipped {
                reason: "already published".into(),
            };
        }
        state::save_state(&fixture.state_dir, &state)?;
        let mut calls = 0;
        let earlier = without_network(&fixture, &mut calls)?.receipt;
        let summary = state::receipt_path(&fixture.state_dir);
        let path = events::events_path(&fixture.state_dir);
        fs::remove_file(&path)?;
        without_network(&fixture, &mut calls)?;
        let complete = fs::read_to_string(&path)?;
        let rows = complete.split_inclusive('\n').collect::<Vec<_>>();
        let first = rows
            .iter()
            .position(|line| line.contains("package_skipped"))
            .context("first marker")?;
        for count in [first, first + 1, first + 2] {
            // Interrupt the first legacy replay after the header or a
            // prefix of its markers, before the new receipt is finalized.
            let prefix = rows[..count].concat();
            fs::write(&path, &prefix)?;
            // Markers from an unfinished replay cannot explain an
            // omission from an older receipt whose own journal is absent.
            let mut truncated = earlier.clone();
            truncated.packages.pop().context("last receipt row")?;
            fs::write(&summary, serde_json::to_vec(&truncated)?)?;
            let before = fixture.snapshot()?;
            let error = without_network(&fixture, &mut calls)
                .err()
                .context("replay excused earlier omission")?;
            ensure!(is_publish_admission_error(&error), "{error:#}");
            ensure!(fixture.snapshot()? == before);

            for with_receipt in [true, false] {
                fs::write(&path, &prefix)?;
                if with_receipt {
                    fs::write(&summary, serde_json::to_vec(&earlier)?)?;
                } else {
                    fs::remove_file(&summary)?;
                }
                let receipt = without_network(&fixture, &mut calls)?.receipt;
                ensure!(receipt.execution_result == ExecutionResult::Success);
                ensure!(fs::read_to_string(&path)?.starts_with(&prefix));
                ensure!(calls == 0 && fixture.registry.hits() == 0 && fixture.cargo_calls() == 0);
            }
        }
    }
    Ok(())
}

/// The fixture registry is available. Failing construction, before any GET,
/// distinguishes a genuinely local terminal path from a zero-request client.
fn without_network(fixture: &Fixture, calls: &mut usize) -> Result<PublishRunOutcome> {
    fixture.with_cargo("71", || {
        run_publish_with_state_requirement(
            &fixture.ws,
            &fixture.opts,
            &mut CollectingReporter::default(),
            true,
            |_, _, _| {
                *calls += 1;
                anyhow::bail!("registry client unavailable")
            },
        )
    })
}

#[test]
#[serial]
fn terminal_resume_finalizes_without_constructing_a_registry_client() -> Result<()> {
    for parallel in [false, true] {
        let fixture = Fixture::new(parallel, true);
        let mut state = init_state(&fixture.ws, &fixture.state_dir)?;
        let first = state.packages.get_mut("demo@0.1.0").context("demo")?;
        first.attempts = 1;
        first.state = PackageState::Published;
        state
            .packages
            .get_mut("later-sibling@0.1.0")
            .context("sibling")?
            .state = PackageState::Skipped {
            reason: "already present".into(),
        };
        state::save_state(&fixture.state_dir, &state)?;
        let mut calls = 0;
        for _ in 0..2 {
            let outcome = without_network(&fixture, &mut calls)?;
            ensure!(calls == 0 && fixture.registry.hits() == 0 && fixture.cargo_calls() == 0);
            ensure!(outcome.receipt.execution_result == ExecutionResult::Success);
            ensure!(outcome.receipt.packages.len() == 2);
            ensure!(
                serde_json::to_value(&outcome.state.packages)?
                    == serde_json::to_value(&state.packages)?
            );
            let saved = state::load_receipt(&fixture.state_dir)?.context("new receipt")?;
            ensure!(
                saved.execution_result == ExecutionResult::Success
                    && saved.plan_id == state.plan_id
            );
        }
        let log = events::EventLog::read_from_file(&events::events_path(&fixture.state_dir))?;
        let expected =
            validated_registry_identity(fixture.ws.plan.registry.clone(), &fixture.opts)?
                .sanitized_evidence();
        let (mut skips, mut policies, mut finishes) = (0, 0, 0);
        for row in log.all_events() {
            match &row.event_type {
                EventType::PackageSkipped { .. } => skips += 1,
                EventType::RegistryPolicyApplied { evidence } => {
                    ensure!(evidence == &expected);
                    policies += 1;
                }
                EventType::ExecutionFinished { .. } => finishes += 1,
                EventType::PackageAttempted { .. } | EventType::PackageStarted { .. } => {
                    anyhow::bail!("unexpected execution event")
                }
                _ => {}
            }
        }
        ensure!((skips, policies, finishes) == (4, 2, 2));
    }
    Ok(())
}

#[test]
#[serial]
fn unfinished_resume_needs_a_client_before_execution_starts() -> Result<()> {
    for parallel in [false, true] {
        for pending in [
            None,
            Some(PackageState::Pending),
            Some(PackageState::Uploaded),
        ] {
            let fixture = Fixture::new(parallel, true);
            let mut state = init_state(&fixture.ws, &fixture.state_dir)?;
            state.packages.get_mut("demo@0.1.0").context("demo")?.state = PackageState::Published;
            if let Some(progress) = pending {
                let sibling = state
                    .packages
                    .get_mut("later-sibling@0.1.0")
                    .context("sibling")?;
                sibling.attempts = u32::from(progress == PackageState::Uploaded);
                sibling.state = progress;
            } else {
                state.packages.remove("later-sibling@0.1.0");
            }
            state::save_state(&fixture.state_dir, &state)?;
            let before = fs::read(state::state_path(&fixture.state_dir))?;
            let mut calls = 0;
            let error = without_network(&fixture, &mut calls)
                .err()
                .context("unavailable client")?;
            ensure!(
                calls == 1 && error.to_string().contains("registry client unavailable"),
                "{error:#}"
            );
            ensure!(fixture.registry.hits() == 0 && fixture.cargo_calls() == 0);
            ensure!(fs::read(state::state_path(&fixture.state_dir))? == before);
            ensure!(!events::events_path(&fixture.state_dir).try_exists()?);
            ensure!(!state::receipt_path(&fixture.state_dir).try_exists()?);
        }
    }
    Ok(())
}
