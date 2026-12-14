from __future__ import annotations

import copy
import zipfile
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core.contracts.dataset import Dataset
from core.importers.powerbi import PowerBIImporter, import_powerbi, pbip_cache
from core.importers.powerbi.pbip_cache import hydrate_pbip_model_cache, m_layout
from core.importers.powerbi.pbix_model import PbixModelError
from core.materialize_powerbi import HydrationLimits, PowerBIHydration, SourceStatus
from tests.importers.test_powerbi_source_ast import _build_pbip_project

CACHE = b"abf-backup-bytes"
MODEL = {
    "tables": [
        {
            "name": "Sales",
            "columns": [
                {"name": "Amount", "dataType": "double", "sourceColumn": "Amount"},
                {"name": "OrderDate", "dataType": "dateTime", "sourceColumn": "OrderDate"},
                {"name": "CustomerKey", "dataType": "int64", "sourceColumn": "CustomerKey"},
            ],
            "partitions": [
                {
                    "source": {
                        "type": "m",
                        "expression": "let Source = #table(type table [Amount], {{}}) in Source",
                    }
                }
            ],
        },
        {"name": "Customer", "columns": [], "partitions": []},
    ]
}
ROWS = (
    {"Amount": 2.5, "OrderDate": "2024-01-01T10:30:00", "CustomerKey": 7},
    {"Amount": None, "OrderDate": None, "CustomerKey": 8},
)


def _project(tmp_path: Path) -> tuple[Path, Any]:
    root = _build_pbip_project(tmp_path)
    cache = root / "Sales.SemanticModel" / ".pbi" / "cache.abf"
    cache.parent.mkdir()
    cache.write_bytes(CACHE)
    return root, import_powerbi(root)


def _pending() -> PowerBIHydration:
    return PowerBIHydration(
        {},
        {
            "Sales": SourceStatus("data_unavailable", "m_unsupported", partitions=1),
            "Customer": SourceStatus("data_unavailable", "partition_source_unsupported"),
        },
        "decoder",
    )


def _decoder(monkeypatch: pytest.MonkeyPatch, model: dict[str, Any] | None = None) -> list[int]:
    calls: list[int] = []

    def decode(path: Path, limits: HydrationLimits) -> tuple[dict[str, Any], Any]:
        with zipfile.ZipFile(path) as archive:
            assert archive.namelist() == ["DataModel"]
            assert archive.read("DataModel") == CACHE
        calls.append(limits.max_rows)
        return copy.deepcopy(model or MODEL), SimpleNamespace(
            datasets={"Sales": Dataset("Sales", ("Amount", "OrderDate", "CustomerKey"), ROWS)}
        )

    monkeypatch.setattr(pbip_cache, "decode_pbix_model", decode)
    return calls


def test_cache_path_is_resolved_only_inside_the_semantic_model(tmp_path: Path) -> None:
    root, _ = _project(tmp_path)
    assert (
        PowerBIImporter(root).pbip_model_cache()
        == (root / "Sales.SemanticModel" / ".pbi" / "cache.abf").resolve()
    )
    (root / "Sales.SemanticModel" / ".pbi" / "cache.abf").unlink()
    assert PowerBIImporter(root).pbip_model_cache() is None


def test_matching_cache_tables_materialize_with_provenance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, ast = _project(tmp_path)
    calls = _decoder(monkeypatch)
    cache = PowerBIImporter(root).pbip_model_cache()
    result = hydrate_pbip_model_cache(ast, cache, _pending(), HydrationLimits(max_rows=10))
    assert calls == [10]
    assert result.datasets["Sales"].rows == ROWS
    assert result.sources["Sales"] == SourceStatus(
        "materialized", "pbip_model_cache", rows=2, partitions=1
    )
    assert result.sources["Customer"] == _pending().sources["Customer"]
    assert result.decoder_sha256 == "decoder"


@pytest.mark.parametrize(
    "change",
    [
        lambda model: model["tables"][0]["partitions"][0]["source"].update(
            expression='let Source = #table(type table [Amount], {{"a  b"}}) in Source'
        ),
        lambda model: model["tables"][0]["columns"][0].update(dataType="int64"),
        lambda model: model["tables"][0]["columns"][2].update(sourceColumn="Key"),
        lambda model: model["tables"][0]["columns"].pop(),
        lambda model: model["tables"][0]["partitions"].append(
            {"source": {"type": "m", "expression": "Other"}}
        ),
    ],
)
def test_stale_or_divergent_cache_definitions_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: Any
) -> None:
    root, ast = _project(tmp_path)
    model = copy.deepcopy(MODEL)
    change(model)
    _decoder(monkeypatch, model)
    pending = _pending()
    result = hydrate_pbip_model_cache(ast, PowerBIImporter(root).pbip_model_cache(), pending)
    assert result.sources == pending.sources and result.datasets == {}


def test_cache_never_overrides_decoded_tables_or_budgets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, ast = _project(tmp_path)
    cache = PowerBIImporter(root).pbip_model_cache()
    calls = _decoder(monkeypatch)
    decoded = PowerBIHydration(
        {"Sales": Dataset("Sales", ("Amount",), ({"Amount": 1.0},))},
        {"Sales": SourceStatus("materialized", rows=1, partitions=1)},
        "decoder",
    )
    assert hydrate_pbip_model_cache(ast, cache, decoded) is decoded
    assert hydrate_pbip_model_cache(ast, None, _pending()).datasets == {}
    assert calls == []
    pending = _pending()
    assert hydrate_pbip_model_cache(ast, cache, pending, HydrationLimits(max_cells=5)) is pending

    def reject(path: Path, limits: HydrationLimits) -> Any:
        raise PbixModelError("pbix_model_budget", "max_rows")

    monkeypatch.setattr(pbip_cache, "decode_pbix_model", reject)
    assert hydrate_pbip_model_cache(ast, cache, pending) is pending


def test_m_layout_ignores_layout_whitespace_but_not_text_literals() -> None:
    assert m_layout('let\n\tA = "x  y",\n  B = A\nin\n\tB') == 'let A = "x  y", B = A in B'
    assert m_layout('"a ""q""  b"   c') == '"a ""q""  b" c'
    assert m_layout('"a  b"') != m_layout('"a b"')
