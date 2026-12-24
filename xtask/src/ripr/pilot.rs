//! Validate the pinned pilot's native output before publishing the two small
//! summaries. Keep the large JSON documents out of serde_json::Value.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PILOT: &str = "target/ripr/pilot";
const OUTPUTS: [(&str, &str); 5] = [
    ("pilot_summary_json", "pilot-summary.json"),
    ("pilot_summary_md", "pilot-summary.md"),
    ("repo_exposure_json", "repo-exposure.json"),
    ("repo_exposure_md", "repo-exposure.md"),
    ("agent_seam_packets_json", "agent-seam-packets.json"),
];
pub(super) const RESULT: &str = "target/ripr/pilot/shipper-result.json";
const POLICY_JSON: &str = "target/policy/ripr-report.json";
const POLICY_MD: &str = "target/policy/ripr-report.md";

/// Invalidate the previous attempt even when the tool is missing. Never
/// recurse into a local output tree or follow redirected output directories.
pub(super) fn begin() -> Result<File> {
    for dir in ["target", "target/ripr", PILOT, "target/policy"] {
        match fs::create_dir(dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => ensure!(
                fs::symlink_metadata(dir)?.is_dir(),
                "expected a directory at {dir}"
            ),
        }
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open("target/ripr/.pilot.lock")?;
    lock.try_lock()
        .context("cannot lock ripr outputs. Is another pilot running?")?;
    for path in [RESULT, POLICY_JSON, POLICY_MD]
        .map(std::path::PathBuf::from)
        .into_iter()
        .chain(OUTPUTS.map(|(_, name)| Path::new(PILOT).join(name)))
    {
        match fs::remove_file(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e).with_context(|| format!("clearing {}", path.display())),
        }
    }
    Ok(lock)
}

pub(super) fn write(path: &str, data: &[u8]) -> Result<()> {
    let mut file = File::create_new(path).with_context(|| format!("creating {path}"))?;
    if let Err(error) = file.write_all(data) {
        drop(file);
        fs::remove_file(path)?;
        return Err(error).with_context(|| format!("writing {path}"));
    }
    Ok(())
}

pub(super) type Files = BTreeMap<&'static str, Value>;

fn read(name: &'static str, files: &mut Files) -> Result<Vec<u8>> {
    let path = Path::new(PILOT).join(name);
    ensure!(
        path.symlink_metadata()?.is_file(),
        "{name} is not a regular file"
    );
    let bytes = fs::read(path)?;
    ensure!(!bytes.is_empty(), "{name} is empty");
    files.insert(
        name,
        json!({"bytes":bytes.len(), "sha256":hex::encode(Sha256::digest(&bytes))}),
    );
    Ok(bytes)
}

#[derive(Deserialize)]
struct Exposure {
    schema_version: String,
    scope: String,
    metrics: Metrics,
    seams: Vec<Seam>,
}

#[derive(Deserialize)]
struct Metrics {
    seams_total: usize,
    headline_eligible: usize,
    opaque: usize,
}

#[derive(Deserialize)]
struct Seam {
    seam_id: String,
    grip_class: String,
    headline_eligible: bool,
}

#[derive(Deserialize)]
struct Packets {
    schema_version: String,
    scope: String,
    packets_total: usize,
    packets: Vec<Packet>,
}

#[derive(Deserialize)]
struct Packet {
    seam_id: String,
}

// Match the public output vocabulary of ripr 0.5.0. An opaque seam gets
// a packet, but is not counted towards the headline metric.
fn actionable_ids(exposure: &Exposure) -> Result<Vec<&str>> {
    let mut ids = Vec::new();
    let mut opaque = 0;
    for seam in &exposure.seams {
        let eligible = match seam.grip_class.as_str() {
            "strongly_gripped" | "intentional" | "suppressed" => false,
            "weakly_gripped"
            | "ungripped"
            | "reachable_unrevealed"
            | "activation_unknown"
            | "propagation_unknown"
            | "observation_unknown"
            | "discrimination_unknown" => true,
            "opaque" => {
                opaque += 1;
                false
            }
            _ => anyhow::bail!("unrecognised grip class in repo-exposure.json"),
        };
        ensure!(
            seam.headline_eligible == eligible && !seam.seam_id.is_empty(),
            "missing seam ID or inconsistent headline eligibility"
        );
        if eligible || seam.grip_class == "opaque" {
            ids.push(seam.seam_id.as_str());
        }
    }
    ensure!(
        opaque == exposure.metrics.opaque
            && ids.len() - opaque == exposure.metrics.headline_eligible,
        "exposure counts disagree with seam classifications"
    );
    Ok(ids)
}

fn check_markdown(
    summary: &Value,
    metrics: &Metrics,
    n: usize,
    files: &mut Files,
) -> Result<Vec<u8>> {
    let exposure = read("repo-exposure.md", files).context("reading repo-exposure.md")?;
    let exposure_header = format!(
        "# ripr repo exposure report\n\nSchema version: 0.3\nScope: repo\n\n## Summary\n\n\
         | Class | Count |\n| --- | --- |\n| seams_total | {} |\n| headline_eligible | {} |\n",
        metrics.seams_total, metrics.headline_eligible
    );
    ensure!(
        std::str::from_utf8(&exposure)?.starts_with(&exposure_header),
        "repo-exposure.md disagrees with JSON"
    );

    let markdown = read("pilot-summary.md", files).context("reading pilot-summary.md")?;
    let mode = summary["mode"].as_str().context("missing pilot mode")?;
    let timeout = &summary["timeout_ms"];
    let config = if Path::new("ripr.toml").try_exists()? {
        ensure!(
            summary["config"]["state"] == "loaded" && summary["config"]["path"] == "./ripr.toml",
            "pilot did not load ripr.toml"
        );
        "loaded `./ripr.toml`"
    } else {
        ensure!(
            summary["config"]["state"] == "missing",
            "unexpected pilot configuration"
        );
        "missing; using built-in defaults"
    };
    let header = format!(
        "# RIPR Pilot Summary\n\n## What Was Inspected\n\n- Status: `complete`\n- Root: `.`\n\
         - Mode: `{mode}`\n- Timeout: {timeout} ms\n- Config: {config}\n\
         - Actionable seams: {n} total, showing up to 5\n"
    );
    ensure!(
        std::str::from_utf8(&markdown)?.starts_with(&header),
        "pilot-summary.md disagrees with JSON"
    );
    Ok(markdown)
}

/// A timeout in 0.5.0 writes partial summaries and returns success. It is
/// distinct from a complete scan with no actionable seams.
pub(super) fn validate(timeout_ms: u64, files: &mut Files) -> Result<Option<Report>> {
    let summary = read("pilot-summary.json", files).context("reading pilot-summary.json")?;
    let s: Value = serde_json::from_slice(&summary).context("parsing pilot-summary.json")?;
    ensure!(
        s["schema_version"] == "0.2"
            && s["tool"] == "ripr"
            && s["scope"] == "repo"
            && s["timeout_ms"] == timeout_ms,
        "unexpected pilot summary or analysis budget"
    );
    if s["status"] == "partial" && s["reason"] == "timeout" {
        return Ok(None);
    }
    let total = s["actionable_seams_total"]
        .as_u64()
        .context("missing actionable seam count")?;
    let n = usize::try_from(total)?;
    let top = s["top_actionable_seams"]
        .as_array()
        .context("missing top actionable seams")?;
    let written = s["outputs_written"]
        .as_array()
        .context("missing pilot output list")?;
    ensure!(
        s["status"] == "complete"
            && s["root"] == "."
            && s["max_seams"] == 5
            && top.len() == n.min(5)
            && written.len() == OUTPUTS.len()
            && OUTPUTS
                .iter()
                .all(|(key, name)| written.iter().any(|id| id == key)
                    && s["outputs"][key] == format!("{PILOT}/{name}")),
        "incomplete pilot summary"
    );

    let exposure: Exposure = serde_json::from_slice(&read("repo-exposure.json", files)?)
        .context("parsing repo-exposure.json")?;
    let packets: Packets = serde_json::from_slice(&read("agent-seam-packets.json", files)?)
        .context("parsing agent-seam-packets.json")?;
    ensure!(
        exposure.schema_version == "0.3"
            && exposure.scope == "repo"
            && packets.schema_version == "0.3"
            && packets.scope == "repo"
            && exposure.metrics.seams_total == exposure.seams.len()
            && packets.packets_total == n
            && packets.packets.len() == n,
        "pilot counts or schemas disagree"
    );
    let mut expected = actionable_ids(&exposure)?;
    let mut actual: Vec<_> = packets.packets.iter().map(|p| p.seam_id.as_str()).collect();
    expected.sort_unstable();
    actual.sort_unstable();
    ensure!(
        actual == expected
            && actual.iter().all(|id| !id.is_empty())
            && top.iter().all(|item| item["seam_id"]
                .as_str()
                .is_some_and(|id| actual.contains(&id))),
        "actionable seams disagree with agent packets"
    );
    let markdown = check_markdown(&s, &exposure.metrics, n, files)?;
    Ok(Some(Report {
        summary,
        markdown,
        findings: n,
    }))
}

pub(super) struct Report {
    summary: Vec<u8>,
    markdown: Vec<u8>,
    findings: usize,
}

impl Report {
    // Local I/O failures still propagate. They are not advisory tool failures.
    pub(super) fn project(self) -> Result<usize> {
        write(POLICY_MD, &self.markdown)?;
        if let Err(error) = write(POLICY_JSON, &self.summary) {
            fs::remove_file(POLICY_MD)?;
            return Err(error);
        }
        Ok(self.findings)
    }
}
