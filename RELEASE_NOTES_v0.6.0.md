# Shipper 0.6.0 release notes

## Upgrade the compiler before upgrading Shipper

All 13 Shipper crates now require Rust 1.100 or newer. This also applies
when you embed `shipper` with default features disabled. If you need Rust
1.95, keep using the 0.5 source line. The registry checks and recovery
safeguards described in the [0.5 migration guide](docs/release/0.5.0-migration.md)
already apply there.

The 0.6 checkout pins Rust 1.100.1 for development and native archives.
Use a separate toolchain to check the minimum supported version.

```sh
rustup toolchain install 1.100.0 --profile minimal
rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy
cargo +1.100.0 check --workspace --locked
```

## Try the CLI from this checkout

From the workspace root, install the local source into a separate directory.
This works before a registry release.

```sh
cargo +1.100.1 install --path crates/shipper --locked --root target/shipper-06
target/shipper-06/bin/shipper --version
target/shipper-06/bin/shipper plan --format json
```

Expect `shipper 0.6.0` and a plan with 13 publishable crates. Planning
uploads nothing. Review the packages, registry and source before following
the [preflight guide](docs/preflight.md). A successful preflight command can
still report missing evidence. Keep the complete evidence directory for
[recovery](docs/how-to/run-recover-rehearsal.md).

Generated GitLab and CircleCI jobs now use Rust 1.100.1. Update the build
image in existing workflows before installing the new version. Keep earlier
release receipts with the exact source and toolchain that created them.
