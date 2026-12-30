import argparse
import fcntl
import hashlib
import json
import multiprocessing
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass
from datetime import date
from functools import cache
from pathlib import Path

from differences import EQUIVALENT, folder_differences
from programs import HYPERD, ROOT, SERVERS, TOOLS, corpus, demos, require, show_load

DEMOS = [
    "Sample Superstore Dashboard.twbx",
    "Tableau Calculations.twbx",
    "Tableau Dashboards.twbx",
    "Tableau LOD Expressions.twbx",
    "dimensional-flat-v2018.2.twbx",
    "hierarchy-navigator-legacy.twbx",
    "hierarchy-navigator-v2.twbx",
    "filtering.twb",
    "sample-superstore.twb",
    "shapes-test.twb",
    "RetailOperations.twb",
]
LOGGED = re.compile(r'\berror=(.+)$|"error":"((?:[^"\\]|\\.)*)"', re.M)
CORRELATION = re.compile(r', correlation_id: "[^"]*"')
DIFFERENCES_SHOWN = 12
NOTE_SHOWN = 400
KEPT = ROOT / ".cache/migrate-check"
FAILED = KEPT / "failed.json"
LIBRARIES = [
    TOOLS / "duckdb-2.0.0/libduckdb.so",
    TOOLS / "dataviz-hyper-bridge/libdataviz_hyper_bridge.so",
]


@dataclass
class Run:
    seconds: float
    processor: float
    memory: float
    error: str
    failed: int


def reason(log: str, code: int) -> str:
    causes = [(one or other.replace('\\"', '"')).strip('"') for one, other in LOGGED.findall(log)]
    last = CORRELATION.sub("", (log.strip().splitlines() or [""])[-1])
    return f"exit {code}: " + "; ".join([*causes, last])


def migrate(server: Path, source: Path, output: Path) -> Run:
    output.mkdir()
    environment = dict(
        os.environ, DATAVIZ_LOCAL_VALIDATION_DIR=str(output), DATAVIZ_HYPERD_PATH=str(HYPERD)
    )
    command = [server, "migrate-workbook", "--source", source, "--output", output]
    log = output.with_suffix(".log")
    with log.open("wb") as errors:
        start = time.perf_counter()
        process = subprocess.Popen(
            [*command, "--name", "run", "--json"],
            stdout=subprocess.DEVNULL,
            stderr=errors,
            env=environment,
        )
        _, status, usage = os.wait4(process.pid, 0)
        seconds = time.perf_counter() - start
    process.returncode = os.waitstatus_to_exitcode(status)
    text = log.read_text(errors="replace")
    return Run(
        seconds,
        usage.ru_utime + usage.ru_stime,
        usage.ru_maxrss / 1024,
        reason(text, process.returncode) if process.returncode else "",
        text.count("visual_query_failed"),
    )


@cache
def digest(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def kept(name: str, source: Path) -> tuple[Run, Path]:
    folder = KEPT / name / source.name
    record, output = folder / "record.json", folder / "output"
    inputs = [SERVERS[name], source, HYPERD, *filter(Path.is_file, LIBRARIES)]
    key = [str(date.today()), *map(digest, inputs)]
    if record.is_file():
        saved = json.loads(record.read_text())
        if saved["key"] == key:
            return Run(**saved["run"]), output
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    run = migrate(SERVERS[name], source, output)
    if not run.error:
        record.write_text(json.dumps({"key": key, "run": asdict(run)}))
    return run, output


def check(source: Path) -> bool:
    found = {name: kept(name, source) for name in SERVERS}
    same, notes = verdict(
        {name: run for name, (run, _) in found.items()},
        {name: output for name, (_, output) in found.items()},
    )
    if not same:
        for name in SERVERS:
            (KEPT / name / source.name / "record.json").unlink(missing_ok=True)
    report(source, "", notes)
    return same


def remember(sources: list[Path], passed: list[bool]) -> None:
    KEPT.mkdir(parents=True, exist_ok=True)
    with (KEPT / "failed.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        failed = {str(source) for source, same in zip(sources, passed) if not same}
        others = set(failures()) - set(map(str, sources))
        FAILED.write_text(json.dumps(sorted(others | failed)))


def failures() -> list[str]:
    return json.loads(FAILED.read_text()) if FAILED.is_file() else []


def report(source: Path, figures: str, notes: list[str]) -> None:
    text = f"{source.name} ({source.stat().st_size / 1e6:.2f} MB){figures}\n"
    print(text + "".join(f"    {note[:NOTE_SHOWN]}\n" for note in notes), end="", flush=True)


def verdict(last: dict[str, Run], folders: dict[str, Path]) -> tuple[bool, list[str]]:
    rust, blood = last["rust"], last["blood"]
    if rust.error or blood.error:
        if rust.error == blood.error:
            return True, [f"both reject it, {rust.error}"]
        return False, [
            "PARITY DEFECT, different errors" if rust.error and blood.error else "PARITY DEFECT",
            *(f"{name}: {run.error or 'accepted'}" for name, run in last.items()),
        ]
    with multiprocessing.get_context("spawn").Pool(1) as apart:
        found = apart.apply(folder_differences, (folders["rust"], folders["blood"]))
    notes = [f"{rust.failed} failed visuals in both"] if rust.failed else []
    if rust.failed != blood.failed:
        notes = [f"PARITY DEFECT, failed visuals: rust {rust.failed}, blood {blood.failed}"]
    if not found:
        return rust.failed == blood.failed, [*notes, "equal output"]
    more = len(found) - DIFFERENCES_SHOWN
    same = all(f": {EQUIVALENT}" in text for text in found)
    title = "equivalent output, rounding or row order" if same else "DIFFERENT OUTPUT"
    notes += [f"{title} in {len(found)} files", *found[:DIFFERENCES_SHOWN]]
    notes += [f"and {more} more files"] if more > 0 else []
    return same and rust.failed == blood.failed, notes


def compare(source: Path, rounds: int) -> bool:
    runs: dict[str, list[Run]] = {name: [] for name in SERVERS}
    with tempfile.TemporaryDirectory(prefix="dv-compare-") as folder:
        outputs = {}
        for number in range(rounds):
            for name in list(SERVERS)[:: 1 if number % 2 == 0 else -1]:
                outputs[name] = Path(folder, f"{name}-{number}")
                runs[name].append(migrate(SERVERS[name], source, outputs[name]))
        same, notes = verdict({name: values[-1] for name, values in runs.items()}, outputs)
    best = {name: min(run.seconds for run in values) for name, values in runs.items()}
    figures = " | ".join(
        f"{name} {best[name]:.2f} s, CPU {min(run.processor for run in values):.2f} s, "
        f"{max(run.memory for run in values):.0f} MB"
        for name, values in runs.items()
    )
    report(source, f": {figures} | x{best['blood'] / best['rust']:.2f}", notes)
    return same


def part(text: str) -> tuple[int, int]:
    number, _, total = text.partition("/")
    if not 1 <= int(number) <= int(total):
        raise ValueError(text)
    return int(number), int(total)


def main() -> int:
    parser = argparse.ArgumentParser(prog="migrate")
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--part", type=part, default=(1, 1), metavar="NUMBER/TOTAL")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--failed", action="store_true")
    parser.add_argument("sources", nargs="*", type=Path, metavar="FILE")
    options = parser.parse_args()
    sources = options.sources or demos(DEMOS)
    if options.all:
        sources = [*sources, *corpus()]
    if options.failed:
        sources = [Path(name) for name in failures()]
    number, total = options.part
    sources = sources[number - 1 :: total]
    require([*SERVERS.values(), HYPERD, *sources])
    show_load()
    if options.check:
        with ThreadPoolExecutor(4) as pool:
            sources.sort(key=lambda source: source.stat().st_size, reverse=True)
            passed = list(pool.map(check, sources))
        remember(sources, passed)
    else:
        passed = [compare(source, max(options.rounds, 1)) for source in sources]
    print(f"{sum(passed)} of {len(passed)} files behave the same")
    return 0 if all(passed) else 1


if __name__ == "__main__":
    sys.exit(main())
