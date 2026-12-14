from __future__ import annotations

import json
import logging
import math
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import pyarrow as pa
import pytest

from apps.dataviz_service.runtime.connectors.local import CancelToken, ConnectorLimits
from core.connectors import json as json_connector
from core.connectors import rust_json
from core.connectors.json import JsonConnectorError, LocalJsonConnector
from core.connectors.rust_json import (
    PreparedJsonData,
    RustJsonConfig,
    RustJsonError,
    RustJsonResourceError,
    RustJsonUnsupported,
    RustJsonValidationError,
    prepare_json_native,
    prepare_json_with_mode,
    redact_error_text,
)
from core.rust_binary import workspace_binary
from core.security.credential_safety import REDACTED

_REPO_ROOT = Path(__file__).resolve().parents[2]
_WORKER_BINARY = workspace_binary("dataviz-tabular-ingest")


def _require_worker_binary() -> Path:
    assert _WORKER_BINARY.is_file(), f"Missing Rust tabular-ingest binary at {_WORKER_BINARY}"
    return _WORKER_BINARY


def _enable_rust_json(monkeypatch: pytest.MonkeyPatch) -> Path:
    binary = _require_worker_binary()
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_BINARY", str(binary))
    return binary


def _disable_python_oracle(monkeypatch: pytest.MonkeyPatch) -> None:
    def _forbidden(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("Python JSON oracle must not be called in rust mode")

    monkeypatch.setattr(json_connector, "_python_prepare_json", _forbidden)
    monkeypatch.setattr(json_connector, "_load_records_bytes", _forbidden)


def test_native_rust_ingest_types_int64_unicode_negative_zero_and_nested(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _enable_rust_json(monkeypatch)
    _disable_python_oracle(monkeypatch)

    payload_text = (
        "["
        '{"all_null":null,"flag":true,"flag_int":true,"mix_num":1,"mix_str":true,'
        '"i64":9223372036854775807,"huge":9223372036854775808,"neg_huge":-9223372036854775809,'
        '"u64_over":18446744073709551616,"nested":{"b":[1,-0,-0.0,1e16,1e-5,"café \\ud83d\\ude00 \\u0007"],"a":{"z":1,"a":2}}},'
        '{"all_null":null,"flag":false,"flag_int":42,"mix_num":-0.0,"mix_str":-0.0,'
        '"i64":-9223372036854775808,"extra":"x\\ty"},'
        '{"mix_str":1e16,"flag_int":null},'
        '{"mix_str":0.00001},'
        '{"mix_str":"last"}'
        "]"
    )
    (tmp_path / "data.json").write_bytes(payload_text.encode("utf-8"))

    connector = LocalJsonConnector(tmp_path, "data.json", batch_size=2)
    info = connector.payload_info
    assert info.columns == (
        "all_null",
        "flag",
        "flag_int",
        "mix_num",
        "mix_str",
        "i64",
        "huge",
        "neg_huge",
        "u64_over",
        "nested",
        "extra",
    )
    assert info.row_count == 5

    result = connector.materialize(name="native_data")
    assert result.rows_emitted == 5
    assert len(result.batches) == 3
    assert [b.num_rows for b in result.batches] == [2, 2, 1]

    schema = result.batches[0].schema
    assert schema.field("all_null").type == pa.string()
    assert schema.field("flag").type == pa.bool_()
    assert schema.field("flag_int").type == pa.int64()
    assert schema.field("mix_num").type == pa.float64()
    assert schema.field("mix_str").type == pa.string()
    assert schema.field("i64").type == pa.int64()
    assert schema.field("huge").type == pa.string()
    assert schema.field("neg_huge").type == pa.string()
    assert schema.field("u64_over").type == pa.string()
    assert schema.field("nested").type == pa.string()
    assert schema.field("extra").type == pa.string()

    rows = result.dataset.rows
    assert rows[0]["flag"] is True
    assert rows[0]["flag_int"] == 1
    assert rows[1]["flag_int"] == 42
    assert rows[2]["flag_int"] is None
    assert rows[0]["mix_num"] == 1.0
    assert rows[1]["mix_num"] == 0.0
    assert math.copysign(1.0, rows[1]["mix_num"]) == -1.0
    assert [r["mix_str"] for r in rows] == ["true", "-0.0", "1e+16", "1e-05", "last"]
    assert rows[0]["i64"] == 2**63 - 1
    assert rows[1]["i64"] == -(2**63)
    assert rows[0]["huge"] == str(2**63)
    assert rows[0]["neg_huge"] == str(-(2**63) - 1)
    assert rows[0]["u64_over"] == str(2**64)
    assert rows[0]["nested"] == '{"a":{"a":2,"z":1},"b":[1,0,-0.0,1e+16,1e-05,"café 😀 \\u0007"]}'
    assert rows[1]["extra"] == "x\ty"


def test_native_empty_zero_column_duplicate_projection_and_limits(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _enable_rust_json(monkeypatch)
    _disable_python_oracle(monkeypatch)

    (tmp_path / "empty.json").write_bytes(b"[]")
    empty_conn = LocalJsonConnector(tmp_path, "empty.json")
    assert empty_conn.payload_info.columns == ()
    assert empty_conn.payload_info.row_count == 0
    assert list(empty_conn.stream()) == []
    with pytest.raises(JsonConnectorError, match="not present"):
        list(empty_conn.stream(columns=["missing"]))

    (tmp_path / "zero_col.json").write_bytes(b"[{},{}]")
    zero_conn = LocalJsonConnector(tmp_path, "zero_col.json")
    assert zero_conn.payload_info.columns == ()
    assert zero_conn.payload_info.row_count == 2
    zero_batches = list(zero_conn.stream())
    assert len(zero_batches) == 1
    assert zero_batches[0].num_rows == 0
    assert zero_batches[0].num_columns == 0
    zero_mat = zero_conn.materialize(name="zero")
    assert zero_mat.dataset.columns == ()
    assert zero_mat.rows_emitted == 0

    (tmp_path / "dup_proj.json").write_bytes(b'[{"a":1,"b":2},{"a":3,"b":4}]')
    dup_conn = LocalJsonConnector(tmp_path, "dup_proj.json", batch_size=1)
    dup_batches = list(dup_conn._iter_source(["a", "a"]))
    assert len(dup_batches) == 2
    assert dup_batches[0].schema.names == ["a", "a"]

    limited = dup_conn.materialize(name="lim", limits=ConnectorLimits(max_rows=1))
    assert limited.rows_emitted == 1
    assert limited.stopped_reason == "row_limit"

    token = CancelToken()
    token.cancel()
    cancelled = dup_conn.materialize(name="cancel", cancel=token)
    assert cancelled.rows_emitted == 0
    assert cancelled.stopped_reason == "cancelled"


def test_read_time_growth_fails_closed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _enable_rust_json(monkeypatch)
    _disable_python_oracle(monkeypatch)

    target = tmp_path / "grow.json"
    target.write_bytes(b'[{"a":1}]')
    conn = LocalJsonConnector(tmp_path, "grow.json", max_file_bytes=32)
    target.write_bytes(b'[{"a":"' + b"x" * 100 + b'"}]')
    with pytest.raises(JsonConnectorError, match="exceeds"):
        _ = conn.payload_info
    with pytest.raises(JsonConnectorError, match="exceeds"):
        conn.materialize(name="grow")


def test_symlink_swap_and_request_cap_fail_closed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _enable_rust_json(monkeypatch)
    _disable_python_oracle(monkeypatch)

    inside = tmp_path / "inside.json"
    inside.write_bytes(b'[{"a":1}]')
    swapped = tmp_path / "swap.json"
    swapped.write_bytes(b'[{"a":2}]')
    swap_conn = LocalJsonConnector(tmp_path, "swap.json")
    try:
        swapped.unlink()
        swapped.symlink_to(inside)
    except OSError:
        swapped.write_bytes(b'[{"a":2}]')
        orig_is_symlink = Path.is_symlink
        monkeypatch.setattr(
            Path,
            "is_symlink",
            lambda self: True if self.name == "swap.json" else orig_is_symlink(self),
        )
    with pytest.raises(JsonConnectorError, match="symlink"):
        _ = swap_conn.payload_info

    cfg = RustJsonConfig(mode="rust", binary=_require_worker_binary())
    monkeypatch.setattr(rust_json, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(RustJsonResourceError, match="request byte budget"):
        rust_json._encode_prepare_request_streaming(
            b'[{"a":1}]',
            include_values=False,
            config=cfg,
        )


def test_preflight_enforces_budgets_before_worker_invocation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    binary = _require_worker_binary()

    def _no_invoke(*_args: Any, **_kwargs: Any) -> bytes:
        raise AssertionError("Worker subprocess must not run when preflight fails")

    monkeypatch.setattr(rust_json, "_invoke", _no_invoke)

    cases: list[tuple[bytes, dict[str, Any], type[Exception]]] = [
        (b'[{"a":1}]', {"max_bytes": 4}, RustJsonResourceError),
        (b"[{},{}]", {"max_rows": 1}, RustJsonResourceError),
        (b'[{"a":1,"b":2}]', {"max_columns": 1}, RustJsonResourceError),
        (b'[{"a":1},{"b":2}]', {"max_cells": 3}, RustJsonResourceError),
        (b'[{"a":[1,2,3,4,5]}]', {"max_nodes": 5}, RustJsonResourceError),
        (b'[{"a":{"b":1}}]', {"max_depth": 2}, RustJsonResourceError),
        (b'[{"a":"abcdef"}]', {"max_string_bytes": 5}, RustJsonResourceError),
        (b'[{"a":256}]', {"max_int_bits": 8}, RustJsonResourceError),
        (b'[{"a":[1,2,3]}]', {"max_work_units": 3}, RustJsonResourceError),
        ((f'[{{"a":"{"x" * 220}"}}]').encode(), {"max_memory_bytes": 256}, RustJsonResourceError),
        (b"\xef\xbb\xbf[]", {}, RustJsonValidationError),
        (b'["\xff"]', {}, RustJsonValidationError),
        (b'[{"a":"\\ud800"}]', {}, RustJsonValidationError),
        (b'[{"a":1,"a":2}]', {}, RustJsonUnsupported),
        (b'[{"a":NaN}]', {}, RustJsonUnsupported),
    ]
    for raw, kwargs, exc_type in cases:
        cfg = RustJsonConfig(mode="rust", binary=binary, **kwargs)
        with pytest.raises(exc_type):
            prepare_json_native(raw, include_values=False, config=cfg)


def test_forged_worker_responses_are_rejected_by_strict_parser_and_verifier(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    binary = _require_worker_binary()
    cfg = RustJsonConfig(mode="rust", binary=binary)
    sample = b'[{"a":1,"b":-0.0,"c":{"k2":2,"k1":1}}]'

    forged_payloads = [
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[[1],[-0.0],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["b","a","c"],"column_types":["float","integer","string"],"row_count":1,"column_values":[[-0.0],["1"],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":2,"column_values":[["1"],["-0.0"],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["float","float","string"],"row_count":1,"column_values":[[1.0],[-0.0],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[["1"],[0.0],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[["1"],[-0.0],["{\\"k2\\":2,\\"k1\\":1}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[["1"],[-0.0],["{\\"k1\\":1,\\"k2\\":2}"],"columns":["a"]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[["1"],[NaN],["{\\"k1\\":1,\\"k2\\":2}"]]}',
        b'{"protocol":1,"status":"ok","op":"prepare_json","json_version":1,"columns":["a","b","c"],"column_types":["integer","float","string"],"row_count":1,"column_values":[["1"],[-0.0],["{\\"k1\\":1,\\"k2\\":2}"]],"extra":1}',
        b"not json",
    ]
    for forged in forged_payloads:
        monkeypatch.setattr(rust_json, "_invoke", lambda _req, _cfg, out=forged: out)
        with pytest.raises(RustJsonError):
            prepare_json_native(sample, include_values=True, config=cfg)


def test_concurrent_independent_connectors_and_error_redaction(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _enable_rust_json(monkeypatch)
    _disable_python_oracle(monkeypatch)

    for idx in range(6):
        (tmp_path / f"f{idx}.json").write_bytes(
            json.dumps([{"id": idx, "label": f"row-{idx}"}]).encode("utf-8")
        )

    def _run_one(idx: int) -> tuple[int, str]:
        conn = LocalJsonConnector(tmp_path, f"f{idx}.json")
        mat = conn.materialize(name=f"ds_{idx}")
        return mat.dataset.rows[0]["id"], mat.dataset.rows[0]["label"]

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(_run_one, range(6)))
    assert results == [(idx, f"row-{idx}") for idx in range(6)]

    redacted = redact_error_text("failed: password=SuperSecretValue123\n" + "z" * 400)
    assert "SuperSecretValue123" not in redacted
    assert REDACTED in redacted
    assert len(redacted) <= 240


def test_mode_isolation_shadow_exact_exception_identity_and_fail_closed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    binary = _require_worker_binary()
    monkeypatch.setenv("DATAVIZ_TABULAR_INGEST_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_TABULAR_INGEST_BINARY", str(tmp_path / "missing_csv.exe"))
    monkeypatch.delenv("DATAVIZ_JSON_INGEST_MODE", raising=False)
    monkeypatch.delenv("DATAVIZ_JSON_INGEST_BINARY", raising=False)

    monkeypatch.setattr(
        rust_json,
        "_invoke",
        lambda *_a, **_kw: (_ for _ in ()).throw(AssertionError("Python default must not spawn worker")),
    )
    (tmp_path / "default.json").write_bytes(b'[{"a":1,"a":2}]')
    conn_default = LocalJsonConnector(tmp_path, "default.json")
    assert conn_default.materialize(name="py_def").dataset.rows == ({"a": 2},)

    monkeypatch.undo()
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_MODE", "shadow")
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_BINARY", str(binary))

    with caplog.at_level(logging.INFO, logger=rust_json.__name__):
        (tmp_path / "ok.json").write_bytes(b'[{"a":1}]')
        ok_mat = LocalJsonConnector(tmp_path, "ok.json").materialize(name="ok")
        assert ok_mat.dataset.rows == ({"a": 1},)
        assert any("status=ok" in rec.message for rec in caplog.records)

        caplog.clear()
        (tmp_path / "dup.json").write_bytes(b'[{"a":1,"a":2}]')
        dup_mat = LocalJsonConnector(tmp_path, "dup.json").materialize(name="dup")
        assert dup_mat.dataset.rows == ({"a": 2},)
        assert any("status=unsupported" in rec.message for rec in caplog.records)

        caplog.clear()
        sentinel_exc = JsonConnectorError("exact python error instance")

        def _oracle_fail(_raw: bytes, _inc: bool) -> PreparedJsonData:
            raise sentinel_exc

        with pytest.raises(JsonConnectorError) as exc_info:
            prepare_json_with_mode(
                b'[{"a":1}]',
                include_values=True,
                python_oracle=_oracle_fail,
                config=RustJsonConfig(mode="shadow", binary=binary),
            )
        assert exc_info.value is sentinel_exc
        assert any("status=mismatch" in rec.message for rec in caplog.records)

    monkeypatch.setenv("DATAVIZ_JSON_INGEST_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_BINARY", str(binary))
    _disable_python_oracle(monkeypatch)
    with pytest.raises(JsonConnectorError):
        LocalJsonConnector(tmp_path, "dup.json").materialize(name="dup_fail_closed")
    (tmp_path / "nan.json").write_bytes(b'[{"a":NaN}]')
    with pytest.raises(JsonConnectorError):
        LocalJsonConnector(tmp_path, "nan.json").materialize(name="nan_fail_closed")
    monkeypatch.setenv("DATAVIZ_JSON_INGEST_BINARY", str(tmp_path / "missing.exe"))
    with pytest.raises(JsonConnectorError):
        LocalJsonConnector(tmp_path, "ok.json").materialize(name="missing_bin_fail_closed")
