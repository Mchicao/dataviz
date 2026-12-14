from __future__ import annotations

import io
import os
import zipfile
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import path_traversal
from apps.dataviz_service.security import rust_path_traversal as bridge
from apps.dataviz_service.security.path_traversal import (
    PathTraversalBoundary,
    PathTraversalError,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = workspace_binary("dataviz-service-path-traversal")
BRIDGE_LOGGER = "apps.dataviz_service.security.rust_path_traversal"
BOUNDARY_LOGGER = "dataviz_service.security.path_traversal"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-path-traversal worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _make_zip_bytes(
    entries: list[tuple[str, bytes, int]],
    *,
    compression: int = zipfile.ZIP_DEFLATED,
) -> io.BytesIO:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=compression) as zf:
        for name, data, external_attr in entries:
            info = zipfile.ZipInfo(name)
            info.compress_type = compression
            if external_attr:
                info.external_attr = external_attr
            zf.writestr(info, data)
    buf.seek(0)
    return buf


def _assert_sanitize_parity(monkeypatch: pytest.MonkeyPatch, raw_path: Any) -> Any:
    try:
        expected: Any = path_traversal._sanitize_relative_path_python(raw_path)
        expected_err: PathTraversalError | None = None
    except PathTraversalError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(PathTraversalError) as native_exc:
            bridge.sanitize_relative_path_native(raw_path)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(PathTraversalError) as dispatched_exc:
            PathTraversalBoundary.sanitize_relative_path(raw_path)
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.sanitize_relative_path_native(raw_path)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = PathTraversalBoundary.sanitize_relative_path(raw_path)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_safe_join_parity(
    monkeypatch: pytest.MonkeyPatch,
    base_dir: str | Path,
    target_path: str | Path,
) -> Any:
    try:
        expected: Any = path_traversal._safe_join_python(base_dir, target_path)
        expected_err: PathTraversalError | None = None
    except PathTraversalError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(PathTraversalError) as native_exc:
            bridge.safe_join_native(base_dir, target_path)
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(PathTraversalError) as dispatched_exc:
            PathTraversalBoundary.safe_join(base_dir, target_path)
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.safe_join_native(base_dir, target_path)
    assert isinstance(native, Path)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = PathTraversalBoundary.safe_join(base_dir, target_path)
    assert isinstance(dispatched, Path)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_zip_parity(
    monkeypatch: pytest.MonkeyPatch,
    archive_source: str | Path | io.BytesIO,
    *,
    max_uncompressed_bytes: int = 100_000_000,
    max_files: int = 1000,
    max_ratio: float = 100.0,
) -> Any:
    try:
        expected: Any = path_traversal._validate_zip_archive_python(
            archive_source,
            max_uncompressed_bytes=max_uncompressed_bytes,
            max_files=max_files,
            max_ratio=max_ratio,
        )
        expected_err: PathTraversalError | None = None
    except PathTraversalError as exc:
        expected = None
        expected_err = exc

    if expected_err is not None:
        with pytest.raises(PathTraversalError) as native_exc:
            bridge.validate_zip_archive_native(
                archive_source,
                max_uncompressed_bytes=max_uncompressed_bytes,
                max_files=max_files,
                max_ratio=max_ratio,
            )
        assert str(native_exc.value) == str(expected_err)
        assert native_exc.value.status_code == 400
        assert native_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"

        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(PathTraversalError) as dispatched_exc:
            PathTraversalBoundary.validate_zip_archive(
                archive_source,
                max_uncompressed_bytes=max_uncompressed_bytes,
                max_files=max_files,
                max_ratio=max_ratio,
            )
        assert str(dispatched_exc.value) == str(expected_err)
        assert dispatched_exc.value.status_code == 400
        assert dispatched_exc.value.error_code == "PATH_TRAVERSAL_DETECTED"
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        return expected_err

    native = bridge.validate_zip_archive_native(
        archive_source,
        max_uncompressed_bytes=max_uncompressed_bytes,
        max_files=max_files,
        max_ratio=max_ratio,
    )
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = PathTraversalBoundary.validate_zip_archive(
        archive_source,
        max_uncompressed_bytes=max_uncompressed_bytes,
        max_files=max_files,
        max_ratio=max_ratio,
    )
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
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"ok","result":"a","result":"b"}',
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","result":"a.txt"}',
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"ok","result":123}',
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"oracle_error","class":"RuntimeError","message":"x"}',
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustServicePathTraversalError):
            PathTraversalBoundary.sanitize_relative_path("a.txt")

    oversized_response = (
        b'{"protocol":"dataviz.service_path_traversal.v1","status":"ok","result":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustServicePathTraversalError):
        PathTraversalBoundary.sanitize_relative_path("a.txt")

    deep_json = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1)
    with pytest.raises(bridge.RustServicePathTraversalError):
        bridge.parse_response(deep_json)

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustServicePathTraversalError):
        PathTraversalBoundary.sanitize_relative_path("very/long/relative/path/name.txt")


def test_rust_worker_rejects_duplicate_keys_trailing_data_and_bad_ops() -> None:
    dup = b'{"protocol":"dataviz.service_path_traversal.v1","op":"sanitize_relative_path","path":"a.txt","op":"sanitize_relative_path"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.service_path_traversal.v1","op":"sanitize_relative_path","path":"a.txt"}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    bad_op = b'{"protocol":"dataviz.service_path_traversal.v1","op":"unknown_op"}'
    raw_op = bridge._invoke(bad_op, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_op) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }


def test_sanitize_relative_path_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    valid_cases = [
        "report.twbx",
        "  nested\\./folder//file.csv  ",
        "\x1c \t data/sub/./sheet.json \x1f ",
        "./.",
        "console.txt",
        "mycon/sub/nulled.txt",
        "%2e%2e/literal_encoded/file.txt",
        "..%2fencoded_slash.txt",
    ]
    for raw in valid_cases:
        _assert_sanitize_parity(monkeypatch, raw)

    rejected_cases: list[tuple[Any, str]] = [
        ("", "Path must not be empty."),
        ("   \t\n\x1c  ", "Path must not be empty."),
        (None, "Path must not be empty."),
        (123, "Path must not be empty."),
        (b"a.txt", "Path must not be empty."),
        ("file\x00.txt", "Null bytes in path are forbidden."),
        ("  \x00  ", "Null bytes in path are forbidden."),
        ("\\\\server\\share\\file.txt", "UNC and device paths are forbidden."),
        ("//server/share/file.txt", "UNC and device paths are forbidden."),
        ("\\\\?\\C:\\file.txt", "UNC and device paths are forbidden."),
        ("\\\\.\\pipe\\named", "UNC and device paths are forbidden."),
        ("/etc/passwd", "Absolute paths are forbidden."),
        ("\\Windows\\System32", "Absolute paths are forbidden."),
        ("C:\\Users\\test.txt", "Absolute paths are forbidden."),
        ("d:relative_drive.txt", "Absolute paths are forbidden."),
        ("../etc/passwd", "Directory traversal ('..') is forbidden."),
        ("sub\\..\\..\\escape", "Directory traversal ('..') is forbidden."),
        ("sub/file.txt:zone.identifier", "Alternate Data Streams (':') in path are forbidden."),
        ("CON", "Reserved device name 'CON' is forbidden."),
        ("dir/con.txt", "Reserved device name 'con.txt' is forbidden."),
        ("sub\\PrN.tar.gz", "Reserved device name 'PrN.tar.gz' is forbidden."),
        ("AUX", "Reserved device name 'AUX' is forbidden."),
        ("NUL.json", "Reserved device name 'NUL.json' is forbidden."),
        ("COM1", "Reserved device name 'COM1' is forbidden."),
        ("dir/com9.log", "Reserved device name 'com9.log' is forbidden."),
        ("LPT1.txt", "Reserved device name 'LPT1.txt' is forbidden."),
        ("lpt9", "Reserved device name 'lpt9' is forbidden."),
    ]
    for raw, expected_msg in rejected_cases:
        err = _assert_sanitize_parity(monkeypatch, raw)
        assert str(err) == expected_msg


def test_safe_join_containment_and_symlink_escape_parity(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    base = tmp_path / "workspace_base"
    base.mkdir()
    outside = tmp_path / "workspace_base2"
    outside.mkdir()
    (outside / "secret.txt").write_text("secret", encoding="utf-8")

    _assert_safe_join_parity(monkeypatch, base, "nested\\file.txt")
    _assert_safe_join_parity(monkeypatch, base, Path("nested/sub/item.json"))
    _assert_safe_join_parity(monkeypatch, base, ".")

    for bad_target in (
        "../workspace_base2/secret.txt",
        "sub\\..\\..\\workspace_base2\\secret.txt",
        "C:\\Windows\\win.ini",
        "\\\\server\\share\\file",
        "dir/CON.txt",
        "file:ads",
    ):
        _assert_safe_join_parity(monkeypatch, base, bad_target)

    escape_link = base / "escape_dir"
    linked = False
    try:
        os.symlink(outside, escape_link, target_is_directory=True)
        linked = True
    except OSError:
        if os.name == "nt":
            import _winapi

            _winapi.CreateJunction(str(outside), str(escape_link))
            linked = True

    if linked:
        err = _assert_safe_join_parity(monkeypatch, base, "escape_dir/secret.txt")
        assert str(err) == "Path resolves outside base directory."


def test_validate_zip_archive_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    valid_buf = _make_zip_bytes(
        [
            ("data\\sales.csv", b"a,b\n1,2\n", 0),
            ("./nested/./meta.json", b"{}", 0),
        ]
    )
    assert _assert_zip_parity(monkeypatch, valid_buf) == ["data/sales.csv", "nested/meta.json"]

    disk_zip = tmp_path / "valid.zip"
    disk_zip.write_bytes(valid_buf.getvalue())
    assert _assert_zip_parity(monkeypatch, disk_zip) == ["data/sales.csv", "nested/meta.json"]

    small_high_ratio = _make_zip_bytes([("small.txt", b"A" * 500_000, 0)])
    assert _assert_zip_parity(monkeypatch, small_high_ratio, max_ratio=5.0) == ["small.txt"]

    bomb_buf = _make_zip_bytes([("bomb.txt", b"A" * 1_500_000, 0)])
    bomb_err = _assert_zip_parity(monkeypatch, bomb_buf, max_ratio=10.0)
    assert str(bomb_err) == "Zip bomb detected (excessive compression ratio)."

    zero_compressed_buf = _make_zip_bytes([("zero.bin", b"A" * 1_100_000, 0)])
    with zipfile.ZipFile(zero_compressed_buf, "r") as zf:
        raw_info = zf.infolist()[0]
    assert raw_info.file_size == 1_100_000

    size_cap_err = _assert_zip_parity(
        monkeypatch,
        _make_zip_bytes([("a.bin", b"x" * 600, 0), ("b.bin", b"y" * 600, 0)]),
        max_uncompressed_bytes=1000,
    )
    assert str(size_cap_err) == "ZIP uncompressed payload size limit exceeded."

    file_cap_err = _assert_zip_parity(
        monkeypatch,
        _make_zip_bytes([("a.txt", b"1", 0), ("b.txt", b"2", 0), ("c.txt", b"3", 0)]),
        max_files=2,
    )
    assert str(file_cap_err) == "ZIP contains too many files (max 2)."

    symlink_buf = _make_zip_bytes([("link.txt", b"/etc/passwd", 0o120777 << 16)])
    symlink_err = _assert_zip_parity(monkeypatch, symlink_buf)
    assert str(symlink_err) == "Symbolic links in ZIP archives are forbidden."

    traversal_buf = _make_zip_bytes([("../evil.txt", b"x", 0)])
    traversal_err = _assert_zip_parity(monkeypatch, traversal_buf)
    assert str(traversal_err) == "Directory traversal ('..') is forbidden."

    reserved_buf = _make_zip_bytes([("dir/NUL.txt", b"x", 0)])
    reserved_err = _assert_zip_parity(monkeypatch, reserved_buf)
    assert str(reserved_err) == "Reserved device name 'NUL.txt' is forbidden."

    corrupt_buf = io.BytesIO(b"not a zip archive")
    corrupt_err = _assert_zip_parity(monkeypatch, corrupt_buf)
    assert str(corrupt_err) == "Invalid or corrupted ZIP archive."

    with pytest.raises(PathTraversalError) as zero_exc:
        bridge._execute(
            {
                "protocol": bridge.PROTOCOL,
                "op": "validate_zip_archive",
                "entries": [
                    {
                        "filename": "zero.bin",
                        "external_attr": 0,
                        "file_size": 1_500_000,
                        "compress_size": 0,
                    }
                ],
                "max_uncompressed_bytes": 100_000_000,
                "max_files": 1000,
                "max_ratio": 100.0,
            }
        )
    assert str(zero_exc.value) == "Zip bomb detected (zero compressed size for non-empty payload)."
