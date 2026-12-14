from __future__ import annotations

import math
from pathlib import Path
from typing import Any

import pytest

from core import memory_estimator, rust_bridge
from core import rust_memory_estimator as bridge
from core.memory_estimator import (
    MemoryEstimate,
    MemoryEstimator,
    ModelMemoryEstimate,
    TableMemoryEstimate,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-memory-estimator")
LOGGER = "core.rust_memory_estimator"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release memory-estimator worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_column_parity(
    monkeypatch: pytest.MonkeyPatch,
    data_type: str,
    row_count: int,
    cardinality: int,
    avg_length: int = 0,
) -> MemoryEstimate:
    expected = MemoryEstimator._estimate_column_size_python(
        data_type, row_count, cardinality, avg_length
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = MemoryEstimator.estimate_column_size(
        data_type, row_count, cardinality, avg_length
    )
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_format_parity(monkeypatch: pytest.MonkeyPatch, size: float) -> str:
    expected = MemoryEstimator._format_bytes_python(size)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = MemoryEstimator.format_bytes(size)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_table_parity(
    monkeypatch: pytest.MonkeyPatch,
    table_name: str,
    row_count: int,
    columns: list[dict[str, Any]],
) -> TableMemoryEstimate:
    expected = memory_estimator._estimate_table_memory_python(
        table_name, row_count, columns
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = memory_estimator.estimate_table_memory(table_name, row_count, columns)
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_mode_rejects_corrupt_oversized_and_bad_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","estimate":{},"estimate":{}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","estimate":{"data_bytes":0,"dictionary_bytes":0,"hierarchy_bytes":0,"total_bytes":2000}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","estimate":{"data_bytes":0,"dictionary_bytes":0,"hierarchy_bytes":0}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustMemoryEstimatorError):
            MemoryEstimator.estimate_column_size("int64", 100, 10)

    for bad_table_raw in (
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","table":{"table_name":"Other","row_count":10,"columns":[],"total_mb":0.0}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","table":{"table_name":"T","row_count":99,"columns":[],"total_mb":0.0}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","table":{"table_name":"T","row_count":10,"columns":[{}],"total_mb":0.0}}',
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","table":{"table_name":"T","row_count":10,"columns":[],"total_mb":Infinity}}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_table_raw: r)
        with pytest.raises(bridge.RustMemoryEstimatorError):
            memory_estimator.estimate_table_memory("T", 10, [])

    oversized_response = (
        b'{"protocol":"dataviz.memory_estimator.v1","status":"ok","formatted":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustMemoryEstimatorError):
        MemoryEstimator.format_bytes(100)

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    for non_finite in (math.nan, math.inf, -math.inf):
        with pytest.raises(bridge.RustMemoryEstimatorError):
            MemoryEstimator.format_bytes(non_finite)

    bad_str: Any = 123
    with pytest.raises(bridge.RustMemoryEstimatorError):
        MemoryEstimator.estimate_column_size(bad_str, 10, 10)

    bad_bool: Any = True
    with pytest.raises(bridge.RustMemoryEstimatorError):
        MemoryEstimator.estimate_column_size("int64", bad_bool, 10)

    bad_cols: Any = ["not_a_dict"]
    with pytest.raises(bridge.RustMemoryEstimatorError):
        memory_estimator.estimate_table_memory("T", 10, bad_cols)

    with pytest.raises(bridge.RustMemoryEstimatorError):
        memory_estimator.estimate_table_memory("T", 10, [{"name": None}])

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustMemoryEstimatorError):
        MemoryEstimator.estimate_column_size("int64", 100, 10)


def test_rust_worker_rejects_duplicate_keys_trailing_data_depth_and_overflow() -> None:
    dup = b'{"protocol":"dataviz.memory_estimator.v1","op":"format_bytes","size":1024,"op":"format_bytes"}'
    parsed_dup = bridge.parse_response(
        bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_dup == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.memory_estimator.v1","op":"format_bytes","size":1024}{}'
    parsed_trailing = bridge.parse_response(
        bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    deep = b"[" * 70 + b"1" + b"]" * 70
    parsed_deep = bridge.parse_response(
        bridge._invoke(deep, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_deep == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_depth_budget",
    }

    bad_col_keys = b'{"protocol":"dataviz.memory_estimator.v1","op":"estimate_table_memory","table_name":"T","row_count":10,"columns":[{"extra":1}]}'
    parsed_col = bridge.parse_response(
        bridge._invoke(bad_col_keys, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_col == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "bad_column_keys",
    }

    overflow = b'{"protocol":"dataviz.memory_estimator.v1","op":"estimate_column_size","data_type":"string","row_count":9223372036854775807,"cardinality":1000000,"avg_length":20}'
    parsed_overflow = bridge.parse_response(
        bridge._invoke(overflow, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_overflow == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "int_range",
    }


def test_parity_estimate_column_size_all_bit_tiers_and_types(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for cardinality, expected_bits in (
        (0, 0),
        (255, 8),
        (256, 16),
        (65536, 32),
        (4_294_967_296, 64),
    ):
        est = _assert_column_parity(monkeypatch, "int64", 1000, cardinality)
        assert est.data_bytes == 1000 * (expected_bits // 8)
        assert est.dictionary_bytes == cardinality * 8
        assert est.total_bytes == est.data_bytes + est.dictionary_bytes + 2000
        assert est.total_mb == est.total_bytes / (1024 * 1024)

    for raw_type in ("I4", "VARCHAR", "datetime", "boolean", "double", "unknown_type"):
        _assert_column_parity(monkeypatch, raw_type, 5000, 120)

    default_str = _assert_column_parity(monkeypatch, "string", 100, 10, 0)
    assert default_str.dictionary_bytes == 10 * (8 + 20 * 2)
    custom_len_str = _assert_column_parity(monkeypatch, "string", 100, 10, 12)
    assert custom_len_str.dictionary_bytes == 10 * (8 + 12 * 2)


def test_parity_format_bytes_boundary_transitions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cases = [
        (-500.0, "-500.00 "),
        (0.125, "0.12 "),
        (1024, "1024.00 "),
        (1025, "1.00 KB"),
        (1024**2 + 1024, "1.00 MB"),
        (1024**3 + 1024**2, "1.00 GB"),
        (1024**5, "1024.00 TB"),
    ]
    for value, expected_str in cases:
        formatted = _assert_format_parity(monkeypatch, value)
        assert formatted == expected_str


def test_parity_estimate_table_memory_defaults_missing_keys_and_model_total(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for row_count, expected_default_card in (
        (0, 0),
        (50, 50),
        (500, 100),
        (5000, 500),
    ):
        table = _assert_table_parity(
            monkeypatch,
            "FactSales",
            row_count,
            [
                {},
                {"name": "OnlyName"},
                {"datatype": "int64"},
                {"name": "NullCard", "datatype": "boolean", "cardinality": None},
                {"name": "Explicit", "datatype": "double", "cardinality": 17},
            ],
        )
        assert table.columns[0].column_name == "Unknown"
        assert table.columns[0].data_type == "string"
        assert table.columns[0].cardinality == expected_default_card
        assert table.columns[1].column_name == "OnlyName"
        assert table.columns[1].data_type == "string"
        assert table.columns[2].column_name == "Unknown"
        assert table.columns[2].data_type == "int64"
        assert table.columns[3].cardinality == expected_default_card
        assert table.columns[4].cardinality == 17

    empty_table = _assert_table_parity(monkeypatch, "Empty", 0, [])
    assert empty_table.total_mb == 0.0

    t1 = _assert_table_parity(
        monkeypatch,
        "DimCustomer",
        2000,
        [{"name": "CustomerKey", "datatype": "int64", "cardinality": 2000}],
    )
    model = ModelMemoryEstimate(model_name="SalesModel", tables=[t1, empty_table])
    assert model.total_mb == t1.total_mb
