from __future__ import annotations

import io
import logging
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import rust_upload as bridge
from apps.dataviz_service.security import upload
from apps.dataviz_service.security.upload import (
    UploadBoundary,
    UploadError,
    _FileMeta,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = (
    workspace_binary("dataviz-service-upload")
)
BRIDGE_LOGGER = "apps.dataviz_service.security.rust_upload"
UPLOAD_LOGGER = "dataviz_service.security.upload"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-upload worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _meta_tuple(meta: _FileMeta) -> tuple[str, str, int]:
    assert type(meta) is _FileMeta
    return (meta.filename, meta.content_type, meta.size)


def _assert_filename_parity(
    monkeypatch: pytest.MonkeyPatch,
    raw_filename: Any,
    *,
    max_length: int = upload.DEFAULT_MAX_FILENAME_LENGTH,
) -> Any:
    try:
        expected: Any = upload._validate_filename_python(raw_filename, max_length=max_length)
        expected_err: UploadError | None = None
    except UploadError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(UploadError) as native_exc:
            bridge.validate_filename_native(raw_filename, max_length=max_length)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 413
        assert native_exc.value.error_code == "UPLOAD_REJECTED"

        for mode in ("shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            with pytest.raises(UploadError) as mode_exc:
                UploadBoundary.validate_filename(raw_filename, max_length=max_length)
            assert str(mode_exc.value) == str(expected_err)
            assert mode_exc.value.status_code == 413
            assert mode_exc.value.error_code == "UPLOAD_REJECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.validate_filename_native(raw_filename, max_length=max_length)
    assert native == expected
    for mode in ("shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        assert UploadBoundary.validate_filename(raw_filename, max_length=max_length) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_metadata_parity(
    monkeypatch: pytest.MonkeyPatch,
    filename: Any,
    content_type: Any,
    declared_size: Any,
    *,
    allowed_content_types: Any = upload.DEFAULT_ALLOWED_CONTENT_TYPES,
    max_individual_size: int = upload.DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
    max_filename_length: int = upload.DEFAULT_MAX_FILENAME_LENGTH,
) -> Any:
    try:
        expected: Any = upload._validate_file_metadata_python(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        )
        expected_err: UploadError | None = None
    except UploadError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(UploadError) as native_exc:
            bridge.validate_file_metadata_native(
                filename,
                content_type,
                declared_size,
                allowed_content_types=allowed_content_types,
                max_individual_size=max_individual_size,
                max_filename_length=max_filename_length,
            )
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 413
        assert native_exc.value.error_code == "UPLOAD_REJECTED"

        for mode in ("shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            with pytest.raises(UploadError) as mode_exc:
                UploadBoundary.validate_file_metadata(
                    filename,
                    content_type,
                    declared_size,
                    allowed_content_types=allowed_content_types,
                    max_individual_size=max_individual_size,
                    max_filename_length=max_filename_length,
                )
            assert str(mode_exc.value) == str(expected_err)
            assert mode_exc.value.status_code == 413
            assert mode_exc.value.error_code == "UPLOAD_REJECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.validate_file_metadata_native(
        filename,
        content_type,
        declared_size,
        allowed_content_types=allowed_content_types,
        max_individual_size=max_individual_size,
        max_filename_length=max_filename_length,
    )
    assert _meta_tuple(native) == _meta_tuple(expected)
    for mode in ("shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        got = UploadBoundary.validate_file_metadata(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        )
        assert _meta_tuple(got) == _meta_tuple(expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_batch_parity(
    monkeypatch: pytest.MonkeyPatch,
    files: Any,
    *,
    allowed_content_types: Any = upload.DEFAULT_ALLOWED_CONTENT_TYPES,
    max_individual_size: int = upload.DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
    max_total_size: int = upload.DEFAULT_MAX_TOTAL_SIZE_BYTES,
    max_file_count: int = upload.DEFAULT_MAX_FILE_COUNT,
    max_filename_length: int = upload.DEFAULT_MAX_FILENAME_LENGTH,
) -> Any:
    try:
        expected: Any = upload._validate_batch_python(
            files,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        )
        expected_err: UploadError | None = None
    except UploadError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(UploadError) as native_exc:
            bridge.validate_batch_native(
                files,
                allowed_content_types=allowed_content_types,
                max_individual_size=max_individual_size,
                max_total_size=max_total_size,
                max_file_count=max_file_count,
                max_filename_length=max_filename_length,
            )
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 413
        assert native_exc.value.error_code == "UPLOAD_REJECTED"

        for mode in ("shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            with pytest.raises(UploadError) as mode_exc:
                UploadBoundary.validate_batch(
                    files,
                    allowed_content_types=allowed_content_types,
                    max_individual_size=max_individual_size,
                    max_total_size=max_total_size,
                    max_file_count=max_file_count,
                    max_filename_length=max_filename_length,
                )
            assert str(mode_exc.value) == str(expected_err)
            assert mode_exc.value.status_code == 413
            assert mode_exc.value.error_code == "UPLOAD_REJECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    expected_tuples = [_meta_tuple(item) for item in expected]
    native = bridge.validate_batch_native(
        files,
        allowed_content_types=allowed_content_types,
        max_individual_size=max_individual_size,
        max_total_size=max_total_size,
        max_file_count=max_file_count,
        max_filename_length=max_filename_length,
    )
    assert [_meta_tuple(item) for item in native] == expected_tuples
    for mode in ("shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        got = UploadBoundary.validate_batch(
            files,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        )
        assert [_meta_tuple(item) for item in got] == expected_tuples
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_mode_rejects_corrupt_oversized_and_bad_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.service_upload.v1","status":"ok","result":"a","result":"b"}',
        b'{"protocol":"dataviz.service_upload.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","result":"a.txt"}',
        b'{"protocol":"dataviz.service_upload.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.service_upload.v1","status":"ok","result":123}',
        b'{"protocol":"dataviz.service_upload.v1","status":"oracle_error","class":"RuntimeError","message":"x"}',
        b'{"protocol":"dataviz.service_upload.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustServiceUploadError):
            UploadBoundary.validate_filename("a.txt")

    oversized_response = (
        b'{"protocol":"dataviz.service_upload.v1","status":"ok","result":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustServiceUploadError):
        UploadBoundary.validate_filename("a.txt")

    deep_json = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1)
    with pytest.raises(bridge.RustServiceUploadError):
        bridge.parse_response(deep_json)

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustServiceUploadError):
        UploadBoundary.validate_filename("very_long_upload_filename_exceeding_request_budget.txt")


def test_rust_worker_rejects_duplicate_keys_trailing_data_and_bad_ops() -> None:
    dup = b'{"protocol":"dataviz.service_upload.v1","op":"validate_filename","filename":"a.txt","max_length":255,"op":"validate_filename"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.service_upload.v1","op":"validate_filename","filename":"a.txt","max_length":255}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    bad_op = b'{"protocol":"dataviz.service_upload.v1","op":"unknown_op"}'
    raw_op = bridge._invoke(bad_op, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_op) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }


def test_validate_filename_parity_and_warnings(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert _assert_filename_parity(monkeypatch, "  ./report.twbx  ") == "report.twbx"
    assert _assert_filename_parity(monkeypatch, "  ./.  ") == ""
    assert _assert_filename_parity(monkeypatch, "résumé.pdf", max_length=12) == "résumé.pdf"

    rejected: list[tuple[Any, int, str, bool]] = [
        ("", 255, "Upload filename must not be empty.", False),
        ("  \t\n\x1c  ", 255, "Upload filename must not be empty.", False),
        (None, 255, "Upload filename must not be empty.", False),
        (123, 255, "Upload filename must not be empty.", False),
        (b"a.txt", 255, "Upload filename must not be empty.", False),
        ("../evil.txt", 255, "Upload filename failed traversal hardening.", True),
        ("file\x00.txt", 255, "Upload filename failed traversal hardening.", True),
        ("CON.txt", 255, "Upload filename failed traversal hardening.", True),
        ("lpt9", 255, "Upload filename failed traversal hardening.", True),
        ("file.txt:ads", 255, "Upload filename failed traversal hardening.", True),
        ("C:\\secret.txt", 255, "Upload filename failed traversal hardening.", True),
        ("\\\\server\\share\\file.txt", 255, "Upload filename failed traversal hardening.", True),
        ("sub/report.twbx", 255, "Upload filename must not contain path separators.", True),
        ("sub\\report.twbx", 255, "Upload filename must not contain path separators.", True),
        ("résumé.pdf", 11, "Upload filename exceeds maximum length of 11 bytes.", True),
    ]
    for raw, max_len, expected_msg, expect_warning in rejected:
        caplog.clear()
        with caplog.at_level(logging.WARNING, logger=UPLOAD_LOGGER):
            err = _assert_filename_parity(monkeypatch, raw, max_length=max_len)
        assert str(err) == expected_msg
        upload_warnings = [r for r in caplog.records if r.name == UPLOAD_LOGGER]
        assert bool(upload_warnings) is expect_warning


def test_validate_file_metadata_parity_and_warnings(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    meta = _assert_metadata_parity(
        monkeypatch,
        " ./sales.json ",
        " Application/JSON ; charset=utf-8 ",
        -1,
        allowed_content_types={"  APPLICATION/JSON  "},
        max_individual_size=1024,
    )
    assert _meta_tuple(meta) == ("sales.json", "application/json", -1)

    rejected: list[tuple[Any, Any, Any, int, str, bool]] = [
        ("a.json", "", 10, 100, "Content-Type must not be empty.", False),
        ("a.json", " \r\n ", 10, 100, "Content-Type must not be empty.", False),
        ("a.json", None, 10, 100, "Content-Type must not be empty.", False),
        (
            "a.json",
            "application/json\n",
            10,
            100,
            "Control characters in Content-Type are forbidden.",
            True,
        ),
        (
            "a.json",
            "application/json\x00;a=b",
            10,
            100,
            "Control characters in Content-Type are forbidden.",
            True,
        ),
        (
            "a.json",
            "; charset=utf-8",
            10,
            100,
            "Content-Type is not permitted by upload policy.",
            True,
        ),
        (
            "a.json",
            "text/html",
            10,
            100,
            "Content-Type is not permitted by upload policy.",
            True,
        ),
        ("a.json", "application/json", True, 100, "Declared upload size must be an integer.", False),
        ("a.json", "application/json", False, 100, "Declared upload size must be an integer.", False),
        ("a.json", "application/json", 1.0, 100, "Declared upload size must be an integer.", False),
        ("a.json", "application/json", "10", 100, "Declared upload size must be an integer.", False),
        ("a.json", "application/json", None, 100, "Declared upload size must be an integer.", False),
        ("a.json", "application/json", -2, 100, "Declared upload size is invalid.", False),
        (
            "a.json",
            "application/json",
            101,
            100,
            "Upload exceeds per-file size limit of 100 bytes.",
            True,
        ),
    ]
    for fname, ctype, size, cap, expected_msg, expect_warning in rejected:
        caplog.clear()
        with caplog.at_level(logging.WARNING, logger=UPLOAD_LOGGER):
            err = _assert_metadata_parity(
                monkeypatch,
                fname,
                ctype,
                size,
                max_individual_size=cap,
            )
        assert str(err) == expected_msg
        upload_warnings = [r for r in caplog.records if r.name == UPLOAD_LOGGER]
        assert bool(upload_warnings) is expect_warning


def test_validate_batch_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    ok_files = [
        ("a.json", "application/json; charset=utf-8", 60),
        ("b.txt", "TEXT/PLAIN", -1),
        ("c.xml", "text/xml", 40),
    ]
    batch = _assert_batch_parity(
        monkeypatch,
        ok_files,
        max_individual_size=100,
        max_total_size=100,
        max_file_count=3,
    )
    assert [_meta_tuple(item) for item in batch] == [
        ("a.json", "application/json", 60),
        ("b.txt", "text/plain", -1),
        ("c.xml", "text/xml", 40),
    ]

    malformed_cases: list[tuple[list[Any], str]] = [
        ([["a.json", "application/json", 10]], "Upload entry 0 is malformed."),
        ([("a.json", "application/json", 10), ("b.json", "application/json")], "Upload entry 1 is malformed."),
        ([("a.json", "application/json", 10), ("b.json", "application/json", 1, 2)], "Upload entry 1 is malformed."),
    ]
    for entries, expected_msg in malformed_cases:
        err = _assert_batch_parity(monkeypatch, entries)
        assert str(err) == expected_msg

    total_err = _assert_batch_parity(
        monkeypatch,
        [("a.json", "application/json", 60), ("b.json", "application/json", 41)],
        max_individual_size=100,
        max_total_size=100,
        max_file_count=5,
    )
    assert str(total_err) == "Upload batch exceeds total size limit of 100 bytes."

    count_err = _assert_batch_parity(
        monkeypatch,
        [("a.json", "application/json", 10), ("b.json", "application/json", 10)],
        max_individual_size=100,
        max_total_size=100,
        max_file_count=1,
    )
    assert str(count_err) == "Upload batch exceeds file count limit of 1."

    order_err = _assert_batch_parity(
        monkeypatch,
        [("a.json", "application/json", 60)],
        max_individual_size=100,
        max_total_size=50,
        max_file_count=0,
    )
    assert str(order_err) == "Upload batch exceeds total size limit of 50 bytes."


def test_capped_reader_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        assert list(UploadBoundary.capped_reader(io.BytesIO(b""), 0, chunk_size=4)) == []
        assert list(UploadBoundary.capped_reader(io.BytesIO(b"abcdef"), 6, chunk_size=2)) == [
            b"ab",
            b"cd",
            b"ef",
        ]

        reader = UploadBoundary.capped_reader(io.BytesIO(b"abcdefg"), 6, chunk_size=2)
        assert next(reader) == b"ab"
        assert next(reader) == b"cd"
        assert next(reader) == b"ef"
        caplog.clear()
        with caplog.at_level(logging.WARNING, logger=UPLOAD_LOGGER):
            with pytest.raises(UploadError) as overflow_exc:
                next(reader)
        assert str(overflow_exc.value) == "Upload stream exceeded maximum size of 6 bytes."
        assert overflow_exc.value.status_code == 413
        assert overflow_exc.value.error_code == "UPLOAD_REJECTED"
        assert any(r.name == UPLOAD_LOGGER for r in caplog.records)

        neg_gen = UploadBoundary.capped_reader(io.BytesIO(b"x"), -1)
        with pytest.raises(UploadError) as neg_exc:
            next(neg_gen)
        assert str(neg_exc.value) == "max_bytes must not be negative."

        zero_gen = UploadBoundary.capped_reader(io.BytesIO(b"x"), 10, chunk_size=0)
        with pytest.raises(UploadError) as zero_exc:
            next(zero_gen)
        assert str(zero_exc.value) == "chunk_size must be positive."
