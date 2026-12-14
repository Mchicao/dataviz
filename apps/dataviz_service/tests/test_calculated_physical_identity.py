from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict
from threading import Barrier
from types import SimpleNamespace

import pytest

from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor, UnsupportedQueryError
from apps.dataviz_service.runtime.executor import QueryExecutor, UnknownFieldError
from apps.dataviz_service.runtime.rust_compiler import (
    RustCompilerConfig,
    RustCompilerUnsupported,
    compiler_request,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.compilers.pbip.adapter import _CASE_UNSUPPORTED, _case_expression_value
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)
from core.contracts.source_ast import NodeKind, SourceNode
from core.materialize_powerbi import DecodedTable, SourceUnavailable, _bind_dataset


def model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Synthetic",
        entities=[
            Entity(
                name="Facts",
                fields=[
                    Field(name="Units", data_type=DataType.INTEGER),
                    Field(
                        name="Score",
                        data_type=DataType.INTEGER,
                        expression=Expression(kind="literal", value=7, data_type=DataType.INTEGER),
                    ),
                ],
            ),
            Entity(name="Other", fields=[Field(name="Units", data_type=DataType.INTEGER)]),
        ],
        metrics=[
            Metric(
                name="Total",
                entity="Facts",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", entity="Facts", name="Score"),),
                ),
            )
        ],
    )


def query(source: str = "Facts", *, aggregate: bool = False) -> QuerySpec:
    expression = (
        Expression(kind="measure_ref", name="Total")
        if aggregate
        else Expression(kind="field_ref", name="Score")
    )
    return QuerySpec(from_datasource=source, select=[SelectItem(expression, alias="result")])


@pytest.mark.parametrize("aggregate,expected", [(False, [7, 7]), (True, [14])])
def test_calculation_precedes_physical_shadow(aggregate, expected) -> None:
    data = Dataset.from_records("Facts", [{"Units": 1, "Score": 100}, {"Units": 2, "Score": 200}])
    result = QueryExecutor(model()).execute(query(aggregate=aggregate), data)
    assert [row["result"] for row in result.rows] == expected


def test_calculation_cannot_escape_its_entity() -> None:
    executor = QueryExecutor(model())
    data = Dataset.from_records("Other", [{"Units": 1}])
    with pytest.raises(UnknownFieldError):
        executor.execute(query("Other"), data)
    facts = Dataset.from_records("Facts", [{"Units": 1, "Score": 100}])
    assert executor.execute(query(), facts).rows[0]["result"] == 7
    with pytest.raises(UnknownFieldError):
        executor.execute(query("Other"), data)


def test_shared_executor_keeps_concurrent_entity_scopes_separate(monkeypatch) -> None:
    executor = QueryExecutor(model())
    ready = Barrier(2)
    original = QueryExecutor._validate

    def validate(self, request, dataset):
        ready.wait(timeout=5)
        return original(self, request, dataset)

    monkeypatch.setattr(QueryExecutor, "_validate", validate)
    facts = Dataset.from_records("Facts", [{"Units": 1, "Score": 100}])
    other = Dataset.from_records("Other", [{"Units": 1}])
    with ThreadPoolExecutor(max_workers=2) as pool:
        accepted = pool.submit(executor.execute, query(), facts)
        denied = pool.submit(executor.execute, query("Other"), other)
        assert accepted.result().rows[0]["result"] == 7
        with pytest.raises(UnknownFieldError):
            denied.result()


def test_export_case_helpers_evaluate_calculated_dependencies_before_shadow_values() -> None:
    reference = Expression(kind="field_ref", entity="Facts", name="Score")
    calculated = {"Score": Expression(kind="literal", value="computed")}
    assert (
        _case_expression_value(reference, {"Score": "shadow"}, {}, calculated, "Facts")
        == "computed"
    )
    cyclic = {"Score": reference}
    assert (
        _case_expression_value(reference, {"Score": "shadow"}, {}, cyclic, "Facts")
        is _CASE_UNSUPPORTED
    )
    assert (
        _case_expression_value(reference, {"Score": "shadow"}, {}, calculated, "Other")
        is _CASE_UNSUPPORTED
    )


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
@pytest.mark.parametrize("aggregate", [False, True])
def test_snapshot_refuses_calculation_before_download(tmp_path, mode, aggregate) -> None:
    data = Dataset.from_records("Facts", [{"Units": 1, "Score": 100}])
    storage = DatasetSnapshotStorage(
        InMemoryObjectBackend(), staging_directory=tmp_path / "staging"
    )
    prepared = storage.prepare("tenant", "Facts", data)

    def forbidden(*_args, **_kwargs):
        pytest.fail("A calculated query must be refused before download")

    storage.backend.download_to = forbidden
    executor = DuckDBQueryExecutor(
        compiler=RustCompilerConfig(mode=mode), work_dir=tmp_path / "worker"
    )
    with pytest.raises(UnsupportedQueryError):
        executor.execute_snapshot(
            tenant_id="tenant",
            version_id="version",
            query=query(aggregate=aggregate),
            model=model(),
            principal=None,
            rls_roles=frozenset(),
            storage=storage,
            manifest=asdict(prepared.manifest),
            dataset_name="Facts",
        )


def test_rust_request_refuses_calculated_metric_dependencies() -> None:
    fields = {name: SimpleNamespace(physical_type="int64") for name in ("Units", "Score")}
    with pytest.raises(RustCompilerUnsupported):
        compiler_request(query(aggregate=True), model(), fields, "Facts")


@pytest.mark.parametrize("physical", ["Score", "score"])
def test_hydration_refuses_calculated_name_collision(physical: str) -> None:
    table = SourceNode(
        node_id="table",
        kind=NodeKind.DATASOURCE,
        origin_tag="table",
        name="Facts",
        children=(
            SourceNode(
                node_id="physical",
                kind=NodeKind.FIELD,
                origin_tag="column",
                name="Units",
                attributes={"source_column": physical, "tmdl_data_type": "int64"},
            ),
            SourceNode(
                node_id="calculated",
                kind=NodeKind.CALCULATION,
                origin_tag="calculated_column",
                name="Score",
                attributes={"expression": "7", "tmdl_data_type": "int64"},
            ),
        ),
    )
    with pytest.raises(SourceUnavailable, match="field_identity_conflict"):
        _bind_dataset(table, DecodedTable(columns=(physical,), types=("int64",), rows=((100,),)))
