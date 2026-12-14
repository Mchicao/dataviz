from __future__ import annotations

import base64
import json
import logging
import os
import subprocess
from pathlib import Path
from typing import Any

import pytest
from pydantic import ValidationError

from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security import connector_credentials as cc
from apps.dataviz_service.security import rust_connector_credentials as bridge
from apps.dataviz_service.security.connector_credentials import (
    CONNECTOR_CREDENTIAL_INVALID,
    CONNECTOR_CREDENTIALS_KEY_MISSING,
    DEFAULT_KEY_ID,
    MASTER_KEY_ENV_VAR,
    REFRESH_CONNECTOR_UNRESOLVED,
    ConnectorCredentialSecret,
    ConnectorCredentialService,
    CredentialCipher,
    CredentialDecryptionError,
)
from apps.dataviz_service.tests.test_connector_credentials import (
    _MemoryRecords,
    make_cipher,
    secret_payload,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = (
    workspace_binary("dataviz-service-connector-credentials")
)
LOGGER = "apps.dataviz_service.security.rust_connector_credentials"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-connector-credentials worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_secret_validation_and_hostname_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, mode)

    for url, expected_host in (
        ("https://Source.Example/api/v1", "source.example"),
        ("https://source.example:443/v1", "source.example"),
        ("https://[::1]:443/x", "::1"),
    ):
        payload = secret_payload(
            base_url=url,
            allowed_principals=("alice", "bob"),
            scope="OPS",
            ttl_seconds=3600,
            token="secret-token-value",
        )
        m1 = ConnectorCredentialSecret.model_validate(payload)
        m2 = ConnectorCredentialSecret.model_validate_json(json.dumps(payload))
        m3 = ConnectorCredentialSecret(**payload)
        assert m1 == m2 == m3
        assert m1.hostname == expected_host
        assert m2.hostname == expected_host

    invalid_payloads: list[dict[str, Any]] = [
        secret_payload(base_url="http://source.example"),
        secret_payload(base_url="https://source.example:8443"),
        secret_payload(base_url="https://source.example:99999"),
        secret_payload(base_url="https://user@source.example"),
        secret_payload(base_url="https://:pass@source.example"),
        secret_payload(base_url="https://source.example?q=1"),
        secret_payload(base_url="https://source.example#frag"),
        secret_payload(base_url="https:///missing-host"),
        secret_payload(token="header\r\ninjection"),
        secret_payload(token="  padded"),
        secret_payload(token="   "),
        secret_payload(allowed_principals=[" alice"]),
        secret_payload(allowed_principals=[""]),
        secret_payload(allowed_principals=[]),
        secret_payload(ttl_seconds=0),
        secret_payload(ttl_seconds=31_536_001),
        secret_payload(ttl_seconds=True),
        secret_payload(ttl_seconds=60.5),
        secret_payload(auth_kind="password_ref"),
        secret_payload(extra_field="forbidden"),
    ]
    for bad in invalid_payloads:
        with pytest.raises(ValidationError) as exc_info:
            ConnectorCredentialSecret.model_validate(bad)
        if mode == "rust" and isinstance(bad.get("token"), str) and len(bad["token"]) > 4:
            assert bad["token"] not in str(exc_info.value)
        if not isinstance(bad.get("ttl_seconds"), bool):
            with pytest.raises(ValidationError):
                ConnectorCredentialSecret.model_validate_json(json.dumps(bad))


def test_scope_id_base64_and_cipher_keys_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def run_all(fn: Any) -> list[Any]:
        results = []
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            results.append(fn())
        return results

    assert run_all(lambda: cc._validated_scope_id("project-a", "project_id")) == [
        "project-a",
        "project-a",
        "project-a",
    ]
    assert run_all(lambda: cc._validated_source_id("jira-a")) == ["jira-a", "jira-a", "jira-a"]

    bad_scopes: list[Any] = ["", "   ", " project-a", "x" * 201, 123]
    for bad_scope in bad_scopes:
        messages = []
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            with pytest.raises(ValueError) as exc:
                cc._validated_scope_id(bad_scope, "project_id")
            messages.append(str(exc.value))
        assert len(set(messages)) == 1
        assert messages[0] == "project_id must be a non-blank identifier of at most 200 characters"

    valid_b64_trailing_bits = "A" * 42 + "B="
    decoded = run_all(lambda: CredentialCipher._decode(valid_b64_trailing_bits))
    assert all(len(item) == 32 for item in decoded)

    for bad_b64 in ("not-base64!!", "A" * 43, base64.b64encode(os.urandom(16)).decode(), base64.b64encode(os.urandom(33)).decode()):
        messages = []
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            monkeypatch.setenv(MASTER_KEY_ENV_VAR, bad_b64)
            with pytest.raises(ValueError) as exc:
                CredentialCipher.from_environment()
            messages.append(str(exc.value))
        assert len(set(messages)) == 1

    key = os.urandom(32)
    for bad_keys, active_id in (
        ({}, "primary"),
        ({"other": key}, "primary"),
        ({"": key}, ""),
        ({"primary": os.urandom(16)}, "primary"),
    ):
        messages = []
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            with pytest.raises(ValueError) as exc:
                CredentialCipher(bad_keys, active_key_id=active_id)
            messages.append(str(exc.value))
        assert len(set(messages)) == 1


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_aad_encrypt_decrypt_and_service_roundtrip_with_redaction(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    cipher = make_cipher()
    assert cipher._aad("tenant-a", "jira-a") == b"connector-credentials/v1:tenant-a:jira-a"

    records = _MemoryRecords()
    service = ConnectorCredentialService(records, cipher)
    secret = ConnectorCredentialSecret.model_validate(
        secret_payload(token="ultra-secret-bearer-value")
    )
    saved = service.save("tenant-a", "alice", "project-a", "jira-a", secret)
    assert saved["key_id"] == DEFAULT_KEY_ID
    assert "ciphertext" not in saved
    assert "ultra-secret-bearer-value" not in repr(saved)

    connector = service.resolve("tenant-a", "project-a", "jira-a")
    assert connector.base_url == "https://source.example"
    assert connector.binding.tenant_id == "tenant-a"
    assert connector.binding.source_id == "jira-a"
    assert connector.secret_resolver(connector.binding.credential_ref) == {
        "token": "ultra-secret-bearer-value"
    }

    with pytest.raises(CredentialDecryptionError):
        cipher.decrypt("tenant-a", "jira-a", "missing-key", b"\x00" * 32)
    with pytest.raises(CredentialDecryptionError):
        cipher.decrypt("tenant-a", "jira-a", DEFAULT_KEY_ID, b"\x00" * 12)
    bad_blob: Any = "not-bytes"
    with pytest.raises(CredentialDecryptionError):
        cipher.decrypt("tenant-a", "jira-a", DEFAULT_KEY_ID, bad_blob)

    records.corrupt_ciphertext("tenant-a", "project-a", "jira-a")
    with pytest.raises(SanitizedServiceError) as bad_tag:
        service.resolve("tenant-a", "project-a", "jira-a")
    assert bad_tag.value.status_code == 409
    assert bad_tag.value.error_code == CONNECTOR_CREDENTIAL_INVALID

    unconfigured = ConnectorCredentialService(records, None)
    with pytest.raises(SanitizedServiceError) as no_key:
        unconfigured.save("tenant-a", "alice", "project-a", "jira-a", secret)
    assert no_key.value.status_code == 503
    assert no_key.value.error_code == CONNECTOR_CREDENTIALS_KEY_MISSING
    with pytest.raises(SanitizedServiceError) as unresolved:
        unconfigured.resolve("tenant-a", "project-a", "jira-a")
    assert unresolved.value.status_code == 409
    assert unresolved.value.error_code == REFRESH_CONNECTOR_UNRESOLVED


def test_shadow_logging_redacts_secrets_and_reports_statuses(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    master_b64 = base64.b64encode(os.urandom(32)).decode()
    monkeypatch.setenv(MASTER_KEY_ENV_VAR, master_b64)

    cipher = CredentialCipher.from_environment()
    assert cipher is not None
    records = _MemoryRecords()
    service = ConnectorCredentialService(records, cipher)
    secret_token = "shadow-secret-token-9988"
    secret = ConnectorCredentialSecret.model_validate(
        secret_payload(base_url="https://secret-host.example", token=secret_token)
    )
    service.save("tenant-a", "alice", "project-a", "jira-a", secret)
    service.resolve("tenant-a", "project-a", "jira-a")

    messages = [r.getMessage() for r in caplog.records if r.name == LOGGER]
    assert messages and all(msg == "rust_service_connector_credentials status=match" for msg in messages)
    assert secret_token not in caplog.text
    assert "secret-host.example" not in caplog.text
    assert master_b64 not in caplog.text

    caplog.clear()
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY.parent / "missing.exe"))
    validated = ConnectorCredentialSecret.model_validate(secret_payload(token=secret_token))
    assert validated.token == secret_token
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        "rust_service_connector_credentials status=rejected"
    ]
    assert secret_token not in caplog.text

    caplog.clear()
    monkeypatch.setattr(bridge, "extract_hostname_native", lambda _url: "wrong.example")
    assert validated.hostname == "source.example"
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        "rust_service_connector_credentials status=mismatch"
    ]

    caplog.clear()

    def boom() -> str:
        raise RuntimeError("unexpected oracle failure")

    with pytest.raises(RuntimeError, match="unexpected oracle failure"):
        bridge.dispatch_extract_hostname("https://source.example", boom)
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        "rust_service_connector_credentials status=python_error"
    ]


def test_binary_guards_and_fail_closed_rust_mode(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "invalid-mode")
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        ConnectorCredentialSecret.model_validate(secret_payload())

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, "")
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        ConnectorCredentialSecret.model_validate(secret_payload())

    monkeypatch.setenv(bridge.BINARY_ENV, "relative/worker.exe")
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        ConnectorCredentialSecret.model_validate(secret_payload())

    not_exe = tmp_path / "worker.bin"
    not_exe.write_bytes(b"")
    monkeypatch.setenv(bridge.BINARY_ENV, str(not_exe))
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        ConnectorCredentialSecret.model_validate(secret_payload())

    missing_exe = tmp_path / "missing.exe"
    monkeypatch.setenv(bridge.BINARY_ENV, str(missing_exe))
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        ConnectorCredentialSecret.model_validate(secret_payload())

    records = _MemoryRecords()
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    cipher = make_cipher()
    service = ConnectorCredentialService(records, cipher)
    service.save("tenant-a", "alice", "project-a", "jira-a", ConnectorCredentialSecret.model_validate(secret_payload()))
    monkeypatch.setenv(bridge.BINARY_ENV, str(missing_exe))
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        service.resolve("tenant-a", "project-a", "jira-a")

    real_exe = tmp_path / "real.exe"
    real_exe.write_bytes(b"")
    linked_dir = tmp_path / "linked"
    if os.name == "nt":
        import _winapi

        real_dir = tmp_path / "real"
        real_dir.mkdir()
        real_exe.replace(real_dir / real_exe.name)
        _winapi.CreateJunction(str(real_dir), str(linked_dir))
    else:
        linked_dir.symlink_to(tmp_path, target_is_directory=True)
    monkeypatch.setenv(bridge.BINARY_ENV, str(linked_dir / real_exe.name))
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.configured_binary()


def test_json_and_budget_rejections() -> None:
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(b"")

    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(b" " * (bridge.MAX_RESPONSE_BYTES + 1))

    dup = (
        b'{"protocol":"dataviz.service_connector_credentials.v1",'
        b'"protocol":"dataviz.service_connector_credentials.v1","status":"ok"}'
    )
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(dup)

    nan_payload = b'{"protocol":"dataviz.service_connector_credentials.v1","status":"ok","n":NaN}'
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(nan_payload)

    inf_payload = b'{"protocol":"dataviz.service_connector_credentials.v1","status":"ok","n":1e9999}'
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(inf_payload)

    wrong_proto = b'{"protocol":"wrong.v1","status":"ok"}'
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(wrong_proto)

    deep = b"[" * (bridge.MAX_RESPONSE_DEPTH + 2) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 2)
    with pytest.raises(bridge.RustServiceConnectorCredentialsError):
        bridge.parse_response(deep)

    bad_dup = (
        b'{"protocol":"dataviz.service_connector_credentials.v1",'
        b'"protocol":"dataviz.service_connector_credentials.v1","op":"build_aad"}'
    )
    proc_dup = subprocess.run(
        [str(BINARY)],
        input=bad_dup,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_dup.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = (
        b'{"protocol":"dataviz.service_connector_credentials.v1",'
        b'"op":"build_aad","tenant_id":"t","source_id":"s"} extra'
    )
    proc_trailing = subprocess.run(
        [str(BINARY)],
        input=trailing,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_trailing.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    bad_op = json.dumps({"protocol": bridge.PROTOCOL, "op": "unknown_op"}).encode("utf-8")
    proc_op = subprocess.run(
        [str(BINARY)],
        input=bad_op,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_op.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }

    oversized = b"{" + b" " * (bridge.MAX_REQUEST_BYTES + 8) + b"}"
    proc_big = subprocess.run(
        [str(BINARY)],
        input=oversized,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_big.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "input_budget",
    }
