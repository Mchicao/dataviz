
from __future__ import annotations

import hashlib
import json
import math
import random
import re
from datetime import date
from typing import Any

MODEL_SCHEMA_VERSION = "2.0.0"
SCHEMA_VERSION = "1.0.0"
NETWORK_IDENTITY = "synthetic-network"

VIEW_KEYS = {
    "stock_snapshots": "snapshot_id",
    "availability_checks": "check_id",
    "purchase_orders": "order_line_id",
}
VIEW_DIMENSIONS = {
    "stock_snapshots": (
        "company",
        "site",
        "material_key",
        "material_class",
        "stock_status_class",
        "snapshot_date",
    ),
    "availability_checks": (
        "company",
        "site",
        "material_key",
        "material_class",
        "day_class",
        "snapshot_date",
    ),
    "purchase_orders": (
        "company",
        "site",
        "material_key",
        "material_class",
        "supplier_code",
        "purchase_class",
        "order_status",
        "delay_status",
        "snapshot_date",
    ),
}
VIEW_MEASURES = {
    "stock_snapshots": ("stock_units", "stock_value", "coverage_days"),
    "availability_checks": (
        "stock_units",
        "daily_consumption",
        "target_percentage",
        "availability_percentage",
    ),
    "purchase_orders": (
        "net_order_value",
        "line_count",
        "perfect_delivery_flag",
        "closed_flag",
    ),
}
AUXILIARY_COLUMNS: dict[str, tuple[str, ...]] = {
    "availability_checks": ("checked_flag", "target_met_flag"),
}
COLUMNS: dict[str, tuple[str, ...]] = {
    view: (key, *VIEW_DIMENSIONS[view], *VIEW_MEASURES[view], *AUXILIARY_COLUMNS.get(view, ()))
    for view, key in VIEW_KEYS.items()
}
DATE_COLUMNS = frozenset({"snapshot_date"})
INTEGER_COLUMNS = frozenset({
    "stock_units",
    "stock_value",
    "coverage_days",
    "daily_consumption",
    "target_percentage",
    "availability_percentage",
    "net_order_value",
    "line_count",
    "perfect_delivery_flag",
    "closed_flag",
    "checked_flag",
    "target_met_flag",
})
NULLABLE_COLUMNS: dict[str, frozenset[str]] = {
    "stock_snapshots": frozenset({"coverage_days"}),
    "availability_checks": frozenset({"availability_percentage"}),
    "purchase_orders": frozenset({"delay_status", "net_order_value"}),
}
PARAMETER_SPECS: dict[str, tuple[int, int, int]] = {
    "companies": (1, 8, 2),
    "sites": (1, 24, 4),
    "materials": (8, 400, 60),
    "suppliers": (4, 200, 20),
    "snapshot_months": (1, 36, 12),
}
STATUS_ORDER_OPEN = "ORDER-STATUS-01"
STATUS_ORDER_CLOSED = "ORDER-STATUS-02"

METRIC_DEFINITIONS = {
    "stock_snapshots_total_stock_units": "SUM of fictional on-hand units in one snapshot view; nulls excluded; all-null sums are null. Views are not additive across entities.",
    "stock_snapshots_total_stock_value": "SUM of fictional inventory value; a derived demo magnitude, not a client monetary figure.",
    "stock_snapshots_average_coverage_days": "MEAN fictional coverage days, excluding nulls. Denominator is the non-null row count.",
    "stock_snapshots_distinct_materials": "COUNT_DISTINCT of fictional material keys in one view; materials repeat across snapshot months, so this is below the row count.",
    "availability_checks_target_hit_rate": "SUM(target_met_flag) / SUM(checked_flag) over fictional material-day checks; rows with null availability are unchecked and leave the denominator. Zero checked rows return null, not zero.",
    "availability_checks_average_daily_consumption": "MEAN fictional daily consumption, excluding nulls; not a forecast or a safety-stock claim.",
    "availability_checks_checked_checks": "SUM of checked_flag: how many fictional checks carried a non-null availability percentage.",
    "purchase_orders_net_order_value_total": "SUM of fictional net order values; nulls excluded; not realized spend, savings, or any client figure.",
    "purchase_orders_line_total": "SUM of fictional order lines; the row grain is a synthetic line, so this equals the row count by construction.",
    "purchase_orders_distinct_suppliers": "COUNT_DISTINCT of fictional supplier codes in one view.",
    "purchase_orders_perfect_delivery_rate": "SUM(perfect_delivery_flag) / SUM(closed_flag) over fictional closed order lines; open lines leave both numerator and denominator. Zero closed lines return null.",
    "purchase_orders_closed_lines": "SUM of closed_flag, consistent with ORDER-STATUS-02 in the same row.",
}


def _hash(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(
            value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode()
    ).hexdigest()


def _checksum(value: Any) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", value):
        raise ValueError("source SHA-256 hashes are required")
    return value.lower()


def _label(prefix: str, index: int) -> str:
    return f"{prefix}-{index + 1:02d}"


def _allocate(weights: list[float], total: int, minimum: int = 0) -> list[int]:
    if not weights:
        return []
    minimum = min(minimum, total // len(weights))
    remaining = total - minimum * len(weights)
    denominator = sum(weights)
    exact = [remaining * weight / denominator for weight in weights]
    counts = [minimum + math.floor(value) for value in exact]
    remainder = total - sum(counts)
    order = sorted(range(len(weights)), key=lambda index: (-(exact[index] % 1), index))
    for index in order[:remainder]:
        counts[index] += 1
    return counts


def _normalize(profile: dict[str, Any]) -> tuple[list[str], dict[str, int], list[str], str]:
    if not isinstance(profile, dict):
        raise ValueError("a structure-only source profile is required")
    if profile.get("kind") != "structure_only_profile":
        raise ValueError("profile kind must be structure_only_profile")
    hashes = profile.get("source_hashes")
    if not isinstance(hashes, list) or not 1 <= len(hashes) <= 8:
        raise ValueError("profile must declare between one and eight source hashes")
    source_hashes = sorted({_checksum(item) for item in hashes})
    declared = profile.get("views")
    if not isinstance(declared, dict) or not declared:
        raise ValueError("profile must declare at least one view")
    views: list[str] = []
    for name, section in declared.items():
        if name not in VIEW_KEYS:
            continue
        if not isinstance(section, dict):
            raise ValueError("view sections must be objects")
        dimensions = section.get("dimensions")
        measures = section.get("measures")
        if not isinstance(dimensions, list) or not isinstance(measures, list):
            raise ValueError("view dimensions and measures must be string lists")
        if sorted(dimensions) != sorted(VIEW_DIMENSIONS[name]):
            raise ValueError(f"{name} dimensions must match the generic profile contract exactly")
        if sorted(measures) != sorted(VIEW_MEASURES[name]):
            raise ValueError(f"{name} measures must match the generic profile contract exactly")
        if any(not isinstance(item, str) for item in (*dimensions, *measures)):
            raise ValueError("view dimensions and measures must be strings")
        views.append(name)
    if not views:
        raise ValueError("profile views must be a subset of the known supply-chain views")
    parameters: dict[str, int] = {}
    for name, (low, high, default) in PARAMETER_SPECS.items():
        value = profile.get(name, default)
        if type(value) is not int or not low <= value <= high:
            raise ValueError(f"{name} must be an integer between {low} and {high}")
        parameters[name] = value
    return views, parameters, source_hashes, _hash(profile)


def _month_grid(epoch: date, months: int) -> list[date]:
    year, month = epoch.year, epoch.month
    anchors: list[date] = []
    for _ in range(months):
        anchors.append(date(year, month, 1))
        month -= 1
        if month == 0:
            year, month = year - 1, 12
    return sorted(anchors)


def _weighted_label(rng: random.Random, prefix: str, count: int, head: float) -> str:
    labels = [_label(prefix, index) for index in range(count)]
    weights = [head] + [(1 - head) / (len(labels) - 1)] * (len(labels) - 1)
    return rng.choices(labels, weights=weights, k=1)[0]


def _generate_stock_snapshots(
    count: int, rng: random.Random, grid: list[date], companies: list[str], sites: list[str], materials: list[str]
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        units = 0 if rng.random() < 0.05 else rng.randint(1, 5000)
        rows.append(
            {
                "snapshot_id": f"SNAP-{index:06d}",
                "company": rng.choices(companies, weights=[0.6] + [0.4 / (len(companies) - 1)] * (len(companies) - 1), k=1)[0]
                if len(companies) > 1
                else companies[0],
                "site": rng.choice(sites),
                "material_key": rng.choice(materials),
                "material_class": _weighted_label(rng, "MATERIAL-CLASS", 3, 0.5),
                "stock_status_class": _weighted_label(rng, "STOCK-STATUS", 3, 0.5),
                "snapshot_date": rng.choice(grid).isoformat(),
                "stock_units": units,
                "stock_value": 0 if units == 0 else units * rng.randint(20, 900),
                "coverage_days": None if rng.random() < 0.08 else rng.randint(0, 365),
            }
        )
    return rows


def _generate_availability_checks(
    count: int, rng: random.Random, grid: list[date], companies: list[str], sites: list[str], materials: list[str]
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        availability = None if rng.random() < 0.1 else rng.randint(55, 100)
        target = rng.choice((85, 90, 95, 98))
        checked = 1 if availability is not None else 0
        rows.append(
            {
                "check_id": f"CHECK-{index:06d}",
                "company": rng.choices(companies, weights=[0.6] + [0.4 / (len(companies) - 1)] * (len(companies) - 1), k=1)[0]
                if len(companies) > 1
                else companies[0],
                "site": rng.choice(sites),
                "material_key": rng.choice(materials),
                "material_class": _weighted_label(rng, "MATERIAL-CLASS", 3, 0.5),
                "day_class": _weighted_label(rng, "DAY-CLASS", 2, 0.8),
                "snapshot_date": rng.choice(grid).isoformat(),
                "stock_units": rng.randint(0, 5000),
                "daily_consumption": rng.randint(0, 400),
                "target_percentage": target,
                "availability_percentage": availability,
                "checked_flag": checked,
                "target_met_flag": 1 if availability is not None and availability >= target else 0,
            }
        )
    return rows


def _generate_purchase_orders(
    count: int, rng: random.Random, grid: list[date], companies: list[str], sites: list[str], materials: list[str], suppliers: list[str]
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []

    def company() -> str:
        if len(companies) == 1:
            return companies[0]
        return rng.choices(companies, weights=[0.6] + [0.4 / (len(companies) - 1)] * (len(companies) - 1), k=1)[0]

    for index in range(count):
        status = STATUS_ORDER_OPEN if rng.random() < 0.3 else STATUS_ORDER_CLOSED
        closed = 1 if status == STATUS_ORDER_CLOSED else 0
        delay = None
        if closed:
            delay = _label("DELAY-STATUS", 1 if rng.random() < 0.25 else 0)
        value = None if rng.random() < 0.05 else rng.randint(1, 10_000) * 1_000
        rows.append(
            {
                "order_line_id": f"PO-{index:06d}",
                "company": company(),
                "site": rng.choice(sites),
                "material_key": rng.choice(materials),
                "material_class": _weighted_label(rng, "MATERIAL-CLASS", 3, 0.5),
                "supplier_code": rng.choice(suppliers),
                "purchase_class": _weighted_label(rng, "PURCHASE-CLASS", 3, 0.5),
                "order_status": status,
                "delay_status": delay,
                "snapshot_date": rng.choice(grid).isoformat(),
                "net_order_value": value,
                "line_count": rng.randint(1, 8),
                "perfect_delivery_flag": 1 if closed and rng.random() < 0.85 else 0,
                "closed_flag": closed,
            }
        )
    return rows


def _generate_view(
    view: str, count: int, rng: random.Random, parameters: dict[str, int], epoch: date
) -> list[dict[str, Any]]:
    grid = _month_grid(epoch, parameters["snapshot_months"])
    companies = [_label("COMPANY", index) for index in range(parameters["companies"])]
    sites = [_label("SITE", index) for index in range(parameters["sites"])]
    materials = [f"MAT-{index:04d}" for index in range(1, parameters["materials"] + 1)]
    suppliers = [f"SUP-{index:04d}" for index in range(1, parameters["suppliers"] + 1)]
    if view == "stock_snapshots":
        return _generate_stock_snapshots(count, rng, grid, companies, sites, materials)
    if view == "availability_checks":
        return _generate_availability_checks(count, rng, grid, companies, sites, materials)
    return _generate_purchase_orders(count, rng, grid, companies, sites, materials, suppliers)


def _expr(
    kind: str,
    *,
    value: object = None,
    data_type: str = "unknown",
    name: str = "",
    entity: str = "",
    op: str = "",
    distinct: bool = False,
    children: tuple[dict[str, Any], ...] = (),
) -> dict[str, Any]:
    return {
        "kind": kind,
        "value": value,
        "data_type": data_type,
        "name": name,
        "entity": entity,
        "op": op,
        "distinct": distinct,
        "children": list(children),
    }


def _semantic_model(
    datasets: dict[str, list[dict[str, Any]]], provenance: dict[str, Any]
) -> dict[str, Any]:
    entities: list[dict[str, Any]] = []
    metrics: list[dict[str, Any]] = []
    policies: list[dict[str, Any]] = []
    for view in datasets:
        key = VIEW_KEYS[view]
        nullable = NULLABLE_COLUMNS[view]
        fields = [
            {
                "name": name,
                "data_type": "date"
                if name in DATE_COLUMNS
                else "integer"
                if name in INTEGER_COLUMNS
                else "string",
                "is_key": name == key,
                "nullable": name in nullable,
                "hidden": False,
                "description": f"Synthetic. Generic role from the sanitized structure profile: {name}.",
                "source_column": "",
                "expression": None,
            }
            for name in COLUMNS[view]
        ]
        entities.append(
            {
                "name": view,
                "fields": fields,
                "grain": {
                    "fields": [key],
                    "description": "Generated synthetic row key; the source grain is not certified.",
                },
                "description": "Separate fictional supply-KPI view; views are not additive.",
                "hidden": False,
            }
        )

        def ref(column: str, entity_name: str = view) -> dict[str, Any]:
            return _expr(
                "field_ref",
                entity=entity_name,
                name=column,
                data_type="integer" if column in INTEGER_COLUMNS else "string",
            )

        def aggregate(column: str, function: str = "sum") -> dict[str, Any]:
            return _expr(
                "agg",
                name=function,
                children=(ref(column),),
                data_type="decimal" if function == "avg" else "integer",
            )

        def ratio(numerator: str, denominator: str) -> dict[str, Any]:
            return _expr(
                "binary",
                op="div",
                data_type="decimal",
                children=(aggregate(numerator), aggregate(denominator)),
            )

        specs: list[tuple[str, dict[str, Any], str, str | None]]
        if view == "stock_snapshots":
            specs = [
                ("total_stock_units", aggregate("stock_units"), "integer", None),
                ("total_stock_value", aggregate("stock_value"), "integer", None),
                ("average_coverage_days", aggregate("coverage_days", "avg"), "decimal", None),
                ("distinct_materials", aggregate("material_key", "count_distinct"), "integer", None),
            ]
        elif view == "availability_checks":
            specs = [
                ("target_hit_rate", ratio("target_met_flag", "checked_flag"), "decimal", "0.0%"),
                (
                    "average_daily_consumption",
                    aggregate("daily_consumption", "avg"),
                    "decimal",
                    None,
                ),
                ("checked_checks", aggregate("checked_flag"), "integer", None),
            ]
        else:
            specs = [
                ("net_order_value_total", aggregate("net_order_value"), "integer", None),
                ("line_total", aggregate("line_count"), "integer", None),
                ("distinct_suppliers", aggregate("supplier_code", "count_distinct"), "integer", None),
                (
                    "perfect_delivery_rate",
                    ratio("perfect_delivery_flag", "closed_flag"),
                    "decimal",
                    "0.0%",
                ),
                ("closed_lines", aggregate("closed_flag"), "integer", None),
            ]
        for name, expression, data_type, format_string in specs:
            metrics.append(
                {
                    "name": f"{view}_{name}",
                    "expression": expression,
                    "entity": view,
                    "data_type": data_type,
                    "format_string": format_string or "",
                    "description": f"Synthetic. {METRIC_DEFINITIONS[f'{view}_{name}']}",
                    "hidden": False,
                }
            )
        identity = _expr("principal", name="id", data_type="string")
        network = _expr(
            "binary",
            op="eq",
            children=(
                identity,
                _expr("literal", value=NETWORK_IDENTITY, data_type="string"),
            ),
            data_type="boolean",
        )
        own_site = _expr(
            "binary", op="eq", children=(ref("site"), identity), data_type="boolean"
        )
        policies.append(
            {
                "name": f"{view}_demo_access",
                "entity": view,
                "expression": _expr(
                    "binary", op="or", children=(network, own_site), data_type="boolean"
                ),
                "roles": [],
                "description": "Synthetic demo authorization scope; network identity sees all sites, a site identity sees its own rows. Not a privacy guarantee.",
            }
        )
    return {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "Fictional supply-KPI network (synthetic)",
        "entities": entities,
        "relationships": [],
        "metrics": metrics,
        "parameters": [],
        "filters": [],
        "rls_intents": policies,
        "description": json.dumps({"kind": "synthetic", "provenance": provenance}, ensure_ascii=False),
    }


def _questions(datasets: dict[str, list[dict[str, Any]]]) -> list[dict[str, Any]]:
    questions: list[dict[str, Any]] = []
    for view, records in datasets.items():
        base = {"from_datasource": view}
        if view == "stock_snapshots":
            values = [row["stock_value"] for row in records]
            questions.extend(
                [
                    {
                        **base,
                        "id": f"{view}-stock-value",
                        "question": f"What is the total fictional stock value in {view}?",
                        "operation": "sum",
                        "field": "stock_value",
                        "expected": sum(values) if values else None,
                        "unit": "fictional CLP",
                        "family": "sum",
                        "split": "development",
                    },
                    {
                        **base,
                        "id": f"{view}-distinct-materials",
                        "question": f"How many distinct fictional materials appear in {view}?",
                        "operation": "count_distinct",
                        "field": "material_key",
                        "expected": len({row["material_key"] for row in records}),
                        "unit": "materials",
                        "family": "count_distinct",
                        "split": "heldout",
                    },
                ]
            )
        if view == "availability_checks":
            checked = sum(row["checked_flag"] for row in records)
            met = sum(row["target_met_flag"] for row in records)
            questions.append(
                {
                    **base,
                    "id": f"{view}-target-hit-rate",
                    "question": f"What share of checked fictional availability rows met their target in {view}?",
                    "operation": "ratio",
                    "field": "target_met_flag",
                    "expected": met / checked if checked else None,
                    "unit": "ratio",
                    "family": "ratio",
                    "split": "development",
                }
            )
        if view == "purchase_orders":
            questions.append(
                {
                    **base,
                    "id": f"{view}-distinct-suppliers",
                    "question": f"How many distinct fictional suppliers appear in {view}?",
                    "operation": "count_distinct",
                    "field": "supplier_code",
                    "expected": len({row["supplier_code"] for row in records}),
                    "unit": "suppliers",
                    "family": "count_distinct",
                    "split": "heldout",
                }
            )
        amount = {
            "stock_snapshots": "stock_value",
            "availability_checks": "stock_units",
            "purchase_orders": "net_order_value",
        }[view]
        groups = sorted({row["company"] for row in records})
        questions.append(
            {
                **base,
                "id": f"{view}-company-value",
                "question": f"Break the fictional value of {view} down by fictional company, keeping views separate.",
                "operation": "sum",
                "field": amount,
                "group_by": ["company"],
                "expected": [
                    {
                        "company": company,
                        "value": sum(values)
                        if (
                            values := [
                                row[amount]
                                for row in records
                                if row["company"] == company and row[amount] is not None
                            ]
                        )
                        else None,
                    }
                    for company in groups
                ],
                "unit": "units" if view == "availability_checks" else "fictional CLP",
                "family": "grouped_sum",
                "split": "heldout",
            }
        )
    return questions


def build_supply_chain_demo(
    profile: dict[str, Any], *, seed: int = 42, rows: int = 5000, epoch: str = "2026-01-01"
) -> dict[str, Any]:
    if (
        type(seed) is not int
        or not 0 <= seed < 2**32
        or type(rows) is not int
        or not 1 <= rows <= 200_000
    ):
        raise ValueError("seed must be a uint32 and rows must be between one and 200000")
    if not isinstance(epoch, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", epoch):
        raise ValueError("epoch must be an ISO date in YYYY-MM-DD format")
    views, parameters, source_hashes, profile_hash = _normalize(profile)
    if rows < len(views):
        raise ValueError("row budget must retain at least one row per declared view")
    rng = random.Random(seed)
    counts = iter(_allocate([1.0] * len(views), rows, minimum=20))
    datasets = {
        view: _generate_view(view, next(counts), rng, parameters, date.fromisoformat(epoch))
        for view in views
    }
    provenance = {
        "source": "Structure-profile-grounded fictional generation; original records, labels, and figures are not copied.",
        "grounding": "partial: report-layer structure only; the tabular model was not readable, so distributions, spans, status flows, and label values are invented demo choices.",
        "seed": seed,
        "epoch": epoch,
        "requested_rows": rows,
        "source_profile_sha256": profile_hash,
        "source_hashes": source_hashes,
        "view_parameters": dict(parameters),
        "scaling": "Exact synthetic row budget split evenly across declared views with a minimum per view; generated counts are not original counts.",
        "inferred_sampler_choices": "Material keys repeat across monthly snapshots to mirror the panel structure implied by report filters. Open order lines carry no delay status; closed lines are late with an invented probability. Availability percentages below target fail the target flag; unchecked rows leave the rate denominator. Amounts are fresh rounded fictional integers; no negative amounts are generated because none were observable in the report layer.",
        "limitations": "Not anonymization, representativeness, a source-fidelity certificate, or validation of the original dashboards. Separate views are not additive. Rate denominators are explicit in metric definitions; zero denominators return null. Structure grounding is partial.",
    }
    documents = [
        {
            "id": "supply-chain-scope",
            "title": "Fictional supply-KPI demo scope",
            "text": "The profile structure covers stock snapshots, availability checks against targets, and purchase-order lines. The generated entities are separate views; never add them to infer a network-wide inventory position.",
        },
        {
            "id": "supply-chain-metric-dictionary",
            "title": "Availability and delivery semantics",
            "text": " ".join(METRIC_DEFINITIONS.values()),
        },
        {
            "id": "supply-chain-source-provenance",
            "title": "Grounding and reproducibility",
            "text": (
                f"Synthetic seed {seed}; fixed snapshot {epoch}; sanitized structure profile "
                f"SHA-256 {profile_hash}; source SHA-256 hashes {', '.join(source_hashes)}. "
                "Grounding is partial: report-layer structure only. No real record, identifier, "
                "or figure is present. This is an independent synthetic baseline, not final "
                "client validation."
            ),
        },
        {
            "id": "supply-chain-evidence-limits",
            "title": "Questions requiring more evidence",
            "text": "These rows do not establish real stock levels, supplier performance, savings, or causes of delays or shortages. Unknown metric denominators require clarification.",
        },
    ]
    return {
        "schema_version": SCHEMA_VERSION,
        "kind": "synthetic",
        "provenance": provenance,
        "datasets": datasets,
        "semantic_model": _semantic_model(datasets, provenance),
        "questions": _questions(datasets),
        "metric_definitions": dict(METRIC_DEFINITIONS),
        "knowledge_documents": documents,
    }
