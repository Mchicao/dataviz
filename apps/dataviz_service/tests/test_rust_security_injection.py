from __future__ import annotations

import logging
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import injection
from apps.dataviz_service.security import rust_injection as bridge
from apps.dataviz_service.security.injection import InjectionBoundary, InjectionError
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = workspace_binary("dataviz-service-injection")
BRIDGE_LOGGER = "apps.dataviz_service.security.rust_injection"
INJECTION_LOGGER = "apps.dataviz_service.security.injection"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-injection worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_sql_parity(
    monkeypatch: pytest.MonkeyPatch,
    sql: Any,
    *,
    allow_write: bool = False,
) -> Any:
    try:
        expected: Any = injection._validate_sql_query_python(sql, allow_write=allow_write)
        expected_err: InjectionError | None = None
    except InjectionError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(InjectionError) as native_exc:
            bridge.validate_sql_query_native(sql, allow_write=allow_write)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "INJECTION_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(InjectionError) as dispatched_exc:
            InjectionBoundary.validate_sql_query(sql, allow_write=allow_write)
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "INJECTION_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.validate_sql_query_native(sql, allow_write=allow_write)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = InjectionBoundary.validate_sql_query(sql, allow_write=allow_write)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_dax_parity(monkeypatch: pytest.MonkeyPatch, dax: Any) -> Any:
    try:
        expected: Any = injection._validate_dax_query_python(dax)
        expected_err: InjectionError | None = None
    except InjectionError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(InjectionError) as native_exc:
            bridge.validate_dax_query_native(dax)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "INJECTION_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(InjectionError) as dispatched_exc:
            InjectionBoundary.validate_dax_query(dax)
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "INJECTION_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.validate_dax_query_native(dax)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = InjectionBoundary.validate_dax_query(dax)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_html_parity(monkeypatch: pytest.MonkeyPatch, html: Any) -> Any:
    try:
        expected: Any = injection._sanitize_html_python(html)
        expected_err: InjectionError | None = None
    except InjectionError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(InjectionError) as native_exc:
            bridge.sanitize_html_native(html)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "INJECTION_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(InjectionError) as dispatched_exc:
            InjectionBoundary.sanitize_html(html)
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "INJECTION_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.sanitize_html_native(html)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = InjectionBoundary.sanitize_html(html)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_mode_rejects_corrupt_oversized_and_bad_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.service_injection.v1","status":"ok","result":"a","result":"b"}',
        b'{"protocol":"dataviz.service_injection.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","result":"SELECT 1"}',
        b'{"protocol":"dataviz.service_injection.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.service_injection.v1","status":"ok","result":123}',
        b'{"protocol":"dataviz.service_injection.v1","status":"oracle_error","class":"RuntimeError","message":"x"}',
        b'{"protocol":"dataviz.service_injection.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustServiceInjectionError):
            InjectionBoundary.validate_sql_query("SELECT 1")

    oversized_response = (
        b'{"protocol":"dataviz.service_injection.v1","status":"ok","result":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustServiceInjectionError):
        InjectionBoundary.validate_dax_query("EVALUATE Sales")

    deep_json = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1)
    with pytest.raises(bridge.RustServiceInjectionError):
        bridge.parse_response(deep_json)

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustServiceInjectionError):
        InjectionBoundary.validate_sql_query("SELECT * FROM very_long_table_name")


def test_rust_worker_rejects_duplicate_keys_trailing_data_and_bad_ops() -> None:
    dup = b'{"protocol":"dataviz.service_injection.v1","op":"validate_dax_query","dax":"EVALUATE Sales","op":"validate_dax_query"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.service_injection.v1","op":"validate_dax_query","dax":"EVALUATE Sales"}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    bad_op = b'{"protocol":"dataviz.service_injection.v1","op":"unknown_op"}'
    raw_op = bridge._invoke(bad_op, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_op) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }


def test_sql_validation_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    valid_cases = [
        ("SELECT id, name FROM orders WHERE amount > 10", False),
        ("\x1c \t\n SELECT 1 \x1f ", False),
        ("INSERT INTO orders VALUES (1, 'ok')", True),
        ("UPDATE orders SET status = 'done' WHERE id = 1", True),
        ("DELETE FROM staging WHERE id = 1", True),
        ("CREATE TABLE tmp_orders (id INT)", True),
        ("MERGE INTO target USING src ON target.id = src.id", True),
        ("REPLACE INTO cache_tbl VALUES (1)", True),
    ]
    for sql, allow_write in valid_cases:
        _assert_sql_parity(monkeypatch, sql, allow_write=allow_write)

    rejected_cases: list[tuple[Any, bool, str]] = [
        ("", False, "SQL query must not be empty."),
        ("   \t\n\x1c  ", False, "SQL query must not be empty."),
        (None, False, "SQL query must not be empty."),
        (123, False, "SQL query must not be empty."),
        (b"SELECT 1", False, "SQL query must not be empty."),
        ("SELECT 1\x00DROP TABLE x", False, "Null bytes in SQL query are forbidden."),
        (
            "drop table customers",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "SELECT * FROM t WHERE a = 1; DROP\nDATABASE prod",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "TRUNCATE TABLE audit_log",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "ALTER SCHEMA dbo TRANSFER t",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "exec(sp_who2)",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "SELECT xp_cmdshell",
            True,
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.",
        ),
        (
            "INSERT INTO users VALUES ('a')",
            False,
            "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.",
        ),
        (
            "update users set role='admin'",
            False,
            "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.",
        ),
        (
            "DELETE FROM users",
            False,
            "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.",
        ),
        (
            "CREATE INDEX idx ON users(id)",
            False,
            "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.",
        ),
        (
            "SELECT 1; DELETE FROM users",
            True,
            "Multi-statement stacked SQL queries are forbidden.",
        ),
        (
            "SELECT 1;\nINSERT INTO t VALUES (1)",
            True,
            "Multi-statement stacked SQL queries are forbidden.",
        ),
    ]
    for sql, allow_write, expected_msg in rejected_cases:
        err = _assert_sql_parity(monkeypatch, sql, allow_write=allow_write)
        assert str(err) == expected_msg

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "python")
    with caplog.at_level(logging.WARNING, logger=INJECTION_LOGGER):
        with pytest.raises(InjectionError):
            InjectionBoundary.validate_sql_query("DROP TABLE users")
    py_warnings = list(caplog.messages)

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with caplog.at_level(logging.WARNING, logger=INJECTION_LOGGER):
        with pytest.raises(InjectionError):
            InjectionBoundary.validate_sql_query("DROP TABLE users")
    assert caplog.messages == py_warnings


def test_dax_and_html_sanitization_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _assert_dax_parity(monkeypatch, "\x1f\t EVALUATE SUMMARIZE(Sales, Sales[Region]) \n")
    for bad_dax in ("", "   \n\t", None, 42, b"EVALUATE Sales", "EVALUATE\x00Sales"):
        _assert_dax_parity(monkeypatch, bad_dax)

    html_cases: list[Any] = [
        "<p>Safe <b>report</b> summary</p>",
        "<script>alert(1)</script><iframe src='x'></iframe>",
        "<SCRIPT\nsrc='https://evil.test/x.js'\n>body",
        "<svg onload=alert(1)><img src=x onerror='fetch(1)'><a href=\"x\">link</a>",
        '<div onclick="x()" onMouseOver=y() on\u017fer="keep">text</div>',
        '<a href="j a v a s c r i p t:alert(1)">click</a>',
        '<span data-url="j a v a s c r i p t:alert(1)">click</span>',
        '<span data-url="V\tB\nS C R I P T : msgbox(1)">vb</span>',
        '<div data-src="data : text/html:<b>x</b>"></div>',
        None,
        123,
        b"<script>x</script>",
        "<div>hello\x00world</div>",
    ]
    for payload in html_cases:
        _assert_html_parity(monkeypatch, payload)
