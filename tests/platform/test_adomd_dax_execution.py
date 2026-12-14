
from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "dev"))

from adomd_dax_executor import (
    DependencyMissingError,
    _discover_as_port_from,
    _parse_session_dir,
    _read_port_file,
    discover_as_port,
    execute_dax,
    write_trace,
)

LIVE_PORT = discover_as_port()
PYADOMD_AVAILABLE = importlib.util.find_spec("pyadomd") is not None
PBLIVE = pytest.mark.skipif(
    LIVE_PORT is None or not PYADOMD_AVAILABLE,
    reason="no live PBID instance or pyadomd dependency",
)


def test_parse_session_dir_from_fixture_cmdline(tmp_path: Path) -> None:
    session = tmp_path / "session42"
    session.mkdir()
    (session / "msmdsrv.port.txt").write_text("51337\n", encoding="utf-8")
    cmdline = (
        '"C:\\Program Files\\...\\msmdsrv.exe" -s "'
        + str(session)
        + '" -n "PBIX123" ...'
    )
    parsed = _parse_session_dir(cmdline)
    assert parsed is not None
    assert _read_port_file(parsed) == 51337


def test_read_port_file_utf16_le_without_bom(tmp_path: Path) -> None:
    (tmp_path / "msmdsrv.port.txt").write_bytes("55584".encode("utf-16-le"))
    assert _read_port_file(str(tmp_path)) == 55584


def test_discover_without_processes_returns_none() -> None:
    assert _discover_as_port_from([]) is None


def test_discover_ignores_msmdsrv_without_pbid_parent(tmp_path: Path) -> None:
    session = tmp_path
    (session / "msmdsrv.port.txt").write_text("60000", encoding="utf-8")
    pairs = [(100, 200)]
    cmdline = f'msmdsrv.exe -s "{session}"'
    result = _discover_as_port_from(
        pairs,
        name_of=lambda pid: "explorer.exe" if pid == 200 else "msmdsrv.exe",
        cmdline_of=lambda pid: cmdline if pid == 100 else None,
    )
    assert result is None


def test_discover_accepts_pbid_child(tmp_path: Path) -> None:
    (tmp_path / "msmdsrv.port.txt").write_text("51000", encoding="utf-8")
    pairs = [(101, 202)]
    cmdline = f'msmdsrv.exe -s "{tmp_path}"'
    result = _discover_as_port_from(
        pairs,
        name_of=lambda pid: "pbidesktop.exe" if pid == 202 else "msmdsrv.exe",
        cmdline_of=lambda pid: cmdline if pid == 101 else None,
    )
    assert result == 51000


def test_discover_rejects_invalid_port(tmp_path: Path) -> None:
    (tmp_path / "msmdsrv.port.txt").write_text("no-es-puerto", encoding="utf-8")
    pairs = [(101, 202)]
    cmdline = f'msmdsrv.exe -s "{tmp_path}"'
    result = _discover_as_port_from(
        pairs,
        name_of=lambda pid: "pbidesktop.exe" if pid == 202 else None,
        cmdline_of=lambda pid: cmdline if pid == 101 else None,
    )
    assert result is None


def test_write_trace_jsonl_contract(tmp_path: Path) -> None:
    rows = [
        {"visual_id": "v1", "measure": "Sales", "query": "EVALUATE 1",
         "status": "executed", "value": 3.5, "cause": None},
        {"visual_id": "v2", "measure": "Margin", "query": "EVALUATE 2",
         "status": "error", "value": None, "cause": "conn refused"},
    ]
    path = tmp_path / "trace.jsonl"
    write_trace(rows, path)
    lines = path.read_text(encoding="utf-8").splitlines()
    assert len(lines) == 2
    parsed = [json.loads(line) for line in lines]
    assert parsed == rows
    assert parsed[0]["status"] == "executed"
    assert parsed[1]["cause"] == "conn refused"


@PBLIVE
def test_execute_dax_live() -> None:
    rows = execute_dax(LIVE_PORT, "EVALUATE ROW(\"x\", 1)")
    assert rows and rows[0].get("x", rows[0].get("[x]")) == 1


def test_execute_dax_missing_dependency_message() -> None:
    try:
        import pyadomd
        pytest.skip("pyadomd instalado; no se puede probar el fallo")
    except ImportError:
        pass
    with pytest.raises(DependencyMissingError, match=r"uv add pyadomd"):
        execute_dax(1234, "EVALUATE 1")
