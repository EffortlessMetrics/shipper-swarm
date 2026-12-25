//! Existing skips may predate a correct sparse cache. Never retry one as an upload.
use super::*;
use crate::types::ReadinessMethod;

const FIRST: &str = "demo@0.1.0";
const LAST: &str = "later-sibling@0.1.0";

fn skipped_dependency(parallel: bool) -> Result<Fixture> {
    let mut fixture = two_levels(parallel);
    fixture.opts.max_attempts = 0;
    fixture.opts.readiness.enabled = true;
    fixture.opts.readiness.method = ReadinessMethod::Both;
    fixture.registry.respond_with(&[200, 404, 404]);
    let receipt = fixture.with_cargo("71", || {
        run_publish(
            &fixture.ws,
            &fixture.opts,
            &mut CollectingReporter::default(),
        )
    })?;
    ensure!(receipt.execution_result == ExecutionResult::PartialFailure);
    let state = fixture.retained()?;
    ensure!(
        matches!(&state.packages[FIRST].state, PackageState::Skipped { reason } if reason == "already published")
    );
    ensure!(state.packages[LAST].state == PackageState::Pending);
    ensure!(state.attempt_history.is_empty() && fixture.cargo_calls() == 0);
    ensure!(fixture.registry.hits() == 3);
    Ok(fixture)
}

fn unchanged(fixture: &Fixture, snapshot: &fixtures::ArtifactBytes) -> Result<()> {
    ensure!(fixture.snapshot()? == *snapshot);
    ensure!(fixture.cargo_calls() == 0);
    ensure!(
        fs::read_dir(&fixture.state_dir)?.all(|entry| entry.is_ok_and(|file| !file
            .file_name()
            .to_string_lossy()
            .starts_with("receipt.prior.")))
    );
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_conflict_blocks_every_entry_before_new_work() -> Result<()> {
    for parallel in [false, true] {
        let fixture = skipped_dependency(parallel)?;
        let mut state = fixture.retained()?;
        let retained = fixture.snapshot()?;
        for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
            for (method, answers) in [
                (ReadinessMethod::Index, &[404, 404][..]),
                (ReadinessMethod::Both, &[404, 503]),
                (ReadinessMethod::Both, &[503, 404]),
                (ReadinessMethod::Api, &[404]),
            ] {
                let mut opts = fixture.opts.clone();
                opts.readiness.method = method;
                opts.max_attempts = 1;
                opts.resume_from = Some("demo".to_owned());
                opts.force_resume = true;
                fixture.registry.respond_with(answers);
                let before = fixture.registry.hits();
                let error = invoke(&fixture, entry, &opts, &mut state).expect_err("skip conflict");
                ensure!(is_publish_admission_error(&error), "{entry:?}: {error:#}");
                ensure!(format!("{error:#}").contains(FIRST), "{error:#}");
                ensure!(fixture.registry.hits() == before + answers.len());
                unchanged(&fixture, &retained)?;
            }
        }
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_can_be_rechecked_across_two_partial_runs_without_an_attempt() -> Result<()> {
    for parallel in [false, true] {
        let fixture = skipped_dependency(parallel)?;
        let receipt = state::receipt_path(&fixture.state_dir);
        let events = events::events_path(&fixture.state_dir);
        let retained = fixture.retained()?;
        for complete in [false, true] {
            let before = fs::read(&events)?;
            let prior = fs::read(&receipt)?;
            let digest = hex::encode(Sha256::digest(&prior));
            let history = fixture
                .state_dir
                .join(format!("receipt.prior.{digest}.json"));
            let hits = fixture.registry.hits();
            let answers = if complete {
                &[200, 200][..]
            } else {
                &[200, 404, 404]
            };
            fixture.registry.respond_with(answers);
            let summary = fixture.with_cargo("71", || {
                run_resume(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })?;
            ensure!(fixture.registry.hits() == hits + answers.len());
            ensure!(fs::read(&events)?.starts_with(&before) && fs::read(history)? == prior);
            ensure!(fixture.cargo_calls() == 0 && fixture.retained()?.attempt_history.is_empty());
            ensure!(summary.packages[0].state == retained.packages[FIRST].state);
            ensure!(
                summary
                    .packages
                    .iter()
                    .all(|p| p.attempts == 0 && p.evidence.attempts.is_empty())
            );
            ensure!(
                summary.execution_result
                    == if complete {
                        ExecutionResult::Success
                    } else {
                        ExecutionResult::PartialFailure
                    }
            );
        }
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_needs_its_own_durable_disposition_before_a_new_segment() -> Result<()> {
    for parallel in [false, true] {
        let fixture = skipped_dependency(parallel)?;
        let mut state = fixture.retained()?;
        let path = events::events_path(&fixture.state_dir);
        let log = events::EventLog::read_from_file(&path)?;
        let rows = log.all_events();
        // Model interruption before finalization. No receipt can mask the
        // journal/state discrepancy or supply the missing package event.
        fs::remove_file(state::receipt_path(&fixture.state_dir))?;
        for damage in [
            "start-only",
            "missing",
            "wrong-version",
            "newer-start",
            "no-journal",
        ] {
            let mut damaged = events::EventLog::new();
            for event in rows {
                if damage == "no-journal"
                    || matches!(event.event_type, EventType::ExecutionFinished { .. })
                {
                    continue;
                }
                let mut event = event.clone();
                if event.package == FIRST {
                    if damage == "missing" {
                        continue;
                    }
                    if matches!(event.event_type, EventType::PackageSkipped { .. }) {
                        match damage {
                            "start-only" => continue,
                            "wrong-version" => event.package = "demo@0.0.1".into(),
                            _ => {}
                        }
                    }
                }
                damaged.record(event);
            }
            if damage == "newer-start" {
                damaged.record(
                    rows.iter()
                        .find(|r| {
                            r.package == FIRST
                                && matches!(r.event_type, EventType::PackageStarted { .. })
                        })
                        .context("first start")?
                        .clone(),
                );
            }
            fs::write(&path, [])?;
            damaged.write_to_file(&path)?;
            let before = fixture.snapshot()?;
            for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
                let mut opts = fixture.opts.clone();
                // The selected suffix cannot validate an omitted prefix by merely
                // writing a new "resume: state already skipped" event for it.
                opts.resume_from = Some("later-sibling".into());
                let result = invoke(&fixture, entry, &opts, &mut state);
                ensure!(result.is_err(), "{entry:?} accepted {damage}");
                let error = result.expect_err("missing skip disposition");
                ensure!(
                    is_publish_admission_error(&error),
                    "{entry:?} {damage}: {error:#}"
                );
                ensure!(fixture.registry.hits() == 3);
                unchanged(&fixture, &before)?;
            }
        }
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_confirmation_uses_the_planned_registry() -> Result<()> {
    let fixture = skipped_dependency(true)?;
    let mut state = fixture.retained()?;
    let retained = fixture.snapshot()?;
    let other = fixtures::AdmissionRegistry::new();
    other.respond_with(&[200, 200]);
    let mut target = fixture.ws.plan.registry.clone();
    target.api_base = other.url.clone();
    target.index_base = Some(other.url.clone());
    let client = test_registry_client(target)?;
    let error = fixture
        .with_cargo("71", || {
            parallel::run_publish_parallel(
                &fixture.ws,
                &fixture.opts,
                &mut state,
                &fixture.state_dir,
                &client,
                &mut CollectingReporter::default(),
            )
        })
        .expect_err("a different registry cannot validate the skip");
    ensure!(is_publish_admission_error(&error), "{error:#}");
    ensure!(other.hits() == 0 && fixture.registry.hits() == 3);
    ensure!(serde_json::to_value(&state)? == serde_json::to_value(fixture.retained()?)?);
    unchanged(&fixture, &retained)
}

#[test]
#[serial]
fn inherited_skip_conflict_never_spends_or_resets_a_bounded_retry() -> Result<()> {
    for parallel in [false, true] {
        let mut fixture = skipped_dependency(parallel)?;
        fixture.opts.max_attempts = 1;
        fixture.opts.readiness.method = ReadinessMethod::Api;
        let original = fixture.snapshot()?;
        let path = events::events_path(&fixture.state_dir);
        let prefix = fs::read(&path)?;
        let prior = fs::read(state::receipt_path(&fixture.state_dir))?;
        let history = fixture.state_dir.join(format!(
            "receipt.prior.{}.json",
            hex::encode(Sha256::digest(&prior))
        ));
        let resume = |opts: &RuntimeOptions| {
            fixture.with_cargo("1", || {
                run_resume(&fixture.ws, opts, &mut CollectingReporter::default())
            })
        };
        // Neither package is visible. Leave the only attempt untouched.
        let denied = resume(&fixture.opts).expect_err("missing dependency");
        ensure!(is_publish_admission_error(&denied), "{denied:#}");
        unchanged(&fixture, &original)?;
        // Only the dependency is visible. One refused call for its dependent
        // now consumes the available budget.
        fixture.registry.respond_with(&[200]);
        let error = resume(&fixture.opts).expect_err("controlled stop");
        ensure!(
            matches!(
                classify_publish_stop(&error),
                Some(PublishStopClassification::RecoverableNotPublished {
                    evidence_consistent: true
                })
            ),
            "{error:#}"
        );
        let stopped = fixture.retained()?;
        ensure!(stopped.packages[FIRST].attempts == 0 && stopped.packages[LAST].attempts == 1);
        ensure!(fs::read(&path)?.starts_with(&prefix) && fs::read(&history)? == prior);
        let snapshot = fixture.snapshot()?;
        let hits = fixture.registry.hits();
        ensure!(resume(&fixture.opts).is_err());
        ensure!(fixture.snapshot()? == snapshot && fixture.registry.hits() == hits);
        let mut raised = fixture.opts.clone();
        raised.max_attempts = 2;
        // With budget available, a missing dependency still blocks retry.
        let denied = resume(&raised).expect_err("missing dependency after a stop");
        ensure!(is_publish_admission_error(&denied), "{denied:#}");
        ensure!(fixture.snapshot()? == snapshot && fixture.cargo_calls() == 1);
        fixture.registry.respond_with(&[200, 200]);
        let receipt = resume(&raised)?;
        ensure!(receipt.execution_result == ExecutionResult::Success);
        ensure!(receipt.packages[0].attempts == 0 && receipt.packages[1].attempts == 1);
        ensure!(fixture.retained()?.attempt_history.len() == 1 && fixture.cargo_calls() == 1);
        ensure!(fs::read(&history)? == prior && fs::read(&path)?.starts_with(&prefix));
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_terminal_snapshot_cannot_overrule_a_partial_receipt() -> Result<()> {
    let fixture = skipped_dependency(false)?;
    let mut state = fixture.retained()?;
    let summary = state::receipt_path(&fixture.state_dir);
    let partial: Receipt = serde_json::from_slice(&fs::read(&summary)?)?;
    // A transfer mixed a terminal state with an earlier receipt. Equal
    // counters do not make them agree about the pending dependent.
    state.packages.get_mut(LAST).context("dependent")?.state = PackageState::Skipped {
        reason: "already published".into(),
    };
    state::save_state(&fixture.state_dir, &state)?;
    fs::remove_file(events::events_path(&fixture.state_dir))?;
    for case in [
        "pending",
        "unaccounted",
        "wrong-reason",
        "duplicate",
        "missing",
        "empty",
    ] {
        let mut receipt = partial.clone();
        if case != "pending" {
            receipt.packages[1].state = state.packages[LAST].state.clone();
        }
        if !matches!(case, "pending" | "unaccounted") {
            receipt.execution_result = ExecutionResult::Success;
        }
        match case {
            "duplicate" => receipt.packages.push(receipt.packages[0].clone()),
            "missing" => receipt.packages.retain(|p| p.name != "demo"),
            "empty" => receipt.packages.clear(),
            "wrong-reason" => {
                receipt.packages[0].state = PackageState::Skipped {
                    reason: "other".into(),
                }
            }
            _ => {}
        }
        fs::write(&summary, serde_json::to_vec(&receipt)?)?;
        let before = fixture.snapshot()?;
        for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
            let result = invoke(&fixture, entry, &fixture.opts, &mut state);
            ensure!(result.is_err(), "{entry:?} accepted {case}");
            ensure!(is_publish_admission_error(
                &result.expect_err("receipt conflict")
            ));
            ensure!(fixture.registry.hits() == 3);
            unchanged(&fixture, &before)?;
        }
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_marker_cannot_turn_an_unfinished_probe_into_a_skip() -> Result<()> {
    let fixture = skipped_dependency(true)?;
    let mut state = fixture.retained()?;
    let path = events::events_path(&fixture.state_dir);
    let original = events::EventLog::read_from_file(&path)?;
    fs::remove_file(state::receipt_path(&fixture.state_dir))?;
    let mut opts = fixture.opts.clone();
    opts.resume_from = Some("later-sibling".into());
    for newer in [false, true] {
        let mut log = events::EventLog::new();
        for row in original.all_events() {
            if row.package == FIRST
                && !newer
                && matches!(row.event_type, EventType::PackageSkipped { .. })
            {
                continue;
            }
            log.record(row.clone());
        }
        log.record(PublishEvent {
            package: "all".into(),
            timestamp: Timestamp::now(),
            event_type: EventType::ExecutionStarted,
        });
        if newer {
            log.record(
                original
                    .all_events()
                    .iter()
                    .find(|r| {
                        r.package == FIRST
                            && matches!(r.event_type, EventType::PackageStarted { .. })
                    })
                    .context("original probe")?
                    .clone(),
            );
        }
        log.record(PublishEvent {
            package: FIRST.into(),
            timestamp: Timestamp::now(),
            event_type: EventType::PackageSkipped {
                reason: "resume: state already skipped".into(),
            },
        });
        fs::write(&path, [])?;
        log.write_to_file(&path)?;
        let before = fixture.snapshot()?;
        for entry in [Entry::Publish, Entry::Resume, Entry::DirectParallel] {
            let result = invoke(&fixture, entry, &opts, &mut state);
            ensure!(result.is_err(), "{entry:?} accepted unproven marker");
            ensure!(is_publish_admission_error(
                &result.expect_err("unproven marker")
            ));
            ensure!(fixture.registry.hits() == 3);
            unchanged(&fixture, &before)?;
        }
    }
    Ok(())
}

#[test]
#[serial]
fn inherited_skip_can_use_either_positive_without_polling_an_omitted_prefix() -> Result<()> {
    for parallel in [false, true] {
        for source in ["index", "api", "omitted"] {
            let mut fixture = skipped_dependency(parallel)?;
            let answers = match source {
                "index" => {
                    // A configured index can confirm the exact version even
                    // when the first API call was inconclusive.
                    let path = fixture.state_dir.join("demo-index");
                    fs::write(&path, "{\"name\":\"demo\",\"vers\":\"0.1.0\"}\n")?;
                    fixture.opts.readiness.index_path = Some(path);
                    &[503, 200][..]
                }
                "api" => {
                    // Index preference still accepts the API safeguard.
                    fixture.opts.readiness.method = ReadinessMethod::Index;
                    &[404, 200, 404, 200]
                }
                _ => {
                    fixture.opts.resume_from = Some("later-sibling".into());
                    &[200]
                }
            };
            fixture.registry.respond_with(answers);
            let receipt = fixture.with_cargo("71", || {
                run_resume(
                    &fixture.ws,
                    &fixture.opts,
                    &mut CollectingReporter::default(),
                )
            })?;
            ensure!(
                receipt.execution_result == ExecutionResult::Success,
                "{source}"
            );
            ensure!(receipt.packages.len() == if source == "omitted" { 1 } else { 2 });
            ensure!(fixture.registry.hits() == 3 + answers.len());
            ensure!(fixture.cargo_calls() == 0 && fixture.retained()?.attempt_history.is_empty());
        }
    }
    Ok(())
}
