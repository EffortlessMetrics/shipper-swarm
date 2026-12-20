"""Read the repository's static runner declarations and direct Rust layer imports.

Workflow syntax belongs to actionlint. This check admits the explicit hosted
labels and native matrix used here. It does not evaluate expressions. Likewise the
layer rule checks explicit use paths, not a complete Rust import graph.
"""
import argparse
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory


FORBIDDEN = {
    "ops": ("engine", "plan", "state", "runtime"),
    "runtime": ("engine", "plan", "state"),
    "state": ("engine", "plan"),
    "plan": ("engine",),
}
NATIVE_RUNNERS = {"ubuntu-24.04", "macos-15-intel", "macos-15", "windows-2025"}


def declaration_line(line):
    # Keep literal hashes in quoted names, especially in a flow mapping
    # with several job fields. Comments cannot supply runner labels.
    for token in re.finditer(r"""'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|(?<!\S)#""", line):
        if token[0] == "#":
            return line[:token.start()].rstrip()
    return line.rstrip()


def runner_problems(name, text):
    """Keep development off private pools, including scoped and matrix routes.

    Release jobs belong to the separate release authority. Retain the scoped
    group requirement there and check the repository guard on each job.
    """
    release = name == "release.yml"
    native = name == "native-candidate.yml"
    lines = [declaration_line(line) for line in text.splitlines()]
    job_start = 0
    runners = set()
    for index, line in enumerate(lines):
        if re.match(r"^  [\w-]+:$", line):
            job_start = index
        if release and line.startswith("    runs-on:"):
            guard = "    if: >-\n      github.repository == 'EffortlessMetrics/shipper' &&\n"
            if guard not in "\n".join(lines[job_start:index]):
                yield index + 1, "release job missing release-authority guard"
            if line == "    runs-on:":
                if lines[index + 1:index + 3] != [
                    "      group: em-ci-small",
                    "      labels: [self-hosted, linux, x64, em-ci, cx53, rust-large, trusted-pr]",
                ]:
                    yield index + 1, "unscoped release runner"
                continue

        # Only the two native build matrices may select a runner indirectly.
        if re.search(r"""(?:^|[\s,{])["']?runs-on["']?\s*:""", line):
            if line == "    runs-on: ubuntu-24.04":
                continue
            if (native or release) and line == "    runs-on: ${{ matrix.runner }}":
                continue
            yield index + 1, "expected a GitHub-hosted runner"
        elif re.search(r"""(?:^|[\s,{])["']?runner["']?\s*:""", line):
            value = line.removeprefix("            runner: ")
            if (native or release) and value in NATIVE_RUNNERS:
                runners.add(value)
            else:
                yield index + 1, "unapproved matrix runner"
        elif not release and re.search(r"(?<![\w-])self-hosted(?![\w-])", line, re.I):
            yield index + 1, "self-hosted capacity is not a development route"
    if native and runners != NATIVE_RUNNERS:
        yield 1, "incomplete native runner matrix"


def check(root, target):
    if target == "runners":
        directory = root / ".github/workflows"
        paths = sorted(p for p in directory.iterdir() if p.suffix in (".yml", ".yaml"))
        findings = [
            f"{path}:{line}: {message}"
            for path in paths
            for line, message in runner_problems(path.name, path.read_text(encoding="utf-8"))
        ]
    else:
        directory = root / "crates/shipper-core/src" / target
        paths = sorted(directory.rglob("*.rs"))
        pattern = re.compile(r"\buse\s+crate::(?:" + "|".join(FORBIDDEN[target]) + r")::")
        findings = [
            f"{path}:{line}: {source.strip()}"
            for path in paths
            for line, source in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
            if pattern.search(source)
        ]
    if not paths:
        raise ValueError(f"No input files for {directory}")
    return len(paths), findings


def test():
    with TemporaryDirectory() as temp:
        root = Path(temp)
        workflows = root / ".github/workflows"
        workflows.mkdir(parents=True)
        probe = workflows / "probe.yaml"
        for runner, expected in (
            ("self-hosted", True),
            ("'self-hosted' # comment", True),
            ("[self-hosted, linux, x64]", True),
            ("\n      - linux\n      - x64\n      - self-hosted\n    name: em-ci", True),
            ("\n      - self-hosted\n      - linux\n      - x64\n      - rust-large", True),
            ("\n      group: em-ci-nano\n      labels: [self-hosted, linux, x64]", True),
            ("ubuntu-24.04", False),
            ("${{ matrix.runner }}", True),
            ("${{ inputs.runner }}", True),
            ("{group: private-builders}", True),
        ):
            probe.write_text(f"jobs:\n  probe:\n    runs-on: {runner}\n", encoding="utf-8")
            if bool(check(root, "runners")[1]) != expected:
                raise AssertionError(runner)
        probe.write_text("matrix:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n", encoding="utf-8")
        if not check(root, "runners")[1]:
            raise AssertionError("bare matrix block")
        for declaration, expected in (
            ("probe: {runs-on: [self-hosted, linux, x64], steps: [{run: 'echo test'}]}", True),
            ("- runs-on: [self-hosted, linux, x64]", True),
            ("- runs-on:\n    - self-hosted\n    - linux\n    - x64\n  name: rust-large", True),
            ("probe: {name: 'CI #1', runs-on: [self-hosted, linux, x64]}", True),
            ("runs-on:\n  - self-hosted\n  - linux\n  - x64 # rust-large", True),
            ("runs-on:\n  labels:\n    - self-hosted\n    - linux\n    - x64\n  group: em-ci-nano", True),
            ("runs-on: {group: em-ci-nano, labels: [self-hosted, linux, x64]}", True),
        ):
            if bool(list(runner_problems(probe.name, declaration))) != expected:
                raise AssertionError(declaration)
        guard = "    if: >-\n      github.repository == 'EffortlessMetrics/shipper' &&\n      true\n"
        scoped = ("    runs-on:\n      group: em-ci-small\n"
                  "      labels: [self-hosted, linux, x64, em-ci, cx53, rust-large, trusted-pr]\n")
        valid = "jobs:\n  release:\n" + guard + scoped
        if list(runner_problems("release.yml", valid)):
            raise AssertionError("release-only scoped route")
        for name, changed in [
            ("ci.yml", valid),
            ("release.yml", valid + "  other:\n" + scoped),
            ("release.yml", valid.replace("em-ci-small", "other")),
            ("release.yml", valid.replace("EffortlessMetrics/shipper", "EffortlessMetrics/shipper-swarm")),
            ("release.yml", valid.replace(scoped, "    runs-on: self-hosted\n")),
            ("native-candidate.yml", "            runner: ${{ inputs.host }}"),
        ]:
            if not list(runner_problems(name, changed)):
                raise AssertionError((name, changed))
        for layer, forbidden in FORBIDDEN.items():
            directory = root / "crates/shipper-core/src" / layer / "nested"
            directory.mkdir(parents=True)
            for imported in (*FORBIDDEN, "engine"):
                source = directory / "mod.rs"
                source.write_text(f"use crate::{imported}::Item;\n", encoding="utf-8")
                if bool(check(root, layer)[1]) != (imported in forbidden):
                    raise AssertionError((layer, imported))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=["runners", *FORBIDDEN])
    parser.add_argument("--test", action="store_true")
    args = parser.parse_args()
    if args.test:
        test()
    count, problems = check(Path("."), args.target)
    print(f"Checked {count} {args.target} source files")
    for problem in problems:
        print(problem, file=sys.stderr)
    sys.exit(1 if problems else 0)
