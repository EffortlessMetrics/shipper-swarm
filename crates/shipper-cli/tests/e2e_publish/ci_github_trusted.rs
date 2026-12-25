//! Exercise the standalone consumer template without minting a token or publishing.
use super::*;
use yaml_serde::Value;

fn template() -> Result<Value> {
    let yaml = checkout::fixture("templates/github-trusted-publishing.yml");
    Ok(yaml_serde::from_str(&yaml)?)
}

#[cfg_attr(shipper_packaged, ignore = "needs repository Actions template")]
#[test]
fn ci_github_trusted_requires_approval_and_preserves_each_attempt() -> Result<()> {
    let workflow = template()?;
    let job = &workflow["jobs"]["publish"];
    ensure!(workflow["on"]["push"]["tags"][0] == "v*");
    ensure!(job["if"] == "github.event.created && !github.event.deleted");
    ensure!(job["environment"] == "release" && job["runs-on"] == "ubuntu-24.04");
    ensure!(job["permissions"]["contents"] == "read");
    ensure!(job["permissions"]["id-token"] == "write");
    let [checkout, rust, prepare, auth, publish, upload] = job["steps"]
        .as_sequence()
        .context("workflow steps")?
        .as_slice()
    else {
        bail!("expected a fresh checkout without cache or artifact restore");
    };
    ensure!(checkout["with"]["persist-credentials"] == false);
    ensure!(rust["uses"] == "dtolnay/rust-toolchain@stable");
    ensure!(prepare["env"]["SHIPPER_VERSION"] == "${{ vars.SHIPPER_VERSION }}");
    ensure!(prepare["env"]["APPROVED_SOURCE_SHA"] == "${{ vars.SHIPPER_APPROVED_RELEASE_SHA }}");
    ensure!(prepare["env"]["APPROVED_PLAN_ID"] == "${{ vars.SHIPPER_APPROVED_PREFLIGHT_PLAN_ID }}");
    ensure!(auth["id"] == "auth" && auth["uses"] == "rust-lang/crates-io-auth-action@v1");
    for step in [prepare, auth, publish, upload] {
        ensure!(step["continue-on-error"].is_null());
    }
    ensure!(prepare["shell"] == "bash" && publish["shell"] == "bash");
    ensure!(prepare["if"].is_null() && auth["if"].is_null() && publish["if"].is_null());
    ensure!(publish["id"] == "publish");
    ensure!(publish["env"]["CARGO_REGISTRY_TOKEN"] == "${{ steps.auth.outputs.token }}");
    ensure!(upload["if"] == "always() && steps.publish.outputs.started == 'true'");
    ensure!(upload["uses"] == "actions/upload-artifact@v7");
    let inputs = &upload["with"];
    ensure!(inputs["name"] == "shipper-state-${{ github.run_id }}-${{ github.run_attempt }}");
    ensure!(inputs["path"] == "./.shipper/" && inputs["include-hidden-files"] == true);
    ensure!(inputs["if-no-files-found"] == "error");
    Ok(())
}

#[cfg(unix)]
#[cfg_attr(shipper_packaged, ignore = "needs repository Actions template")]
#[test]
#[serial_test::serial]
fn ci_github_trusted_runs_only_fresh_approved_publications() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let workflow = template()?;
    let steps = &workflow["jobs"]["publish"]["steps"];
    let temp = tempdir()?;
    let bin = temp.path();
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        r#"#!/bin/bash
set -eu
case "$1" in
  install)
    test -z "${CARGO_REGISTRY_TOKEN-}"
    echo install >> "$RUNNER_TEMP/install-log"
    test "$*" = "install shipper --locked --version =1.2.3 --registry crates-io --root $RUNNER_TEMP/shipper-tools"
    mkdir -p "$RUNNER_TEMP/shipper-tools/bin"
    cp "$0" "$RUNNER_TEMP/shipper-tools/bin/shipper" ;;
  plan)
    test -z "${CARGO_REGISTRY_TOKEN-}"
    test "$*" = 'plan --registry crates-io --api-base https://crates.io --state-dir ./.shipper --format json'
    case "$FIXTURE" in
      lock) echo changed > Cargo.lock ;;
      late-cache) mkdir -p .shipper/cache; echo keep > .shipper/cache/index ;;
    esac
    echo '{"plan_id":"reviewed"}' ;;
  publish)
    printf '%s\n' "$@" >> .shipper/calls
    test "$CARGO_REGISTRY_TOKEN" = 'minted-sentinel'
    exit "$PUBLISH_EXIT" ;;
  *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))?;
    let path = std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("fixture PATH")?),
    ))?;
    for (case, code) in [
        ("cache", None),
        ("link", None),
        ("rerun", None),
        ("version", None),
        ("checkout", None),
        ("dirty", None),
        ("tag", None),
        ("approval", None),
        ("plan", None),
        ("lock", None),
        ("late-cache", None),
        ("empty", None),
        ("blank", None),
        ("success", Some(0)),
        ("failure", Some(17)),
    ] {
        let runner = tempdir()?;
        let root = runner.path().join("checkout");
        write_file(&root.join(".gitignore"), "/.shipper/\n");
        write_file(&root.join("Cargo.lock"), "approved");
        let git = |args: &[&str]| git_fixture::git(&root, args);
        git(&["init", "-q"]);
        git(&["add", ".gitignore", "Cargo.lock"]);
        git(&[
            "-c",
            "user.name=CI",
            "-c",
            "user.email=ci@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ]);
        let sha = git(&["rev-parse", "HEAD"]);
        let state = root.join(".shipper");
        let marker = runner.path().join("outputs");
        let shell = |index: usize| -> Result<Command> {
            let mut cmd = Command::new("bash");
            cmd.current_dir(&root)
                .timeout(Duration::from_secs(10))
                .args([
                    "--noprofile",
                    "--norc",
                    "-eo",
                    "pipefail",
                    "-c",
                    steps[index]["run"].as_str().context("template shell")?,
                ])
                .env_clear()
                .env("PATH", &path)
                .env("RUNNER_TEMP", runner.path())
                .env("GITHUB_OUTPUT", &marker);
            Ok(cmd)
        };
        let mut prepare = shell(2)?;
        prepare
            .env("FIXTURE", case)
            .env("GITHUB_RUN_ATTEMPT", "1")
            .env("GITHUB_SHA", &sha)
            .env("APPROVED_SOURCE_SHA", &sha)
            .env("APPROVED_PLAN_ID", "reviewed")
            .env("SHIPPER_VERSION", "1.2.3");
        match case {
            "cache" => write_file(&state.join("cache/index"), "keep"),
            "link" => symlink(runner.path().join("missing"), &state)?,
            "rerun" => {
                prepare.env("GITHUB_RUN_ATTEMPT", "2");
            }
            "version" => {
                prepare.env("SHIPPER_VERSION", "*");
            }
            "checkout" => {
                prepare.env("APPROVED_SOURCE_SHA", "other");
            }
            "dirty" => write_file(&root.join("Cargo.toml"), "unreviewed"),
            "tag" => {
                prepare
                    .env("GITHUB_SHA", "unreviewed")
                    .env("APPROVED_SOURCE_SHA", "unreviewed");
            }
            "approval" => {
                prepare.env("APPROVED_PLAN_ID", "");
            }
            "plan" => {
                prepare.env("APPROVED_PLAN_ID", "other");
            }
            _ => {}
        }
        let ready = prepare.output()?;
        ensure!(!marker.exists());
        if matches!(case, "cache" | "late-cache") {
            ensure!(fs::read_to_string(state.join("cache/index"))?.trim() == "keep");
        }
        if case == "link" {
            ensure!(state.is_symlink());
        }
        if code.is_none() && !matches!(case, "empty" | "blank") {
            ensure!(
                ready.status.code() == Some(1),
                "{case} did not stop before authentication"
            );
            ensure!(
                runner.path().join("install-log").exists()
                    == matches!(case, "plan" | "lock" | "late-cache"),
                "{case} install"
            );
            ensure!(!state.join("calls").exists());
            continue;
        }
        ensure!(
            ready.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&ready.stderr)
        );
        let token = match case {
            "empty" => "",
            "blank" => " \t\n",
            _ => "minted-sentinel",
        };
        let result = shell(4)?
            .env("CARGO_REGISTRY_TOKEN", token)
            .env("PUBLISH_EXIT", code.unwrap_or(0).to_string())
            .output()?;
        for stream in [result.stdout, result.stderr] {
            ensure!(!String::from_utf8_lossy(&stream).contains("minted-sentinel"));
        }
        let calls = state.join("calls");
        if let Some(expected) = code {
            ensure!(result.status.code() == Some(expected));
            ensure!(fs::read_to_string(&marker)? == "started=true\n");
            ensure!(
                fs::read_to_string(calls)?
                    == "publish\n--registry\ncrates-io\n--api-base\nhttps://crates.io\n--state-dir\n./.shipper\n--quiet\n"
            );
        } else {
            ensure!(!result.status.success() && !marker.exists() && !calls.exists());
        }
    }
    Ok(())
}
