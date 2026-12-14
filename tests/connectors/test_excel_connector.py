
from __future__ import annotations

import datetime as dt

import pytest
from openpyxl import Workbook

from apps.dataviz_service.runtime.connectors.local import CancelToken, ConnectorLimits
from core.connectors import EXCEL_CAPABILITY_CONTRACT, ExcelConnectorError, LocalExcelConnector
from core.contracts.connector import AuthKind, ConnectorCapabilityContract


def _make_wb(path, rows: list[tuple], *, headers: list[str] | None = None) -> None:
    wb = Workbook()
    ws = wb.active
    ws.title = "Data"
    if headers is not None:
        ws.append(headers)
    for row in rows:
        ws.append(row)
    wb.save(path)


def _connector(tmp_path, name: str = "sample.xlsx", **kwargs) -> LocalExcelConnector:
    return LocalExcelConnector(tmp_path, name, **kwargs)


def test_capability_contract_is_truthful() -> None:
    contract = EXCEL_CAPABILITY_CONTRACT
    assert contract.implementation.name == "SUPPORTED"
    assert contract.auth.kinds == (AuthKind.NONE,)
    assert contract.requires_network is False
    assert contract.schema_discovery.name == "FULL"
    assert contract.limits.row_limit is True and contract.limits.time_limit is True
    assert contract.supported_types
    restored = ConnectorCapabilityContract.from_dict(contract.to_dict())
    assert restored.to_dict() == contract.to_dict()


def test_materialize_basic_types(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(
        path,
        [("North", 12.5, dt.date(2026, 3, 1)), ("South", 7, None)],
        headers=["region", "amount", "day"],
    )
    result = _connector(tmp_path).materialize(name="sample")
    assert result.dataset.columns == ("region", "amount", "day")
    assert result.dataset.rows == (
        {"region": "North", "amount": 12.5, "day": dt.datetime(2026, 3, 1)},
        {"region": "South", "amount": 7.0, "day": None},
    )
    assert result.rows_emitted == 2
    assert result.stopped_reason == "complete"


def test_deterministic_materialization(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [("a", 1), ("b", 2)], headers=["label", "value"])
    first = _connector(tmp_path).materialize(name="sample")
    second = _connector(tmp_path).materialize(name="sample")
    assert first.dataset.columns == second.dataset.columns
    assert first.dataset.rows == second.dataset.rows


def test_path_sandbox_escapes_fail_closed(tmp_path) -> None:
    with pytest.raises(ExcelConnectorError):
        _connector(tmp_path, str(tmp_path.parent / "outside.xlsx"))
    with pytest.raises(ExcelConnectorError):
        _connector(tmp_path, "../outside.xlsx")


def test_legacy_and_macro_extensions_refused(tmp_path) -> None:
    (tmp_path / "legacy.xls").write_bytes(b"not a real xls")
    (tmp_path / "macro.xlsm").write_bytes(b"PK\x03\x04not a real package")
    (tmp_path / "template.xltm").write_bytes(b"PK\x03\x04macro template")
    (tmp_path / "bad.csv").write_bytes(b"a,b\n1,2")
    (tmp_path / "bad.exe").write_bytes(b"MZfake")

    with pytest.raises(ExcelConnectorError, match="BIFF|legacy"):
        _connector(tmp_path, "legacy.xls")
    with pytest.raises(ExcelConnectorError, match=r"macro-enabled \.xlsm"):
        _connector(tmp_path, "macro.xlsm")
    with pytest.raises(ExcelConnectorError, match=r"macro-enabled \.xltm"):
        _connector(tmp_path, "template.xltm")
    with pytest.raises(ExcelConnectorError, match="unsupported workbook extension"):
        _connector(tmp_path, "bad.csv")
    with pytest.raises(ExcelConnectorError, match="unsupported workbook extension"):
        _connector(tmp_path, "bad.exe")


def test_allowed_extensions_xlsx_and_xltx(tmp_path) -> None:
    xlsx_path = tmp_path / "sheet.xlsx"
    xltx_path = tmp_path / "template.xltx"
    _make_wb(xlsx_path, [("val1", 10)], headers=["k", "v"])
    _make_wb(xltx_path, [("val2", 20)], headers=["k", "v"])

    xlsx_res = _connector(tmp_path, "sheet.xlsx").materialize(name="s")
    assert xlsx_res.rows_emitted == 1
    assert xlsx_res.dataset.rows == ({"k": "val1", "v": 10},)

    xltx_res = _connector(tmp_path, "template.xltx").materialize(name="t")
    assert xltx_res.rows_emitted == 1
    assert xltx_res.dataset.rows == ({"k": "val2", "v": 20},)


def test_size_cap(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [("a", 1)], headers=["label", "value"])
    with pytest.raises(ExcelConnectorError, match="exceeds"):
        _connector(tmp_path, max_file_bytes=10)


def test_headers_must_be_unique_and_filled(tmp_path) -> None:
    path = tmp_path / "dup.xlsx"
    _make_wb(path, [("x", 1)], headers=["same", "same"])
    with pytest.raises(ExcelConnectorError, match="duplicate"):
        _connector(tmp_path, "dup.xlsx").materialize(name="dup")

    path = tmp_path / "blank.xlsx"
    _make_wb(path, [(1,)], headers=["first", None])
    with pytest.raises(ExcelConnectorError, match="header"):
        _connector(tmp_path, "blank.xlsx").materialize(name="blank")


def test_formulas_are_never_executed(tmp_path) -> None:
    path = tmp_path / "formula.xlsx"
    wb = Workbook()
    ws = wb.active
    ws.append(["name", "computed"])
    ws.append(["a", "=1+1"])
    ws.append(["b", "=A2*2"])
    wb.save(path)

    result = _connector(tmp_path, "formula.xlsx").materialize(name="formula")
    assert result.dataset.rows == (
        {"name": "a", "computed": None},
        {"name": "b", "computed": None},
    )


def test_row_limit(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [(index,) for index in range(1, 16)], headers=["n"])
    result = _connector(tmp_path).materialize(name="sample", limits=ConnectorLimits(max_rows=5))
    assert result.rows_emitted == 5
    assert result.stopped_reason == "row_limit"
    assert len(result.dataset.rows) == 5


def test_projection_and_missing_column(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [("a", 1)], headers=["label", "value"])
    projected = _connector(tmp_path).materialize(name="sample", columns=["value"])
    assert projected.dataset.columns == ("value",)
    with pytest.raises(ExcelConnectorError, match="not present"):
        _connector(tmp_path).materialize(name="sample", columns=["nope"])


def test_sheet_info_without_materializing(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [("a", 1)], headers=["label", "value"])
    info = _connector(tmp_path).sheet_info
    assert info.sheet_name == "Data"
    assert info.columns == ("label", "value")
    assert info.to_dict() == {"sheet_name": "Data", "columns": ["label", "value"]}


def test_time_limit_and_cancellation(tmp_path) -> None:
    path = tmp_path / "sample.xlsx"
    _make_wb(path, [(index, f"row_{index}") for index in range(1, 100)], headers=["id", "name"])

    timed = _connector(tmp_path, batch_size=5).materialize(
        name="sample",
        limits=ConnectorLimits(max_seconds=0.0),
    )
    assert timed.rows_emitted == 0
    assert timed.stopped_reason == "time_limit"

    cancel = CancelToken()
    cancel.cancel()
    cancelled = _connector(tmp_path, batch_size=5).materialize(
        name="sample",
        cancel=cancel,
    )
    assert cancelled.rows_emitted == 0
    assert cancelled.stopped_reason == "cancelled"
