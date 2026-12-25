use super::*;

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
        without_network(&fixture, &mut calls)?;
        let path = events::events_path(&fixture.state_dir);
        let complete = fs::read_to_string(&path)?;
        let rows = complete.split_inclusive('\n').collect::<Vec<_>>();
        let first = rows
            .iter()
            .position(|line| line.contains("package_skipped"))
            .context("first marker")?;
        for count in [first, first + 1, first + 2] {
            // Interrupt the first legacy replay after the header or a
            // prefix of its markers, before the new receipt is finalized.
            fs::remove_file(state::receipt_path(&fixture.state_dir))?;
            let prefix = rows[..count].concat();
            fs::write(&path, &prefix)?;
            let receipt = without_network(&fixture, &mut calls)?.receipt;
            ensure!(receipt.execution_result == ExecutionResult::Success);
            ensure!(fs::read_to_string(&path)?.starts_with(&prefix));
            ensure!(calls == 0 && fixture.registry.hits() == 0 && fixture.cargo_calls() == 0);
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
