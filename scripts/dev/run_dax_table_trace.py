
from __future__ import annotations

import argparse
import json
import sys
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

_PROJECT_ROOT = Path(__file__).resolve().parents[2]
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))

from scripts.dev.adomd_dax_executor import discover_as_port, execute_dax


def _short_cause(exc: Exception) -> str:
    return " ".join(str(exc).split())[:800]


def execute_queries(
    case_id: str,
    queries: list[dict[str, Any]],
    port_provider: Callable[[], int | None],
    *,
    executor=execute_dax,
    sleep_fn=time.sleep,
    port_attempts: int = 5,
    port_retry_seconds: float = 0.2,
) -> list[dict[str, Any]]:
    trace = []
    for item in queries:
        port = None
        for attempt in range(max(port_attempts, 1)):
            port = port_provider()
            if port is not None:
                break
            if attempt + 1 < max(port_attempts, 1):
                sleep_fn(port_retry_seconds)
        if port is None:
            outcome = {"status": "error", "rows": [], "cause": "no active PBID instance"}
        else:
            try:
                result_rows = executor(port, item["dax"])
                outcome = {"status": "executed", "rows": result_rows, "cause": ""}
            except Exception as exc:
                outcome = {"status": "error", "rows": [], "cause": _short_cause(exc)}
        trace.append(
            {
                "case_id": case_id,
                "visual_id": item["visual_id"],
                "measure": item["measure"],
                "query": item["dax"],
                "status": outcome["status"],
                "rows": outcome["rows"],
                "row_count": len(outcome["rows"]),
                "cause": outcome["cause"],
            }
        )
    return trace


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Ejecuta las consultas DAX agrupadas de un caso y conserva todas las filas.")
    parser.add_argument("--case-id", required=True)
    parser.add_argument("--pending", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    pending = json.loads(args.pending.read_text(encoding="utf-8"))
    demo = pending.get("demos", {}).get(args.case_id)
    if not isinstance(demo, dict):
        parser.error(f"case_id not present in pending corpus: {args.case_id}")
    trace = execute_queries(args.case_id, demo.get("queries", []), discover_as_port)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("w", encoding="utf-8") as fh:
        for row in trace:
            fh.write(json.dumps(row, ensure_ascii=False, default=str) + "\n")
    counts: dict[str, int] = {}
    for row in trace:
        counts[row["status"]] = counts.get(row["status"], 0) + 1
    print(f"case={args.case_id} queries={len(trace)} counts={counts} -> {args.output}")
    return 0 if all(row["status"] == "executed" for row in trace) else 1

if __name__ == "__main__":
    raise SystemExit(main())

