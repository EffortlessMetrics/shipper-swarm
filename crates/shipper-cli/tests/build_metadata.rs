//! Exercise the actual std-only build script, including when the crate is
//! vendored as tracked source inside an unrelated project.

use std::fs;
use std::process::Command;

#[path = "support/git_fixture.rs"]
mod git_fixture;
use git_fixture::{REPOSITORY_ENV, git};

#[test]
fn archive_markers_never_borrow_a_vendor_revision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let package = root.join("vendor/shipper-cli");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("build.rs"), include_bytes!("../build.rs")).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "-f", "vendor/shipper-cli/build.rs"]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Track the vendor import",
        ],
    );
    let parent = git(root, &["rev-parse", "--short", "HEAD"]);
    let script = root.join(format!("metadata{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("--edition=2024")
        .arg(package.join("build.rs"))
        .arg("-o")
        .arg(&script)
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");

    let manifest = package.join("Cargo.toml.orig");
    let vcs = package.join(".cargo_vcs_info.json");
    for (orig, info) in [(false, false), (true, false), (true, true), (false, true)] {
        for (file, present) in [(&manifest, orig), (&vcs, info)] {
            if present {
                fs::write(file, "{}").unwrap();
            } else if file.exists() {
                fs::remove_file(file).unwrap();
            }
        }
        let mut cmd = Command::new(&script);
        for var in REPOSITORY_ENV {
            cmd.env_remove(var);
        }
        let output = cmd.current_dir(&package).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            lines
                .lines()
                .any(|line| line == "cargo::rustc-cfg=shipper_packaged"),
            orig && info,
            "{lines}"
        );
        if orig || info {
            assert!(
                !lines.contains(&format!("SHIPPER_GIT_SHA={parent}")),
                "{lines}"
            );
            assert!(!lines.replace('\\', "/").contains(".git/HEAD"), "{lines}");
        }
        if !orig || !info {
            let expected = if orig || info { "unknown" } else { &parent };
            assert!(
                lines.contains(&format!("SHIPPER_GIT_SHA={expected}")),
                "{lines}"
            );
        }
    }
}
