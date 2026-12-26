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
    options = parser.parse_args()
    packages = workspace()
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
