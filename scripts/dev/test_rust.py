import argparse
import json
import os
import re
import subprocess
import sys
import time
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path

from memory import GIB, LOW_MEMORY, free_memory, shortage

ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "rust"
MEMORY_PER_JOB = 1.5 * GIB
MEMORY_TO_START = 3
SHARED_FILES = ("Cargo.toml", "Cargo.lock", ".cargo/", "clippy.toml", "rust-toolchain")
SHARED_CRATES = {"service-core", "service-domain-core", "semantic-authoring", "service-store"}
CI_REQUIRED = {
    "dataviz-server",
    "dataviz-tools",
    "service-catalog",
    "service-hydration",
    "service-insight",
    "service-migration",
    "service-pbix",
    "service-sources",
    "service-store",
}
RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", re.M)
FAILURE_LINES = 60


@dataclass
class Package:
    name: str
    folder: str
    needs: set[str]


def safe_jobs(free: int, processors: int) -> int:
    return max(1, min(processors // 2, int(free / MEMORY_PER_JOB)))


def workspace() -> list[Package]:
    command = ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"]
    found = json.loads(subprocess.check_output(command, cwd=RUST))["packages"]
    names = {package["name"] for package in found}
    return [
        Package(
            package["name"],
            Path(package["manifest_path"]).parent.name,
            {need["name"] for need in package["dependencies"]} & names,
        )
        for package in found
    ]


def changed_files() -> list[str]:
    commands = (
        ["git", "diff", "--name-only", "-z", "--relative", "HEAD", "--", "."],
        ["git", "ls-files", "--others", "--exclude-standard", "-z", "--", "."],
    )
    texts = [subprocess.check_output(command, cwd=RUST).decode() for command in commands]
    return [name for text in texts for name in text.split("\0") if name]


def touched(files: Iterable[str], packages: list[Package]) -> list[str] | None:
    folders = {package.folder: package.name for package in packages}
    names = set()
    for file in files:
        name = folders.get(file.partition("/")[0])
        if name:
            names.add(name)
        elif file.startswith(SHARED_FILES):
            return None
    return sorted(names)


def with_dependents(names: Iterable[str], packages: list[Package]) -> list[str]:
    found = set(names)
    while more := {p.name for p in packages if p.needs & found} - found:
        found |= more
    return sorted(found)


def ci_selection(files: Iterable[str], packages: list[Package]) -> list[str]:
    folders = {package.folder: package.name for package in packages}
    names = set()
    for file in files:
        if file.startswith(
            ("apps/dataviz_blood/packages/", "apps/dataviz_web/src/", "apps/dataviz_web/tests/")
        ):
            continue
        root, _, relative = file.partition("/")
        folder, _, path = relative.partition("/")
        if (
            root != "rust"
            or folder not in folders
            or not path.startswith(("src/", "tests/"))
            or not path.endswith(".rs")
            or folder in SHARED_CRATES
            or "ir" in Path(path).parts
            or "ir" in Path(path).stem.split("_")
        ):
            return sorted(folders.values())
        names.add(folders[folder])
    if not names:
        return sorted(folders.values())
    required = {folders[f] for f in CI_REQUIRED if f in folders}
    return sorted(required.union(with_dependents(names, packages)))


def failure_summary(log: str, omitted: list[str]) -> str:
    failed = set(re.findall(r"^error: .*to rerun pass `-p ([\w-]+)", log, re.M))
    missed = sorted(failed.intersection(omitted))
    if missed:
        return "Prediction missed failures in " + ", ".join(missed)
    if not failed:
        return "Cargo did not identify the failing package. Review the failure manually."
    return "All package failures identified by Cargo were in the prediction."


def cargo_features(selection: list[str]) -> set[str]:
    command = [
        "cargo",
        "tree",
        *selection,
        "--features",
        "bundled-duckdb",
        "--locked",
        "--offline",
        "--prefix",
        "none",
        "--format",
        "{p}|{f}",
    ]
    lines = subprocess.check_output(command, cwd=RUST, encoding="utf-8").splitlines()
    return {line.removesuffix(" (*)") for line in lines if "|" in line}


def ci_arguments(selected: list[str], packages: list[Package]) -> list[str]:
    full = ["--workspace"]
    if not selected or len(selected) >= len(packages):
        return full
    if not CI_REQUIRED.issubset(p.folder for p in packages if p.name in selected):
        return full
    if not all(re.fullmatch(r"[A-Za-z0-9_-]+", name) for name in selected):
        return full
    arguments = [arg for name in selected for arg in ("-p", name)]
    features = cargo_features(arguments)
    if not features or not features.issubset(cargo_features(full)):
        return full
    return arguments


def pr_selection(packages: list[Package]) -> list[str]:
    diff = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", "HEAD^1", "HEAD"], cwd=ROOT
    )
    return ci_selection(filter(None, os.fsdecode(diff).split("\0")), packages)


def report_selection(packages: list[Package], failure_log: Path | None) -> None:
    selected = pr_selection(packages)
    omitted = sorted({package.name for package in packages} - set(selected))
    print(f"### Rust PR prediction ({len(selected)}/{len(packages)} packages, full suite runs)")
    print("Selected packages: " + ", ".join(selected))
    print("\nPackages that would be skipped: " + (", ".join(omitted) or "none"))
    if failure_log:
        print("\n" + failure_summary(failure_log.read_text(errors="replace"), omitted))


def run(action: str, selection: list[str], jobs: int | None) -> bool:
    count = jobs or safe_jobs(free_memory(), os.cpu_count() or 1)
    command = ["cargo", action, "--locked", "--offline", "-j", str(count), *selection]
    if action == "test":
        command.append("--no-fail-fast")
    if action == "clippy":
        command += ["--all-targets", "--", "-D", "warnings"]
    start = time.perf_counter()
    done = subprocess.run(command, cwd=RUST, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    seconds = time.perf_counter() - start
    text = done.stdout.decode(errors="replace")
    totals = [sum(map(int, column)) for column in zip(*RESULT.findall(text))]
    counts = "{} passed, {} failed, {} ignored".format(*totals) if totals else ""
    verdict = "ok" if done.returncode == 0 else f"FAILED, exit {done.returncode}"
    figures = f"{seconds:.1f} s with {count} jobs"
    print(f"{action} {selection[-1]}: {verdict}; {counts}{'; ' if counts else ''}{figures}")
    if done.returncode:
        lines = [
            line
            for line in text.splitlines()
            if not line.lstrip().startswith(("Compiling", "Checking"))
            and not line.endswith("... ok")
        ]
        print("\n".join(lines[-FAILURE_LINES:]))
    sys.stdout.flush()
    return done.returncode == 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Test the packages with uncommitted changes, one cargo call each."
    )
    parser.add_argument("packages", nargs="*", help="packages to use instead of the changed ones")
    parser.add_argument(
        "--dependents", action="store_true", help="add every package that uses them"
    )
    parser.add_argument("--clippy", action="store_true", help="also lint them")
    parser.add_argument("--jobs", type=int, help="replace the number chosen from free memory")
    parser.add_argument("--list", action="store_true", help="only print the packages")
    parser.add_argument("--ci-report", action="store_true", help="predict packages for a PR merge")
    parser.add_argument(
        "--ci-select", action="store_true", help="print Cargo test arguments for a PR merge"
    )
    parser.add_argument("--failure-log", type=Path, help="compare the prediction with Cargo errors")
    options = parser.parse_args()
    packages = workspace()
    if options.ci_select:
        print(" ".join(ci_arguments(pr_selection(packages), packages)))
        return 0
    if options.ci_report:
        report_selection(packages, options.failure_log)
        return 0
    unknown = set(options.packages) - {package.name for package in packages}
    if unknown:
        parser.error("unknown packages: " + ", ".join(sorted(unknown)))
    names = options.packages or touched(changed_files(), packages)
    if names is not None and options.dependents:
        names = with_dependents(names, packages)
    selections = [["--workspace"]] if names is None else [["-p", name] for name in names]
    if options.list or not selections:
        print("\n".join(selection[-1] for selection in selections) or "no package changed")
        return 0
    if options.jobs is None and (message := shortage(free_memory(), MEMORY_TO_START)):
        print(message, file=sys.stderr)
        return LOW_MEMORY
    actions = ["test", "clippy"] if options.clippy else ["test"]
    passed = [run(action, item, options.jobs) for action in actions for item in selections]
    return 0 if all(passed) else 1


if __name__ == "__main__":
    sys.exit(main())
