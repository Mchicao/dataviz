import json
import re
import sys
from pathlib import Path

pages = Path(sys.argv[1], "cargo-timings").glob("*.html")
page = max(pages, key=lambda path: path.stat().st_mtime).read_text(encoding="utf-8")
found = re.search(r"UNIT_DATA = (\[.*?\]);", page, re.S)
if not found:
    raise SystemExit("the cargo timings page holds no unit data")
seconds = [unit["duration"] for unit in json.loads(found[1]) if unit["name"] == "libduckdb-sys"]
print(f"longest DuckDB step: {max(seconds, default=0):.0f} s")
