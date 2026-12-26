import re
import subprocess
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
UNIT_TESTS = re.compile(r"^#\[cfg\(test\)\]\s*\n(?:\s*#\[[^\n]*\]\s*\n)*\s*mod \w+ \{", re.M)


def sources(folder: str, suffix: str) -> list[Path]:
    listed = subprocess.run(
        ["git", "ls-files", "-co", "--exclude-standard", "-z", folder],
        cwd=ROOT,
        capture_output=True,
        check=True,
    ).stdout.decode()
    paths = [Path(name) for name in listed.split("\0") if name.endswith(suffix)]
    return [path for path in paths if (ROOT / path).is_file()]


def add(totals: Counter, kind: str, text: str) -> None:
    totals[f"{kind} lines"] += sum(1 for line in text.splitlines() if line.strip())
    totals[f"{kind} characters"] += len("".join(text.split()))


def rust() -> Counter:
    totals: Counter = Counter()
    for path in sources("rust", ".rs"):
        text = (ROOT / path).read_text(encoding="utf-8")
        if {"tests", "benches"} & set(path.parts) or path.name.endswith("tests.rs"):
            add(totals, "test", text)
            continue
        found = UNIT_TESTS.search(text)
        split = found.start() if found else len(text)
        add(totals, "production", text[:split])
        add(totals, "test", text[split:])
    return totals


def blood() -> Counter:
    totals: Counter = Counter()
    for path in sources("apps/dataviz_blood/packages", ".blood"):
        test = path.name.endswith("tests.blood") or path.parts[3].endswith("_check")
        text = (ROOT / path).read_text(encoding="utf-8")
        add(totals, "test" if test else "production", text)
    return totals


if __name__ == "__main__":
    for name, totals in (("rust", rust()), ("blood", blood())):
        print(name + ": " + ", ".join(f"{kind} {count:,}" for kind, count in totals.items()))
