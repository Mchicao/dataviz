
import base64
import gzip
import hashlib
import json
import re
from dataclasses import replace
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

from apps.dataviz_service.runtime.errors import OpaqueDAXExecutionUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.ast_render_plan import compile_source_ast
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.render_plan import RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, Filter, SemanticModel
from core.importers.powerbi import import_powerbi
from core.importers.tableau import import_tableau
from scripts.utils.build_migration_showcase import (
    DEFAULT_SOURCES,
    NAME,
    _canonical,
    build_showcase,
    generate_sources,
    numeric_oracle,
    showcase_ui_artifact,
    synthetic_rows,
)


@pytest.fixture(scope="module")
def showcase(tmp_path_factory):
    return build_showcase(tmp_path_factory.mktemp("migration-showcase"), repetitions=1)


def test_showcase_handoff_schema_and_canonical_contracts(showcase) -> None:
    schema = json.loads((DEFAULT_SOURCES / "showcase.schema.json").read_text(encoding="utf-8"))
    Draft202012Validator(schema).validate(showcase)
    assert {source["origin"] for source in showcase["sources"]} == {"power_bi", "tableau"}
    for source in showcase["sources"]:
        SemanticModel.from_dict(source["semantic_model"])
        plan = RenderPlan.from_dict(source["render_plan"])
        assert len(plan.visuals) == 4
        assert len({visual.page for visual in plan.visuals}) == 2
        assert source["source_row_count"] == source["hydrated_row_count"] == 12
        assert source["render_plan_derivation"] == "three_ir_snapshot"
        assert all(visual.query is not None for visual in plan.visuals)
        assert sum(visual.kind == "kpi" for visual in plan.visuals) == 2
        assert source["timings"]["filter_compile_and_query"]["samples"] == 5


def test_independent_known_totals_and_grains(showcase) -> None:
    expected = {
        None: (12, 3090, 1460),
        "North": (4, 790, 376),
        "South": (4, 1010, 472),
        "West": (4, 1290, 612),
        "Missing": (0, 0, 0),
    }
    for source in showcase["sources"]:
        model = SemanticModel.from_dict(source["semantic_model"])
        rows = Dataset.from_records("Orders", showcase["rows"])
        for case in source["cases"]:
            count, revenue, profit = expected[case["region"]]
            oracle = case["oracle"]
            assert (oracle["row_count"], oracle["TotalRevenue"], oracle["GrossProfit"]) == (
                count,
                revenue,
                profit,
            )
            assert oracle["grain_unique"]
            assert case["verdict"] == "pass"
        plan = RenderPlan.from_dict(source["render_plan"])
        outputs = []
        for visual in plan.visuals:
            assert visual.query is not None
            outputs.append(list(QueryExecutor(model).execute(visual.query, rows).rows))
        category = next(output for output in outputs if output and "Category" in output[0])
        assert {row["Category"]: row["TotalRevenue"] for row in category} == {
            "Hardware": 400,
            "Supplies": 90,
            "Services": 300,
        }
        month = next(output for output in outputs if output and "Month" in output[0])
        assert {row["Month"]: row["GrossProfit"] for row in month} == {
            "2026-01": 132,
            "2026-02": 180,
            "2026-03": 64,
        }


def test_retained_powerbi_project_links_and_embedded_rows(tmp_path: Path) -> None:
    paths = generate_sources(tmp_path)
    entry = json.loads(paths["power_bi"].read_text(encoding="utf-8"))
    report = paths["power_bi"].parent / entry["artifacts"][0]["report"]["path"]
    pbir = json.loads((report / "definition.pbir").read_text(encoding="utf-8"))
    model = (report / pbir["datasetReference"]["byPath"]["path"]).resolve()
    assert model.is_dir()
    table = (model / "definition/tables/Orders.tmdl").read_text(encoding="utf-8")
    match = re.search(r'Binary.FromText\("([^"]+)"', table)
    assert match is not None
    embedded = json.loads(gzip.decompress(base64.b64decode(match[1])))
    assert embedded == synthetic_rows()
    assert len(embedded) == len({row["OrderId"] for row in embedded}) == 12
    imported = compile_powerbi_render_plan(import_powerbi(paths["power_bi"]))
    assert len(imported.semantic_model.entities) == 1
    assert {metric.name for metric in imported.semantic_model.metrics} == {
        "TotalRevenue",
        "GrossProfit",
    }
    assert {visual["title"] for visual in imported.render_plan.body["visuals"]} >= {
        "Revenue by category",
        "Profit by month",
    }


def test_deterministic_sources_and_no_overwrite_of_user_edits(tmp_path: Path) -> None:
    first, second = tmp_path / "first", tmp_path / "second"
    generate_sources(first)
    generate_sources(second)

    def hashes(root):
        return {
            path.relative_to(root).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in root.rglob("*")
            if path.is_file()
        }

    assert hashes(first) == hashes(second)
    generate_sources(first)
    changed = first / "orders.csv"
    changed.write_text("user change", encoding="utf-8")
    with pytest.raises(FileExistsError, match="preserve and review"):
        generate_sources(first)
    assert changed.read_text(encoding="utf-8") == "user change"


def test_pbix_corpus_and_acceptance_remain_explicitly_partial(showcase) -> None:
    corpus = showcase["corpus"]
    assert corpus["synthetic_sales"] == {
        "tables": 2,
        "visuals": 2,
        "row_hydration": "unavailable; external source declared only",
    }
    pbix = corpus["synthetic_layout.pbix"]
    assert pbix["mode"] == "layout_only"
    assert pbix["layout"]["pages"] == pbix["layout"]["visuals"] == 1
    assert pbix["data_model_member_present"] is False
    assert showcase["acceptance"]["visual"] == "requires_manual_review"
    assert showcase["acceptance"]["production"] == "not_validated"


def test_unsupported_dax_is_preserved_and_execution_fails_closed(tmp_path: Path) -> None:
    paths = generate_sources(tmp_path)
    table = tmp_path / "powerbi" / f"{NAME}.SemanticModel/definition/tables/Orders.tmdl"
    with table.open("a", encoding="utf-8") as stream:
        stream.write("\n\tmeasure Unsupported = CALCULATE(SUM(Orders[Revenue]))\n")
    compilation = compile_powerbi_render_plan(import_powerbi(paths["power_bi"]))
    metric = next(
        metric for metric in compilation.semantic_model.metrics if metric.name == "Unsupported"
    )
    assert metric.expression.kind == "opaque"
    assert metric.expression.value == "CALCULATE(SUM(Orders[Revenue]))"
    query = QuerySpec(
        from_datasource="Orders",
        select=[
            SelectItem(
                Expression(kind="measure_ref", name="Unsupported"),
                alias="Unsupported",
            )
        ],
    )
    with pytest.raises(OpaqueDAXExecutionUnavailableError, match="Opaque DAX"):
        QueryExecutor(compilation.semantic_model).execute(
            query, Dataset.from_records("Orders", synthetic_rows())
        )


def test_oracle_tracks_retained_rows_instead_of_cached_expected_values() -> None:
    rows = synthetic_rows()
    rows[0] = {**rows[0], "Revenue": rows[0]["Revenue"] + 17}
    assert numeric_oracle(rows, "North")["TotalRevenue"] == 807
    assert numeric_oracle(rows, "North")["GrossProfit"] == 393


def test_generator_accepts_relative_source_directory(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.chdir(tmp_path)
    artifact = build_showcase(Path("relative-input"), repetitions=1)
    assert {source["entry"] for source in artifact["sources"]} == {
        "powerbi/RetailOperations.pbip",
        "RetailOperations.twb",
    }


def test_ui_export_preserves_executed_results_page_identity_and_explicit_limits(showcase) -> None:
    exported = showcase_ui_artifact(showcase)
    assert exported["kind"] == "migration_artifact"
    for example, source in zip(exported["examples"], showcase["sources"]):
        assert len(example["pages"]) == 2
        assert example["pages"][0]["title"]["en"] == "Overview"
        for page in example["pages"]:
            assert page["width"] > 0 and page["height"] > 0
            for variant, case in zip(page["variants"], source["cases"]):
                runtime = variant["runtime"]
                for visual in runtime["plan"]["visuals"]:
                    assert visual["page"] == page["id"]
                    assert runtime["results"]["visuals"][visual["name"]] == case["runtime"]["results"]["visuals"][visual["name"]]
                total = sum(value["value"] for value in variant["sourceValues"])
                expected = case["oracle"]["TotalRevenue" if page["title"]["en"] == "Overview" else "GrossProfit"]
                assert total == expected
        evidence = {check["dimension"]: check for check in example["evidence"]}
        assert evidence["numerical"]["status"] == "passed"
        assert evidence["runtime"]["status"] == "partial"
        assert evidence["visual"]["status"] == "requires_manual_review"
        assert evidence["operational"]["status"] == "not_run"
        assert "precomputed" in evidence["runtime"]["detail"]["en"]


def test_ui_export_rejects_a_failed_case(showcase) -> None:
    import copy

    failed = copy.deepcopy(showcase)
    failed["sources"][0]["cases"][0]["verdict"] = "fail"
    with pytest.raises(ValueError, match="failed numerical"):
        showcase_ui_artifact(failed)


@pytest.mark.parametrize("region,revenue,profit", [(None, 1320, 482), ("North", 400, 160)])
def test_region_comparison_preserves_non_region_source_filters(region, revenue, profit):
    compilation = compile_source_ast(import_tableau(DEFAULT_SOURCES / f"{NAME}.twb"))
    model = replace(compilation.semantic_model, filters=[*compilation.semantic_model.filters, Filter(
        name="Keep hardware", target=Expression(kind="field_ref", entity="Orders", name="Category"),
        operator="eq", values=["Hardware"],
    )])
    plan = _canonical(replace(compilation, semantic_model=model), region)
    dataset = Dataset.from_records("Orders", synthetic_rows())
    totals = {}
    for visual in plan.visuals:
        assert visual.query is not None
        assert any(predicate.expression.name == "Category" for predicate in visual.query.filters)
        rows = list(QueryExecutor(model).execute(visual.query, dataset).rows)
        if visual.kind == "kpi":
            assert len(rows) == 1
            totals.update(rows[0])
    assert totals == {"TotalRevenue": revenue, "GrossProfit": profit}
