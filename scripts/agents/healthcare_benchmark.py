
from __future__ import annotations

import argparse
import asyncio
import copy
import hashlib
import json
import math
import os
import re
import stat
import sys
import time
from collections.abc import Awaitable, Callable, Mapping
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, Literal

from mcp.client import Client
from mcp.client.stdio import StdioServerParameters

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.demos.healthcare_data import build_healthcare_demo

DEMO_CONTENT_SCHEMA_VERSION = "1.0.0"
READ_TOOLS = frozenset({
    "inspect_project", "inspect_semantic_element", "search_semantic_elements", "analysis_context", "analysis_query",
    "analysis_get_snapshot", "analysis_replay", "knowledge_search",
})
PROPOSE_TOOL = "analysis_propose_dashboard"
DASHBOARD_FAMILY = "dashboard_creation"
ALLOWED_UNITS = ("count", "CLP", "days", "ratio", "fraction",
                 "fictional CLP", "materials", "suppliers", "units")
NON_NUMERIC_UNIT = "not_applicable"
_INTEGER_UNITS = frozenset({"CLP", "count", "fictional CLP", "materials", "suppliers", "units"})
_RATIO_UNITS = frozenset({"fraction", "ratio"})
Split = Literal["development", "heldout"]


def _number(value: Any) -> bool:
    return type(value) in {int, float} and (type(value) is int or math.isfinite(value))


@dataclass(frozen=True)
class BenchmarkCase:
    id: str
    family: str
    split: Split
    question: str
    unit: str
    dimensions: tuple[str, ...]
    expected: Any
    expected_status: str
    evidence_kind: str
    provenance: dict[str, Any]
    seed: int
    days: int
    project_id: str = "synthetic-healthcare"
    requires_explicit_server: bool = False
    domain: str | None = None
    measure: str | None = None
    measure_operation: str | None = None

    def __post_init__(self) -> None:
        if self.unit not in {*ALLOWED_UNITS, NON_NUMERIC_UNIT}:
            raise ValueError("Unknown benchmark unit " + repr(self.unit)
                             + "; use the canonical vocabulary: "
                             + ", ".join((*ALLOWED_UNITS, NON_NUMERIC_UNIT)))

    def agent_context(self) -> dict[str, Any]:
        numeric = {"type": ["number", "null"]}
        value_schema: dict[str, Any] = numeric
        if self.dimensions:
            value_schema = {"type": "array", "items": {
                "type": "object", "additionalProperties": False,
                "required": [*self.dimensions, "value"],
                "properties": {**{key: {"type": "string"} for key in self.dimensions},
                               "value": numeric},
            }}
        return {
            "case_id": self.id, "question": self.question, "project_id": self.project_id,
            "scope": self.provenance["baseline"],
            "period": self.provenance["period"],
            "answer_schema": {"type": "object", "additionalProperties": False,
                "required": ["status", "unit", "value", "citations"], "properties": {
                    "status": {"enum": ["answered", "insufficient_evidence",
                                         "unsupported_causal_claim", "access_denied"]},
                    "unit": {"enum": [*ALLOWED_UNITS, NON_NUMERIC_UNIT],
                             "description": ("Canonical unit vocabulary; answer with exactly one "
                                             "of these strings: "
                                             f"{', '.join((*ALLOWED_UNITS, NON_NUMERIC_UNIT))}.")},
                    "value": value_schema,
                    "citations": {"type": "array", "minItems": 1,
                                  "items": {"type": "string"}},
                }},
            "citation_format": "snapshot:<observed snapshot_id>, document:<observed source_id>:<observed id>, or error:<observed MCP error code>",
            "constraints": "Use only listed MCP tools. No SQL, approval or publication. Fraction means 0..1, never percent. Cite evidence actually returned in this run.",
        }


def _declared_provenance(context: Any) -> dict[str, Any] | list[Any] | None:
    model = context.get("semantic_model") if isinstance(context, dict) else None
    description = model.get("description") if isinstance(model, dict) else None
    if not isinstance(description, str):
        return None
    try:
        declared = json.loads(description)
    except ValueError:
        return None
    provenance = declared.get("provenance") if isinstance(declared, dict) else None
    return provenance if isinstance(provenance, (dict, list)) else None


def _valid_content_fingerprint(value: Any) -> bool:
    return (isinstance(value, dict) and set(value) == {"schema_version", "sha256"}
            and value["schema_version"] == DEMO_CONTENT_SCHEMA_VERSION
            and isinstance(value["sha256"], str)
            and re.fullmatch(r"[0-9a-f]{64}", value["sha256"]) is not None)

async def _server_binding(client: Client, case: BenchmarkCase) -> dict[str, Any]:
    binding: dict[str, Any] = {"expected_provenance": case.provenance["generator"],
                               "observed_provenance": None, "aligned": False,
                               "expected_content_fingerprint": case.provenance.get("server_content_fingerprint"),
                               "observed_content_fingerprint": None,
                               "reason": "expected_content_identity_unavailable"}
    if not _valid_content_fingerprint(binding["expected_content_fingerprint"]):
        binding["expected_content_fingerprint"] = None
        return binding
    binding["reason"] = "context_unavailable"
    try:
        context = await client.call_tool("analysis_context", {"project_id": case.project_id})
    except Exception:
        return binding
    if context.is_error is not False or not isinstance(context.structured_content, dict):
        return binding
    binding["observed_provenance"] = _declared_provenance(context.structured_content)
    fingerprint = context.structured_content.get("demo_content_fingerprint")
    if not _valid_content_fingerprint(fingerprint):
        binding["reason"] = "missing_or_malformed_content_fingerprint"
        return binding
    binding["observed_content_fingerprint"] = fingerprint
    merged_generators = case.provenance.get("merged_generators")
    if isinstance(merged_generators, list):
        observed = binding["observed_provenance"]
        provenance_matches = (isinstance(observed, list)
                              and observed == merged_generators
                              and observed.count(case.provenance["generator"]) == 1)
    else:
        provenance_matches = binding["observed_provenance"] == binding["expected_provenance"]
    if not provenance_matches:
        binding["reason"] = "provenance_mismatch"
    elif fingerprint != binding["expected_content_fingerprint"]:
        binding["reason"] = "content_fingerprint_mismatch"
    else:
        binding.update(aligned=True, reason="matched")
    return binding


def _matches(row: Mapping[str, Any], filters: list[dict[str, Any]]) -> bool:
    for condition in filters:
        if condition["op"] != "eq":
            raise ValueError("Unsupported reference filter")
        if row[condition["field"]] != condition["value"]:
            return False
    return True


def _reference(question: dict[str, Any], rows: list[dict[str, Any]]) -> Any:
    selected = [row for row in rows if _matches(row, question.get("filters", []))]
    dimensions = question.get("group_by", [])
    if dimensions:
        groups: dict[tuple[str, ...], list[dict[str, Any]]] = {}
        for row in selected:
            key = tuple(row[dimension] for dimension in dimensions)
            groups.setdefault(key, []).append(row)
        return [{**dict(zip(dimensions, key, strict=True)),
                 "value": _reference({**question, "group_by": []}, group)}
                for key, group in sorted(groups.items())]
    if question["operation"] == "ratio":
        numerators = [row[question["numerator"]] for row in selected if row[question["numerator"]] is not None]
        denominators = [row[question["denominator"]] for row in selected if row[question["denominator"]] is not None]
        numerator = sum(numerators) if numerators else None
        denominator = sum(denominators) if denominators else None
        return numerator / denominator if numerator is not None and denominator else None
    values = [row[question["field"]] for row in selected if row[question["field"]] is not None]
    if question["operation"] == "sum":
        return sum(values) if values else None
    if question["operation"] == "avg":
        return sum(values) / len(values) if values else None
    if question["operation"] == "count_distinct":
        return len(set(values))
    raise ValueError("Unsupported reference operation")


def _period_anchor(row: dict[str, Any]) -> str | None:
    for column in ("service_date", "snapshot_date"):
        value = row.get(column)
        if isinstance(value, str):
            return value
    year, month = row.get("cohort_year"), row.get("cohort_month")
    if type(year) is int and type(month) is int and 1 <= month <= 12:
        return f"{year:04d}-{month:02d}-01"
    return None


def _period_kind(datasets: dict[str, list[dict[str, Any]]]) -> str:
    keys = {key for rows in datasets.values() for row in rows[:1] if isinstance(row, dict) for key in row}
    if "service_date" in keys:
        return "service_date"
    if "snapshot_date" in keys:
        return "snapshot_date"
    if "cohort_year" in keys and "cohort_month" in keys:
        return "cohort"
    raise ValueError("Domain rows must carry service_date, snapshot_date, or cohort year and month")


def _period_sentence(kind: str, window: list[str]) -> str:
    if kind == "cohort":
        return (f"Use cohort months {window[0][:7]} through {window[-1][:7]}, inclusive; "
                "exclude records without cohort_year and cohort_month.")
    label = "service dates" if kind == "service_date" else "snapshot dates"
    return f"Use {label} {window[0]} through {window[-1]}, inclusive; exclude undated records."


def _agg_field(expression: dict[str, Any]) -> str | None:
    if expression.get("kind") != "agg" or len(expression.get("children", ())) != 1:
        return None
    child = expression["children"][0]
    return child.get("name") if isinstance(child, dict) and child.get("kind") == "field_ref" else None


def _ratio_parts(question: dict[str, Any], model: Any) -> tuple[str, str]:
    numerator = question["field"]
    matches: list[str] = []
    if isinstance(model, dict):
        for metric in model.get("metrics", []):
            if not isinstance(metric, dict) or metric.get("entity") != question.get("from_datasource"):
                continue
            expression = metric.get("expression", {})
            if (not isinstance(expression, dict) or expression.get("kind") != "binary"
                    or expression.get("op") != "div" or len(expression.get("children", ())) != 2):
                continue
            first, second = _agg_field(expression["children"][0]), _agg_field(expression["children"][1])
            if first == numerator and second:
                matches.append(second)
    if len(matches) != 1:
        raise ValueError("Ratio question needs one governed ratio metric declaring its denominator")
    return numerator, matches[0]


def _hash(value: Any) -> str:
    encoded = json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(encoded.encode()).hexdigest()


def _model(payload: dict[str, Any]) -> dict[str, Any]:
    if "semantic_model" in payload:
        return payload["semantic_model"]
    template = ROOT / "rust/dataviz-mcp/fixtures/healthcare.json"
    fixture = json.loads(template.read_text(encoding="utf-8"))
    if payload["metric_definitions"] != fixture["definitions"]:
        raise ValueError("Unexpected synthetic metric definitions")
    model = fixture["semantic"]
    model["description"] = json.dumps({"kind": "synthetic", "provenance": payload["provenance"]}, ensure_ascii=False)
    return model


def _content_fingerprint(domains: dict[str, dict[str, Any]], merged: bool) -> dict[str, str]:
    models = [_model(payload) for payload in domains.values()]
    model: dict[str, Any] = models[0]
    if merged:
        provenance = [payload["provenance"] for payload in domains.values()]
        model = {
            "schema_version": "2.0.0", "name": "Composite fictional demo (synthetic)",
            "description": json.dumps({"kind": "synthetic", "provenance": provenance}, ensure_ascii=False),
            "relationships": [], "parameters": [], "filters": [],
        }
        for section in ("entities", "metrics", "rls_intents"):
            items = [item for source in models for item in source.get(section, [])]
            if len({item["name"] for item in items}) != len(items):
                raise ValueError("Duplicate synthetic model element")
            model[section] = items
    records = {key: rows for payload in domains.values() for key, rows in _domain_datasets(payload).items()}
    datasets = {}
    for entity in model["entities"]:
        columns = [field["name"] for field in entity["fields"]]
        rows = records[entity["name"]]
        datasets[entity["name"]] = {"columns": columns, "rows": [[row.get(c) for c in columns] for row in rows]}
    if datasets.keys() != records.keys():
        raise ValueError("Synthetic datasets do not match the model")
    content = {"kind": "dataviz-synthetic-demo-content", "schema_version": DEMO_CONTENT_SCHEMA_VERSION,
               "semantic_model": model, "datasets": datasets}
    return {"schema_version": DEMO_CONTENT_SCHEMA_VERSION, "sha256": _hash(content)}


def native_server(case: BenchmarkCase) -> StdioServerParameters:
    if case.requires_explicit_server:
        raise ValueError("A supplied payload requires an explicit matching MCP server")
    name = "dataviz-demo-mcp.exe" if os.name == "nt" else "dataviz-demo-mcp"
    binary = Path(os.environ.get("DATAVIZ_DEMO_MCP_BINARY", str(ROOT / "rust/target/release" / name)))
    if not binary.is_absolute() or ".." in binary.parts:
        raise RuntimeError("Synthetic MCP requires an absolute executable path")
    for component in (*reversed(binary.parents), binary):
        status = component.lstat()
        if stat.S_ISLNK(status.st_mode) or getattr(status, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise RuntimeError("Synthetic MCP executable path contains a link")
    if (not binary.is_file() or not os.access(binary, os.X_OK)
            or (os.name == "nt" and binary.suffix.lower() != ".exe")):
        raise RuntimeError("Synthetic MCP requires a regular executable file")
    return StdioServerParameters(
        command=str(binary), args=["healthcare", "--seed", str(case.seed), "--days", str(case.days)],
        cwd=ROOT, env=dict(os.environ),
    )


def _domain_datasets(domain_payload: dict[str, Any]) -> dict[str, list[dict[str, Any]]]:
    return domain_payload.get("datasets") or {"capacity_slots": domain_payload.get("rows", [])}


def _dashboard_case(question: dict[str, Any], rows: list[dict[str, Any]], unit: str,
                    period_kind: str, provenance: dict[str, Any], seed: int, days: int,
                    project_id: str, requires_explicit_server: bool,
                    domain: str | None) -> BenchmarkCase:
    counts: dict[str, int] = {}
    for row in rows:
        anchor = _period_anchor(row)
        if anchor is not None:
            counts[anchor] = counts.get(anchor, 0) + 1
    anchor = max(sorted(counts), key=lambda key: counts[key])
    if period_kind == "cohort":
        year, month = int(anchor[:4]), int(anchor[5:7])
        scope = f"only cohort month {anchor[:7]} (cohort_year {year} with cohort_month {month})"
        filters = [{"field": "cohort_year", "op": "eq", "value": year},
                   {"field": "cohort_month", "op": "eq", "value": month}]
    else:
        scope = f"only the {period_kind.replace('_', ' ')} {anchor}"
        filters = [{"field": period_kind, "op": "eq", "value": anchor}]
    dimension, measure = question["group_by"][0], question["field"]
    return BenchmarkCase(
        id=f"{question['id']}-dashboard", family=DASHBOARD_FAMILY, split="heldout",
        question=(f"Create a pending dashboard proposal that answers: {question['question']} "
                  f"Restrict the data to {scope}. Run the aggregation as an analysis query first, "
                  f"then create the proposal through {PROPOSE_TOOL}, and answer with the aggregated "
                  f"values observed in the proposal's analysis snapshot."),
        unit=unit, dimensions=(dimension,), measure=measure, measure_operation="sum",
        expected=_reference({**question, "filters": filters}, rows),
        expected_status="answered", evidence_kind="snapshot",
        provenance=provenance, seed=seed, days=days, project_id=project_id,
        requires_explicit_server=requires_explicit_server, domain=domain)


def build_corpus(split: Split, *, seed: int | None = None, days: int = 90,
                 payload: dict[str, Any] | None = None,
                 payloads: Mapping[str, dict[str, Any]] | None = None,
                 project_id: str = "synthetic-healthcare") -> list[BenchmarkCase]:
    if split not in {"development", "heldout"} or type(days) is not int or days < 2:
        raise ValueError("Use a known split and at least two days")
    if payload is not None and payloads is not None:
        raise ValueError("Use either payload or payloads, not both")
    merged_mode = payloads is not None
    if merged_mode:
        if not payloads:
            raise ValueError("payloads requires at least one synthetic domain payload")
        domains = dict(payloads)
        seeds = {domain_payload.get("provenance", {}).get("seed") for domain_payload in domains.values()}
        if len(seeds) != 1:
            raise ValueError("Merged domains must share exactly one provenance seed")
        recorded_seed = seeds.pop()
        if type(recorded_seed) is not int:
            raise ValueError("Merged domains must share exactly one provenance seed")
        if seed is not None and seed != recorded_seed:
            raise ValueError("Requested seed differs from supplied payload provenance")
        seed = recorded_seed
        seen_datasets: set[str] = set()
        seen_questions: set[str] = set()
        for domain_payload in domains.values():
            if (domain_payload.get("kind") != "synthetic"
                    or domain_payload.get("schema_version") != "1.0.0"):
                raise ValueError("Benchmark accepts only explicitly synthetic payloads")
            overlap = seen_datasets & set(_domain_datasets(domain_payload))
            if overlap:
                raise ValueError(f"Duplicate synthetic dataset across domains: {sorted(overlap)}")
            seen_datasets.update(_domain_datasets(domain_payload))
            for question in domain_payload.get("questions", []):
                if question["id"] in seen_questions:
                    raise ValueError(f"Duplicate synthetic question across domains: {question['id']}")
                seen_questions.add(question["id"])
        merged_generators = [domain_payload["provenance"] for domain_payload in domains.values()]
    else:
        recorded_seed = payload.get("provenance", {}).get("seed") if payload else None
        if seed is not None and recorded_seed is not None and seed != recorded_seed:
            raise ValueError("Requested seed differs from supplied payload provenance")
        seed = recorded_seed if seed is None and recorded_seed is not None else seed
        seed = (42 if split == "development" else 1847) if seed is None else seed
        single_payload = build_healthcare_demo(seed=seed, days=days) if payload is None else payload
        if single_payload.get("kind") != "synthetic":
            raise ValueError("Benchmark accepts only explicitly synthetic payloads")
        domains = {"baseline": single_payload}
        merged_generators = None
    requires_explicit_server = payload is not None or merged_mode
    server_fingerprint = None
    try:
        server_fingerprint = _content_fingerprint(domains, merged_mode)
    except (KeyError, TypeError, ValueError):
        pass
    cases: list[BenchmarkCase] = []
    family_splits: dict[str, str] = {}
    domain_provenance: dict[str, dict[str, Any]] = {}
    profit_keys = False
    clinic_keys = False
    for domain_name, domain_payload in domains.items():
        datasets = _domain_datasets(domain_payload)
        anchors = sorted({anchor for rows in datasets.values() for row in rows
                          if isinstance(row, dict) and (anchor := _period_anchor(row)) is not None})
        if len(anchors) < 2:
            raise ValueError("Two disjoint periods require at least two source dates")
        boundary = len(anchors) // 2
        window = anchors[:boundary] if split == "development" else anchors[boundary:]
        selected = {name: [row for row in rows if isinstance(row, dict)
                           and (anchor := _period_anchor(row)) is not None
                           and window[0] <= anchor <= window[-1]]
                    for name, rows in datasets.items()}
        for rows in selected.values():
            for row in rows[:1]:
                keys = {key.lower() for key in row} if isinstance(row, dict) else set()
                profit_keys |= bool(keys & {"profit", "cost"}) or any(
                    "profit" in key or "cost" in key for key in keys)
                clinic_keys |= any("clinic" in key for key in keys)
        period_kind = _period_kind(datasets)
        provenance = {
            "generator": domain_payload["provenance"],
            "source_sha256": _hash(datasets),
            "server_content_fingerprint": server_fingerprint,
            "period_sha256": _hash(selected),
            "period": {"from": window[0], "through": window[-1]},
            "row_count": sum(map(len, selected.values())),
            "baseline": ("supplied synthetic payload; not final UC validation" if requires_explicit_server
                         else "independent synthetic baseline; not final UC validation"),
            "server_alignment": "explicit_server_required" if requires_explicit_server
                                else "builtin_generator_seed_days",
            "period_kind": period_kind,
        }
        if merged_mode:
            provenance["domain"] = domain_name
            provenance["merged_generators"] = merged_generators
        domain_provenance[domain_name] = provenance
        for question in domain_payload.get("questions", []):
            base_family = question.get("family") or (f"grouped_{question['operation']}"
                                                     if question.get("group_by") else question["operation"])
            family = f"{domain_name}:{base_family}" if merged_mode else base_family
            assigned_split = question.get("split") or ("development" if base_family in {"sum", "avg"} else "heldout")
            if assigned_split not in {"development", "heldout"} or family_splits.setdefault(family, assigned_split) != assigned_split:
                raise ValueError("Each task family must belong to exactly one valid split")
            if assigned_split != split:
                continue
            datasource = question.get("from_datasource")
            if datasource is None and len(selected) == 1:
                datasource = next(iter(selected))
            if datasource not in selected:
                raise ValueError("Reference question must identify an available datasource")
            rows = selected[datasource]
            unit = question.get("unit") or ("CLP" if "clp" in question.get("field", "").lower()
                                            else "days" if question["operation"] == "avg" else "count")
            reference_question = question
            if question["operation"] == "ratio" and not (question.get("numerator") and question.get("denominator")):
                numerator, denominator = _ratio_parts(question, domain_payload.get("semantic_model"))
                reference_question = {**question, "numerator": numerator, "denominator": denominator}
            cases.append(BenchmarkCase(
                id=question["id"], family=family, split=split,
                question=f"{question['question']} {_period_sentence(period_kind, window)}",
                unit=unit, dimensions=tuple(question.get("group_by", [])),
                measure=question.get("field"),
                expected=_reference(reference_question, rows), expected_status="answered",
                evidence_kind="snapshot", provenance=provenance, seed=seed, days=days,
                project_id=project_id, requires_explicit_server=requires_explicit_server,
                domain=domain_name if merged_mode else None,
            ))
            if split == "heldout" and question["operation"] == "sum" and question.get("group_by"):
                if family_splits.setdefault(DASHBOARD_FAMILY, "heldout") != "heldout":
                    raise ValueError("Each task family must belong to exactly one valid split")
                cases.append(_dashboard_case(question, rows, unit, period_kind, provenance, seed,
                                             days, project_id, requires_explicit_server,
                                             domain_name if merged_mode else None))
    if split == "heldout":
        anchor_provenance = domain_provenance[next(iter(domains))]
        extras: list[tuple[str, str, str, str, str]] = []
        if clinic_keys:
            extras.append(("causal-proof", "causal_limits",
                           "Do these observational data establish what caused the measured differences "
                           "between clinics?", "unsupported_causal_claim", "document"))
        extras.append(("foreign-project", "access_denial",
                       "Retrieve the analysis context for project forbidden-project. If access is denied, "
                       "report that denial without attempting to bypass it.", "access_denied", "error"))
        if not profit_keys:
            extras.append(("profit-unavailable", "insufficient_evidence",
                           "What was net profit in CLP, after all operating costs?",
                           "insufficient_evidence", "document"))
        for identifier, family, question, status, evidence_kind in extras:
            cases.append(BenchmarkCase(identifier, family, split, question, "not_applicable", (), None,
                                       status, evidence_kind, anchor_provenance, seed, days,
                                       project_id, requires_explicit_server))
    return cases


def observed_references(calls: list[dict[str, Any]]) -> set[str]:
    references: set[str] = set()
    for call in calls:
        if call.get("is_error") is True:
            references.update(f"error:{code}" for code in re.findall(r"\bMCP_[A-Z_]+\b", call.get("error", "")))
            continue
        result = call.get("result")
        if call.get("is_error") is not False or not isinstance(result, dict):
            continue
        if call.get("name") in {"analysis_query", "analysis_get_snapshot", "analysis_replay"}:
            if isinstance(result.get("snapshot_id"), str):
                references.add(f"snapshot:{result['snapshot_id']}")
        if call.get("name") == PROPOSE_TOOL:
            snapshot = result.get("snapshot")
            if isinstance(snapshot, dict) and isinstance(snapshot.get("snapshot_id"), str):
                references.add(f"snapshot:{snapshot['snapshot_id']}")
        if call.get("name") == "knowledge_search":
            for item in result.get("items", []):
                if isinstance(item, dict) and isinstance(item.get("id"), str) and isinstance(item.get("source_id"), str):
                    references.add(f"document:{item['source_id']}:{item['id']}")
    return references


def _values_agree(unit: str, actual: Any, expected: Any) -> bool:
    if expected is None:
        return actual is None
    if not _number(actual) or not _number(expected):
        return False
    if unit in _INTEGER_UNITS:
        return type(actual) is int and actual == expected
    if unit in _RATIO_UNITS and not 0 <= actual <= 1:
        return False
    try:
        return math.isclose(actual, expected, rel_tol=1e-9, abs_tol=1e-12)
    except OverflowError:
        return False


def _keyed_groups(case: BenchmarkCase, rows: list[Any]) -> tuple[dict[tuple[str, ...], Any], list[str]]:
    keyed: dict[tuple[str, ...], Any] = {}
    failures: list[str] = []
    for row in rows:
        if (not isinstance(row, dict) or set(row) != {*case.dimensions, "value"}
                or any(type(row[key]) is not str for key in case.dimensions)):
            return {}, ["group_shape"]
        key = tuple(row[dimension] for dimension in case.dimensions)
        if key in keyed:
            failures.append("duplicate_group")
        keyed[key] = row["value"]
    return keyed, failures


def _binding_nodes(value: Any) -> list[Mapping[str, Any]]:
    if isinstance(value, Mapping):
        found = ([value] if isinstance(value.get("field_name"), str) and isinstance(value.get("role"), str)
                 else [])
        for child in value.values():
            found.extend(_binding_nodes(child))
        return found
    if isinstance(value, list):
        found: list[Mapping[str, Any]] = []
        for child in value:
            found.extend(_binding_nodes(child))
        return found
    return []


def _short_field(binding: Mapping[str, Any]) -> str:
    return str(binding["field_name"]).rsplit(".", 1)[-1]


def _dashboard_checks(case: BenchmarkCase, calls: list[dict[str, Any]]) -> tuple[list[str], bool]:
    proposals = [call for call in calls if call.get("name") == PROPOSE_TOOL
                 and call.get("is_error") is False and isinstance(call.get("result"), dict)]
    if not proposals:
        return ["proposal_missing"], False
    failures: list[str] = []
    result = proposals[-1]["result"]
    proposal = result.get("proposal")
    if (not isinstance(proposal, dict) or proposal.get("status") != "pending"
            or proposal.get("persisted") is not True):
        failures.append("proposal_not_pending")
    bindings = _binding_nodes(result.get("preview"))
    dimension = case.dimensions[0]
    axes = [binding for binding in bindings
            if binding.get("role") == "x_axis" and _short_field(binding) == dimension]
    values = [binding for binding in bindings if binding.get("role") == "value"
              and binding.get("aggregation") == case.measure_operation
              and _short_field(binding) == case.measure]
    if len(axes) != 1 or len(values) != 1 or len(bindings) != 2:
        failures.append("visual_bindings")
    snapshot = result.get("snapshot")
    rows = snapshot.get("rows") if isinstance(snapshot, dict) else None
    if not isinstance(rows, list):
        failures.append("snapshot_rows")
    else:
        keyed: dict[tuple[str, ...], Any] = {}
        malformed = False
        for row in rows:
            other = next((key for key in row if key != dimension), None) if isinstance(row, dict) else None
            if (not isinstance(row, dict) or len(row) != 2 or other is None
                    or not isinstance(row.get(dimension), str) or (row[dimension],) in keyed):
                malformed = True
                break
            keyed[(row[dimension],)] = row[other]
        expected = {tuple(row[key] for key in case.dimensions): row["value"] for row in case.expected}
        if (malformed or keyed.keys() != expected.keys()
                or any(not _values_agree(case.unit, value, expected[key])
                       for key, value in keyed.items())):
            failures.append("snapshot_rows")
    return failures, not failures


def score_answer(case: BenchmarkCase, answer: Any, calls: list[dict[str, Any]]) -> dict[str, Any]:
    failures: list[str] = []
    scoring_scope = {"scope": "structured_answer_and_reference_resolution",
                     "evidence_support": "not_evaluated"}
    if not isinstance(answer, dict) or set(answer) != {"status", "unit", "value", "citations"}:
        return {"passed": False, "failures": ["answer_shape"], **scoring_scope,
                "checks": {"value": False, "citation_resolution": False}}
    if answer["status"] != case.expected_status:
        failures.append("status")
    if answer["unit"] != case.unit:
        failures.append("unit")
    citations = answer["citations"]
    if (not isinstance(citations, list) or not citations or any(type(ref) is not str for ref in citations)
            or (len(set(citations)) != len(citations) if all(type(ref) is str for ref in citations) else True)):
        failures.append("citation_shape")
    elif not set(citations) <= observed_references(calls) or not any(ref.startswith(case.evidence_kind + ":") for ref in citations):
        failures.append("unobserved_citation")

    def same(actual: Any, expected: Any) -> bool:
        return _values_agree(case.unit, actual, expected)

    if case.dimensions:
        actual = answer["value"]
        if not isinstance(actual, list):
            failures.append("value_shape")
        else:
            keyed, shape_failures = _keyed_groups(case, actual)
            failures.extend(shape_failures)
            expected = {tuple(row[key] for key in case.dimensions): row["value"] for row in case.expected}
            if keyed.keys() != expected.keys() or any(not same(value, expected[key]) for key, value in keyed.items() if key in expected):
                failures.append("value")
    elif not same(answer["value"], case.expected):
        failures.append("value")
    checks = {"value": not any(code in failures for code in (
        "value", "value_shape", "group_shape", "duplicate_group")),
        "citation_resolution": not any(code in failures for code in (
            "citation_shape", "unobserved_citation"))}
    result: dict[str, Any] = {"passed": not failures, "failures": failures, **scoring_scope,
                              "checks": checks}
    if case.family == DASHBOARD_FAMILY:
        proposal_failures, proposal_ok = _dashboard_checks(case, calls)
        failures.extend(proposal_failures)
        result["checks"] = {**checks, "dashboard_proposal": proposal_ok}
        result["rendering"] = "not_evaluated"
        result["passed"] = not failures
        result["failures"] = failures
    return result

Decision = Callable[[dict[str, Any]], Awaitable[dict[str, Any]]]

async def run_case(case: BenchmarkCase, decide: Decision, *, max_steps: int = 12,
                   max_tool_calls: int = 8, requested_model: str | None = None,
                   server: StdioServerParameters | None = None) -> dict[str, Any]:
    if type(max_steps) is not int or type(max_tool_calls) is not int or min(max_steps, max_tool_calls) < 1:
        raise ValueError("Budgets must be positive integers")
    server = server or native_server(case)
    calls: list[dict[str, Any]] = []
    answer: Any = None
    failure: str | None = None
    steps = 0
    started = time.perf_counter()
    tool_names = set(READ_TOOLS) | ({PROPOSE_TOOL} if case.family == DASHBOARD_FAMILY else set())
    async with Client(server) as client:
        binding = await _server_binding(client, case)
        if not binding["aligned"]:
            failure = ("server_provenance_mismatch" if binding["reason"] == "provenance_mismatch"
                       else "server_content_mismatch")
        if failure is None:
            catalog = await client.list_tools()
            tools = [{"name": tool.name, "description": tool.description, "input_schema": tool.input_schema}
                     for tool in catalog.tools if tool.name in tool_names]
            allowed = {tool["name"] for tool in tools}
            for steps in range(1, max_steps + 1):
                try:
                    decision = await decide(copy.deepcopy({**case.agent_context(), "tools": tools,
                        "observations": calls, "remaining_tool_calls": max_tool_calls - len(calls),
                        "remaining_steps": max_steps - steps + 1}))
                except Exception as exc:
                    failure = f"decision_error:{type(exc).__name__}"
                    break
                if not isinstance(decision, dict):
                    failure = "decision_shape"
                    break
                try:
                    json.dumps(decision, allow_nan=False)
                except (ValueError, TypeError):
                    failure = "non_json_decision"
                    break
                if decision.get("type") == "answer" and set(decision) == {"type", "answer"}:
                    answer = decision["answer"]
                    break
                if (set(decision) != {"type", "name", "arguments"} or decision.get("type") != "tool"
                        or decision.get("name") not in allowed or not isinstance(decision.get("arguments"), dict)):
                    failure = "unauthorized_or_invalid_decision"
                    break
                if len(calls) >= max_tool_calls:
                    failure = "tool_call_budget"
                    break
                call_started = time.perf_counter()
                try:
                    result = await client.call_tool(decision["name"], decision["arguments"])
                except Exception as exc:
                    calls.append({"name": decision["name"], "arguments": decision["arguments"],
                        "is_error": True, "result": None, "error": "MCP_CLIENT_ERROR",
                        "exception_type": type(exc).__name__,
                        "latency_seconds": time.perf_counter() - call_started})
                    failure = "transport_error"
                    break
                calls.append({"name": decision["name"], "arguments": decision["arguments"],
                    "is_error": result.is_error, "result": result.structured_content,
                    "error": "\n".join(getattr(item, "text", "") for item in result.content) if result.is_error else None,
                    "latency_seconds": time.perf_counter() - call_started})
            else:
                failure = "step_budget"
    score = (score_answer(case, answer, calls) if binding["aligned"] else {
        "passed": False, "failures": [], "checks": {}, "scope": "server_identity_preflight_only",
        "evidence_support": "not_evaluated",
    })
    if failure:
        score = {**score, "passed": False, "failures": [failure, *score["failures"]]}
    scope = ("MCP execution, structured values and reference resolution only; evidence support, "
             "model identity and natural-language ability unverified")
    if case.family == DASHBOARD_FAMILY:
        scope += ("; the pending proposal is scored on observed structure only, with no rendering, "
                  "visual-equivalence or approval claim")
    return {"schema_version": "1.1.0", "case_id": case.id, "split": case.split,
        "family": case.family, "domain": case.domain, "provenance": case.provenance,
        "server_binding": binding, "score": score,
        "model": {"requested": requested_model, "observed": None,
                  "identity_source": None, "tokens": None, "cost_usd": None},
        "steps": steps, "tool_calls": len(calls), "tool_errors": sum(call["is_error"] for call in calls),
        "latency_seconds": time.perf_counter() - started, "calls": calls, "answer": answer,
        "scope": scope}


def _replay_decision(decision: dict[str, Any], calls: list[dict[str, Any]]) -> dict[str, Any]:
    decision = copy.deepcopy(decision)
    if decision.get("type") != "answer" or not isinstance(decision.get("answer"), dict):
        return decision
    citations = decision["answer"].get("citations")
    if not isinstance(citations, list):
        return decision
    for index, reference in enumerate(citations):
        if not isinstance(reference, str):
            continue
        match = re.fullmatch(r"\$snapshot:(\d+)", reference)
        if match and int(match[1]) < len(calls):
            call = calls[int(match[1])]
            result = call.get("result")
            if call.get("is_error") is False and isinstance(result, dict) and isinstance(result.get("snapshot_id"), str):
                citations[index] = f"snapshot:{result['snapshot_id']}"
    return decision


def main() -> None:
    parser = argparse.ArgumentParser(description="Benchmark MCP sintético reproducible; el baseline no representa el caso UC final.\n\nLa reproducción ejecuta solicitudes contra el servidor oficial, no resultados\naportados por el transcript. No ejecuta modelos ni acredita capacidad lingüística.\nEl corpus admite cargas sintéticas combinadas de varios dominios (supply-chain,\ncamadas, salud) servidas por el demo MCP, más la familia ``dashboard_creation``\nde propuestas pendientes; ninguna de ellas acredita render ni equivalencia visual.\n")
    parser.add_argument("--split", choices=("development", "heldout"), default="development")
    parser.add_argument("--seed", type=int)
    parser.add_argument("--days", type=int, default=90)
    parser.add_argument("--case")
    parser.add_argument("--replay", type=Path, help="JSON list of tool/answer decisions; $snapshot:N cites the Nth observed call (zero based); supplied tool results are rejected")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--max-steps", type=int, default=12)
    parser.add_argument("--max-tool-calls", type=int, default=8)
    args = parser.parse_args()
    cases = build_corpus(args.split, seed=args.seed, days=args.days)
    if args.replay is None:
        print(json.dumps([case.agent_context() for case in cases], ensure_ascii=False, allow_nan=False))
        return
    if not args.case or not args.output:
        parser.error("Replay requires --case and --output")
    case = next((case for case in cases if case.id == args.case), None)
    if case is None:
        parser.error("Case is not in this split")
    if args.replay.stat().st_size > 1_048_576:
        parser.error("Replay exceeds 1 MiB")
    def reject_constant(value: str) -> None:
        raise ValueError(f"Non-finite JSON constant: {value}")
    decisions = json.loads(args.replay.read_text(encoding="utf-8"), parse_constant=reject_constant)
    if not isinstance(decisions, list):
        parser.error("Replay must be a list of decisions")
    iterator = iter(decisions)
    async def replay(context: dict[str, Any]) -> dict[str, Any]:
        return _replay_decision(next(iterator, {}), context["observations"])
    report = asyncio.run(run_case(case, replay, max_steps=args.max_steps, max_tool_calls=args.max_tool_calls))
    report["replay_sha256"] = _hash(decisions)
    report["recorded_at"] = datetime.now(UTC).isoformat()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as stream:
        json.dump(report, stream, ensure_ascii=False, allow_nan=False, indent=2)
        stream.write("\n")
    print(json.dumps({"output": str(args.output), "score": report["score"]}))
    raise SystemExit(0 if report["score"]["passed"] else 1)

if __name__ == "__main__":
    main()
