//! Test-only phase entry points for the separate-run rehearsal in #465.
//! This adds no Actions transport or publication authority by itself.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::process::Output;

use super::*;

const PHASE_ENV: &str = "SHIPPER_CROSS_RUN_PHASE";
const PHASE_TEST: &str = "cross_run::hosted_recovery_phase";
const RESUME_TEST: &str =
    "live_runner_interruption_resume_downloaded_artifact_preserves_invariants";

pub(super) enum Phase {
    Seed,
    Resume,
    Retry,
    Finish,
}

fn assert_checkpoint(state_dir: &Path, attempts: usize, interrupted: bool) -> Vec<u8> {
    let root = state_dir.parent().expect("checkpoint parent");
    // The downloaded artifact contains only ordinary files under .shipper/.
    // Refuse checkout roots, redirected state and unexpected payloads.
    assert!(
        root.symlink_metadata().is_ok_and(|m| m.is_dir())
            && state_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            && fs::read_dir(root)
                .expect("read fixture")
                .all(|item| item.is_ok_and(|entry| entry.path() == state_dir))
            && fs::read_dir(state_dir)
                .expect("read checkpoint")
                .all(|item| item.is_ok_and(|entry| entry.file_type().is_ok_and(|ty| ty.is_file()))),
        "expected just the downloaded .shipper/ rehearsal checkpoint in a dedicated directory"
    );

    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(state_dir.join("state.json")).expect("checkpoint state"))
            .expect("checkpoint state JSON");
    assert_eq!(
        state["packages"]
            .as_object()
            .expect("fixture packages")
            .len(),
        3
    );
    assert_eq!(
        state["packages"]["crate-c@0.1.0"]["attempts"], attempts,
        "immediate predecessor must retain the expected cumulative attempts"
    );
    if interrupted {
        assert_live_rehearsal_interrupted_state(state_dir);
        assert_eq!(
            package_state(&state, "crate-c@0.1.0").as_deref(),
            Some("failed")
        );
        assert!(!state_dir.join("receipt.json").exists());
    } else {
        assert_live_rehearsal_resumed_state(state_dir);
    }
    let log = fake_cargo_log(state_dir);
    for name in ["crate-a", "crate-b"] {
        assert_eq!(
            count_fake_cargo_publishes(&log, name),
            1,
            "publish {name} exactly once"
        );
    }
    assert_eq!(count_fake_cargo_publishes(&log, "crate-c"), attempts);
    let events_path = state_dir.join("events.jsonl");
    let events = read_events(&events_path);
    assert_eq!(
        count_events_matching(&events, |event| {
            event_type_matches(event, "ExecutionStarted")
        }),
        attempts,
        "checkpoint must retain every execution segment"
    );
    fs::read(events_path).expect("checkpoint event bytes")
}

pub(super) fn run(phase: Phase) {
    let (action, attempts, fail_c) = match phase {
        Phase::Seed => ("publish", 1, true),
        Phase::Resume => ("resume", 2, false),
        Phase::Retry => ("resume", 2, true),
        Phase::Finish => ("resume", 3, false),
    };
    let address = live_registry_addr();
    let destination = live_rehearsal_root();
    let checkpoint = destination.join(".shipper");
    let previous = if matches!(phase, Phase::Seed) {
        // Claim the directory atomically. Never remove a caller-selected path.
        fs::create_dir_all(destination.parent().expect("rehearsal root parent"))
            .expect("fixture parent");
        fs::create_dir(&destination).expect("seed requires a fresh rehearsal root");
        fs::create_dir(&checkpoint).expect("checkpoint directory");
        Vec::new()
    } else {
        // Reject a missing, stale or completed checkpoint before writing anything.
        assert_checkpoint(&checkpoint, attempts - 1, true)
    };

    // Work on independent files even if a local restore used hard links.
    // Keep the copy on the same volume so we can replace files by rename.
    let staging = tempfile::tempdir_in(&destination).expect("checkpoint staging");
    let state_dir = staging.path().join(".shipper");
    transfer_release_artifact(&checkpoint, &state_dir);

    // Only .shipper/ crosses runner boundaries. Never populate a caller's
    // directory with a manifest, configuration, or executable.
    let fixture = tempdir().expect("disposable rehearsal workspace");
    let root = fixture.path();
    create_three_crate_workspace(root);
    let bin = root.join("fake-bin");
    fs::create_dir(&bin).expect("fake Cargo directory");
    let fake = write_fake_cargo(&bin);
    let (url, stop, registry) = spawn_registry_at(&address);
    if fail_c {
        registry.pin_404("crate-c");
    }
    write_live_rehearsal_config(root, &url);

    let mut command = workspace::local(loopback_shipper_cmd(), root);
    // Also handle loopback aliases outside the usual proxy bypass list.
    for key in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ] {
        command.env_remove(key);
    }
    common_args_with_max_attempts(
        &mut command,
        &root.join("Cargo.toml"),
        &url,
        &state_dir,
        &fake,
        &attempts.to_string(),
    );
    let result = command
        .current_dir(root)
        .arg(action)
        .env("CARGO_HOME", root.join("cargo-home"))
        .env("CARGO_NET_OFFLINE", "true")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .env_remove("CARGO_REGISTRIES_CRATES_IO_TOKEN")
        .env("SHIPPER_FAKE_CARGO_LOG", fake_cargo_log(&state_dir))
        .env("SHIPPER_FAKE_EXIT_FOR_A", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_B", "0")
        .env("SHIPPER_FAKE_EXIT_FOR_C", if fail_c { "1" } else { "0" })
        .timeout(Duration::from_secs(30))
        .assert();
    let _ = stop.send(());
    if fail_c {
        result.code(1);
    } else {
        result.success();
    }
    let events = assert_checkpoint(&state_dir, attempts, fail_c);
    assert!(events.starts_with(&previous) && events.len() > previous.len());
    let files = fs::read_dir(&state_dir)
        .expect("validated checkpoint")
        .collect::<std::io::Result<Vec<_>>>()
        .expect("checkpoint files");
    for item in files {
        fs::rename(item.path(), checkpoint.join(item.file_name())).expect("retain checkpoint file");
    }
    staging.close().expect("remove empty staging directory");
    assert_eq!(assert_checkpoint(&checkpoint, attempts, fail_c), events);
}

#[test]
#[ignore = "workflow-driven: one seed, retry or finish phase per fresh process"]
fn hosted_recovery_phase() {
    let phase = env::var(PHASE_ENV).expect("explicit cross-run rehearsal phase");
    run(match phase.as_str() {
        "seed" => Phase::Seed,
        "retry" => Phase::Retry,
        "finish" => Phase::Finish,
        _ => panic!("unknown cross-run rehearsal phase"),
    });
}

fn runner_command(root: &Path, address: &str, test: &str) -> Command {
    let mut command = Command::new(env::current_exe().expect("integration test executable"));
    let parent = root.parent().expect("phase parent");
    command
        .args(["--ignored", "--exact", test, "--nocapture"])
        .env("SHIPPER_LIVE_REHEARSAL_ROOT", root)
        .env("SHIPPER_LIVE_REHEARSAL_REGISTRY_ADDR", address)
        .env("TMPDIR", parent)
        .env("TEMP", parent)
        .env("TMP", parent)
        .env("http_proxy", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env_remove("CARGO_REGISTRY_TOKEN")
        .timeout(Duration::from_mins(1));
    command
}

fn run_phase(root: &Path, address: &str, phase: &str) -> Output {
    runner_command(root, address, PHASE_TEST)
        .env(PHASE_ENV, phase)
        .output()
        .expect("bounded fresh phase process")
}

fn checkpoint_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).expect("checkpoint directory") {
        let path = entry.expect("checkpoint entry").path();
        if path.is_dir() {
            files.extend(checkpoint_bytes(&path));
        } else {
            files.insert(path.clone(), fs::read(path).expect("checkpoint file"));
        }
    }
    files
}

#[test]
fn seed_refuses_an_occupied_root_without_removing_files() {
    let fixture = tempdir().expect("disposable parent");
    let root = fixture.path().join("occupied");
    write_file(&root.join("Cargo.toml"), "keep this manifest");
    write_file(&root.join(".shipper/events.jsonl"), "keep this history");
    let before = checkpoint_bytes(&root);
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve address");
    let result = run_phase(&root, &listener.local_addr().unwrap().to_string(), "seed");
    assert_eq!(checkpoint_bytes(&root), before);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("fresh rehearsal root"));
}

#[test]
fn seed_requires_a_loopback_registry_before_creating_files() {
    let fixture = tempdir().expect("disposable parent");
    let root = fixture.path().join("new");
    let result = run_phase(&root, "192.0.2.1:39197", "seed");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("loopback socket address"));
    assert!(!root.exists());
}

fn assert_refused_resume(root: &Path, address: &str) {
    let before = checkpoint_bytes(root);
    let result = runner_command(root, address, RESUME_TEST)
        .output()
        .expect("start resume test");
    assert_eq!(checkpoint_bytes(root), before);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("rehearsal checkpoint"));
}

#[test]
fn resume_checks_the_checkpoint_before_writing_files() {
    let fixture = tempdir().expect("disposable parent");
    let root = fixture.path().join("occupied");
    write_file(&root.join("Cargo.toml"), "keep this manifest");
    write_file(&root.join("fake-bin/cargo"), "keep this executable");
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve address");
    assert_refused_resume(&root, &listener.local_addr().unwrap().to_string());
}

#[test]
#[serial]
fn fresh_process_phases_require_the_immediate_incomplete_predecessor() {
    let fixture = tempdir().expect("phase fixture");
    // Simulate a developer keeping temporary files under a real checkout.
    git_fixture::git(fixture.path(), &["init", "-q"]);
    git_fixture::git(
        fixture.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "parent",
        ],
    );
    let root = fixture.path().join("workspace");
    let listener = TcpListener::bind("127.0.0.1:0").expect("unused loopback port");
    let address = listener.local_addr().expect("loopback address").to_string();
    drop(listener);

    let seed = run_phase(&root, &address, "seed");
    assert!(seed.status.success(), "seed output: {seed:?}");
    let state_dir = root.join(".shipper");
    assert_checkpoint(&state_dir, 1, true);
    let seed_bytes = checkpoint_bytes(&root);

    // An otherwise valid checkpoint next to caller files or redirected to
    // another workspace is never a destination for a continuation.
    let occupied = fixture.path().join("occupied");
    transfer_release_artifact(&state_dir, &occupied.join(".shipper"));
    write_file(&occupied.join("Cargo.toml"), "keep this manifest");
    assert_refused_resume(&occupied, &address);
    #[cfg(unix)]
    {
        let linked = fixture.path().join("linked");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(&state_dir, linked.join(".shipper")).unwrap();
        assert_refused_resume(&linked, &address);
    }

    // The two-job workflow needs only the downloaded artifact on a new runner.
    let downloaded = fixture.path().join("downloaded");
    let restored = downloaded.join(".shipper");
    fs::create_dir_all(&restored).unwrap();
    // Even an extraction that shares file storage must leave the seed intact.
    for item in fs::read_dir(&state_dir).unwrap() {
        let item = item.unwrap();
        fs::hard_link(item.path(), restored.join(item.file_name())).unwrap();
    }
    let resumed = runner_command(&downloaded, &address, RESUME_TEST)
        .output()
        .expect("resume process");
    assert_eq!(checkpoint_bytes(&root), seed_bytes);
    assert!(resumed.status.success(), "resume output: {resumed:?}");
    assert_checkpoint(&restored, 2, false);

    // A stale seed cannot stand in for the second run's checkpoint.
    let stale = run_phase(&root, &address, "finish");
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("immediate predecessor"));
    assert_eq!(checkpoint_bytes(&root), seed_bytes);
    let unknown = run_phase(&root, &address, "unknown");
    assert!(!unknown.status.success());
    assert_eq!(checkpoint_bytes(&root), seed_bytes);

    let retry = run_phase(&root, &address, "retry");
    assert!(retry.status.success(), "retry output: {retry:?}");
    assert_checkpoint(&state_dir, 2, true);
    let finish = run_phase(&root, &address, "finish");
    assert!(finish.status.success(), "finish output: {finish:?}");
    assert_checkpoint(&state_dir, 3, false);
}
