"""Run Cargo coverage for Auryn's selection, with a full-suite fallback."""

import os
from pathlib import Path
import re
import subprocess

COVERAGE = ["cargo", "llvm-cov", "--locked", "--workspace"]
LCOV = ["--lcov", "--output-path", "target/lcov.info"]


def selected_names():
    if os.environ["AURYN_OUTCOME"] != "success" or os.environ["AURYN_RUN_ALL"] != "false":
        return None

    try:
        if int(os.environ["AURYN_TOTAL"]) <= 0:
            return None
        count = int(os.environ["AURYN_SELECTED"])
        test_ids = Path(os.environ["AURYN_TESTS_FILE"]).read_text(encoding="utf-8").splitlines()
    except (OSError, ValueError):
        return None
    if count != len(test_ids):
        return None
    if not test_ids:
        return []

    # Auryn identifies tests by source path and function name. Cargo uses the
    # compiled module path, so include all exact Cargo names with each leaf name.
    leaves = set()
    for test_id in test_ids:
        path, separator, name = test_id.rpartition("::")
        if not path or not separator or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
            return None
        leaves.add(name)

    try:
        listing = subprocess.check_output([*COVERAGE, "--no-report", "--", "--list"], text=True)
    except subprocess.CalledProcessError:
        return None

    names = set(re.findall(r"^([A-Za-z_][A-Za-z0-9_:]*): test$", listing, re.MULTILINE))
    matching = {name for name in names if name.rsplit("::", 1)[-1] in leaves}
    if {name.rsplit("::", 1)[-1] for name in matching} != leaves:
        return None
    return sorted(matching)


def write_summary(flag):
    """Show the line coverage on the run's page. Codecov does not process this repository's
    reports, because its commits have SHA-256 IDs: https://github.com/codecov/feedback/issues/1004"""
    found = hit = 0
    for line in Path("target/lcov.info").read_text(encoding="utf-8").splitlines():
        if line.startswith("LF:"):
            found += int(line[3:])
        elif line.startswith("LH:"):
            hit += int(line[3:])
    if not found:
        return
    scope = "full suite" if flag == "rust" else "selected tests only"
    text = f"Rust line coverage ({scope}): {100 * hit / found:.2f}% ({hit} of {found} lines)"
    print(text, flush=True)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
        print(f"### {text}", file=summary)

def main():
    names = selected_names()
    if names is None:
        print("Running the full Rust suite.", flush=True)
        subprocess.run([*COVERAGE, *LCOV], check=True)
        flag = "rust"
    elif names:
        print(f"Running {len(names)} selected Rust test names.", flush=True)
        subprocess.run([*COVERAGE, *LCOV, "--", "--exact", *names], check=True)
        flag = "rust-selected"
    else:
        print("Auryn found no affected Rust tests.", flush=True)
        return

    subprocess.run(
        ["cargo", "llvm-cov", "report", "--locked", "--html", "--output-dir", "target/coverage"],
        check=True,
    )
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        print(f"flag={flag}", file=output)
    write_summary(flag)


if __name__ == "__main__":
    main()
