//! `cargo xtask ripr-pr` — thin wrapper around the external `ripr` CLI.
//!
//! ripr (`crates.io/crates/ripr`) is static mutation-exposure analysis
//! authored and maintained by EffortlessMetrics. Shipper *consumes* ripr
//! as an advisory PR lane; this module is intentionally a thin shim. It
//! does NOT implement RIPR analysis — that surface lives in the upstream
//! crate.
//!
//! Only fresh, complete repo reports reach the policy projections. The
//! child outcome is recorded independently of the advisory wrapper exit.
//! See docs/ci/ripr.md for the report and timeout contract.

mod pilot;

use std::fs;
use std::num::NonZeroU64;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

const RIPR_INSTALL_HINT: &str =
    "ripr not found on PATH. Install with: `cargo install ripr --locked --version 0.5.0`";

/// Arguments for `cargo xtask ripr-pr`. `--base` is forward-looking: `ripr
/// pilot` does not consume it today, but the wrapper accepts it so the CI
/// command line is already shaped for the eventual switch to
/// `ripr check --base <ref>` once that format contract stabilises.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// PR base ref. Currently advisory only — `ripr pilot` operates on
    /// the working tree, not a diff. Kept on the CLI surface so the
    /// invocation shape ("`cargo xtask ripr-pr --base origin/main`")
    /// stays stable across future wrapper revisions.
    #[arg(long, default_value = "origin/main")]
    pub base: String,

    /// Optional pilot analysis budget. Without it, use ripr's own default.
    #[arg(long)]
    pub timeout_ms: Option<NonZeroU64>,
}

fn pilot_command(timeout_ms: Option<NonZeroU64>) -> Command {
    let mut command = Command::new("ripr");
    command.args(["pilot", "--root", "."]);
    if let Some(ms) = timeout_ms {
        command.arg("--timeout-ms").arg(ms.to_string());
    }
    command
}

pub fn ripr_pr(args: &Args) -> Result<()> {
    let _lock = pilot::begin().context("preparing fresh ripr output")?;
    if args.base != "origin/main" {
        eprintln!("note: ripr pilot analyzes the whole checkout and ignores --base");
    }

    let mut command = pilot_command(args.timeout_ms);
    let version = ripr_version();
    let mut files = pilot::Files::new();
    let (outcome, code) = match &version {
        Some(tool) => {
            println!("{tool}");
            let budget = args.timeout_ms.map_or(30_000, NonZeroU64::get);
            run_pilot(&mut command, budget, &mut files)?
        }
        None => {
            println!("{RIPR_INSTALL_HINT}");
            (Outcome::Unavailable, None)
        }
    };
    let (label, findings) = match outcome {
        Outcome::Complete(0) => ("completed_clean", Some(0)),
        Outcome::Complete(n) => ("completed_with_findings", Some(n)),
        Outcome::TimedOut => ("timed_out", None),
        Outcome::Partial => ("partial", None),
        Outcome::Failed => ("failed", None),
        Outcome::Unavailable => ("unavailable", None),
        #[cfg(unix)]
        Outcome::Cancelled => ("cancelled", None),
    };
    let result = serde_json::json!({
        "schema_version": 1, "outcome": label, "exit_code": code,
        "tool_version": version, "actionable_seams_total": findings,
        "args": command.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
        "files": files,
    });
    pilot::write(pilot::RESULT, &serde_json::to_vec(&result)?)?;
    println!("ripr (advisory) {label} — see {}", pilot::RESULT);
    Ok(())
}

enum Outcome {
    Complete(usize),
    TimedOut,
    Partial,
    Failed,
    Unavailable,
    #[cfg(unix)]
    Cancelled,
}

fn run_pilot(
    command: &mut Command,
    budget: u64,
    files: &mut pilot::Files,
) -> Result<(Outcome, Option<i32>)> {
    let status = match command.status() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("failed to start ripr pilot: {error}");
            return Ok((Outcome::Failed, None));
        }
    };
    // ripr 0.5.0 has no nonzero findings exit code.
    if !status.success() {
        eprintln!("ripr pilot failed ({status})");
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if matches!(status.signal(), Some(2 | 15)) {
                return Ok((Outcome::Cancelled, None));
            }
        }
        return Ok((Outcome::Failed, status.code()));
    }

    let outcome = match pilot::validate(budget, files) {
        Ok(Some(report)) => Outcome::Complete(report.project()?),
        Ok(None) => {
            eprintln!("ripr timed out. Increase --timeout-ms for a complete report.");
            Outcome::TimedOut
        }
        Err(error) => {
            eprintln!("incomplete ripr output: {error:#}");
            Outcome::Partial
        }
    };
    Ok((outcome, Some(0)))
}

fn ripr_version() -> Option<String> {
    let output = Command::new("ripr").arg("--version").output().ok()?;
    let version = std::str::from_utf8(&output.stdout).ok()?.trim();
    (output.status.success() && version.starts_with("ripr ") && version.lines().count() == 1)
        .then(|| version.to_owned())
}

// ─── repo-ripr-badge-artifacts ──────────────────────────────────────────────
//
// Repo-scoped Shields endpoint JSON for the public README badges. Per
// ripr's badge policy (docs/BADGE_POLICY.md upstream), README badges
// must be repo-scoped — a diff-scoped artifact would read `0` on `main`
// simply because nothing changed, not because the repo is clean.
//
// This command runs `ripr check --root . --mode ready --format
// repo-exposure-json`, captures the resulting repo summary, extracts
// `metrics.headline_eligible` (the count of repo seams the configured
// `[severity.seams]` policy treats as non-off), maps the number to a
// Shields color, and writes two Shields-compatible endpoint JSON files
// under `badges/`. Both badges currently project the same metric;
// `ripr+` is a forward-looking name kept aligned with upstream's pair.
// Differentiating it requires combining test-efficiency findings with
// exposure gaps and is deferred.

const SHIELDS_RIPR_PATH: &str = "badges/ripr.json";
const SHIELDS_RIPR_PLUS_PATH: &str = "badges/ripr-plus.json";
const RIPR_CHECK_REPO_OUT: &str = "target/ripr/check-repo.json";

pub fn repo_badge_artifacts() -> Result<()> {
    if ripr_version().is_none() {
        bail!(
            "ripr not found on PATH. Install with: `cargo install ripr --locked --version 0.5.0` \
             before regenerating badges."
        );
    }

    // `ripr check` streams its JSON output on stdout; capture it directly.
    let output = Command::new("ripr")
        .args([
            "check",
            "--root",
            ".",
            "--mode",
            "ready",
            "--format",
            "repo-exposure-json",
        ])
        .output()
        .context("spawning `ripr check`")?;
    if !output.status.success() {
        bail!(
            "`ripr check` exited with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    // Persist the raw repo-exposure JSON so the badge inputs are inspectable.
    if let Some(parent) = Path::new(RIPR_CHECK_REPO_OUT).parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(RIPR_CHECK_REPO_OUT, &output.stdout)
        .with_context(|| format!("writing {RIPR_CHECK_REPO_OUT}"))?;

    let value: Value =
        serde_json::from_slice(&output.stdout).context("parsing ripr repo-exposure JSON")?;
    let headline = value
        .get("metrics")
        .and_then(|m| m.get("headline_eligible"))
        .and_then(|v| v.as_u64())
        .context("`metrics.headline_eligible` missing from ripr repo-exposure JSON")?;

    fs::create_dir_all("badges").context("creating badges/")?;
    write_shields_endpoint(SHIELDS_RIPR_PATH, "ripr", headline)?;
    // `ripr+` upstream-aligned name. Pinned to the same count for now;
    // the differentiation between exposure-only (ripr) and exposure +
    // test-efficiency (ripr+) is upstream territory and not yet projected
    // here. Documented in `docs/ci/ripr.md`.
    write_shields_endpoint(SHIELDS_RIPR_PLUS_PATH, "ripr+", headline)?;

    println!(
        "repo-ripr-badge-artifacts: headline_eligible={headline} -> {SHIELDS_RIPR_PATH}, {SHIELDS_RIPR_PLUS_PATH}"
    );
    Ok(())
}

fn write_shields_endpoint(path: &str, label: &str, count: u64) -> Result<()> {
    let endpoint = serde_json::json!({
        "schemaVersion": 1,
        "label": label,
        "message": count.to_string(),
        "color": shields_color(count),
    });
    let mut s =
        serde_json::to_string_pretty(&endpoint).with_context(|| format!("serialising {path}"))?;
    s.push('\n');
    fs::write(path, s).with_context(|| format!("writing {path}"))
}

fn shields_color(count: u64) -> &'static str {
    // Color thresholds mirror ripr's own dogfood pattern: `0` is the
    // inbox-zero goal (brightgreen); any non-zero count is concern. The
    // exact thresholds will tune over time as Shipper's debt shrinks.
    match count {
        0 => "brightgreen",
        1..=99 => "yellowgreen",
        100..=999 => "orange",
        _ => "red",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pilot_budget_is_opt_in_and_forwarded_as_milliseconds() {
        let local = pilot_command(None);
        assert_eq!(local.get_program(), "ripr");
        assert!(local.get_args().eq(["pilot", "--root", "."]));
        let hosted = pilot_command(NonZeroU64::new(450_000));
        assert!(
            hosted
                .get_args()
                .eq(["pilot", "--root", ".", "--timeout-ms", "450000"])
        );
    }

    #[test]
    fn install_hint_mentions_pinned_version() {
        // Guard against a future bump to the install command that forgets
        // to update the user-facing hint.
        assert!(RIPR_INSTALL_HINT.contains("cargo install ripr"));
        assert!(RIPR_INSTALL_HINT.contains("--locked"));
        assert!(RIPR_INSTALL_HINT.contains("--version"));
    }

    #[test]
    fn install_hint_pinned_version_matches_workflow() {
        // The pinned version in the hint and in .github/workflows/ripr.yml
        // must stay in sync. The workflow file is read at test time so any
        // bump in one place flags the other. The hint wraps the command in
        // backticks, so trim non-version chars off the parsed tail.
        let workflow = include_str!("../../.github/workflows/ripr.yml");
        let tail = RIPR_INSTALL_HINT
            .rsplit_once("--version ")
            .map(|(_, v)| v.trim())
            .expect("install hint includes `--version <X>`");
        let pin = tail.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.');
        assert!(
            workflow.contains(&format!(r#"PILOT_VERSION: "{pin}""#))
                && workflow.contains(r#"cargo install ripr --locked --version "$PILOT_VERSION""#)
                && workflow.contains(r#""$tool" --version | grep -Fx "ripr $PILOT_VERSION""#),
            ".github/workflows/ripr.yml does not pin ripr at version {pin} \
             (xtask install hint and workflow are out of sync)"
        );
    }

    #[test]
    fn shields_color_thresholds() {
        // Guard against accidental threshold drift — these influence the
        // visual signal of the public badges.
        assert_eq!(shields_color(0), "brightgreen");
        assert_eq!(shields_color(1), "yellowgreen");
        assert_eq!(shields_color(99), "yellowgreen");
        assert_eq!(shields_color(100), "orange");
        assert_eq!(shields_color(999), "orange");
        assert_eq!(shields_color(1000), "red");
        assert_eq!(shields_color(u64::MAX), "red");
    }

    #[test]
    fn write_shields_endpoint_shape() {
        // Round-trip via serde_json to confirm the four required keys are
        // present and that the count goes into the `message` field as a
        // string (Shields rejects numeric `message`).
        let dir = std::env::temp_dir().join("shipper-ripr-badge-test");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("ripr-probe.json");
        write_shields_endpoint(path.to_str().unwrap(), "ripr", 42).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["label"], "ripr");
        assert_eq!(v["message"], "42");
        assert_eq!(v["color"], "yellowgreen");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn args_default_base_is_origin_main() {
        // Clap defaults can drift quietly; pin the expected default so a
        // future refactor that changes the base default flags it loudly.
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct Probe {
            #[command(flatten)]
            args: Args,
        }
        let parsed = Probe::parse_from(["probe"]);
        assert_eq!(parsed.args.base, "origin/main");
    }
}
