import hashlib
import json
import os
import sys
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from programs import CORPUS, MANIFEST

LIMIT = 32 * 1024 * 1024
HOST = "https://raw.githubusercontent.com/"


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fetch(entry: dict[str, str]) -> str:
    target = CORPUS / entry["name"]
    label = f"{entry['name']} ({entry['licence']})"
    if target.is_file() and digest(target) == entry["sha256"]:
        return f"present {label}"
    if not entry["url"].startswith(HOST):
        raise RuntimeError(f"{label}: the URL is not on {HOST}")
    with urllib.request.urlopen(entry["url"], timeout=60) as response:
        data = response.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise RuntimeError(f"{label}: larger than {LIMIT} bytes")
    found = hashlib.sha256(data).hexdigest()
    if found != entry["sha256"]:
        raise RuntimeError(f"{label}: SHA-256 is {found}, expected {entry['sha256']}")
    partial = target.with_name(target.name + ".partial")
    partial.write_bytes(data)
    os.replace(partial, target)
    return f"fetched {label}, {len(data) / 1e6:.1f} MB"


def main() -> int:
    CORPUS.mkdir(parents=True, exist_ok=True)
    status = 0
    with ThreadPoolExecutor(6) as pool:
        tasks = [pool.submit(fetch, entry) for entry in json.loads(MANIFEST.read_text())]
        for task in tasks:
            try:
                print(task.result(), flush=True)
            except (OSError, RuntimeError) as error:
                print(f"FAILED {error}", flush=True)
                status = 1
    print(f"folder: {CORPUS}")
    return status


if __name__ == "__main__":
    sys.exit(main())
