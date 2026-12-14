from __future__ import annotations

import collections
import json
import logging
import os
import subprocess
import unicodedata
import zipfile
from pathlib import Path
from typing import Any, NamedTuple

import pytest

from core.rust_binary import workspace_binary
from core.security import credential_safety as oracle
from core.security import rust_credential_safety as bridge
from core.security.rust_credential_safety import (
    BINARY_ENV,
    MODE_ENV,
    PROTOCOL,
    RustCredentialSafetyError,
    configured_binary,
    configured_mode,
    parse_response,
)

RELEASE_BINARY = workspace_binary("dataviz-credential-safety")

DIRECT_TEXT_SAMPLES = [
    "no secrets here",
    (
        'password="hunter2"\n'
        "Server=db;Password=s3cret;User Id=bob;Uid=carol\r\n"
        "Authorization: Bearer abcdefgh12345\n"
        "pwd=a pwd=b\npwd=c\npwd=your_password\n"
        "token=Credential.Current() token=environment.api_token"
    ),
    (
        "password\x1c=\x1fabc\n"
        "authorızatİon=abc\n"
        "PAſſWORD=abc\n"
        "²Bearer abcdefgh1\n"
        "́Bearer abcdefgh1\n"
        "secret='x\ntoken='yyy'\n"
        "\ufeffpwd=퟿\U0001f600"
    ),
]

CURATED_TEXTS = [
    "",
    "no secrets here",
    'password="hunter2"',
    "password='abc\ndef'",
    "secret='x\ntoken='yyy'",
    "secret='x token='yyy'",
    "pwd=a pwd=b\npwd=c",
    "pwd=<your password>",
    "pwd=your_password",
    'password="change me"',
    "token=Credential.Current()",
    "token=environment.api_token",
    "Server=db;Password=s3cret;User Id=bob;Uid=carol",
    "Authorization: Bearer abcdefgh12345",
    "xBearer abcdefgh1",
    "²Bearer abcdefgh1",
    "́Bearer abcdefgh1",
    "xBearer  abc-Bearer   secret1234",
    "password\x1c=\x1fabc",
    "authorızatİon=abc",
    "PAſſWORD=abc",
    "pwd=İı",
    "pwd =  ;",
    "pwd='none\n'",
    "api_key: 'k1' api-key = \"k2\" apikey=k3",
    "client_secret = \"a\" refresh_token='b' access token=c",
    "line1\nline2 password=abc\r\nline3 sig=xyz",
    "pwd= value",
    "token='  '",
    "x" * 5000 + " pwd=late",
    "﻿pwd=abc",
    "pwd=퟿\U0001f600",
]


@pytest.fixture
def native(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert RELEASE_BINARY.is_file(), f"Missing release binary at {RELEASE_BINARY}"
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    return RELEASE_BINARY


def _set_mode(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    monkeypatch.setenv(MODE_ENV, mode)


def _assert_parity(expected: Any, actual: Any) -> None:
    assert bridge._equal(expected, actual), f"{expected!r} != {actual!r}"


class Pair(NamedTuple):
    first: str
    second: str


class Marked(str):
    pass


class Loud(dict):
    pass


def test_default_mode_is_python_and_invalid_mode_is_rejected(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(MODE_ENV, raising=False)
    assert configured_mode() == "python"
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(MODE_ENV, mode)
        assert configured_mode() == mode
    monkeypatch.setenv(MODE_ENV, "native")
    with pytest.raises(RustCredentialSafetyError):
        configured_mode()


def test_binary_configuration_is_strict(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv(BINARY_ENV, "")
    with pytest.raises(RustCredentialSafetyError):
        configured_binary()
    monkeypatch.setenv(BINARY_ENV, "relative.exe")
    with pytest.raises(RustCredentialSafetyError):
        configured_binary()
    monkeypatch.setenv(BINARY_ENV, str(tmp_path / "missing.exe"))
    with pytest.raises(RustCredentialSafetyError):
        configured_binary()
    monkeypatch.setenv(BINARY_ENV, str(tmp_path))
    with pytest.raises(RustCredentialSafetyError):
        configured_binary()
    plain = tmp_path / "worker.txt"
    plain.write_bytes(b"x")
    monkeypatch.setenv(BINARY_ENV, str(plain))
    with pytest.raises(RustCredentialSafetyError):
        configured_binary()


def test_python_mode_never_starts_the_native_worker(monkeypatch: pytest.MonkeyPatch) -> None:
    _set_mode(monkeypatch, "python")

    def forbidden(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("native worker must not run in python mode")

    monkeypatch.setattr(bridge, "_invoke", forbidden)
    assert oracle.sanitize_text("pwd=abc")[0] == "pwd=[REDACTED]"
    assert oracle.sanitize_json_value({"password": "abc"})[0] == {"password": "[REDACTED]"}
    assert oracle.report_from_json({"token": "abc"}).redactions == 1
    assert oracle.hash_safe_text("abc").startswith("ba7816bf")
    assert oracle.scan_artifact("missing-path-for-test").scanned_files == 0


@pytest.mark.parametrize("text", DIRECT_TEXT_SAMPLES, ids=["clean", "multiline", "unicode"])
def test_sanitize_text_native_matches_python_oracle(native: Path, text: str) -> None:
    expected = oracle._sanitize_text_python(text, source="doc")
    actual = bridge.sanitize_text_native(text, source="doc")
    _assert_parity(expected, actual)


def test_curated_texts_batch_matches_python_oracle(native: Path) -> None:
    expected = oracle._sanitize_json_value_python(CURATED_TEXTS, source="doc")
    actual = bridge.sanitize_json_value_native(CURATED_TEXTS, source="doc")
    _assert_parity(expected, actual)


def test_sanitize_text_trivial_inputs_return_the_original_object(native: Path) -> None:
    marker = Marked("plain text")
    safe, report = bridge.sanitize_text_native(marker)
    assert safe is marker
    assert report == oracle.CredentialScanReport()
    assert bridge.sanitize_text_native("") == ("", oracle.CredentialScanReport())
    sentinel = object()
    assert bridge.sanitize_text_native(sentinel) == (sentinel, oracle.CredentialScanReport())


def test_sanitize_text_over_budget_is_rejected(native: Path) -> None:
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_text_native("a" * (bridge.MAX_TEXT_BYTES + 1))
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_text_native("\ud800 pwd=abc")


def _json_samples() -> list[Any]:
    shared = {"password": "abc", "note": "token=xyz"}
    nan = float("nan")
    composite = (
        0,
        {"password": 0, "token": 0.0, "secret": False, "pwd": None, "sig": ""},
        {"password": "abc", "token": 1, "secret": True, "pwd": [], "sig": {}, "api_key": ()},
        {"Password": ["x"], "AUTHORIZATION": ("y",), "client-secret": b"z"},
        {1: "pwd=abc", 2.5: ("Bearer abcdefgh1", [None, 0, False, 1.5, nan])},
        {"outer": {"inner": [{"refresh_token": "abc"}, ("a", {"b": "secret=q"})]}},
        [shared, shared, [shared]],
        Pair("pwd=abc", "plain"),
        Loud({"password": "abc", "n": Marked("clean")}),
        collections.OrderedDict([("token", "x"), ("z", "pwd=abc")]),
        {"empty": "", "none": None, "msg": "Server=a;Password=b"},
        {"k": Marked("pwd=abc")},
        {"sigma": "x", "design": "y", "assignment": "z"},
        ({"a": 1}, [("b", "c")], "d"),
    )
    return ["pwd=abc", None, composite]


@pytest.mark.parametrize("index", range(len(_json_samples())), ids=["root-str", "root-none", "composite"])
def test_sanitize_json_value_native_matches_python_oracle(native: Path, index: int) -> None:
    value = _json_samples()[index]
    expected = oracle._sanitize_json_value_python(value, source="json")
    actual = bridge.sanitize_json_value_native(value, source="json")
    _assert_parity(expected, actual)
    _assert_parity(
        oracle._report_from_json_python(value, source="json"),
        bridge.report_from_json_native(value, source="json"),
    )


def test_sanitize_json_value_preserves_identity_of_opaque_leaves(native: Path) -> None:
    leaf = object()
    nan = float("nan")
    value = {"a": leaf, "b": [nan, 1, True], "c": (leaf,)}
    safe, _ = bridge.sanitize_json_value_native(value)
    assert safe["a"] is leaf
    assert safe["b"][0] is nan
    assert type(safe["c"]) is tuple and safe["c"][0] is leaf
    assert safe is not value and safe["b"] is not value["b"]


def test_sensitive_key_blank_check_uses_python_equality(native: Path) -> None:
    class Hostile:
        def __eq__(self, other: object) -> bool:
            raise RuntimeError("boom")

    safe, report = bridge.sanitize_json_value_native({"name": Hostile()})
    assert isinstance(safe["name"], Hostile)
    assert report.redactions == 0
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native({"password": Hostile()})


def test_sanitize_json_value_rejects_cycles_depth_and_budgets(native: Path) -> None:
    cyclic: list[Any] = []
    cyclic.append(cyclic)
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native(cyclic)
    deep: Any = "pwd=abc"
    for _ in range(bridge.MAX_DEPTH + 1):
        deep = [deep]
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native(deep)
    oracle._sanitize_json_value_python(deep)
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native(["a"] * bridge.MAX_NODES)
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native(["a" * (bridge.MAX_TEXT_BYTES // 2 + 1)] * 2)
    bad_source: Any = None
    with pytest.raises(RustCredentialSafetyError):
        bridge.sanitize_json_value_native({"k": 1}, source=bad_source)


def test_shared_references_are_visited_once_per_occurrence(native: Path) -> None:
    shared = {"token": "abc"}
    value = [shared, shared]
    actual = bridge.sanitize_json_value_native(value)
    _assert_parity(oracle._sanitize_json_value_python(value), actual)
    assert actual[1].redactions == 2


def test_hash_safe_text_native_matches_python_oracle(native: Path) -> None:
    for text in ("", "café \U0001f600" + "a" * 70_000):
        assert bridge.hash_safe_text_native(text) == oracle._hash_safe_text_python(text)


def test_hash_safe_text_rejects_invalid_input_like_the_oracle(native: Path) -> None:
    with pytest.raises(UnicodeEncodeError):
        oracle._hash_safe_text_python("\ud800")
    with pytest.raises(RustCredentialSafetyError):
        bridge.hash_safe_text_native("\ud800")
    with pytest.raises(RustCredentialSafetyError):
        bridge.hash_safe_text_native(b"abc")


def _write(path: Path, data: bytes | str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data.encode("utf-8") if isinstance(data, str) else data)


def _build_tree(root: Path) -> None:
    _write(root / "B.json", '{"password": "abc"}')
    _write(root / "a.json", "pwd=abc\nsecret=def")
    _write(root / "A2.tmdl", "token = 'xyz'")
    _write(root / "sub" / "deep" / "c.m", "Server=x;Password=q")
    _write(root / "sub" / "Z.TXT", b"\xef\xbb\xbfBearer abcdefgh1")
    _write(root / "sub" / "bad.csv", b"pwd=\xff\xfe\nsig=zz")
    _write(root / "nul_early.txt", b"a" * 4095 + b"\x00pwd=skipped")
    _write(root / "nul_late.txt", b"a" * 4096 + b"\x00pwd=kept")
    _write(root / "image.png", b"pwd=ignored")
    _write(root / "empty.txt", b"")
    _write(root / "huge.txt", b"pwd=abc " * (bridge.MAX_FILE_BYTES // 8) + b"pwd=extra")
    (root / "emptydir").mkdir()


def test_scan_artifact_directory_matches_python_oracle(native: Path, tmp_path: Path) -> None:
    root = tmp_path / "artifact"
    _build_tree(root)
    expected = oracle._scan_artifact_python(root)
    actual = bridge.scan_artifact_native(root)
    _assert_parity(expected, actual)
    assert expected.scanned_files > 5
    assert not any(f.source == "huge.txt" for f in actual.findings)
    assert not any(f.source == "nul_early.txt" for f in actual.findings)
    assert any(f.source == "nul_late.txt" for f in actual.findings)


def test_scan_artifact_single_file_and_missing_path_match_python_oracle(
    native: Path, tmp_path: Path
) -> None:
    target = tmp_path / "one.json"
    _write(target, '{"token": "abc"}')
    ignored = tmp_path / "one.png"
    _write(ignored, "pwd=abc")
    for path in (target, ignored, tmp_path / "missing", str(target)):
        _assert_parity(oracle._scan_artifact_python(path), bridge.scan_artifact_native(path))


def test_scan_artifact_archive_matches_python_oracle(native: Path, tmp_path: Path) -> None:
    archive_path = tmp_path / "model.PBIT"
    with zipfile.ZipFile(archive_path, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("folder/", b"")
        archive.writestr("Book.twb", "<connection password='sample'/>")
        archive.writestr("DataModelSchema.json", '{"password": "abc", "note": "pwd=zzz"}')
        archive.writestr("Z/a.tmdl", b"\xef\xbb\xbftoken='abc'")
        archive.writestr("b.bin", b"pwd=ignored")
        archive.writestr("big.txt", b"pwd=abc " * (bridge.MAX_FILE_BYTES // 8 + 1))
        archive.writestr("nul.txt", b"pwd=x" + b"\x00" * 10)
        archive.writestr("bad.csv", b"secret=\xff\xfe\nBearer abcdefgh1")
        archive.writestr("A/a.json", "pwd=abc")
    _assert_parity(
        oracle._scan_artifact_python(archive_path), bridge.scan_artifact_native(archive_path)
    )


def test_scan_artifact_budgets_are_fail_closed(
    native: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    archive_path = tmp_path / "many.zip"
    with zipfile.ZipFile(archive_path, "w", zipfile.ZIP_STORED) as archive:
        for index in range(bridge.MAX_FILES + 1):
            archive.writestr(f"f{index}.txt", b"x")
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(archive_path)

    monkeypatch.setattr(bridge, "MAX_FILES", 3)
    many = tmp_path / "many"
    many.mkdir()
    for index in range(4):
        (many / f"f{index}.txt").write_bytes(b"x")
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(many)
    assert oracle._scan_artifact_python(many).scanned_files == 4

    monkeypatch.setattr(bridge, "MAX_TOTAL_BYTES", 10)
    heavy = tmp_path / "heavy"
    heavy.mkdir()
    for index in range(3):
        (heavy / f"h{index}.txt").write_bytes(b"aaaa")
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(heavy)


def test_scan_artifact_rejects_symlinks(native: Path, tmp_path: Path) -> None:
    root = tmp_path / "artifact"
    _write(root / "a.txt", "pwd=abc")
    link = root / "link.txt"
    try:
        link.symlink_to(root / "a.txt")
    except OSError:
        pytest.skip("symlinks require privilege on this Windows host")
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(root)
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(link)
    directory_link = tmp_path / "dirlink"
    directory_link.symlink_to(root, target_is_directory=True)
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(directory_link)


def _unicode_boundary_chars() -> list[str]:
    selected: set[int] = set(range(0x0250))
    first_by_category: dict[str, int] = {}
    last_by_category: dict[str, int] = {}
    special_categories = {"Zs", "Zl", "Zp", "Cc", "Cf", "Pc"}
    for codepoint in range(0x10000):
        if 0xD800 <= codepoint < 0xE000:
            continue
        ch = chr(codepoint)
        category = unicodedata.category(ch)
        first_by_category.setdefault(category, codepoint)
        last_by_category[category] = codepoint
        if (
            category in special_categories
            or ch.isspace()
            or ch.lower().isascii()
            or ch.upper().isascii()
            or ch.casefold().isascii()
        ):
            selected.add(codepoint)
    selected.update(first_by_category.values())
    selected.update(last_by_category.values())
    selected.update(c for c in range(0, 0x10000, 61) if not 0xD800 <= c < 0xE000)
    selected.update((0x0301, 0xD7FF, 0xFFFF, 0x1F600))
    return [chr(codepoint) for codepoint in sorted(selected)]


def test_unicode_boundaries_match_python_oracle(native: Path) -> None:
    chars = _unicode_boundary_chars()
    probes = [
        ("bearer-boundary", lambda c: c + "Bearer abcdefgh1"),
        ("bearer-value", lambda c: "Bearer abcdefg" + c),
        ("whitespace", lambda c: "password" + c + "= abc"),
        ("case-fold", lambda c: "author" + c + "zat" + c + "on=abc"),
        ("placeholder", lambda c: "pwd=envir" + c + "nment.abc"),
        ("strip", lambda c: "pwd='" + c + "none'"),
        ("key", lambda c: "tok" + c + "n=abc" + c),
    ]
    batch = [[probe(ch) for ch in chars] for _, probe in probes]
    expected_values, expected_report = oracle._sanitize_json_value_python(batch, source="sweep")
    actual_values, actual_report = bridge.sanitize_json_value_native(batch, source="sweep")
    for (label, _), exp, act in zip(probes, expected_values, actual_values, strict=True):
        assert bridge._equal(exp, act), f"unicode parity mismatch in probe {label}"
    _assert_parity(expected_report, actual_report)


def _raw_response(**overrides: Any) -> bytes:
    envelope: dict[str, Any] = {"protocol": PROTOCOL, "status": "ok", "result": {}}
    envelope.update(overrides)
    return json.dumps(envelope).encode("utf-8")


def test_parse_response_accepts_the_ok_envelope() -> None:
    assert parse_response(_raw_response(result={"a": 1})) == {"a": 1}


@pytest.mark.parametrize(
    "raw",
    [
        b"",
        b"not json",
        b"[]",
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":{},"result":{}}',
        b'{"protocol":"other","status":"ok","result":{}}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":[]}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok"}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":{},"extra":1}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":{"a":NaN}}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":{"a":1}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"error","code":"x"}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"error","code":"x","message":"m"}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"weird","result":{}}',
        b'{"protocol":"dataviz.credential_safety.v1","status":"ok","result":'
        + b"[" * 80
        + b"]" * 80
        + b"}",
        b"\xff\xfe",
    ],
)
def test_parse_response_rejects_invalid_envelopes(raw: bytes) -> None:
    with pytest.raises(RustCredentialSafetyError):
        parse_response(raw)


def test_parse_response_rejects_oversized_payloads() -> None:
    with pytest.raises(RustCredentialSafetyError):
        parse_response(b" " * (bridge.MAX_BYTES + 1))


def test_worker_rejection_surfaces_as_bridge_error(native: Path) -> None:
    with pytest.raises(RustCredentialSafetyError):
        bridge._call("unknown_operation")
    with pytest.raises(RustCredentialSafetyError):
        bridge._call("hash_safe_text", text="a", extra=1)


def test_shadow_mode_returns_python_result_and_logs_status_only(
    monkeypatch: pytest.MonkeyPatch, native: Path, caplog: pytest.LogCaptureFixture
) -> None:
    _set_mode(monkeypatch, "shadow")
    caplog.set_level(logging.INFO, logger=bridge.__name__)
    text = "Server=db;Password=hunter2"
    safe, report = oracle.sanitize_text(text, source="shadow")
    assert "hunter2" not in safe and report.redactions == 1
    messages = [r.getMessage() for r in caplog.records]
    assert messages == ["rust_credential_safety status=match"]
    assert "hunter2" not in caplog.text

    caplog.clear()
    monkeypatch.setattr(bridge, "hash_safe_text_native", lambda text: "0" * 64)
    assert oracle.hash_safe_text("abc").startswith("ba7816bf")
    assert [r.getMessage() for r in caplog.records] == ["rust_credential_safety status=mismatch"]

    caplog.clear()
    monkeypatch.setenv(BINARY_ENV, str(native.parent / "missing.exe"))
    assert oracle.report_from_json({"token": "abc"}).redactions == 1
    assert [r.getMessage() for r in caplog.records] == ["rust_credential_safety status=rejected"]

    caplog.clear()
    with pytest.raises(UnicodeEncodeError):
        oracle.hash_safe_text("\ud800")
    assert [r.getMessage() for r in caplog.records] == [
        "rust_credential_safety status=python_error"
    ]


def test_rust_mode_is_fail_closed_without_python_fallback(
    monkeypatch: pytest.MonkeyPatch, native: Path, tmp_path: Path
) -> None:
    _set_mode(monkeypatch, "rust")

    def forbidden(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("python oracle must not run in rust mode")

    for name in (
        "_sanitize_text_python",
        "_sanitize_json_value_python",
        "_report_from_json_python",
        "_scan_artifact_python",
        "_hash_safe_text_python",
    ):
        monkeypatch.setattr(bridge, name, forbidden)
    assert oracle.sanitize_text("pwd=abc")[0] == "pwd=[REDACTED]"
    assert oracle.sanitize_json_value({"password": "abc"})[0] == {"password": "[REDACTED]"}
    assert oracle.report_from_json({"token": "abc"}).redactions == 1
    assert oracle.hash_safe_text("abc").startswith("ba7816bf")
    assert oracle.scan_artifact(tmp_path).scanned_files == 0

    monkeypatch.setenv(BINARY_ENV, str(native.parent / "missing.exe"))
    for call in (
        lambda: oracle.sanitize_text("pwd=abc"),
        lambda: oracle.sanitize_json_value({"a": 1}),
        lambda: oracle.report_from_json({"a": 1}),
        lambda: oracle.scan_artifact(tmp_path),
        lambda: oracle.hash_safe_text("abc"),
    ):
        with pytest.raises(RustCredentialSafetyError):
            call()


def test_rust_mode_rejects_invalid_worker_output(
    monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    _set_mode(monkeypatch, "rust")
    monkeypatch.setattr(bridge, "_invoke", lambda payload: b"{}")
    with pytest.raises(RustCredentialSafetyError):
        oracle.sanitize_text("pwd=abc")
    monkeypatch.setattr(
        bridge,
        "_invoke",
        lambda payload: _raw_response(result={"text": "x", "report": {"findings": []}}),
    )
    with pytest.raises(RustCredentialSafetyError):
        oracle.sanitize_text("pwd=abc")
    monkeypatch.setattr(
        bridge,
        "_invoke",
        lambda payload: _raw_response(result={"digest": "G" * 64}),
    )
    with pytest.raises(RustCredentialSafetyError):
        oracle.hash_safe_text("abc")


@pytest.mark.parametrize(
    "report",
    [
        {"findings": [], "scanned_files": 0, "redactions": 0},
        {"findings": [], "scanned_files": -1, "redactions": 0, "skipped_files": 0},
        {"findings": [], "scanned_files": True, "redactions": 0, "skipped_files": 0},
        {"findings": [], "scanned_files": 0, "redactions": 0, "skipped_files": -1},
        {"findings": [{"kind": "other"}], "scanned_files": 0, "redactions": 0, "skipped_files": 0},
        {
            "findings": [
                {"kind": "bogus", "severity": "high", "source": "s", "line": 1, "message": "m"}
            ],
            "scanned_files": 0,
            "redactions": 0,
            "skipped_files": 0,
        },
        {
            "findings": [
                {
                    "kind": "embedded_secret",
                    "severity": "high",
                    "source": "s",
                    "line": 0,
                    "message": "m",
                }
            ],
            "scanned_files": 0,
            "redactions": 0,
            "skipped_files": 0,
        },
        {"findings": {}, "scanned_files": 0, "redactions": 0, "skipped_files": 0},
    ],
)
def test_report_validation_rejects_malformed_payloads(report: dict[str, Any]) -> None:
    with pytest.raises(RustCredentialSafetyError):
        bridge._parse_report(report)


def test_value_decoder_rejects_inconsistent_node_streams() -> None:
    value = {"a": ["x", 1], "b": ("y",)}
    for nodes in (
        [],
        [["s", "x"]],
        [["d", 2], ["l", 3], ["s", "x"], ["o"], ["u", 1], ["s", "y"]],
        [["d", 2], ["l", 2], ["s", "x"], ["o"], ["l", 1], ["s", "y"]],
        [["d", 2], ["l", 2], ["s", "x"], ["x"], ["u", 1], ["s", "y"]],
        [["d", 2], ["l", 2], ["s", "x"], ["o"], ["u", 1], ["s", "y"], ["o"]],
        [["d", 2], ["l", 2], ["s", 1], ["o"], ["u", 1], ["s", "y"]],
        "nodes",
    ):
        with pytest.raises(RustCredentialSafetyError):
            decoder = bridge._Decoder(nodes)
            decoder.rebuild(value)
            if decoder.cursor != len(decoder.nodes):
                raise RustCredentialSafetyError("trailing")


@pytest.mark.skipif(os.name != "nt", reason="junctions are a Windows feature")
def test_scan_artifact_rejects_junctions(native: Path, tmp_path: Path) -> None:
    root = tmp_path / "artifact"
    _write(root / "a.txt", "pwd=abc")
    outside = tmp_path / "outside"
    _write(outside / "b.txt", "pwd=abc")
    junction = root / "jn"
    created = subprocess.run(
        ["cmd", "/c", "mklink", "/J", str(junction), str(outside)],
        capture_output=True,
        check=False,
    )
    assert created.returncode == 0, created.stderr
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(root)
    with pytest.raises(RustCredentialSafetyError):
        bridge.scan_artifact_native(junction)
