//! Keep the caller's machine out of temporary workspace checks.

use std::path::Path;

use assert_cmd::Command;

pub(super) fn local(mut command: Command, root: &Path) -> Command {
    command
        // A repository in the fixture is valid. Stop before finding
        // an enclosing checkout or reporting the parent mount point.
        .env_remove("SHIPPER_GIT_BIN")
        .env(
            "GIT_CEILING_DIRECTORIES",
            root.parent().expect("fixture parent"),
        )
        // A test registry must receive its own requests, even on a proxy network.
        .env_remove("no_proxy")
        .env("NO_PROXY", "127.0.0.1,localhost,::1");
    command
}
