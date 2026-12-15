//! The commit is a debugging hint about the CLI source, never release authority.

use std::io::{self, Write};

pub(super) fn print_version(verbose: bool) -> io::Result<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "shipper {}", env!("CARGO_PKG_VERSION"))?;
    if verbose {
        #[cfg(shipper_packaged)]
        let commit = archive_commit(include_bytes!("../.cargo_vcs_info.json"));
        #[cfg(not(shipper_packaged))]
        let commit = env!("SHIPPER_GIT_SHA");

        writeln!(
            output,
            "commit: {commit}\nbuild:  {}\nrustc:  {}",
            env!("SHIPPER_BUILD_PROFILE"),
            env!("SHIPPER_RUSTC_VERSION"),
        )?;
    }
    output.flush()
}

// Parse only on --verbose in a packaged binary. This keeps the build script
// std-only and avoids opening a file from the caller's working directory.
#[cfg(any(shipper_packaged, test))]
fn archive_commit(bytes: &[u8]) -> &str {
    #[derive(serde::Deserialize)]
    struct VcsInfo<'a> {
        #[serde(borrow)]
        git: Git<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Git<'a> {
        sha1: &'a str,
        #[serde(default)]
        dirty: bool,
    }

    let Ok(info) = serde_json::from_slice::<VcsInfo>(bytes) else {
        return "unknown";
    };
    let sha = info.git.sha1;
    if info.git.dirty || sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return "unknown";
    }
    &sha[..7]
}

#[cfg(test)]
mod tests {
    use super::archive_commit;

    #[test]
    fn clean_archive_reports_its_own_short_commit() {
        let info = br#"{"git":{"sha1":"0123456789abcdef0123456789abcdef01234567"},"path_in_vcs":"crates/shipper-cli"}"#;
        assert_eq!(archive_commit(info), "0123456");
    }

    #[test]
    fn incomplete_or_dirty_archive_does_not_claim_a_commit() {
        for info in [
            "invalid",
            "{}",
            r#"{"git":{"sha1":"0123456"}}"#,
            r#"{"git":{"sha1":"0123456789abcdef0123456789abcdef0123456Z"}}"#,
            r#"{"git":{"sha1":"0123456789abcdef0123456789abcdef01234567","dirty":true}}"#,
        ] {
            assert_eq!(archive_commit(info.as_bytes()), "unknown");
        }
    }
}
