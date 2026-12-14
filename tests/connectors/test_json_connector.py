
from __future__ import annotations

import json

import pytest

from apps.dataviz_service.runtime.connectors.local import ConnectorLimits
from core.connectors import JSON_CAPABILITY_CONTRACT, JsonConnectorError, LocalJsonConnector
from core.contracts.connector import AuthKind, ConnectorCapabilityContract


def _write(tmp_path, payload, name: str = "data.json") -> None:
    (tmp_path / name).write_text(json.dumps(payload), encoding="utf-8")


def _connector(tmp_path, name: str = "data.json", **kwargs) -> LocalJsonConnector:
    return LocalJsonConnector(tmp_path, name, **kwargs)


def test_capability_contract_is_truthful() -> None:
    contract = JSON_CAPABILITY_CONTRACT
    assert contract.implementation.name == "SUPPORTED"
    assert contract.auth.kinds == (AuthKind.NONE,)
    assert contract.requires_network is False
    assert contract.schema_discovery.name == "FULL"
    restored = ConnectorCapabilityContract.from_dict(contract.to_dict())
    assert restored.to_dict() == contract.to_dict()


def test_materialize_basic_and_deterministic(tmp_path) -> None:
    _write(tmp_path, [{"a": 1, "b": "x"}, {"b": "y", "a": 2, "c": True}])
    result = _connector(tmp_path).materialize(name="data")
    assert result.dataset.columns == ("a", "b", "c")
    assert result.dataset.rows == (
        {"a": 1, "b": "x", "c": None},
        {"a": 2, "b": "y", "c": True},
    )

    again = _connector(tmp_path).materialize(name="data")
    assert again.dataset.columns == result.dataset.columns
    assert again.dataset.rows == result.dataset.rows


def test_root_must_be_array_of_objects(tmp_path) -> None:
    _write(tmp_path, {"a": 1})
    with pytest.raises(JsonConnectorError, match="array of objects"):
        _connector(tmp_path).materialize(name="data")

    _write(tmp_path, [1, 2])
    with pytest.raises(JsonConnectorError, match="element 0"):
        _connector(tmp_path).materialize(name="data")


def test_deterministic_neutral_types(tmp_path) -> None:
    _write(
        tmp_path,
        [{"ints": 1, "mixed": "a", "nested": {"x": 2, "y": 1}, "floats": 1.0, "bools": True}],
    )
    result = _connector(tmp_path).materialize(name="data")
    batch = result.batches[0]
    assert str(batch.schema.field("ints").type) == "int64"
    assert str(batch.schema.field("mixed").type) == "string"
    assert str(batch.schema.field("nested").type) == "string"
    assert str(batch.schema.field("floats").type) == "double"
    assert str(batch.schema.field("bools").type) == "bool"
    assert json.loads(result.dataset.rows[0]["nested"]) == {"x": 2, "y": 1}


def test_missing_keys_become_null_and_big_ints_stringify(tmp_path) -> None:
    _write(tmp_path, [{"a": 1, "huge": 2**70}])
    rows = _connector(tmp_path).materialize(name="data").dataset.rows
    assert rows[0]["huge"] == str(2**70)
    assert rows[0]["a"] == 1


def test_path_sandbox_escapes_fail_closed(tmp_path) -> None:
    with pytest.raises(JsonConnectorError):
        _connector(tmp_path, str(tmp_path.parent / "other.json"))
    with pytest.raises(JsonConnectorError):
        _connector(tmp_path, "../other.json")


def test_extension_and_size_cap(tmp_path) -> None:
    _write(tmp_path, [{"a": 1}], name="data.txt")
    with pytest.raises(JsonConnectorError, match="extension"):
        _connector(tmp_path, "data.txt")
    _write(tmp_path, [{"payload": "x" * 500}])
    with pytest.raises(JsonConnectorError, match="exceeds"):
        _connector(tmp_path, max_file_bytes=10)


def test_row_and_time_limits(tmp_path) -> None:
    _write(tmp_path, [{"n": index} for index in range(1, 11)])
    result = _connector(tmp_path).materialize(name="data", limits=ConnectorLimits(max_rows=3))
    assert result.rows_emitted == 3
    assert result.stopped_reason == "row_limit"

    timed = _connector(tmp_path).materialize(name="data", limits=ConnectorLimits(max_seconds=0.0))
    assert timed.rows_emitted == 0


def test_projection_and_missing_column(tmp_path) -> None:
    _write(tmp_path, [{"a": 1, "b": 2}])
    projected = _connector(tmp_path).materialize(name="data", columns=["b"])
    assert projected.dataset.columns == ("b",)
    with pytest.raises(JsonConnectorError, match="not present"):
        _connector(tmp_path).materialize(name="data", columns=["zz"])


def test_payload_info_without_materializing(tmp_path) -> None:
    _write(tmp_path, [{"a": 1}, {"a": 2, "b": 3}])
    info = _connector(tmp_path).payload_info
    assert info.columns == ("a", "b")
    assert info.row_count == 2
    assert info.to_dict() == {"columns": ["a", "b"], "row_count": 2}
