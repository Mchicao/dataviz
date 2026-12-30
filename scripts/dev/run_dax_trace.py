
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

_PROJECT_ROOT = Path(__file__).resolve().parents[2]
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))

from scripts.dev.adomd_dax_executor import discover_as_port, execute_dax, write_trace

MAX_ATTEMPTS_PER_QUERY = 2

MAX_CAUSE_LENGTH = 400

TRACE_FIELDS = ("visual_id", "measure", "query", "status", "value", "cause")

_MEASURE_ROLE_PRIORITY = (
    "value",
    "y_axis",
    "x_axis",
    "size",
    "label",
    "color",
    "series",
)


def _load_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _first_measure_reference(visual: dict, known_measures: set[str]) -> str | None:
    roles = visual.get("data_roles", {})
    ordered_roles = [role for role in _MEASURE_ROLE_PRIORITY if role in roles]
    ordered_roles.extend(role for role in roles if role not in ordered_roles)
    for role in ordered_roles:
        reference = roles[role]
        if isinstance(reference, str) and reference.startswith("measure:"):
            measure = reference.split(":", 1)[1]
            if measure in known_measures:
                return measure
    return None


def derive_corpus_queries(render_plan: dict, semantic_model: dict) -> list[dict]:
    known = {metric["name"] for metric in semantic_model.get("metrics", [])}
    queries: list[dict] = []
    for visual in render_plan.get("visuals", []):
        measure = _first_measure_reference(visual, known)
        if measure is not None:
            queries.append({"visual_id": visual["name"], "measure": measure})
    return queries


def _dataviz_tools_binary() -> Path:
    suffix = ".exe" if os.name == "nt" else ""
    override = os.environ.get("DATAVIZ_TOOLS_BINARY")
    if override:
        candidate = Path(override)
        if candidate.is_file() and not candidate.is_symlink():
            return candidate
        raise FileNotFoundError(f"DATAVIZ_TOOLS_BINARY not found: {candidate}")
    for profile in ("release", "debug"):
        candidate = _PROJECT_ROOT / "rust" / "target" / profile / f"dataviz-tools{suffix}"
        if candidate.is_file() and not candidate.is_symlink():
            return candidate
    raise FileNotFoundError(
        "dataviz-tools binary not found under rust/target/{release,debug}; "
        "build with `cargo build --release --locked --offline -p dataviz-tools` "
        "or pass --queries"
    )


def collect_queries(
    render_plan_path: Path,
    semantic_ir_path: Path,
    *,
    queries_path: Path | None = None,
) -> tuple[list[dict], str]:
    if queries_path is not None:
        loaded = json.loads(queries_path.read_text(encoding="utf-8"))
        if not isinstance(loaded, list):
            raise ValueError("--queries must point to a JSON list")
        return (
            [
                {
                    "visual_id": q["visual_id"],
                    "measure": q["measure"],
                    "query": q.get("query") or q.get("dax", ""),
                }
                for q in loaded
            ],
            "precomputed_queries",
        )
    proc = subprocess.run(
        [
            str(_dataviz_tools_binary()),
            "dax-queries",
            "--render-plan",
            str(render_plan_path),
            "--semantic-ir",
            str(semantic_ir_path),
        ],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
        timeout=60,
    )
    generated = json.loads(proc.stdout)
    if generated:
        return (
            [{"visual_id": q["visual_id"], "measure": q["measure"], "query": q["dax"]} for q in generated],
            "dataviz_tools",
        )
    derived = derive_corpus_queries(_load_json(render_plan_path), _load_json(semantic_ir_path))
    return derived, "corpus_derived"


def resolve_measure_home_tables(port: int) -> dict[str, str]:
    try:
        tables = {
            int(row["ID"]): str(row["Name"])
            for row in execute_dax(port, "SELECT [ID],[Name] FROM $SYSTEM.TMSCHEMA_TABLES")
        }
        homes: dict[str, str] = {}
        for row in execute_dax(
            port, "SELECT [Name],[TableID] FROM $SYSTEM.TMSCHEMA_MEASURES"
        ):
            table_name = tables.get(int(row["TableID"]))
            if table_name:
                homes[str(row["Name"])] = table_name
        return homes
    except Exception:
        return {}


def build_query(measure: str, home_table: str) -> str:
    safe_table = home_table.replace("'", "''")
    safe_measure = measure.replace("'", "''")
    return f"EVALUATE ROW(\"value\", '{safe_table}'[{safe_measure}])"


def _extract_numeric_value(rows: list[dict]) -> float | None:
    if not rows:
        return None
    row = rows[0]
    preferred = row.get("[value]", row.get("value"))
    candidates = [preferred] + [v for k, v in row.items() if k not in ("[value]", "value")]
    for candidate in candidates:
        if isinstance(candidate, bool) or not isinstance(candidate, (int, float)):
            continue
        return float(candidate)
    return None


def _short_cause(exc: Exception) -> str:
    text = " ".join(str(exc).split())
    return text[:MAX_CAUSE_LENGTH]


def execute_with_retry(
    query: str,
    port_provider,
    executor=execute_dax,
    attempts: int = MAX_ATTEMPTS_PER_QUERY,
) -> dict:
    last_cause = ""
    for attempt in range(attempts):
        port = port_provider()
        if port is None:
            return {
                "status": "error",
                "value": None,
                "cause": f"sin instancia PBID viva (discover_as_port()=None), intento {attempt + 1}",
            }
        try:
            rows = executor(port, query)
        except Exception as exc:
            last_cause = _short_cause(exc)
            continue
        value = _extract_numeric_value(rows)
        if value is None:
            return {
                "status": "error",
                "value": None,
                "cause": (
                    "la consulta ejecutó sin errores pero devolvió BLANK/None "
                    f"(filas={rows!r}); el modelo vivo no expone datos evaluables"
                ),
            }
        return {"status": "executed", "value": value, "cause": ""}
    return {"status": "error", "value": None, "cause": last_cause or "error desconocido"}


def build_trace_rows(
    queries: list[dict],
    semantic_model: dict,
    port_provider,
    executor=execute_dax,
) -> list[dict]:
    known_measures = {metric["name"]: metric.get("entity", "") for metric in semantic_model.get("metrics", [])}
    port = port_provider()
    homes = resolve_measure_home_tables(port) if port is not None else {}
    rows: list[dict] = []
    for item in queries:
        visual_id, measure = item["visual_id"], item["measure"]
        query = item.get("query") or build_query(measure, homes.get(measure, known_measures.get(measure, "")))
        if measure not in known_measures:
            outcome = {
                "status": "skipped",
                "value": None,
                "cause": "medida no declarada en la IR semántica",
            }
        elif not query:
            outcome = {
                "status": "skipped",
                "value": None,
                "cause": "no se pudo construir consulta (sin tabla hogar ni entidad)",
            }
        else:
            outcome = execute_with_retry(query, port_provider, executor)
        rows.append(
            {
                "visual_id": visual_id,
                "measure": measure,
                "query": query,
                "status": outcome["status"],
                "value": outcome["value"],
                "cause": outcome["cause"],
            }
        )
    return rows


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Trazador DAX real por visual del corpus DataVIZ (paquete DVZ-DAX-TRACE-001).")
    parser.add_argument(
        "--render-plan",
        type=Path,
        default=_PROJECT_ROOT / ".cache/dax_run_20260823/render_plan.json",
    )
    parser.add_argument(
        "--semantic-model",
        type=Path,
        default=_PROJECT_ROOT / ".cache/dax_run_20260823/semantic_model.json",
    )
    parser.add_argument(
        "--queries",
        type=Path,
        default=None,
        help="Optional JSON file produced by `dataviz-tools dax-queries`.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=_PROJECT_ROOT
        / "output/validation/dataviz_sprints_01_09/dax_exec_trace_20260823.jsonl",
    )
    args = parser.parse_args(argv)

    queries, origin = collect_queries(
        args.render_plan, args.semantic_model, queries_path=args.queries
    )
    semantic_model = _load_json(args.semantic_model)
    rows = build_trace_rows(queries, semantic_model, discover_as_port)

    args.output.parent.mkdir(parents=True, exist_ok=True)
    write_trace(rows, args.output)
    counts: dict[str, int] = {}
    for row in rows:
        counts[row["status"]] = counts.get(row["status"], 0) + 1
    print(f"origen_consultas={origin} filas={len(rows)} {counts} -> {args.output}")
    return 1 if not rows or counts.get("error") else 0

if __name__ == "__main__":
    raise SystemExit(main())
