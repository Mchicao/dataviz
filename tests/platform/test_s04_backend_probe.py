
from __future__ import annotations

import pytest

from scripts import probe_s04_backends as probe


def test_probe_rejects_non_loopback_hosts() -> None:
    with pytest.raises(ValueError, match="loopback"):
        probe.probe_backend("postgres", host="db.example.invalid")


def test_probe_reports_missing_local_listener(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(probe, "_probe_socket", lambda *_args: (False, "no local TCP listener"))
    result = probe.probe_backend("postgres")
    assert result.status == "unavailable"
    assert result.socket_reachable is False


def test_probe_reports_missing_python_driver(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(probe, "_probe_socket", lambda *_args: (True, "connected"))
    monkeypatch.setattr(probe, "_driver_installed", lambda _backend: False)
    result = probe.probe_backend("sqlserver")
    assert result.status == "blocked"
    assert "pyodbc" in result.detail


def test_error_redaction_removes_connection_passwords() -> None:
    message = probe._redact_error(
        "password=top-secret; postgresql://user:top-secret@localhost/db"
    )
    assert "top-secret" not in message
    assert "<redacted>" in message
