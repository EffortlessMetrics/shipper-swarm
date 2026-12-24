# Shipper 0.6.0 release notes

## Development toolchain transition

The 0.6 checkout pins Rust 1.100.1 for development, queue verification
and native archives. The workspace keeps the 1.95 build minimum during
the transition so the preceding queue verifier can test this change.
The final 0.6 minimum will be qualified separately.

```sh
rustup toolchain install 1.95.0 --profile minimal
rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy
cargo +1.95.0 check --workspace --locked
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
