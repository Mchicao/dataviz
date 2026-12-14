from __future__ import annotations

import logging
import os
import subprocess
import sys
from collections.abc import Iterator
from datetime import date, datetime, time
from decimal import Decimal
from pathlib import Path

import pytest

from core.compilers.pbip import PBIPAdapter, PBIPProject, dax
from core.compilers.pbip.rust_engine import (
    BINARY_ENV,
    ENGINE_ENV,
    PROTOCOL,
    ExportEngine,
    ExportOutcome,
    RustExporterUnavailable,
    RustExportFailed,
    build_project_with_rust,
    compare_projects,
    configured_binary,
    configured_engine,
    expression_to_dax_with_rust,
    run_bounded,
)
from core.compilers.powerbi import compile_powerbi_render_plan
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import (
    SCHEMA_VERSION as INTERACTION_SCHEMA_VERSION,
)
from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    CrossFilterRule,
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    SCHEMA_VERSION as PRES_SCHEMA_VERSION,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Filter,
    Grain,
    Metric,
    Parameter,
    Relationship,
    SemanticModel,
)
from core.importers.powerbi import rust_engine as powerbi_import_engine
from core.importers.powerbi.importer import import_powerbi_with_outcome
from core.migration_pipeline import migrate_tableau_to_pbip
from core.rust_binary import workspace_binary

_REPO_ROOT = Path(__file__).resolve().parents[2]
_MANIFEST_PATH = _REPO_ROOT / "rust" / "pbip-exporter" / "Cargo.toml"


def _locate_or_build_binary() -> Path:
    candidate = workspace_binary("pbip-exporter")
    if candidate.is_file():
        return candidate
    completed = subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--manifest-path",
            str(_MANIFEST_PATH),
            "--offline",
            "--locked",
        ],
        cwd=str(_REPO_ROOT),
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0 or not candidate.is_file():
        pytest.fail(f"failed to build pbip-exporter: {completed.stderr}")
    return candidate


@pytest.fixture(scope="session")
def rust_binary() -> Path:
    return _locate_or_build_binary()


@pytest.fixture
def rust_env(monkeypatch: pytest.MonkeyPatch, rust_binary: Path) -> Iterator[Path]:
    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    yield rust_binary


def _rich_model_and_datasets() -> tuple[
    SemanticModel,
    dict[str, Dataset],
    PresentationIR,
    InteractionIR,
]:
    sales_fields = [
        Field("order_id", DataType.STRING, is_key=True, source_column="order_id"),
        Field("region", DataType.STRING, source_column="region"),
        Field("city", DataType.STRING, source_column="city"),
        Field("order_date", DataType.DATE, source_column="order_date"),
        Field("amount", DataType.DECIMAL, source_column="amount"),
        Field("qty", DataType.INTEGER, source_column="qty"),
        Field("flag", DataType.BOOLEAN, source_column="flag"),
        Field("created_at", DataType.DATETIME, source_column="created_at"),
        Field("event_time", DataType.TIME, source_column="event_time"),
        Field("blob_col", DataType.BINARY, source_column="blob_col"),
        Field(
            "city_domain",
            DataType.STRING,
            expression=Expression(
                "func",
                name="split",
                data_type=DataType.STRING,
                children=(
                    Expression("field_ref", name="city", entity="sales", data_type=DataType.STRING),
                    Expression("literal", value="-", data_type=DataType.STRING),
                    Expression("literal", value=1, data_type=DataType.INTEGER),
                ),
            ),
        ),
        Field(
            "city_code",
            DataType.STRING,
            expression=Expression(
                "binary",
                op="add",
                data_type=DataType.STRING,
                children=(
                    Expression("field_ref", name="region", entity="sales", data_type=DataType.STRING),
                    Expression("literal", value=":", data_type=DataType.STRING),
                ),
            ),
        ),
        Field(
            "multiline_calc",
            DataType.DECIMAL,
            expression=Expression(
                "opaque",
                name="dax",
                value="VAR base_val = SUM(sales[amount])\nRETURN\nbase_val * 2",
                data_type=DataType.DECIMAL,
            ),
        ),
    ]
    dim_fields = [
        Field("region_key", DataType.STRING, is_key=True, source_column="region_key"),
        Field("manager", DataType.STRING, source_column="manager"),
        Field("bucket", DataType.STRING, source_column="bucket"),
    ]
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="northwind_orders",
        description="synthetic parity corpus",
        entities=[
            Entity(
                name="sales",
                fields=sales_fields,
                grain=Grain(fields=["order_id"], description="order line"),
            ),
            Entity(
                name="Region 'Dim' [Main]",
                fields=dim_fields,
                hidden=False,
            ),
        ],
        relationships=[
            Relationship(
                name="rel_sales_dim",
                from_entity="sales",
                from_fields=["region"],
                to_entity="Region 'Dim' [Main]",
                to_fields=["region_key"],
                cardinality="many_to_one",
                cross_filter="both",
                active=True,
            ),
            Relationship(
                name="rel_inactive_dup",
                from_entity="sales",
                from_fields=["city"],
                to_entity="Region 'Dim' [Main]",
                to_fields=["bucket"],
                cardinality="many_to_many",
                cross_filter="single",
                active=False,
            ),
        ],
        metrics=[
            Metric(
                name="Total Amount",
                entity="sales",
                data_type=DataType.DECIMAL,
                format_string="#,##0.00",
                expression=Expression(
                    "agg",
                    name="sum",
                    data_type=DataType.DECIMAL,
                    children=(
                        Expression(
                            "field_ref",
                            name="amount",
                            entity="sales",
                            data_type=DataType.DECIMAL,
                        ),
                    ),
                ),
            ),
            Metric(
                name="Long Measure Block",
                entity="sales",
                data_type=DataType.DECIMAL,
                expression=Expression(
                    "conditional",
                    data_type=DataType.DECIMAL,
                    children=(
                        Expression(
                            "binary",
                            op="gt",
                            data_type=DataType.BOOLEAN,
                            children=(
                                Expression(
                                    "agg",
                                    name="sum",
                                    data_type=DataType.DECIMAL,
                                    children=(
                                        Expression(
                                            "field_ref",
                                            name="amount",
                                            entity="sales",
                                            data_type=DataType.DECIMAL,
                                        ),
                                    ),
                                ),
                                Expression("literal", value=100, data_type=DataType.INTEGER),
                            ),
                        ),
                        Expression(
                            "binary",
                            op="mul",
                            data_type=DataType.DECIMAL,
                            children=(
                                Expression("measure_ref", name="Total Amount", data_type=DataType.DECIMAL),
                                Expression(
                                    "parameter_ref",
                                    name="Tax Rate",
                                    data_type=DataType.DECIMAL,
                                ),
                            ),
                        ),
                        Expression("literal", value=0.0, data_type=DataType.DECIMAL),
                    ),
                ),
            ),
            Metric(
                name="Unbound Ratio",
                entity="",
                data_type=DataType.DECIMAL,
                expression=Expression("literal", value=1.5, data_type=DataType.DECIMAL),
            ),
        ],
        parameters=[
            Parameter(
                name="Tax Rate",
                data_type=DataType.DECIMAL,
                default_value=0.25,
                allowed_values=[0.10, 0.25],
            ),
            Parameter(
                name="Empty String Param",
                data_type=DataType.STRING,
                default_value="",
                allowed_values=[],
            ),
            Parameter(
                name="Region Set",
                data_type=DataType.STRING,
                is_set=True,
                default_value=("East",),
                allowed_values=["East", "West"],
            ),
        ],
        filters=[
            Filter(
                name="flt_report_eq",
                target=Expression("field_ref", name="region", entity="sales", data_type=DataType.STRING),
                operator="eq",
                values=["East"],
                applies_to=["sales"],
            ),
            Filter(
                name="flt_report_ends",
                target=Expression("field_ref", name="city", entity="sales", data_type=DataType.STRING),
                operator="ends_with",
                values=["ton"],
                applies_to=["sales"],
            ),
        ],
    )
    datasets = {
        "sales": Dataset(
            name="sales",
            columns=(
                "order_id",
                "region",
                "city",
                "order_date",
                "amount",
                "qty",
                "flag",
                "created_at",
                "event_time",
                "blob_col",
            ),
            rows=(
                {
                    "order_id": "O-1",
                    "region": "East",
                    "city": "Boston-01",
                    "order_date": date(2025, 1, 15),
                    "amount": Decimal("22.368000000000002"),
                    "qty": 3,
                    "flag": True,
                    "created_at": datetime(2025, 1, 15, 12, 30, 0),
                    "event_time": time(12, 30, 0),
                    "blob_col": b"\x00\x01\x02",
                },
                {
                    "order_id": "O-2",
                    "region": "east",
                    "city": "boston-02",
                    "order_date": date(2025, 1, 16),
                    "amount": float("nan"),
                    "qty": 1,
                    "flag": False,
                    "created_at": datetime(2025, 1, 16, 8, 0, 0),
                    "event_time": time(8, 0, 0),
                    "blob_col": b"abc",
                },
                {
                    "order_id": "O-3",
                    "region": "Straße",
                    "city": "Berlin-03",
                    "order_date": date(2025, 1, 17),
                    "amount": 100.5,
                    "qty": 2,
                    "flag": True,
                    "created_at": datetime(2025, 1, 17, 9, 15, 0),
                    "event_time": time(9, 15, 0),
                    "blob_col": b"",
                },
                {
                    "order_id": "O-4",
                    "region": "STRASSE",
                    "city": "Hamburg-04",
                    "order_date": date(2025, 1, 18),
                    "amount": 50.0,
                    "qty": 4,
                    "flag": False,
                    "created_at": datetime(2025, 1, 18, 10, 45, 0),
                    "event_time": time(10, 45, 0),
                    "blob_col": b"z",
                },
            ),
        ),
        "Region 'Dim' [Main]": Dataset(
            name="Region 'Dim' [Main]",
            columns=("region_key", "manager", "bucket"),
            rows=(
                {"region_key": "East", "manager": "Ada", "bucket": "A"},
                {"region_key": "Straße", "manager": "Grace", "bucket": "B"},
            ),
        ),
    }

    presentation = PresentationIR(
        schema_version=PRES_SCHEMA_VERSION,
        doc_id="exec-overview",
        pages=(
            PagePresentation(
                page_id="page-1",
                name="Overview & Ops",
                display_name="Overview Title",
                width=1280,
                height=720,
                visuals=(
                    VisualPresentation(
                        visual_id="vis-1",
                        title="Sales by Region",
                        intent=VisualIntentKind.COLUMN,
                        geometry=VisualGeometry(x=12.5, y=13.5, width=400.25, height=300.75, z_index=2),
                        bindings=(
                            DataBinding(
                                binding_id="b-1",
                                field_name="region",
                                role=FieldRole.X_AXIS,
                            ),
                            DataBinding(
                                binding_id="b-2",
                                field_name="Total Amount",
                                role=FieldRole.VALUE,
                            ),
                        ),
                    ),
                    VisualPresentation(
                        visual_id="vis-2",
                        title="City Split",
                        intent=VisualIntentKind.BAR,
                        geometry=VisualGeometry(x=420, y=14, width=400, height=300, z_index=1),
                        bindings=(
                            DataBinding(
                                binding_id="b-3",
                                field_name="city_domain",
                                role=FieldRole.Y_AXIS,
                            ),
                            DataBinding(
                                binding_id="b-4",
                                field_name="Unbound Ratio",
                                role=FieldRole.VALUE,
                            ),
                        ),
                    ),
                    VisualPresentation(
                        visual_id="vis-3",
                        title="",
                        intent=VisualIntentKind.SLICER_FILTER,
                        geometry=VisualGeometry(x=10, y=330, width=220, height=120),
                        bindings=(
                            DataBinding(
                                binding_id="b-5",
                                field_name="region_key",
                                role=FieldRole.FILTER_TARGET,
                            ),
                        ),
                    ),
                ),
            ),
            PagePresentation(
                page_id="page-2",
                name="Details",
                display_name="Details",
                width=1280,
                height=720,
                visuals=(
                    VisualPresentation(
                        visual_id="vis-4",
                        title="Detail Table",
                        intent=VisualIntentKind.TABLE,
                        geometry=VisualGeometry(x=0, y=0, width=800, height=500),
                        bindings=(
                            DataBinding(binding_id="b-6", field_name="order_id", role=FieldRole.ROW),
                            DataBinding(binding_id="b-7", field_name="qty", role=FieldRole.VALUE),
                        ),
                    ),
                    VisualPresentation(
                        visual_id="vis-5",
                        title="Timeline",
                        intent=VisualIntentKind.GANTT,
                        geometry=VisualGeometry(x=820, y=0, width=400, height=500),
                        bindings=(),
                    ),
                ),
            ),
        ),
    )

    interaction = InteractionIR(
        schema_version=INTERACTION_SCHEMA_VERSION,
        global_filters=(
            FilterCondition(
                filter_id="f-1",
                name="Flag Filter",
                target_field="flag",
                operator=FilterOperator.EQUALS,
                values=(True,),
                scope=FilterScope.WORKBOOK,
            ),
        ),
        pages=(
            PageInteractionSpec(
                page_id="page-1",
                filters=(
                    FilterCondition(
                        filter_id="f-2",
                        name="City Exclusion",
                        target_field="city",
                        operator=FilterOperator.NOT_IN,
                        values=("Nowhere",),
                        scope=FilterScope.PAGE,
                    ),
                    FilterCondition(
                        filter_id="f-3",
                        name="Qty Between",
                        target_field="qty",
                        operator=FilterOperator.BETWEEN,
                        values=(1, 10),
                        scope=FilterScope.VISUAL,
                        target_visual_ids=("vis-1",),
                    ),
                    FilterCondition(
                        filter_id="f-4",
                        name="City Top N",
                        target_field="city",
                        operator=FilterOperator.TOP_N,
                        values=(5,),
                        scope=FilterScope.VISUAL,
                        target_visual_ids=("vis-1",),
                    ),
                ),
                cross_filters=(
                    CrossFilterRule(
                        rule_id="cf-1",
                        source_visual_id="vis-1",
                        target_visual_ids=("vis-2",),
                        behavior=CrossFilterBehavior.HIGHLIGHT,
                    ),
                    CrossFilterRule(
                        rule_id="cf-2",
                        source_visual_id="vis-2",
                        target_visual_ids=("vis-1",),
                        behavior=CrossFilterBehavior.NONE,
                    ),
                ),
            ),
        ),
    )
    return model, datasets, presentation, interaction


def _assert_projects_identical(py_proj: PBIPProject, rs_proj: PBIPProject) -> None:
    norm_count, norm_paths = compare_projects(py_proj, rs_proj, normalize_gzip=True)
    assert norm_count == 0, f"normalized project mismatch: {norm_paths}"
    assert py_proj.file_paths == rs_proj.file_paths
    for py_file, rs_file in zip(py_proj.files, rs_proj.files, strict=True):
        if py_file.kind != "tmdl":
            assert py_file.content == rs_file.content, f"content mismatch in {py_file.relative_path}"


def test_engine_default_and_configuration_validation(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv(ENGINE_ENV, raising=False)
    monkeypatch.delenv(BINARY_ENV, raising=False)
    assert configured_engine() is ExportEngine.PYTHON

    monkeypatch.setenv(ENGINE_ENV, "shadow")
    assert configured_engine() is ExportEngine.SHADOW

    monkeypatch.setenv(ENGINE_ENV, "RUST")
    assert configured_engine() is ExportEngine.RUST

    monkeypatch.setenv(ENGINE_ENV, "unknown_engine")
    with pytest.raises(ValueError, match=ENGINE_ENV):
        configured_engine()


def test_rust_mode_fails_closed_when_binary_unavailable(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    model, datasets, _, _ = _rich_model_and_datasets()
    monkeypatch.setenv(ENGINE_ENV, "rust")

    monkeypatch.delenv(BINARY_ENV, raising=False)
    with pytest.raises(RustExporterUnavailable, match="binary_not_configured"):
        PBIPAdapter(datasets=datasets).build_project(model)

    monkeypatch.setenv(BINARY_ENV, "relative/path/pbip-exporter")
    with pytest.raises(RustExporterUnavailable, match="binary_path_not_absolute"):
        PBIPAdapter(datasets=datasets).build_project(model)

    missing_bin = tmp_path / "does_not_exist.exe"
    monkeypatch.setenv(BINARY_ENV, str(missing_bin))
    with pytest.raises(RustExporterUnavailable, match="binary_missing"):
        PBIPAdapter(datasets=datasets).build_project(model)


def _write_exec_script(tmp_path: Path, stem: str, py_body: str) -> Path:
    py_file = tmp_path / f"{stem}.py"
    py_file.write_text(py_body, encoding="utf-8")
    if os.name == "nt":
        wrapper = tmp_path / f"{stem}.cmd"
        wrapper.write_text(f'@echo off\n"{sys.executable}" "{py_file}"\n', encoding="utf-8")
        return wrapper
    wrapper = tmp_path / f"{stem}.sh"
    wrapper.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{py_file}"\n', encoding="utf-8")
    wrapper.chmod(0o755)
    return wrapper


def test_shadow_mode_keeps_python_authoritative_on_missing_or_failing_binary(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    tmp_path: Path,
) -> None:
    model, datasets, presentation, interaction = _rich_model_and_datasets()
    caplog.set_level(logging.INFO, logger="core.compilers.pbip.rust_engine")

    monkeypatch.setenv(ENGINE_ENV, "python")
    expected = PBIPAdapter(
        datasets=datasets,
        presentation=presentation,
        interaction=interaction,
        display_name="Shadow Check",
    ).build_project(model)

    monkeypatch.setenv(ENGINE_ENV, "shadow")
    monkeypatch.delenv(BINARY_ENV, raising=False)
    adapter = PBIPAdapter(
        datasets=datasets,
        presentation=presentation,
        interaction=interaction,
        display_name="Shadow Check",
    )
    actual_skipped = adapter.build_project(model)
    assert actual_skipped == expected
    assert isinstance(adapter._last_export_outcome, ExportOutcome)
    assert adapter._last_export_outcome.status == "skipped"
    assert adapter._last_export_outcome.reason == "binary_not_configured"
    assert adapter._last_export_outcome.engine == "python"

    failing_bin = _write_exec_script(tmp_path, "fail_bin", "import sys\nsys.exit(3)\n")
    monkeypatch.setenv(BINARY_ENV, str(failing_bin))
    assert configured_binary() == failing_bin
    actual_errored = adapter.build_project(model)
    assert actual_errored == expected
    assert adapter._last_export_outcome is not None
    assert adapter._last_export_outcome.status == "error"
    assert adapter._last_export_outcome.reason == "exit_status"
    assert adapter._last_export_outcome.engine == "python"

    mismatch_bin = _write_exec_script(
        tmp_path,
        "mismatch_bin",
        (
            "import json\n"
            f"print(json.dumps({{'protocol': '{PROTOCOL}', 'status': 'ok', 'project': {{'schema_version': '1.0.0', 'display_name': 'Other', 'origin': 'tableau', 'source_model': 'x', 'files': [], 'approximations': []}}}}))\n"
        ),
    )
    monkeypatch.setenv(BINARY_ENV, str(mismatch_bin))
    actual_mismatch = adapter.build_project(model)
    assert actual_mismatch == expected
    assert adapter._last_export_outcome is not None
    assert adapter._last_export_outcome.status == "mismatch"
    assert adapter._last_export_outcome.differences > 0
    assert adapter._last_export_outcome.engine == "python"


def test_shadow_mode_records_match_with_rust_binary(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
) -> None:
    model, datasets, presentation, interaction = _rich_model_and_datasets()
    monkeypatch.setenv(ENGINE_ENV, "shadow")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    adapter = PBIPAdapter(
        datasets=datasets,
        presentation=presentation,
        interaction=interaction,
        display_name="Shadow Match",
    )
    project = adapter.build_project(model)
    assert adapter._last_export_outcome is not None
    assert adapter._last_export_outcome.mode is ExportEngine.SHADOW
    assert adapter._last_export_outcome.engine == "python"
    assert adapter._last_export_outcome.status == "match"
    assert adapter._last_export_outcome.differences == 0
    assert len(project.files) > 0


def test_rich_corpus_parity_python_vs_rust(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
) -> None:
    model, datasets, presentation, interaction = _rich_model_and_datasets()
    for with_pres in (False, True):
        pres = presentation if with_pres else None
        inter = interaction if with_pres else None
        monkeypatch.setenv(ENGINE_ENV, "python")
        py_proj = PBIPAdapter(
            datasets=datasets,
            origin="tableau",
            presentation=pres,
            interaction=inter,
            display_name="Parity Corpus",
        ).build_project(model)

        monkeypatch.setenv(ENGINE_ENV, "rust")
        monkeypatch.setenv(BINARY_ENV, str(rust_binary))
        rs_adapter = PBIPAdapter(
            datasets=datasets,
            origin="tableau",
            presentation=pres,
            interaction=inter,
            display_name="Parity Corpus",
        )
        rs_proj = rs_adapter.build_project(model)
        assert rs_adapter._last_export_outcome == ExportOutcome(
            ExportEngine.RUST, "rust", "selected"
        )
        _assert_projects_identical(py_proj, rs_proj)


def test_expression_to_dax_parity_across_all_kinds(rust_binary: Path) -> None:
    cases: list[tuple[Expression, str]] = [
        (Expression("literal", value=None, data_type=DataType.STRING), ""),
        (Expression("literal", value=True, data_type=DataType.BOOLEAN), "sales"),
        (Expression("literal", value=-42, data_type=DataType.INTEGER), "sales"),
        (Expression("literal", value=3.0, data_type=DataType.DECIMAL), "sales"),
        (Expression("literal", value='say "hi"', data_type=DataType.STRING), "sales"),
        (Expression("literal", value=float("nan"), data_type=DataType.DECIMAL), "sales"),
        (Expression("field_ref", name="amount", entity="", data_type=DataType.DECIMAL), "Order Lines"),
        (Expression("field_ref", name="x", entity="Other 'Tbl'", data_type=DataType.STRING), "sales"),
        (Expression("parameter_ref", name="Target Ratio", data_type=DataType.DECIMAL), "sales"),
        (Expression("measure_ref", name="Gross Margin", data_type=DataType.DECIMAL), "sales"),
        (Expression("principal", name="username", data_type=DataType.STRING), "sales"),
        (Expression("principal", name="full_name", data_type=DataType.STRING), "sales"),
        (
            Expression(
                "unary",
                op="neg",
                data_type=DataType.DECIMAL,
                children=(Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),),
            ),
            "sales",
        ),
        (
            Expression(
                "unary",
                op="not",
                data_type=DataType.BOOLEAN,
                children=(Expression("field_ref", name="flag", entity="sales", data_type=DataType.BOOLEAN),),
            ),
            "sales",
        ),
        (
            Expression("literal", value=1e-5, data_type=DataType.DECIMAL),
            "sales",
        ),
        (
            Expression(
                "binary",
                op="div",
                data_type=DataType.DECIMAL,
                children=(
                    Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),
                    Expression("field_ref", name="qty", entity="sales", data_type=DataType.INTEGER),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "func",
                name="contains",
                data_type=DataType.BOOLEAN,
                children=(
                    Expression("field_ref", name="city", entity="sales", data_type=DataType.STRING),
                    Expression("literal", value="Bos", data_type=DataType.STRING),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "func",
                name="split",
                data_type=DataType.STRING,
                children=(
                    Expression("field_ref", name="city", entity="sales", data_type=DataType.STRING),
                    Expression("literal", value="-", data_type=DataType.STRING),
                    Expression("literal", value=-1, data_type=DataType.INTEGER),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "func",
                name="date_diff",
                data_type=DataType.INTEGER,
                children=(
                    Expression("literal", value="day", data_type=DataType.STRING),
                    Expression("field_ref", name="d1", entity="sales", data_type=DataType.DATE),
                    Expression("field_ref", name="d2", entity="sales", data_type=DataType.DATE),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "agg",
                name="count_distinct",
                distinct=True,
                data_type=DataType.INTEGER,
                children=(Expression("field_ref", name="order_id", entity="sales", data_type=DataType.STRING),),
            ),
            "sales",
        ),
        (
            Expression(
                "lod",
                name="fixed",
                data_type=DataType.DECIMAL,
                children=(
                    Expression(
                        "agg",
                        name="sum",
                        data_type=DataType.DECIMAL,
                        children=(Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),),
                    ),
                    Expression("field_ref", name="region", entity="sales", data_type=DataType.STRING),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "modify",
                op="exclude_dimensions",
                data_type=DataType.DECIMAL,
                children=(
                    Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),
                    Expression("field_ref", name="city", entity="sales", data_type=DataType.STRING),
                ),
            ),
            "sales",
        ),
        (
            Expression(
                "window",
                name="sum",
                op="running",
                value={"partition": ["region"], "order": ["order_date"]},
                data_type=DataType.DECIMAL,
                children=(Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),),
            ),
            "sales",
        ),
        (
            Expression(
                "window",
                name="size",
                value={"partition": ["region"]},
                data_type=DataType.INTEGER,
            ),
            "sales",
        ),
        (
            Expression(
                "lookup_map",
                name="qty",
                entity="sales",
                value={1: "One", 2: "Two"},
                data_type=DataType.STRING,
            ),
            "sales",
        ),
        (
            Expression(
                "lookup_map",
                name="region",
                value={"A": 10, "B": 20},
                data_type=DataType.INTEGER,
            ),
            "sales",
        ),
        (
            Expression(
                "set_membership",
                name="Region Set",
                entity="region",
                value=("East", "West"),
                data_type=DataType.BOOLEAN,
            ),
            "sales",
        ),
        (
            Expression("opaque", name="dax", value="VAR x = 1\nRETURN x + 2", data_type=DataType.INTEGER),
            "sales",
        ),
    ]
    for expr, default_entity in cases:
        py_dax, py_notes = dax.expression_to_dax(expr, default_entity=default_entity)
        rs_dax, rs_notes = expression_to_dax_with_rust(
            rust_binary, expr, default_entity=default_entity
        )
        assert (rs_dax, rs_notes) == (py_dax, py_notes), f"mismatch for {expr.kind}/{expr.op}/{expr.name}"


def test_rust_subprocess_failure_and_resource_bounds(
    rust_binary: Path,
    tmp_path: Path,
) -> None:
    from core.compilers.pbip.rust_engine import parse_expression_response

    model, datasets, presentation, interaction = _rich_model_and_datasets()

    cli_err_raw = run_bounded([str(rust_binary), "--unexpected-arg"], input_bytes=b"{}")
    with pytest.raises(RustExportFailed, match="unexpected command-line arguments"):
        parse_expression_response(cli_err_raw)

    with pytest.raises(RustExportFailed, match="input_limit"):
        build_project_with_rust(
            rust_binary,
            model=model,
            datasets=datasets,
            origin="tableau",
            presentation=presentation,
            interaction=interaction,
            display_name="Bounded",
            relationship_strategy="auto",
            project_factory=PBIPProject.from_dict,
            max_input_bytes=64,
        )

    with pytest.raises(RustExportFailed, match="output_limit"):
        build_project_with_rust(
            rust_binary,
            model=model,
            datasets=datasets,
            origin="tableau",
            presentation=presentation,
            interaction=interaction,
            display_name="Output Bounded",
            relationship_strategy="auto",
            project_factory=PBIPProject.from_dict,
            max_output_bytes=128,
        )

    deep_expr = Expression("literal", value=1, data_type=DataType.INTEGER)
    for _ in range(55):
        deep_expr = Expression("unary", op="neg", data_type=DataType.INTEGER, children=(deep_expr,))
    with pytest.raises(RustExportFailed, match="bounds"):
        expression_to_dax_with_rust(rust_binary, deep_expr, default_entity="sales")

    bad_exit = tmp_path / "bad_exit.py"
    bad_exit.write_text("import sys\nsys.exit(2)\n", encoding="utf-8")
    with pytest.raises(RustExportFailed, match="exit_status"):
        run_bounded([sys.executable, str(bad_exit)], input_bytes=b"")

    slow_script = tmp_path / "slow.py"
    slow_script.write_text("import time\ntime.sleep(5)\n", encoding="utf-8")
    with pytest.raises(RustExportFailed, match="timeout"):
        run_bounded([sys.executable, str(slow_script)], timeout_seconds=0.15, input_bytes=b"")

    noisy_script = tmp_path / "noisy.py"
    noisy_script.write_text("import sys\nsys.stdout.write('x' * 4096)\n", encoding="utf-8")
    with pytest.raises(RustExportFailed, match="output_limit"):
        run_bounded([sys.executable, str(noisy_script)], max_output_bytes=256, input_bytes=b"")

    malformed_bin = _write_exec_script(tmp_path, "malformed_bin", "print('not-json')\n")
    with pytest.raises(RustExportFailed, match="malformed_output"):
        expression_to_dax_with_rust(
            malformed_bin,
            Expression("literal", value=1, data_type=DataType.INTEGER),
        )

    wrong_proto_bin = _write_exec_script(
        tmp_path,
        "wrong_proto_bin",
        "import json\nprint(json.dumps({'protocol': 'other', 'status': 'ok', 'dax': '1', 'notes': []}))\n",
    )
    with pytest.raises(RustExportFailed, match="protocol"):
        expression_to_dax_with_rust(
            wrong_proto_bin,
            Expression("literal", value=1, data_type=DataType.INTEGER),
        )


def test_rust_domain_validation_errors_match_python(rust_env: Path) -> None:
    model_unknown = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="bad_col",
        entities=[Entity(name="t", fields=[Field("u", DataType.UNKNOWN)])],
    )
    ds_unknown = {"t": Dataset(name="t", columns=("u",), rows=({"u": None},))}
    with pytest.raises(ValueError, match="unknown"):
        PBIPAdapter(datasets=ds_unknown).build_project(model_unknown)

    model_missing_ds = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="missing_ds",
        entities=[Entity(name="t", fields=[Field("a", DataType.STRING)])],
    )
    with pytest.raises(ValueError, match="dataset"):
        PBIPAdapter(datasets={}).build_project(model_missing_ds)

    import json

    from core.compilers.pbip.rust_engine import parse_expression_response

    sql_payload = json.dumps(
        {
            "protocol": "dataviz.pbip_export.v1",
            "operation": "expression_to_dax",
            "expression": {
                "kind": "opaque",
                "value": "SELECT * FROM sales",
                "data_type": "string",
                "name": "dax",
                "entity": "",
                "op": "",
                "distinct": False,
                "children": [],
            },
            "default_entity": "sales",
        }
    ).encode("utf-8")
    raw_sql_reply = run_bounded([str(rust_env)], input_bytes=sql_payload)
    with pytest.raises(ValueError, match="SQL/Python"):
        parse_expression_response(raw_sql_reply)


def test_end_to_end_public_demo_migration_in_rust_mode(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
    tmp_path: Path,
) -> None:
    demo = _REPO_ROOT / "Demos" / "migration_showcase" / "RetailOperations.twb"
    if not demo.is_file():
        pytest.skip("public demo RetailOperations.twb unavailable")

    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    monkeypatch.setenv(ENGINE_ENV, "python")
    py_res = migrate_tableau_to_pbip(demo, tmp_path / "py_out")

    monkeypatch.setenv(ENGINE_ENV, "rust")
    rs_res = migrate_tableau_to_pbip(demo, tmp_path / "rs_out")

    _assert_projects_identical(py_res.pbip_project, rs_res.pbip_project)
    pbip_files = list((tmp_path / "rs_out").glob("*.pbip"))
    assert len(pbip_files) == 1


def test_large_integer_dax_and_numeric_parity_regressions(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
) -> None:
    import json

    from core.compilers.pbip.rust_engine import parse_expression_response

    monkeypatch.setenv("DATAVIZ_PBIP_TMDL_MODE", "python")
    large_cases = [
        (Expression("literal", value=2**64 + 1, data_type=DataType.DECIMAL), "sales"),
        (Expression("literal", value=-(2**64 + 1), data_type=DataType.INTEGER), "sales"),
        (Expression("literal", value=10**60 + 1, data_type=DataType.DECIMAL), "sales"),
        (Expression("literal", value=-0.0, data_type=DataType.DECIMAL), "sales"),
        (
            Expression(
                "lookup_map",
                name="qty",
                entity="sales",
                value={2**64 + 1: 10**60 + 1, -(2**64 + 1): 3.0},
                data_type=DataType.DECIMAL,
            ),
            "sales",
        ),
        (
            Expression(
                "set_membership",
                name="LargeSet",
                entity="qty",
                value=(2**64 + 1, 2**64 + 2, -(2**64 + 1)),
                data_type=DataType.BOOLEAN,
            ),
            "sales",
        ),
        (
            Expression(
                "window",
                name="lookup",
                data_type=DataType.DECIMAL,
                children=(
                    Expression("field_ref", name="amount", entity="sales", data_type=DataType.DECIMAL),
                    Expression("literal", value=0.0, data_type=DataType.DECIMAL),
                ),
            ),
            "sales",
        ),
    ]
    for expr, default_entity in large_cases:
        py_dax, py_notes = dax.expression_to_dax(expr, default_entity=default_entity)
        rs_dax, rs_notes = expression_to_dax_with_rust(
            rust_binary, expr, default_entity=default_entity
        )
        assert (rs_dax, rs_notes) == (py_dax, py_notes)

    overflow_req = (
        f'{{"protocol":"{PROTOCOL}","operation":"expression_to_dax",'
        f'"expression":{{"kind":"literal","value":1e500,"data_type":"decimal"}}}}'
    ).encode()
    overflow_raw = run_bounded([str(rust_binary)], input_bytes=overflow_req)
    with pytest.raises((ValueError, RustExportFailed)):
        parse_expression_response(overflow_raw)

    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="numeric_parity",
        entities=[
            Entity(
                name="facts",
                fields=[
                    Field("id", DataType.INTEGER, is_key=True, source_column="id"),
                    Field("amt", DataType.DECIMAL, source_column="amt"),
                    Field(
                        "big_calc",
                        DataType.DECIMAL,
                        expression=Expression("literal", value=2**64 + 1, data_type=DataType.DECIMAL),
                    ),
                    Field(
                        "eq_adj_big",
                        DataType.STRING,
                        expression=Expression(
                            "conditional",
                            data_type=DataType.STRING,
                            children=(
                                Expression(
                                    "binary",
                                    op="eq",
                                    data_type=DataType.BOOLEAN,
                                    children=(
                                        Expression("field_ref", name="id", entity="facts", data_type=DataType.INTEGER),
                                        Expression("literal", value=2**64 + 2, data_type=DataType.INTEGER),
                                    ),
                                ),
                                Expression("literal", value="A", data_type=DataType.STRING),
                                Expression("literal", value="a", data_type=DataType.STRING),
                            ),
                        ),
                    ),
                    Field(
                        "eq_53_float",
                        DataType.STRING,
                        expression=Expression(
                            "conditional",
                            data_type=DataType.STRING,
                            children=(
                                Expression(
                                    "binary",
                                    op="eq",
                                    data_type=DataType.BOOLEAN,
                                    children=(
                                        Expression("field_ref", name="id", entity="facts", data_type=DataType.INTEGER),
                                        Expression("literal", value=float(2**53), data_type=DataType.DECIMAL),
                                    ),
                                ),
                                Expression("literal", value="B", data_type=DataType.STRING),
                                Expression("literal", value="b", data_type=DataType.STRING),
                            ),
                        ),
                    ),
                    Field(
                        "eq_64_float",
                        DataType.STRING,
                        expression=Expression(
                            "conditional",
                            data_type=DataType.STRING,
                            children=(
                                Expression(
                                    "binary",
                                    op="eq",
                                    data_type=DataType.BOOLEAN,
                                    children=(
                                        Expression("field_ref", name="id", entity="facts", data_type=DataType.INTEGER),
                                        Expression("literal", value=float(2**64), data_type=DataType.DECIMAL),
                                    ),
                                ),
                                Expression("literal", value="C", data_type=DataType.STRING),
                                Expression("literal", value="c", data_type=DataType.STRING),
                            ),
                        ),
                    ),
                    Field(
                        "eq_nan_param",
                        DataType.STRING,
                        expression=Expression(
                            "conditional",
                            data_type=DataType.STRING,
                            children=(
                                Expression(
                                    "binary",
                                    op="eq",
                                    data_type=DataType.BOOLEAN,
                                    children=(
                                        Expression("parameter_ref", name="NanParam", data_type=DataType.DECIMAL),
                                        Expression("literal", value=float("nan"), data_type=DataType.DECIMAL),
                                    ),
                                ),
                                Expression("literal", value="N", data_type=DataType.STRING),
                                Expression("literal", value="n", data_type=DataType.STRING),
                            ),
                        ),
                    ),
                ],
            )
        ],
        parameters=[
            Parameter(
                name="BigIntParam",
                data_type=DataType.INTEGER,
                default_value=2**64 + 1,
                allowed_values=[2**64 + 1, 2**64 + 2, -(2**64 + 1)],
            ),
            Parameter(
                name="NanParam",
                data_type=DataType.DECIMAL,
                default_value=float("nan"),
                allowed_values=[1.0, float("nan")],
            ),
        ],
        filters=[
            Filter(
                name="flt_big_gt",
                target=Expression("field_ref", name="id", entity="facts", data_type=DataType.INTEGER),
                operator="gt",
                values=[2**64 + 1],
                applies_to=["report"],
            ),
            Filter(
                name="flt_neg_big_in",
                target=Expression("field_ref", name="id", entity="facts", data_type=DataType.INTEGER),
                operator="in",
                values=[-(2**64 + 1), 10**60 + 1],
                applies_to=["report"],
            ),
            Filter(
                name="flt_nan",
                target=Expression("field_ref", name="amt", entity="facts", data_type=DataType.DECIMAL),
                operator="eq",
                values=[float("nan")],
                applies_to=["report"],
            ),
        ],
    )
    datasets = {
        "facts": Dataset.from_records(
            "facts",
            [
                {"id": 2**64 + 1, "amt": 3.0},
                {"id": 2**64 + 2, "amt": -0.0},
                {"id": 2**53 + 1, "amt": 1e-5},
                {"id": 2**53, "amt": 1e20},
                {"id": 2**64, "amt": 2.5},
                {"id": -(2**64 + 1), "amt": 10.0},
            ],
        )
    }
    presentation = PresentationIR(
        schema_version=PRES_SCHEMA_VERSION,
        doc_id="num-doc",
        pages=(
            PagePresentation(
                page_id="p1",
                name="Numeric",
                visuals=(
                    VisualPresentation(
                        visual_id="v1",
                        intent=VisualIntentKind.TABLE,
                        geometry=VisualGeometry(x=0, y=0, width=400, height=300),
                        bindings=(
                            DataBinding("b1", "eq_adj_big", FieldRole.ROW),
                            DataBinding("b2", "eq_53_float", FieldRole.ROW),
                            DataBinding("b3", "eq_64_float", FieldRole.ROW),
                            DataBinding("b4", "eq_nan_param", FieldRole.ROW),
                        ),
                    ),
                ),
            ),
        ),
    )
    interaction = InteractionIR(
        schema_version=INTERACTION_SCHEMA_VERSION,
        global_filters=(
            FilterCondition(
                filter_id="gf1",
                name="BigGt",
                target_field="id",
                operator=FilterOperator.GREATER_THAN,
                values=(2**64 + 1,),
                scope=FilterScope.WORKBOOK,
            ),
            FilterCondition(
                filter_id="gf_nan",
                name="NanEq",
                target_field="amt",
                operator=FilterOperator.EQUALS,
                values=(float("nan"),),
                scope=FilterScope.WORKBOOK,
            ),
        ),
    )

    monkeypatch.setenv(ENGINE_ENV, "python")
    py_proj = PBIPAdapter(
        datasets=datasets,
        origin="tableau",
        presentation=presentation,
        interaction=interaction,
        display_name="Numeric Parity",
    ).build_project(model)

    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    rs_proj = PBIPAdapter(
        datasets=datasets,
        origin="tableau",
        presentation=presentation,
        interaction=interaction,
        display_name="Numeric Parity",
    ).build_project(model)

    _assert_projects_identical(py_proj, rs_proj)
    assert any(
        f.relative_path.endswith("definition/tables/facts.tmdl")
        and "18446744073709551617" in f.content
        for f in rs_proj.files
    )
    report_file = next(
        f for f in rs_proj.files if f.relative_path.endswith("definition/report.json")
    )
    report_json = json.dumps(json.loads(report_file.content), sort_keys=True)
    assert "18446744073709551617L" in report_json
    assert "-18446744073709551617L" in report_json


def test_full_unicode_casefold_parity_regressions(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
) -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="synthetic",
        entities=[
            Entity(
                name="facts",
                fields=[Field("label", DataType.STRING)],
            )
        ],
        filters=[
            Filter(
                name="flt_unicode_scope",
                target=Expression("field_ref", name="label", entity="facts", data_type=DataType.STRING),
                operator="eq",
                values=["a"],
                applies_to=["page:\ufb13"],
            )
        ],
    )
    datasets = {
        "facts": Dataset.from_records(
            "facts",
            [
                {"label": "\ufb13"},
                {"label": "\u0574\u0576"},
                {"label": "\u0574\u0576\u200b"},
                {"label": "\u1fb2"},
                {"label": "\u1f70\u03b9"},
                {"label": "\u0130"},
                {"label": "i\u0307"},
            ],
        )
    }
    presentation = PresentationIR(
        schema_version=PRES_SCHEMA_VERSION,
        doc_id="synthetic",
        pages=(
            PagePresentation(
                page_id="p1",
                name="\u0574\u0576",
                visuals=(
                    VisualPresentation(
                        visual_id="v1",
                        intent=VisualIntentKind.TABLE,
                        geometry=VisualGeometry(x=0, y=0, width=400, height=300),
                        bindings=(
                            DataBinding(
                                binding_id="b1",
                                field_name="label",
                                role=FieldRole.ROW,
                            ),
                        ),
                    ),
                ),
            ),
        ),
    )

    monkeypatch.setenv(ENGINE_ENV, "python")
    py_proj = PBIPAdapter(
        datasets=datasets,
        origin="tableau",
        presentation=presentation,
    ).build_project(model)

    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    rs_proj = PBIPAdapter(
        datasets=datasets,
        origin="tableau",
        presentation=presentation,
    ).build_project(model)

    _assert_projects_identical(py_proj, rs_proj)


def test_multiblock_uuid5_and_bounded_bridge_guards(
    monkeypatch: pytest.MonkeyPatch,
    rust_binary: Path,
    tmp_path: Path,
) -> None:
    import json
    import uuid

    from core.compilers.pbip.rust_engine import (
        encode_expression_request,
        parse_build_response,
        parse_expression_response,
    )

    long_name = "A" * 100
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="uuid5_check",
        entities=[Entity(name="facts", fields=[Field("x", DataType.INTEGER)])],
    )
    datasets = {"facts": Dataset.from_records("facts", [{"x": 1}])}

    monkeypatch.setenv(ENGINE_ENV, "python")
    py_proj = PBIPAdapter(datasets=datasets, display_name=long_name).build_project(model)

    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    rs_proj = PBIPAdapter(datasets=datasets, display_name=long_name).build_project(model)

    _assert_projects_identical(py_proj, rs_proj)
    platform = next(f for f in rs_proj.files if f.relative_path.endswith(".Report/.platform"))
    logical_id = json.loads(platform.content)["config"]["logicalId"]
    assert logical_id == str(uuid.uuid5(uuid.NAMESPACE_URL, f"bi-bridge:{long_name}.Report"))

    dag = Expression("literal", value=1, data_type=DataType.INTEGER)
    for _ in range(18):
        dag = Expression("binary", op="add", data_type=DataType.INTEGER, children=(dag, dag))
    with pytest.raises(RustExportFailed, match="bounds"):
        encode_expression_request(dag)

    nan_out = _write_exec_script(
        tmp_path,
        "nan_out",
        f'print(\'{{"protocol":"{PROTOCOL}","status":"ok","dax":NaN,"notes":[]}}\')\n',
    )
    with pytest.raises(RustExportFailed, match="malformed_output"):
        expression_to_dax_with_rust(
            nan_out,
            Expression("literal", value=1, data_type=DataType.INTEGER),
        )

    dup_key_raw = (
        f'{{"protocol":"{PROTOCOL}","status":"ok","status":"error","dax":"1","notes":[]}}'
    ).encode()
    with pytest.raises(RustExportFailed, match="malformed_output"):
        parse_expression_response(dup_key_raw)

    dup_build_raw = (
        f'{{"protocol":"{PROTOCOL}","status":"ok","project":{{"schema_version":"1.0.0",'
        f'"display_name":"A","display_name":"B","origin":"tableau","source_model":"m",'
        f'"files":[],"approximations":[]}}}}'
    ).encode()
    with pytest.raises(RustExportFailed, match="malformed_output"):
        parse_build_response(dup_build_raw, PBIPProject.from_dict)


_DATE_PART_RELATIONSHIPS_TMDL = (
    "relationship 'r_region'\n"
    "\tfromColumn: Sales.Region\n"
    "\ttoColumn: Region.Key\n"
    "\n"
    "relationship 'r_date'\n"
    "\tjoinOnDateBehavior: datePartOnly\n"
    "\tfromColumn: Sales.'Order Date'\n"
    "\ttoColumn: Calendar.Date\n"
    "\n"
    "relationship 'r_date_inactive'\n"
    "\tcrossFilteringBehavior: bothDirections\n"
    "\tisActive: false\n"
    "\tjoinOnDateBehavior: datePartOnly\n"
    "\tfromColumn: Sales.'Order Date'\n"
    "\ttoColumn: Calendar.Date\n"
)


def _date_part_model_and_datasets() -> tuple[SemanticModel, dict[str, Dataset]]:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="date_part_roundtrip",
        entities=[
            Entity(
                name="Sales",
                fields=[
                    Field("Order Date", DataType.DATETIME, source_column="Order Date"),
                    Field("Region", DataType.STRING, source_column="Region"),
                ],
            ),
            Entity(name="Calendar", fields=[Field("Date", DataType.DATE, source_column="Date")]),
            Entity(name="Region", fields=[Field("Key", DataType.STRING, source_column="Key")]),
        ],
        relationships=[
            Relationship(
                name="r_region",
                from_entity="Sales",
                from_fields=["Region"],
                to_entity="Region",
                to_fields=["Key"],
            ),
            Relationship(
                name="r_date",
                from_entity="Sales",
                from_fields=["Order Date"],
                to_entity="Calendar",
                to_fields=["Date"],
                join_key_mode="date_part",
            ),
            Relationship(
                name="r_date_inactive",
                from_entity="Sales",
                from_fields=["Order Date"],
                to_entity="Calendar",
                to_fields=["Date"],
                cross_filter="both",
                active=False,
                join_key_mode="date_part",
            ),
        ],
    )
    datasets = {
        "Sales": Dataset.from_records(
            "Sales", [{"Order Date": datetime(2024, 2, 10, 15, 30), "Region": "N"}]
        ),
        "Calendar": Dataset.from_records("Calendar", [{"Date": date(2024, 2, 10)}]),
        "Region": Dataset.from_records("Region", [{"Key": "N"}]),
    }
    return model, datasets


def _relationships_tmdl(project: PBIPProject) -> str:
    matches = [
        file.content
        for file in project.files
        if file.relative_path.endswith("/definition/relationships.tmdl")
    ]
    assert len(matches) == 1
    return matches[0]


def _importer_binary() -> Path:
    configured = os.environ.get(powerbi_import_engine.BINARY_ENV, "").strip()
    binary = Path(configured) if configured else workspace_binary("import")
    if not binary.is_file():
        pytest.skip("real Rust Power BI importer binary is not built")
    return binary.resolve()


def test_date_part_relationships_export_with_parity(
    monkeypatch: pytest.MonkeyPatch, rust_binary: Path
) -> None:
    model, datasets = _date_part_model_and_datasets()
    monkeypatch.setenv(ENGINE_ENV, "python")
    py_proj = PBIPAdapter(datasets=datasets, display_name="Date Part").build_project(model)
    assert _relationships_tmdl(py_proj) == _DATE_PART_RELATIONSHIPS_TMDL

    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    rs_adapter = PBIPAdapter(datasets=datasets, display_name="Date Part")
    rs_proj = rs_adapter.build_project(model)
    assert rs_adapter._last_export_outcome == ExportOutcome(ExportEngine.RUST, "rust", "selected")
    assert _relationships_tmdl(rs_proj) == _DATE_PART_RELATIONSHIPS_TMDL
    _assert_projects_identical(py_proj, rs_proj)


@pytest.mark.parametrize("export_engine", ["python", "rust"])
@pytest.mark.parametrize("import_engine", ["python", "rust"])
def test_date_part_relationships_round_trip_through_powerbi_importer(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    rust_binary: Path,
    export_engine: str,
    import_engine: str,
) -> None:
    model, datasets = _date_part_model_and_datasets()
    monkeypatch.setenv(ENGINE_ENV, export_engine)
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    project = PBIPAdapter(datasets=datasets, display_name="Date Part").build_project(model)
    root = tmp_path / "project"
    for file in project.files:
        target = root / file.relative_path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(file.content, encoding="utf-8", newline="")

    monkeypatch.setenv(powerbi_import_engine.ENGINE_ENV, import_engine)
    if import_engine == "rust":
        monkeypatch.setenv(powerbi_import_engine.BINARY_ENV, str(_importer_binary()))
    document, outcome = import_powerbi_with_outcome(root, workspace_root=tmp_path)
    assert (outcome.engine, outcome.status) == (import_engine, "selected")

    imported = compile_powerbi_render_plan(document).semantic_model.relationships
    assert {
        rel.name: (
            rel.from_entity,
            rel.from_fields,
            rel.to_entity,
            rel.to_fields,
            rel.cross_filter,
            rel.active,
            rel.join_key_mode,
        )
        for rel in imported
    } == {
        "r_region": ("Sales", ["Region"], "Region", ["Key"], "single", True, "exact"),
        "r_date": ("Sales", ["Order Date"], "Calendar", ["Date"], "single", True, "date_part"),
        "r_date_inactive": (
            "Sales",
            ["Order Date"],
            "Calendar",
            ["Date"],
            "both",
            False,
            "date_part",
        ),
    }


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_unknown_join_key_mode_fails_closed_on_export(
    monkeypatch: pytest.MonkeyPatch, rust_binary: Path, engine: str
) -> None:
    model, datasets = _date_part_model_and_datasets()
    object.__setattr__(model.relationships[1], "join_key_mode", "dateAndTime")
    monkeypatch.setenv(ENGINE_ENV, engine)
    monkeypatch.setenv(BINARY_ENV, str(rust_binary))
    adapter = PBIPAdapter(datasets=datasets, display_name="Date Part")
    if engine == "python":
        with pytest.raises(ValueError, match="unsupported join_key_mode 'dateAndTime'"):
            adapter.build_project(model)
    else:
        with pytest.raises(RustExportFailed) as exc:
            adapter.build_project(model)
        assert exc.value.code == "invalid_input"
        assert "unknown variant `dateAndTime`" in exc.value.detail
