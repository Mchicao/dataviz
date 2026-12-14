from __future__ import annotations

import json
import os
import subprocess
import sys
from datetime import date
from decimal import Decimal
from pathlib import Path
from typing import Any
from unittest.mock import patch

import pytest

from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tabular import csv as csv_module
from apps.dataviz_service.tabular.csv import (
    TabularBudgetExceeded,
    preview_csv,
    read_csv,
    validate_schema,
)
from apps.dataviz_service.tabular.rust_engine import (
    RustTabularConfig,
    RustTabularError,
    RustTabularResourceError,
    RustTabularUnsupported,
    RustTabularValidationError,
    _invoke,
    decode_cell,
    rust_preview_csv,
    rust_read_csv,
    rust_validate_schema,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]


@pytest.fixture(scope="module")
def ingest_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_TABULAR_INGEST_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-tabular-ingest")
    if not path.is_file():
        pytest.skip("Build dataviz-tabular-ingest binary first.")
    return path.resolve()


def _rust_config(binary: Path, **overrides: Any) -> RustTabularConfig:
    return RustTabularConfig(mode="rust", binary=binary, **overrides)


def test_real_binary_env_and_explicit_caller_integration(ingest_binary: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    raw_schema = [
        {"name": "id", "physical_type": "int64", "nullable": False},
        {"name": "text", "physical_type": "string", "nullable": True},
        {"name": "amount", "physical_type": "decimal", "nullable": True, "precision": 20, "scale": 4},
        {"name": "flag", "physical_type": "boolean", "nullable": True},
        {"name": "day", "physical_type": "date", "nullable": True},
    ]
    payload = (
        "\ufeffid,text,amount,flag,day\r\n"
        '9007199254740993,"",1234567890123456.1234,true,2026-01-02\r\n'
        ' -0 ,"hello\r\n""world""",-0.0,false, 2024-02-29 \r\n'
        "2,,1.2e-2,,\r\n"
        "-9223372036854775808,null,9223372036854775.8070,,0001-01-01\n"
        '9223372036854775807,"a,b",.5,,9999-12-31'
    ).encode("utf-8")

    monkeypatch.setenv("DATAVIZ_TABULAR_INGEST_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_TABULAR_INGEST_BINARY", str(ingest_binary))

    with (
        patch.object(csv_module, "_python_validate_schema", side_effect=AssertionError("python fallback called")),
        patch.object(csv_module, "_python_preview_csv", side_effect=AssertionError("python fallback called")),
        patch.object(csv_module, "_python_read_csv", side_effect=AssertionError("python fallback called")),
    ):
        schema = validate_schema(raw_schema)
        preview = preview_csv(payload)
        dataset = read_csv(payload, "ledger", schema)

    assert len(schema) == 5
    assert schema[2] == DatasetPhysicalField("amount", "decimal", True, precision=20, scale=4)
    assert preview == {
        "schema": [
            {"name": "id", "physical_type": "string", "nullable": True},
            {"name": "text", "physical_type": "string", "nullable": True},
            {"name": "amount", "physical_type": "string", "nullable": True},
            {"name": "flag", "physical_type": "string", "nullable": True},
            {"name": "day", "physical_type": "string", "nullable": True},
        ],
        "row_count": 5,
    }
    assert dataset.name == "ledger"
    assert dataset.columns == ("id", "text", "amount", "flag", "day")
    assert len(dataset.rows) == 5
    assert dataset.rows[0] == {
        "id": 9007199254740993,
        "text": "",
        "amount": Decimal("1234567890123456.1234"),
        "flag": True,
        "day": date(2026, 1, 2),
    }
    assert dataset.rows[1] == {
        "id": 0,
        "text": 'hello\r\n"world"',
        "amount": Decimal("0.0000"),
        "flag": False,
        "day": date(2024, 2, 29),
    }
    assert dataset.rows[2] == {
        "id": 2,
        "text": None,
        "amount": Decimal("0.0120"),
        "flag": None,
        "day": None,
    }
    assert dataset.rows[3] == {
        "id": -9223372036854775808,
        "text": "null",
        "amount": Decimal("9223372036854775.8070"),
        "flag": None,
        "day": date(1, 1, 1),
    }
    assert dataset.rows[4] == {
        "id": 9223372036854775807,
        "text": "a,b",
        "amount": Decimal("0.5000"),
        "flag": None,
        "day": date(9999, 12, 31),
    }
    assert dataset.rows[0]["amount"].as_tuple() == Decimal("1234567890123456.1234").as_tuple()
    assert dataset.rows[1]["amount"].as_tuple() == Decimal("0.0000").as_tuple()
    assert dataset.rows[2]["amount"].as_tuple() == Decimal("0.0120").as_tuple()


def test_differential_corpus_and_snapshot_roundtrip(ingest_binary: Path, tmp_path: Path) -> None:
    rust_cfg = _rust_config(ingest_binary)
    py_cfg = RustTabularConfig(mode="python")

    schema = (
        DatasetPhysicalField("a", "string", True),
        DatasetPhysicalField("b", "string", True),
    )
    valid_bodies = [
        b"a,b\n",
        b"a,b\r\n",
        b"a,b\r",
        b"\xef\xbb\xbfa,b\n1,\n",
        b'\xef\xbb\xbf"a","b"\r\n1,2\r\n',
        b"a,b\n1,\n\n,2\n",
        b"a,b\r\n\r\n1,2\r\n",
        b"a,b\n1,",
        b'a,b\n"","x"\n',
        b'a,b\n"ab"cd,2\n',
    ]
    for body in valid_bodies:
        py_preview = preview_csv(body, config=py_cfg)
        rs_preview = preview_csv(body, config=rust_cfg)
        assert rs_preview == py_preview
        py_data = read_csv(body, "t", schema, config=py_cfg)
        rs_data = read_csv(body, "t", schema, config=rust_cfg)
        assert csv_module._datasets_match(py_data, rs_data)

    cr_multi = b"a,b\r1,\r\r,2\r"
    assert csv_module._datasets_match(
        read_csv(cr_multi, "t", schema, config=py_cfg),
        read_csv(cr_multi, "t", schema, config=rust_cfg),
    )

    typed_schema = (
        DatasetPhysicalField("id", "int64", False),
        DatasetPhysicalField("amount", "decimal", True, precision=12, scale=2),
        DatasetPhysicalField("flag", "boolean", True),
        DatasetPhysicalField("day", "date", True),
    )
    typed_body = (
        b"id,amount,flag,day\n"
        b"1,001.200,true,2026-03-01\n"
        b"2,1.2e-1,false,2024-02-29\n"
        b"3,,,\n"
        b"4,-0,,0001-01-01\n"
    )
    py_typed = read_csv(typed_body, "orders", typed_schema, config=py_cfg)
    rs_typed = read_csv(typed_body, "orders", typed_schema, config=rust_cfg)
    assert csv_module._datasets_match(py_typed, rs_typed)

    py_store = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "py")
    rs_store = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "rs")
    py_prep = py_store.prepare("tenant", "orders", py_typed)
    rs_prep = rs_store.prepare("tenant", "orders", rs_typed)
    assert rs_prep.manifest_sha256 == py_prep.manifest_sha256
    assert rs_prep.manifest.logical_content_sha256 == py_prep.manifest.logical_content_sha256
    loaded = rs_store.load("tenant", rs_prep.manifest, dataset_name="orders", manifest_sha256=rs_prep.manifest_sha256)
    assert csv_module._datasets_match(py_typed, loaded)


@pytest.mark.parametrize("scale,source,expected", [
    (0, "100e-2", "1"),
    (0, "10000e-4", "1"),
    (2, "10000e-4", "1.00"),
    (2, "12300e-4", "1.23"),
    (2, "12301e-4", None),
])
def test_decimal_exponents_rescale_only_without_precision_loss(
    ingest_binary: Path, scale: int, source: str, expected: str | None,
) -> None:
    schema = (DatasetPhysicalField("amount", "decimal", False, precision=8, scale=scale),)
    body = f"amount\n{source}\n".encode()
    for mode in ("python", "rust"):
        config = RustTabularConfig(mode=mode, binary=ingest_binary)
        if expected is None:
            with pytest.raises(ValueError):
                read_csv(body, "synthetic", schema, config=config)
        else:
            dataset = read_csv(body, "synthetic", schema, config=config)
            assert len(dataset.rows) == 1
            value = dataset.rows[0]["amount"]
            assert isinstance(value, Decimal)
            assert value.as_tuple() == Decimal(expected).as_tuple()


def test_differential_validation_rejections(ingest_binary: Path, tmp_path: Path) -> None:
    rust_cfg = _rust_config(ingest_binary)
    py_cfg = RustTabularConfig(mode="python")

    bad_schemas: list[object] = [
        [],
        [{"name": "   ", "physical_type": "string", "nullable": True}],
        [{"name": "bad\nname", "physical_type": "string", "nullable": True}],
        [{"name": "ß", "physical_type": "string", "nullable": True},
         {"name": "SS", "physical_type": "string", "nullable": True}],
        [{"name": "İ", "physical_type": "string", "nullable": True},
         {"name": "i\u0307", "physical_type": "string", "nullable": True}],
        [{"name": "x", "physical_type": "decimal", "nullable": True, "precision": 4, "scale": 5}],
        [{"name": "x", "physical_type": "float64", "nullable": True}],
    ]
    for raw in bad_schemas:
        with pytest.raises(ValueError):
            validate_schema(raw, config=py_cfg)
        with pytest.raises(ValueError):
            validate_schema(raw, config=rust_cfg)

    for bad_preview in [
        b'"unterm\n1\n',
        b'"ab"cd\n1\n',
        b"a,A\n1,2\n",
        b"a,b",
        b"a,b\r1,\r\r,2\r",
        b"\na\n1\n",
        b"\xef\xbb\xbf",
        b"\xff\xfea\n1\n",
    ]:
        with pytest.raises(ValueError):
            preview_csv(bad_preview, config=py_cfg)
        with pytest.raises(ValueError):
            preview_csv(bad_preview, config=rust_cfg)

    schema = (
        DatasetPhysicalField("id", "int64", False),
        DatasetPhysicalField("amount", "decimal", False, precision=8, scale=2),
        DatasetPhysicalField("flag", "boolean", True),
        DatasetPhysicalField("day", "date", True),
    )
    for bad_csv in [
        b"",
        b"id,amount,flag,day",
        b"day,flag,amount,id\n2026-01-01,true,1.00,1\n",
        b'id,amount,flag,day\n"",1.00,true,2026-01-01\n',
        b"id,amount,flag,day\n+1,1.00,true,2026-01-01\n",
        b"id,amount,flag,day\n1,1.234,true,2026-01-01\n",
        b"id,amount,flag,day\n1,9999999.00,true,2026-01-01\n",
        b"id,amount,flag,day\n1,NaN,true,2026-01-01\n",
        b"id,amount,flag,day\n1,1.00,True,2026-01-01\n",
        b"id,amount,flag,day\n1,1.00, true ,2026-01-01\n",
        b"id,amount,flag,day\n1,1.00,true,2025-02-29\n",
        b"id,amount,flag,day\n1,1.00,true\n",
        b'id,amount,flag,day\n"unterm,1.00,true,2026-01-01\n',
    ]:
        with pytest.raises(ValueError):
            read_csv(bad_csv, "t", schema, config=py_cfg)
        with pytest.raises(ValueError):
            read_csv(bad_csv, "t", schema, config=rust_cfg)

    with pytest.raises((ValueError, OverflowError)):
        read_csv(b"id,amount,flag,day\n1,1.00,true,0000-01-01\n", "t", schema, config=py_cfg)
    with pytest.raises(ValueError):
        read_csv(b"id,amount,flag,day\n1,1.00,true,0000-01-01\n", "t", schema, config=rust_cfg)

    store = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "null_check")
    for non_null_bad in [
        b"id,amount,flag,day\n,1.00,true,2026-01-01\n",
        b"id,amount,flag,day\n\n",
    ]:
        with pytest.raises(ValueError):
            read_csv(non_null_bad, "t", schema, config=rust_cfg)
        py_rows = read_csv(non_null_bad, "t", schema, config=py_cfg)
        with pytest.raises(ValueError):
            store.prepare("tenant", "t", py_rows, schema=schema)


def test_resource_budgets_fail_closed_and_distinct_from_unsupported(
    ingest_binary: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = (DatasetPhysicalField("a", "string", True),)

    with pytest.raises(TabularBudgetExceeded):
        preview_csv(b"", config=_rust_config(ingest_binary))

    with pytest.raises(TabularBudgetExceeded):
        read_csv(b"a\n123456\n", "t", schema, config=_rust_config(ingest_binary, max_bytes=5))

    with pytest.raises(TabularBudgetExceeded):
        read_csv(b"a\n1\n2\n", "t", schema, max_rows=1, config=_rust_config(ingest_binary))

    with pytest.raises(TabularBudgetExceeded):
        read_csv(b"a\n1\n2\n", "t", schema, config=_rust_config(ingest_binary, max_rows=1))

    two_cols = [
        {"name": "a", "physical_type": "string", "nullable": True},
        {"name": "b", "physical_type": "string", "nullable": True},
    ]
    with pytest.raises(TabularBudgetExceeded):
        validate_schema(two_cols, config=_rust_config(ingest_binary, max_columns=1))

    with pytest.raises(TabularBudgetExceeded):
        read_csv(b"a\nhello\n", "t", schema, config=_rust_config(ingest_binary, max_cell_bytes=4))

    with pytest.raises(TabularBudgetExceeded):
        read_csv(b"a\nhello\n", "t", schema, config=_rust_config(ingest_binary, max_output_bytes=128))

    ticks = iter([10.0, 25.0])
    with monkeypatch.context() as scoped:
        scoped.setattr(csv_module, "monotonic", lambda: next(ticks))
        with pytest.raises(TabularBudgetExceeded):
            read_csv(b"a\n1\n", "t", schema, config=_rust_config(ingest_binary, timeout_seconds=5.0))

    raw_budget = json.loads(_invoke(
        json.dumps({
            "protocol": 1,
            "op": "read_csv",
            "body_base64": "YQoxCg==",
            "schema": [{"name": "a", "physical_type": "string", "nullable": True}],
            "limits": {"max_output_bytes": 128},
        }).encode("utf-8"),
        _rust_config(ingest_binary),
    ))
    assert raw_budget["status"] == "budget"

    unsupported_field = DatasetPhysicalField("x", "float64", True)
    with pytest.raises(RustTabularUnsupported) as exc_info:
        read_csv(b"x\n1.5\n", "t", (unsupported_field,), config=_rust_config(ingest_binary))
    assert not isinstance(exc_info.value, RustTabularResourceError)

    raw_unsupported = json.loads(_invoke(
        json.dumps({"protocol": 1, "op": "future_op"}).encode("utf-8"),
        _rust_config(ingest_binary),
    ))
    assert raw_unsupported["status"] == "unsupported"


def test_subprocess_timeout_crash_malformed_and_tampered_responses_fail_closed(
    ingest_binary: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = (DatasetPhysicalField("id", "int64", False),)

    with pytest.raises(RustTabularError):
        read_csv(b"id\n1\n", "t", schema, config=RustTabularConfig(mode="rust", binary=None))

    missing_bin = tmp_path / ("missing.exe" if os.name == "nt" else "missing")
    with pytest.raises(RustTabularError):
        read_csv(b"id\n1\n", "t", schema, config=_rust_config(missing_bin))

    monkeypatch.setattr(
        csv_module,
        "_python_read_csv",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(AssertionError("unexpected fallback")),
    )

    with patch("subprocess.Popen", side_effect=OSError("boom")), pytest.raises(RustTabularError):
        read_csv(b"id\n1\n", "t", schema, config=_rust_config(ingest_binary))

    bad_payloads = [
        b"{",
        b'{"protocol":2,"status":"ok"}',
        b'{"protocol":1,"status":"unknown"}',
        b'{"protocol":1,"status":"ok","columns":["id"],"row_count":1,"source_row_count":2,"rows":[[{"type":"int64","value":"1"}]]}',
        b'{"protocol":1,"status":"ok","columns":["wrong"],"row_count":1,"source_row_count":1,"rows":[[{"type":"int64","value":"1"}]]}',
        b'{"protocol":1,"status":"ok","columns":["id"],"row_count":1,"source_row_count":1,"rows":[[null]]}',
        b'{"protocol":1,"status":"ok","columns":["id"],"row_count":1,"source_row_count":1,"rows":[[{"type":"int64","value":1}]]}',
        b'{"protocol":1,"status":"ok","columns":["id"],"row_count":1,"source_row_count":1,"rows":[[{"type":"float64","value":1.5}]]}',
    ]
    for raw in bad_payloads:
        with (
            patch("apps.dataviz_service.tabular.rust_engine._invoke", return_value=raw),
            pytest.raises(RustTabularError),
        ):
            rust_read_csv(b"id\n1\n", "t", schema, config=_rust_config(ingest_binary))

    with pytest.raises(RustTabularError):
        decode_cell(DatasetPhysicalField("amount", "decimal", False, precision=4, scale=2), {"type": "decimal", "value": "1.2"})
    with pytest.raises(RustTabularError):
        decode_cell(DatasetPhysicalField("flag", "boolean", False), {"type": "boolean", "value": 1})

    script = tmp_path / "slow.py"
    script.write_text("import sys, time\nsys.stdin.read()\ntime.sleep(2)\n", encoding="utf-8")
    real_popen = subprocess.Popen

    def slow_popen(_cmd, **kwargs):
        return real_popen([sys.executable, str(script)], **kwargs)

    with (
        patch("subprocess.Popen", side_effect=slow_popen),
        pytest.raises(TabularBudgetExceeded),
    ):
        read_csv(b"id\n1\n", "t", schema, config=_rust_config(ingest_binary, timeout_seconds=0.1))

    with (
        patch("apps.dataviz_service.tabular.rust_engine._invoke", return_value=b'{"protocol":1,"status":"invalid","code":"protocol_invalid","message":"bad"}'),
        pytest.raises(RustTabularError),
    ):
        rust_validate_schema([{"name": "id", "physical_type": "int64", "nullable": False}], _rust_config(ingest_binary))

    with (
        patch("apps.dataviz_service.tabular.rust_engine._invoke", return_value=b'{"protocol":1,"status":"invalid","code":"csv_malformed","message":"bad"}'),
        pytest.raises(RustTabularValidationError),
    ):
        rust_preview_csv(b"a\n1\n", _rust_config(ingest_binary))
