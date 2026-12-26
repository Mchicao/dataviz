
from __future__ import annotations

import argparse
import csv
import hashlib
import json
import math
import random
import re
import unicodedata
from datetime import date, timedelta
from pathlib import Path
from typing import Any

MODEL_SCHEMA_VERSION = "2.0.0"

COLUMNS = (
    "financial_item_id",
    "episode_id",
    "clinic",
    "company",
    "document_class",
    "customer_type",
    "status",
    "service_date",
    "age_days",
    "amount_clp",
)
METRIC_DEFINITIONS = {
    "signed_balance": "SUM of non-null signed fictional CLP amounts within ONE source view; empty/all-null sums are null. Not realized revenue or profit. Views may overlap and must not be added together.",
    "distinct_episodes": "COUNT_DISTINCT of non-null fictional episode identifiers within one view. Financial items can repeat an episode; this is not a count of patients.",
    "average_age_days": "Mean days from a fictional shifted reference date to the fixed synthetic snapshot date, excluding null dates. Reference-date choice and within-span sampling are inferred; no live-clock aging.",
    "clinic_balance": "Signed balance restricted to the fictional CLINIC-01 category, after authorization. A demo drilldown, not a copied client formula.",
}


def _hash(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(
            value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode()
    ).hexdigest()


def _checksum(value: Any) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", value):
        raise ValueError("source and extract SHA-256 hashes are required")
    return value.lower()


def _share(value: Any) -> float:
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or not 0 <= value <= 1
    ):
        raise ValueError("profile shares must be finite fractions between zero and one")
    return float(value)


def _normalized_name(value: str) -> str:
    return "".join(
        char
        for char in unicodedata.normalize("NFD", value.casefold())
        if not unicodedata.combining(char)
    )


def _normalize(profile: dict[str, Any]) -> tuple[list[dict[str, Any]], list[str], str, float]:
    if not isinstance(profile, dict):
        raise ValueError("an aggregate source profile is required")
    aggregate = profile.get("aggregate_profile", profile)
    if not isinstance(aggregate, dict):
        raise ValueError("aggregate_profile must be an object")
    source_hashes = {_checksum(aggregate.get("source_sha256"))}
    resolution = _share(aggregate.get("shares_rounded_to"))
    group_size = aggregate.get("minimum_group_size")
    if not 0 < resolution <= 0.25 or type(group_size) is not int or group_size < 20:
        raise ValueError("a coarse profile with minimum group size at least 20 is required")
    extracts = aggregate.get("extracts")
    if not isinstance(extracts, list) or not 1 <= len(extracts) <= 128:
        raise ValueError("profile must contain between one and 128 extracts")
    views: list[dict[str, Any]] = []
    seen: set[int] = set()
    for extract in extracts:
        if not isinstance(extract, dict):
            raise ValueError("extract profiles must be objects")
        index = extract.get("extract_index")
        if type(index) is not int or not 0 <= index < 10_000 or index in seen:
            raise ValueError("extract indices must be unique nonnegative integers")
        seen.add(index)
        checksum = _checksum(extract.get("extract_sha256"))
        tables = extract.get("tables")
        if not isinstance(tables, list) or not 1 <= len(tables) <= 128:
            raise ValueError("each extract must declare its tables")
        for table_index, table in enumerate(tables):
            if not isinstance(table, dict):
                raise ValueError("table profiles must be objects")
            count = table.get("row_count")
            if type(count) is not int or count < 0:
                raise ValueError("row_count must be a nonnegative integer")
            columns, field_profiles = table.get("columns"), table.get("profiles")
            if not isinstance(columns, list) or not isinstance(field_profiles, list):
                raise ValueError("table columns and aggregate field profiles are required")
            if any(
                not isinstance(item, dict) or not isinstance(item.get("name"), str)
                for item in columns
            ):
                raise ValueError("profile columns must declare names")
            names = {item["name"] for item in columns}
            if len(names) != len(columns):
                raise ValueError("profile column names must be unique")
            profiled_fields: set[str] = set()
            for item in field_profiles:
                if not isinstance(item, dict) or not isinstance(item.get("field"), str):
                    raise ValueError("aggregate field profiles must declare a field")
                if item["field"] not in names or item["field"] in profiled_fields:
                    raise ValueError("field profiles must reference unique declared columns")
                profiled_fields.add(item["field"])
                _share(item.get("null_share", 0))
                for key in ("magnitude_shares", "sign_shares"):
                    weights = item.get(key, {})
                    if not isinstance(weights, dict):
                        raise ValueError("distribution weights must be objects")
                    for weight in weights.values():
                        _share(weight)
                category_weights = item.get("largest_category_shares", [])
                if not isinstance(category_weights, list):
                    raise ValueError("category shares must be a list")
                for weight in category_weights:
                    _share(weight)
            entity = f"view_{index:02d}" + (f"_{table_index:02d}" if len(tables) > 1 else "")
            views.append(
                {
                    "entity": entity,
                    "count": count,
                    "checksum": checksum,
                    "columns": columns,
                    "profiles": field_profiles,
                }
            )
    metadata = profile.get("metadata_profile")
    if metadata is not None:
        if not isinstance(metadata, dict):
            raise ValueError("metadata_profile must be an object")
        for kind in ("tableau", "pbix"):
            items = metadata.get(kind, [])
            if not isinstance(items, list) or any(not isinstance(item, dict) for item in items):
                raise ValueError("metadata source entries must be lists of objects")
            for item in items:
                source_hashes.add(_checksum(item.get("sha256")))
    if not any(view["count"] for view in views):
        raise ValueError("at least one source view must be nonempty")
    return (
        sorted(views, key=lambda view: view["entity"]),
        sorted(source_hashes),
        _hash(profile),
        resolution,
    )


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


def _distribution(
    weights: dict[str, float], count: int, rng: random.Random, resolution: float
) -> list[str]:
    labels = list(weights)
    counts = _allocate(
        [max(_share(weights[label]), resolution / 2) for label in labels], count, minimum=1
    )
    values = [label for label, size in zip(labels, counts, strict=True) for _ in range(size)]
    rng.shuffle(values)
    return values


def _field(view: dict[str, Any], role: str, tokens: tuple[str, ...] = ()) -> dict[str, Any] | None:
    candidates = [
        item
        for item in view["profiles"]
        if item.get("role") == role
        and (not tokens or any(token in _normalized_name(item["field"]) for token in tokens))
    ]
    return min(candidates, key=lambda item: item.get("null_share", 0), default=None)


def _null_count(
    field: dict[str, Any] | None, count: int, *, non_null_supported: bool = False, resolution: float
) -> int:
    if field is None:
        return count
    fraction = _share(field.get("null_share", 0))
    if fraction == 1 and non_null_supported:
        fraction = 1 - resolution / 2
    return min(count - 1 if non_null_supported and count else count, round(fraction * count))


def _categories(
    field: dict[str, Any] | None, prefix: str, count: int, rng: random.Random, resolution: float
) -> list[str | None]:
    if field is None:
        return [None] * count
    categories = field.get("categories_at_least_20", 0)
    if type(categories) is not int or not 0 <= categories <= 100_000:
        raise ValueError("category cardinality must be a bounded nonnegative integer")
    if not categories:
        return [None] * count
    nulls = _null_count(field, count, non_null_supported=True, resolution=resolution)
    categories = min(categories, max(1, count - nulls))
    weights = list(field.get("largest_category_shares", []))[:categories]
    weights += [max(resolution / 2, 1 - sum(weights)) / max(1, categories - len(weights))] * (
        categories - len(weights)
    )
    values: list[str | None] = list(
        _distribution(
            {f"{prefix}-{index + 1:02d}": weight for index, weight in enumerate(weights)},
            count - nulls,
            rng,
            resolution,
        )
    )
    values += [None] * nulls
    rng.shuffle(values)
    return values


def _amounts(
    field: dict[str, Any] | None, count: int, rng: random.Random, resolution: float
) -> list[int | None]:
    if field is None or not field.get("magnitude_shares"):
        return [None] * count
    magnitudes = {key: value for key, value in field["magnitude_shares"].items() if key != "zero"}
    for key in magnitudes:
        if key not in {"abs_below_1e1", "abs_1e0_to_1e1", "abs_1e9_plus"} and not re.fullmatch(
            r"abs_1e([1-8])_to_1e([2-9])", key
        ):
            raise ValueError("unsupported coarse magnitude band")
    signs = field.get("sign_shares", {})
    if not signs:
        signs = {"positive": 1.0}
        if "zero" in field["magnitude_shares"]:
            signs["zero"] = field["magnitude_shares"]["zero"]
    if set(signs) - {"negative", "positive", "zero"}:
        raise ValueError("unsupported amount sign")
    nulls = _null_count(field, count, non_null_supported=True, resolution=resolution)
    sign_values = _distribution(signs, count - nulls, rng, resolution)
    nonzero = sum(sign != "zero" for sign in sign_values)
    if nonzero and not magnitudes:
        raise ValueError("nonzero amounts require supported magnitude bands")
    bands = iter(_distribution(magnitudes, nonzero, rng, resolution))
    values: list[int | None] = []
    for sign in sign_values:
        if sign == "zero":
            values.append(0)
            continue
        band = next(bands)
        if band in {"abs_below_1e1", "abs_1e0_to_1e1"}:
            lower, upper = 1, 9
        elif band == "abs_1e9_plus":
            lower, upper = 10**9, 10**10 - 1
        else:
            exponents = re.findall(r"1e(\d)", band)
            lower, upper = 10 ** int(exponents[0]), 10 ** int(exponents[1]) - 1
        quantum = max(1, lower // 100)
        amount = max(lower, rng.randint(lower, upper) // quantum * quantum)
        values.append(-amount if sign == "negative" else amount)
    values += [None] * nulls
    rng.shuffle(values)
    return values


def _generate_view(
    view: dict[str, Any],
    count: int,
    rng: random.Random,
    resolution: float,
    snapshot: date,
    seed: int,
) -> list[dict[str, Any]]:
    amount = _amounts(_field(view, "financial_amount"), count, rng, resolution)
    clinic_field = _field(view, "category", ("centro", "clinic"))
    clinics = _categories(clinic_field, "CLINIC", count, rng, resolution)
    clinics = [clinic or "CLINIC-UNASSIGNED" for clinic in clinics]
    category_values = {
        name: _categories(_field(view, "category", tokens), prefix, count, rng, resolution)
        for name, tokens, prefix in (
            ("company", ("sociedad", "company"), "COMPANY"),
            ("document_class", ("clase_documento", "document"), "DOCUMENT"),
            ("customer_type", ("tipo_cliente", "customer"), "CUSTOMER"),
            ("status", ("estatus", "status"), "STATUS"),
        )
    }
    episode = _field(view, "episode_identifier")
    episode_nulls = _null_count(
        episode,
        count,
        non_null_supported=bool(episode and episode.get("distinct_rounded_20") != "suppressed"),
        resolution=resolution,
    )
    non_null = count - episode_nulls
    distinct = episode.get("distinct_rounded_20") if episode else None
    if not isinstance(distinct, int) or isinstance(distinct, bool) or distinct < 0:
        distinct = 0
    ratio = (
        min(1.0, distinct / max(1, view["count"] * (1 - episode.get("null_share", 0))))
        if episode
        else 0
    )
    pool_size = min(non_null, max(1, round(non_null * ratio))) if non_null else 0
    if episode and episode.get("unique_among_non_null") is False and non_null > 1:
        pool_size = min(pool_size, non_null - 1)
    episodes: list[str | None] = [
        f"E-{seed:08x}-{view['entity']}-{index % pool_size:05d}" for index in range(non_null)
    ] + [None] * episode_nulls
    rng.shuffle(episodes)
    supported_dates = [
        item
        for item in view["profiles"]
        if item.get("role") == "date_candidate" and item.get("supported_month_span")
    ]
    date_field = min(supported_dates, key=lambda item: item.get("null_share", 0), default=None)
    span = date_field.get("supported_month_span") if date_field else None
    if span is not None:
        if (
            not isinstance(span, list)
            or len(span) != 2
            or any(
                not isinstance(value, str) or not re.fullmatch(r"\d{4}-\d{2}", value)
                for value in span
            )
        ):
            raise ValueError("supported_month_span must contain two year-month values")
        start, end = (date.fromisoformat(value + "-01") for value in span)
        if not 0 <= (end - start).days <= 365 * 200:
            raise ValueError("source month span must be ordered and bounded")
        span_days = max(1, (end - start).days + 30)
        date_nulls = _null_count(date_field, count, non_null_supported=True, resolution=resolution)
        ages: list[int | None] = [
            rng.randrange(span_days + 1) for _ in range(count - date_nulls)
        ] + [None] * date_nulls
        rng.shuffle(ages)
    else:
        ages = [None] * count
    return [
        {
            "financial_item_id": f"F-{seed:08x}-{view['entity']}-{index:06d}",
            "episode_id": episodes[index],
            "clinic": clinics[index],
            **{name: values[index] for name, values in category_values.items()},
            "service_date": (snapshot - timedelta(days=age)).isoformat()
            if age is not None
            else None,
            "age_days": age,
            "amount_clp": amount[index],
        }
        for index, age in enumerate(ages)
    ]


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


def _semantic_model(datasets: dict[str, list[dict[str, Any]]]) -> dict[str, Any]:
    entities: list[dict[str, Any]] = []
    metrics: list[dict[str, Any]] = []
    policies: list[dict[str, Any]] = []
    for entity in datasets:
        fields = [
            {
                "name": name,
                "data_type": "integer"
                if name in {"age_days", "amount_clp"}
                else "date"
                if name == "service_date"
                else "string",
                "is_key": name == "financial_item_id",
                "nullable": name not in {"financial_item_id", "clinic"},
                "hidden": False,
                "description": "",
                "source_column": "",
                "expression": None,
            }
            for name in COLUMNS
        ]
        entities.append(
            {
                "name": entity,
                "fields": fields,
                "grain": {
                    "fields": ["financial_item_id"],
                    "description": "Generated financial-item key; source row grain is not certified.",
                },
                "description": "Separate revenue-cycle source view; not a transition stage and not additive across views.",
                "hidden": False,
            }
        )

        def ref(name: str, entity_name: str = entity) -> dict[str, Any]:
            return _expr("field_ref", entity=entity_name, name=name)

        clinic_filter = _expr(
            "binary",
            op="eq",
            children=(ref("clinic"), _expr("literal", value="CLINIC-01")),
            data_type="boolean",
        )
        for suffix, operation, column, condition in (
            ("signed_balance", "sum", "amount_clp", None),
            ("distinct_episodes", "count_distinct", "episode_id", None),
            ("average_age_days", "avg", "age_days", None),
            ("clinic_balance", "sum", "amount_clp", clinic_filter),
        ):
            metrics.append(
                {
                    "name": f"{entity}_{suffix}",
                    "expression": _expr(
                        "agg",
                        name=operation,
                        children=(ref(column),) if condition is None else (ref(column), condition),
                    ),
                    "entity": entity,
                    "data_type": "unknown",
                    "format_string": "",
                    "description": METRIC_DEFINITIONS[suffix],
                    "hidden": False,
                }
            )
        principal = _expr("principal", name="id", data_type="string")
        network = _expr(
            "binary",
            op="eq",
            children=(principal, _expr("literal", value="synthetic-network")),
            data_type="boolean",
        )
        clinic = _expr(
            "binary", op="eq", children=(ref("clinic"), principal), data_type="boolean"
        )
        policies.append(
            {
                "name": f"{entity}_demo_access",
                "entity": entity,
                "expression": _expr(
                    "binary", op="or", children=(network, clinic), data_type="boolean"
                ),
                "roles": [],
                "description": "Synthetic demo authorization scope; not a privacy guarantee.",
            }
        )
    return {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "synthetic_revenue_cycle",
        "entities": entities,
        "relationships": [],
        "metrics": metrics,
        "parameters": [],
        "filters": [],
        "rls_intents": policies,
        "description": "Source-profile-grounded fictional data; views have no inferred joins or stage progression.",
    }


def _questions(datasets: dict[str, list[dict[str, Any]]]) -> list[dict[str, Any]]:
    questions = []
    for entity, records in datasets.items():
        amounts = [row["amount_clp"] for row in records if row["amount_clp"] is not None]
        base = {"from_datasource": entity}
        questions.extend(
            [
                {
                    **base,
                    "id": f"{entity}-balance",
                    "question": f"What is the signed balance within {entity}, without adding other views?",
                    "operation": "sum",
                    "field": "amount_clp",
                    "expected": sum(amounts) if amounts else None,
                    "unit": "CLP",
                    "family": "sum",
                    "split": "development",
                },
                {
                    **base,
                    "id": f"{entity}-episodes",
                    "question": f"How many distinct non-null fictional episodes are represented in {entity}?",
                    "operation": "count_distinct",
                    "field": "episode_id",
                    "expected": len(
                        {row["episode_id"] for row in records if row["episode_id"] is not None}
                    ),
                    "unit": "episodes",
                    "family": "count_distinct",
                    "split": "heldout",
                },
            ]
        )
        groups = sorted({row["clinic"] for row in records})
        questions.append(
            {
                **base,
                "id": f"{entity}-clinic-balance",
                "question": f"Break down the signed balance within {entity} by fictional clinic, keeping views separate.",
                "operation": "sum",
                "field": "amount_clp",
                "group_by": ["clinic"],
                "expected": [
                    {
                        "clinic": clinic,
                        "value": sum(values)
                        if (
                            values := [
                                row["amount_clp"]
                                for row in records
                                if row["clinic"] == clinic and row["amount_clp"] is not None
                            ]
                        )
                        else None,
                    }
                    for clinic in groups
                ],
                "unit": "CLP",
                "family": "grouped_sum",
                "split": "heldout",
            }
        )
        ages = [row["age_days"] for row in records if row["age_days"] is not None]
        if ages:
            questions.append(
                {
                    **base,
                    "id": f"{entity}-age",
                    "question": f"What is the mean fictional reference-date age within {entity}, excluding missing dates?",
                    "operation": "avg",
                    "field": "age_days",
                    "expected": sum(ages) / len(ages) if ages else None,
                    "unit": "days",
                    "family": "avg",
                    "split": "development",
                }
            )
    return questions


def build_revenue_cycle_demo(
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
    snapshot = date.fromisoformat(epoch)
    views, source_hashes, profile_hash, resolution = _normalize(profile)
    nonempty = [view for view in views if view["count"]]
    if rows < len(nonempty):
        raise ValueError("row budget must retain at least one row per nonempty source view")
    counts = iter(_allocate([float(view["count"]) for view in nonempty], rows, minimum=20))
    rng = random.Random(seed)
    datasets = {
        view["entity"]: _generate_view(
            view, next(counts) if view["count"] else 0, rng, resolution, snapshot, seed
        )
        for view in views
    }
    provenance = {
        "source": "Aggregate-profile-grounded fictional generation; original records and category labels are not copied.",
        "seed": seed,
        "epoch": epoch,
        "requested_rows": rows,
        "source_profile_sha256": profile_hash,
        "source_hashes": source_hashes,
        "view_sources": {view["entity"]: view["checksum"] for view in views},
        "scaling": "Exact synthetic row budget, proportional allocation with up to twenty minimum rows per nonempty source view; original empty views stay empty. Generated counts are not original counts.",
        "inferred_sampler_choices": "Coarse supported zero-weight bins receive half a rounding step before normalization; minority support is retained when budget permits. Amounts are fresh rounded integer CLP draws within magnitude bands, with an inferred upper cap of 1e10 for the open top band. Category tails are redistributed among fresh labels. Dates are sampled uniformly within supported relative month spans, ending at epoch; within-span seasonality and cross-field correlations are unknown. Missing clinics use an explicit unassigned demo authorization partition. Source view overlap and financial-item grain are not certified.",
        "limitations": "Not anonymization, clinical representativeness, exact source distributions, patient-level data, live freshness, or a source-fidelity certificate. Separate views are not additive and do not prove a sequential workflow.",
    }
    documents = [
        {
            "id": "revenue-cycle-scope",
            "title": "Fictional revenue-cycle demo scope",
            "text": "The source metadata covers receivables, hospital account closure, insurer processing, billing, collections, advances, and provisions. The generated entities are separate financial views. Their overlap and stage transitions are not established; never add views to infer a company-wide total or conversion funnel.",
        },
        {
            "id": "metric-dictionary",
            "title": "Balance and episode semantics",
            "text": " ".join(METRIC_DEFINITIONS.values()),
        },
        {
            "id": "source-provenance",
            "title": "Grounding and reproducibility",
            "text": f"Synthetic seed {seed}; fixed snapshot {epoch}; aggregate profile SHA-256 {profile_hash}; source SHA-256 hashes {', '.join(source_hashes)}. Source labels and records are absent. Distribution rounding and sampler choices prevent exact distribution-fidelity claims.",
        },
        {
            "id": "evidence-limits",
            "title": "Questions requiring more evidence",
            "text": "These balances do not establish profit, patient outcomes, appointment attendance or cancellation rates, causal explanations, or stage conversion rates. Unknown metric denominators require clarification. No real patient identity can be recovered from the fictional identifiers.",
        },
    ]
    return {
        "schema_version": "1.0.0",
        "kind": "synthetic",
        "provenance": provenance,
        "datasets": datasets,
        "semantic_model": _semantic_model(datasets),
        "questions": _questions(datasets),
        "metric_definitions": dict(METRIC_DEFINITIONS),
        "knowledge_documents": documents,
    }


def export_revenue_cycle_demo(
    profile: dict[str, Any], output_dir: Path, **kwargs: Any
) -> dict[str, Any]:
    payload = build_revenue_cycle_demo(profile, **kwargs)
    output_dir.mkdir(parents=True, exist_ok=False)
    path = output_dir / "revenue_cycle.json"
    path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2, allow_nan=False) + "\n", encoding="utf-8"
    )
    paths = [path]
    for entity, records in payload["datasets"].items():
        path = output_dir / f"{entity}.csv"
        with path.open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=COLUMNS)
            writer.writeheader()
            writer.writerows(records)
        paths.append(path)
    manifest = {
        "schema_version": "1.0.0",
        "kind": "synthetic",
        "provenance": payload["provenance"],
        "row_counts": {entity: len(records) for entity, records in payload["datasets"].items()},
        "files": {
            path.name: {
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "bytes": path.stat().st_size,
            }
            for path in paths
        },
    }
    (output_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    return manifest


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate fictional revenue-cycle data from a required aggregate-only source profile.")
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--metadata", type=Path)
    parser.add_argument("--relationships", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--rows", type=int, default=5000)
    parser.add_argument("--epoch", default="2026-01-01")
    args = parser.parse_args()
    profile = json.loads(args.profile.read_text(encoding="utf-8"))
    if args.metadata or args.relationships:
        profile = {"aggregate_profile": profile}
        for name in ("metadata", "relationships"):
            path = getattr(args, name)
            if path:
                profile[f"{name}_profile"] = json.loads(path.read_text(encoding="utf-8"))
    export_revenue_cycle_demo(
        profile, args.output, seed=args.seed, rows=args.rows, epoch=args.epoch
    )

if __name__ == "__main__":
    main()
