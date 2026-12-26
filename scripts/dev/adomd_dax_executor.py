
from __future__ import annotations

import argparse
import json
import shlex
import subprocess
import sys
from collections.abc import Iterable
from pathlib import Path

TRACE_FIELDS = (
    "visual_id",
    "measure",
    "query",
    "status",
    "value",
    "cause",
)
VALID_STATUSES = ("executed", "error", "skipped")


class DependencyMissingError(RuntimeError):
    pass

_CIM_QUERY = (
    "Get-CimInstance Win32_Process | "
    "Select-Object ProcessId,ParentProcessId,Name,CommandLine | "
    "ConvertTo-Json -Compress -AsArray"
)


def _process_snapshot() -> dict[int, dict[str, object]]:
    try:
        out = subprocess.run(
            ["pwsh", "-NoProfile", "-Command", _CIM_QUERY],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=20,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return {}
    try:
        rows = json.loads(out.stdout or "[]")
    except json.JSONDecodeError:
        return {}
    if isinstance(rows, dict):
        rows = [rows]
    snapshot: dict[int, dict[str, object]] = {}
    for row in rows:
        try:
            snapshot[int(row["ProcessId"])] = {
                "name": str(row.get("Name") or "").lower(),
                "cmdline": row.get("CommandLine"),
                "ppid": int(row.get("ParentProcessId") or 0),
            }
        except (KeyError, TypeError, ValueError):
            continue
    return snapshot


def _list_msmdsrv_pids() -> list[tuple[int, int]]:
    snapshot = _process_snapshot()
    return [
        (pid, int(info["ppid"]))
        for pid, info in snapshot.items()
        if info["name"] == "msmdsrv.exe"
    ]


def _process_name(pid: int) -> str | None:
    info = _process_snapshot().get(pid)
    return str(info["name"]) if info else None


def _process_command_line(pid: int) -> str | None:
    info = _process_snapshot().get(pid)
    cmdline = info.get("cmdline") if info else None
    return str(cmdline) if cmdline else None


def _parse_session_dir(command_line: str) -> str | None:
    tokens = shlex.split(command_line, posix=False)
    for i, tok in enumerate(tokens):
        if tok == "-s" and i + 1 < len(tokens):
            return _strip_quotes(tokens[i + 1])
        arg = _strip_quotes(tok)
        if arg.startswith("-s") and len(arg) > 2:
            return _strip_quotes(arg[2:])
    return None


def _strip_quotes(value: str) -> str:
    return value.strip('"').strip("'")


def _read_port_file(session_dir: str) -> int | None:
    port_file = Path(session_dir) / "msmdsrv.port.txt"
    try:
        raw = port_file.read_bytes()
        text = (raw.decode("utf-16-le") if b"\x00" in raw else raw.decode("utf-8")).strip()
        port = int(text)
    except (OSError, ValueError, UnicodeDecodeError):
        return None
    if 1 <= port <= 65535:
        return port
    return None


def _discover_as_port_from(pairs: list[tuple[int, int]],
                           name_of=_process_name,
                           cmdline_of=_process_command_line) -> int | None:
    for pid, ppid in pairs:
        parent = name_of(ppid) if ppid else None
        if parent != "pbidesktop.exe":
            continue
        cmdline = cmdline_of(pid)
        if not cmdline:
            continue
        session_dir = _parse_session_dir(cmdline)
        if not session_dir:
            continue
        port = _read_port_file(session_dir)
        if port is not None:
            return port
    return None


def discover_as_port() -> int | None:
    return _discover_as_port_from(_list_msmdsrv_pids())


def execute_dax(port: int, query: str) -> list[dict]:
    try:
        _reference_adomd_dll()
        from pyadomd import Pyadomd
    except ImportError as exc:
        raise DependencyMissingError(
            f"pyadomd no está instalado: uv add pyadomd ({exc})"
        ) from exc

    conn_str = f"Provider=MSOLAP;Data Source=localhost:{port}"
    with Pyadomd(conn_str) as conn:
        with conn.cursor().execute(query) as cursor:
            columns = [d[0] for d in cursor.description]
            return [dict(zip(columns, row)) for row in cursor.fetchall()]

_ADOMD_DLL_ROOTS = (
    Path(r"C:\Windows\Microsoft.NET\assembly\GAC_MSIL\Microsoft.AnalysisServices.AdomdClient"),
    Path(r"C:\Program Files\Microsoft Analysis Services\ADOMD"),
)

_DLL_NAME = "Microsoft.AnalysisServices.AdomdClient.dll"


def _find_adomd_dll() -> Path | None:
    gac_root = _ADOMD_DLL_ROOTS[0]
    if gac_root.is_dir():
        candidates = sorted(gac_root.glob(f"v4.0_*/{_DLL_NAME}"))
        if candidates:
            return candidates[-1]
    for root in _ADOMD_DLL_ROOTS[1:]:
        candidate = root / _DLL_NAME
        if candidate.is_file():
            return candidate
    return None


def _reference_adomd_dll() -> None:
    dll = _find_adomd_dll()
    if dll is None:
        return
    import clr

    try:
        clr.AddReference(str(dll))
    except Exception:
        pass


def write_trace(rows: Iterable[dict], path: Path) -> None:
    with path.open("w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False, default=str))
            fh.write("\n")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Spike ADOMD: descubrir el puerto msmdsrv de PBIDesktop y ejecutar DAX.\n\nContrato local del paquete DVZ-DAX-TRACE-001:\n- ``discover_as_port()`` inspecciona procesos ``msmdsrv.exe`` existentes y solo\n  acepta el hijo de PBIDesktop; lee ``<dir-de-sesión>/msmdsrv.port.txt``.\n- ``execute_dax(port, query)`` ejecuta una consulta EVALUATE vía pyadomd\n  (import diferido) y devuelve filas como dicts sin alterarlas.\n- ``write_trace(rows, path)`` escribe un JSONL UTF-8 con el contrato\n  {visual_id, measure, query, status, value, cause}.\n- CLI: ``--discover-port`` | ``--execute --query Q --port P``.\n\nSolo stdlib; pyadomd se importa dentro de ``execute_dax`` y nunca se agrega\nal pyproject (es responsabilidad del entorno local que lo tenga).\n")
    parser.add_argument("--discover-port", action="store_true",
                        help="Imprime el puerto entero o NO_INSTANCE")
    parser.add_argument("--execute", action="store_true",
                        help="Ejecuta --query contra --port e imprime JSON")
    parser.add_argument("--query", help="Consulta DAX (EVALUATE)")
    parser.add_argument("--port", type=int, help="Puerto AS del msmdsrv")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = _build_parser().parse_args(argv)
    if args.discover_port:
        port = discover_as_port()
        print(port if port is not None else "NO_INSTANCE")
        return 0
    if args.execute:
        if not args.query or args.port is None:
            print("--execute requiere --query y --port", file=sys.stderr)
            return 2
        rows = execute_dax(args.port, args.query)
        print(json.dumps(rows, ensure_ascii=False, default=str))
        return 0
    _build_parser().print_help()
    return 1

if __name__ == "__main__":
    raise SystemExit(main())
