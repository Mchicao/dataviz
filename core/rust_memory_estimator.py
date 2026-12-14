from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from core.memory_estimator import (
        ColumnMemoryEstimate,
        MemoryEstimate,
        TableMemoryEstimate,
    )

PROTOCOL = "dataviz.memory_estimator.v1"
MODE_ENV = "DATAVIZ_MEMORY_ESTIMATOR_MODE"
BINARY_ENV = "DATAVIZ_MEMORY_ESTIMATOR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_ESTIMATE_KEYS = frozenset(
    {"data_bytes", "dictionary_bytes", "hierarchy_bytes", "total_bytes"}
)
_COLUMN_ESTIMATE_KEYS = frozenset(
    {"column_name", "data_type", "cardinality", "row_count", "estimated_mb", "details"}
)
_TABLE_ESTIMATE_KEYS = frozenset({"table_name", "row_count", "columns", "total_mb"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustMemoryEstimatorError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_memory_estimator",
    "Memory estimator",
    RustMemoryEstimatorError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-memory-estimator", BINARY_ENV, RustMemoryEstimatorError, "Memory estimator"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustMemoryEstimatorError(f"Memory estimator {name} must be a str.")
    if len(value.encode("utf-8")) > MAX_STRING:
        raise RustMemoryEstimatorError(f"Memory estimator {name} exceeds string budget.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustMemoryEstimatorError(f"Memory estimator {name} must be an int.")
    return value


def _require_opt_int(value: Any, name: str) -> int | None:
    if value is None:
        return None
    return _require_int(value, name)


def _require_finite_float(value: Any, name: str) -> float:
    if type(value) not in (int, float):
        raise RustMemoryEstimatorError(f"Memory estimator {name} must be numeric.")
    out = float(value)
    if not math.isfinite(out):
        raise RustMemoryEstimatorError(f"Memory estimator {name} must be finite.")
    return out


def _serialize_columns(columns: Any) -> list[dict[str, Any]]:
    if not isinstance(columns, list) or len(columns) > MAX_ITEMS:
        raise RustMemoryEstimatorError("Memory estimator columns must be a list.")
    serialized: list[dict[str, Any]] = []
    for col in columns:
        if not isinstance(col, Mapping):
            raise RustMemoryEstimatorError("Memory estimator column entry must be a mapping.")
        entry: dict[str, Any] = {}
        if "name" in col:
            entry["name"] = _require_str(col["name"], "column.name")
        if "datatype" in col:
            entry["datatype"] = _require_str(col["datatype"], "column.datatype")
        if "cardinality" in col:
            entry["cardinality"] = _require_opt_int(col["cardinality"], "column.cardinality")
        serialized.append(entry)
    return serialized


def _reconstruct_estimate(payload: Any) -> MemoryEstimate:
    from core.memory_estimator import MemoryEstimate

    if not isinstance(payload, dict) or set(payload) != _ESTIMATE_KEYS:
        raise RustMemoryEstimatorError(
            "Memory estimator estimate payload shape is invalid."
        )
    return MemoryEstimate(
        data_bytes=_require_int(payload["data_bytes"], "data_bytes"),
        dictionary_bytes=_require_int(payload["dictionary_bytes"], "dictionary_bytes"),
        hierarchy_bytes=_require_int(payload["hierarchy_bytes"], "hierarchy_bytes"),
        total_bytes=_require_int(payload["total_bytes"], "total_bytes"),
    )


def _reconstruct_column_estimate(
    payload: Any, expected_row_count: int
) -> ColumnMemoryEstimate:
    from core.memory_estimator import ColumnMemoryEstimate

    if not isinstance(payload, dict) or set(payload) != _COLUMN_ESTIMATE_KEYS:
        raise RustMemoryEstimatorError(
            "Memory estimator column estimate payload shape is invalid."
        )
    row_count = _require_int(payload["row_count"], "column.row_count")
    if row_count != expected_row_count:
        raise RustMemoryEstimatorError(
            "Memory estimator column row_count mismatch."
        )
    return ColumnMemoryEstimate(
        column_name=_require_str(payload["column_name"], "column_name"),
        data_type=_require_str(payload["data_type"], "data_type"),
        cardinality=_require_int(payload["cardinality"], "cardinality"),
        row_count=row_count,
        estimated_mb=_require_finite_float(payload["estimated_mb"], "estimated_mb"),
        details=_reconstruct_estimate(payload["details"]),
    )


def _reconstruct_table_estimate(
    payload: Any,
    expected_table_name: str,
    expected_row_count: int,
    expected_column_count: int,
) -> TableMemoryEstimate:
    from core.memory_estimator import TableMemoryEstimate

    if not isinstance(payload, dict) or set(payload) != _TABLE_ESTIMATE_KEYS:
        raise RustMemoryEstimatorError(
            "Memory estimator table estimate payload shape is invalid."
        )
    table_name = _require_str(payload["table_name"], "table_name")
    if table_name != expected_table_name:
        raise RustMemoryEstimatorError("Memory estimator table_name mismatch.")
    row_count = _require_int(payload["row_count"], "row_count")
    if row_count != expected_row_count:
        raise RustMemoryEstimatorError("Memory estimator row_count mismatch.")
    raw_cols = payload["columns"]
    if not isinstance(raw_cols, list) or len(raw_cols) != expected_column_count:
        raise RustMemoryEstimatorError("Memory estimator columns payload is invalid.")
    columns = [_reconstruct_column_estimate(item, expected_row_count) for item in raw_cols]
    return TableMemoryEstimate(
        table_name=table_name,
        row_count=row_count,
        columns=columns,
        total_mb=_require_finite_float(payload["total_mb"], "total_mb"),
    )


def estimate_column_size_native(
    data_type: str,
    row_count: int,
    cardinality: int,
    avg_length: int = 0,
) -> MemoryEstimate:
    req_data_type = _require_str(data_type, "data_type")
    req_row_count = _require_int(row_count, "row_count")
    req_cardinality = _require_int(cardinality, "cardinality")
    req_avg_length = _require_int(avg_length, "avg_length")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "estimate_column_size",
            "data_type": req_data_type,
            "row_count": req_row_count,
            "cardinality": req_cardinality,
            "avg_length": req_avg_length,
        }
    )
    if set(response) != {"protocol", "status", "estimate"}:
        raise RustMemoryEstimatorError(
            "Memory estimator estimate response shape is invalid."
        )
    return _reconstruct_estimate(response["estimate"])


def format_bytes_native(size: float) -> str:
    req_size = _require_finite_float(size, "size")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_bytes",
            "size": req_size,
        }
    )
    if set(response) != {"protocol", "status", "formatted"} or type(response["formatted"]) is not str:
        raise RustMemoryEstimatorError(
            "Memory estimator format_bytes response shape is invalid."
        )
    return response["formatted"]


def estimate_table_memory_native(
    table_name: str,
    row_count: int,
    columns: list[dict[str, Any]],
) -> TableMemoryEstimate:
    req_table_name = _require_str(table_name, "table_name")
    req_row_count = _require_int(row_count, "row_count")
    serialized_cols = _serialize_columns(columns)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "estimate_table_memory",
            "table_name": req_table_name,
            "row_count": req_row_count,
            "columns": serialized_cols,
        }
    )
    if set(response) != {"protocol", "status", "table"}:
        raise RustMemoryEstimatorError(
            "Memory estimator table response shape is invalid."
        )
    return _reconstruct_table_estimate(
        response["table"],
        req_table_name,
        req_row_count,
        len(serialized_cols),
    )


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def dispatch_estimate_column_size(
    data_type: str,
    row_count: int,
    cardinality: int,
    avg_length: int,
    oracle: Callable[[str, int, int, int], MemoryEstimate],
) -> MemoryEstimate:
    return _dispatch(
        lambda: oracle(data_type, row_count, cardinality, avg_length),
        lambda: estimate_column_size_native(data_type, row_count, cardinality, avg_length),
    )


def dispatch_format_bytes(
    size: float,
    oracle: Callable[[float], str],
) -> str:
    return _dispatch(
        lambda: oracle(size),
        lambda: format_bytes_native(size),
    )


def dispatch_estimate_table_memory(
    table_name: str,
    row_count: int,
    columns: list[dict[str, Any]],
    oracle: Callable[[str, int, list[dict[str, Any]]], TableMemoryEstimate],
) -> TableMemoryEstimate:
    return _dispatch(
        lambda: oracle(table_name, row_count, columns),
        lambda: estimate_table_memory_native(table_name, row_count, columns),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustMemoryEstimatorError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_estimate_column_size",
    "dispatch_estimate_table_memory",
    "dispatch_format_bytes",
    "estimate_column_size_native",
    "estimate_table_memory_native",
    "format_bytes_native",
    "parse_response",
]
