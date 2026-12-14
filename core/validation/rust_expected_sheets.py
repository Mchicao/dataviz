from __future__ import annotations

import logging
import os
import re
import stat
import time
import zipfile
import zlib
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary, workspace_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.expected_sheets.v1"
MODE_ENV = "DATAVIZ_EXPECTED_SHEETS_MODE"
BINARY_ENV = "DATAVIZ_EXPECTED_SHEETS_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_ARCHIVE_BYTES = 64 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
MAX_ITEMS = 65_536
MAX_PATH_BYTES = 16_384
TIMEOUT_SECONDS = 10.0

_REPO_ROOT = Path(__file__).resolve().parents[2]
_XML_DECLARATION = re.compile(
    rb"<\?xml[^>]*?\bencoding\s*=\s*[\"']([A-Za-z][A-Za-z0-9._-]*)[\"']",
    re.DOTALL,
)
_INVALID_XML_CHAR = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\ufffe\uffff]")
_DTD_RE = re.compile(r"<!\s*(?:DOCTYPE|ENTITY)\b", re.IGNORECASE)
_UTF8_NAMES = frozenset({"utf-8", "utf8"})
_ASCII_COMPATIBLE_NAMES = frozenset(
    {"us-ascii", "ascii", "iso-8859-1", "latin-1", "latin1", "windows-1252", "cp1252"}
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustExpectedSheetsError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_expected_sheets",
    "Expected sheets",
    RustExpectedSheetsError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable.", Failure.RESPONSE_UNSUPPORTED: "{label} response status is invalid."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _default_binary() -> Path:
    return workspace_binary("dataviz-expected-sheets")


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _check_not_symlink_or_junction(path: Path) -> None:
    if path.is_symlink() or _is_junction(path):
        raise RustExpectedSheetsError(
            "Expected sheets must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise RustExpectedSheetsError(
            "Expected sheets must not traverse symlinks or junctions."
        )


def _check_path_hierarchy(path: Path) -> None:
    _check_not_symlink_or_junction(path)
    for parent in path.parents:
        _check_not_symlink_or_junction(parent)


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustExpectedSheetsError("Expected sheets path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustExpectedSheetsError("Expected sheets path must be valid UTF-8.") from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustExpectedSheetsError("Expected sheets path budget exceeded.")


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-expected-sheets", BINARY_ENV, RustExpectedSheetsError, "Expected sheets"
    )


def _bounded_read(stream: Any, limit: int) -> bytes:
    data = stream.read(limit + 1)
    if len(data) > limit:
        raise RustExpectedSheetsError("Expected sheets input exceeds its byte budget.")
    return data


def _validate_archive_member(name: str) -> None:
    _check_path_budget(name)
    if name.startswith(("/", "\\")):
        raise RustExpectedSheetsError("Expected sheets archive member must be relative.")
    member_path = Path(name)
    if member_path.is_absolute() or member_path.drive or member_path.root or ".." in member_path.parts:
        raise RustExpectedSheetsError("Expected sheets archive member escapes archive root.")


def _read_workbook_bytes(path: Path) -> bytes:
    suffix = path.suffix.lower()
    if suffix not in {".twb", ".twbx"}:
        raise RustExpectedSheetsError(f"Unsupported Tableau source suffix: {path.suffix}")
    try:
        st = path.lstat()
    except OSError:
        raise RustExpectedSheetsError("Expected sheets could not stat source file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustExpectedSheetsError("Expected sheets source must be a regular file.")
    try:
        if suffix == ".twbx":
            if st.st_size > MAX_ARCHIVE_BYTES:
                raise RustExpectedSheetsError("Expected sheets archive exceeds its byte budget.")
            with zipfile.ZipFile(path) as archive:
                names = archive.namelist()
                if len(names) > MAX_ITEMS:
                    raise RustExpectedSheetsError("Expected sheets archive entry budget exceeded.")
                for name in names:
                    _validate_archive_member(name)
                members = sorted(
                    (name for name in names if name.lower().endswith(".twb")),
                    key=lambda name: (len(Path(name).parts), name.casefold()),
                )
                if not members:
                    raise RustExpectedSheetsError(f"TWBX sin workbook TWB: {path}")
                member = members[0]
                info = archive.getinfo(member)
                if ((info.external_attr >> 16) & 0o170000) == stat.S_IFLNK:
                    raise RustExpectedSheetsError("Expected sheets archive member must not be a symlink.")
                if info.file_size > MAX_XML_BYTES:
                    raise RustExpectedSheetsError("Expected sheets XML exceeds its byte budget.")
                with archive.open(member) as stream:
                    return _bounded_read(stream, MAX_XML_BYTES)
        if st.st_size > MAX_XML_BYTES:
            raise RustExpectedSheetsError("Expected sheets XML exceeds its byte budget.")
        with path.open("rb") as stream:
            return _bounded_read(stream, MAX_XML_BYTES)
    except RustExpectedSheetsError:
        raise
    except (UnicodeError, zipfile.BadZipFile) as exc:
        raise RustExpectedSheetsError(f"Artefacto Tableau no parseable: {path}: {exc}") from exc
    except (OSError, RuntimeError, NotImplementedError, EOFError, zlib.error):
        raise RustExpectedSheetsError(
            f"Artefacto Tableau no parseable: {path}: workbook could not be read"
        ) from None


def _decode_workbook(data: bytes, path: Path) -> str:
    unparseable = f"Artefacto Tableau no parseable: {path}"
    bom = data.startswith(b"\xef\xbb\xbf")
    body = data[3:] if bom else data
    if body.startswith((b"\xff\xfe", b"\xfe\xff")) or b"\x00" in body[:4]:
        raise RustExpectedSheetsError(f"{unparseable}: unsupported encoding")
    declared = _XML_DECLARATION.match(body)
    if declared is not None:
        name = declared.group(1).decode("ascii").lower()
        if name not in _UTF8_NAMES and (
            bom or name not in _ASCII_COMPATIBLE_NAMES or not body.isascii()
        ):
            raise RustExpectedSheetsError(f"{unparseable}: unsupported encoding")
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        raise RustExpectedSheetsError(f"{unparseable}: invalid UTF-8") from None
    if _INVALID_XML_CHAR.search(text):
        raise RustExpectedSheetsError(f"{unparseable}: invalid XML character")
    if _DTD_RE.search(text):
        raise RustExpectedSheetsError(f"{unparseable}: XML DTD/DOCTYPE is forbidden")
    return text


def load_workbook_xml(source_path: str | Path) -> tuple[Path, str]:
    if not isinstance(source_path, (str, Path)):
        raise RustExpectedSheetsError("Expected sheets source_path must be a str or Path.")
    raw_path = Path(source_path)
    _check_path_budget(str(raw_path))
    _check_path_hierarchy(raw_path)
    if not raw_path.exists():
        raise FileNotFoundError(f"Archivo fuente Tableau no encontrado: {raw_path.resolve()}")
    try:
        st = raw_path.lstat()
    except OSError:
        raise FileNotFoundError(f"Archivo fuente Tableau no encontrado: {raw_path}") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(raw_path) or not stat.S_ISREG(st.st_mode):
        raise RustExpectedSheetsError("Expected sheets source must be a regular non-symlink file.")
    resolved = raw_path.resolve(strict=True)
    _check_path_hierarchy(resolved)
    return resolved, _decode_workbook(_read_workbook_bytes(resolved), resolved)


def _encode_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    if envelope.get("status") != "ok":
        _BRIDGE.rejected(envelope)
    return envelope


def _verify_str_list(value: Any, label: str) -> list[str]:
    if (
        not isinstance(value, list)
        or len(value) > MAX_ITEMS
        or not all(type(item) is str for item in value)
    ):
        raise RustExpectedSheetsError(f"Expected sheets {label} must be a list of strings.")
    return value


def _validate_created_sheets(hojas_creadas: Any) -> list[str | None]:
    if not isinstance(hojas_creadas, Sequence) or isinstance(hojas_creadas, (str, bytes)):
        raise RustExpectedSheetsError("hojas_creadas must be a sequence.")
    if len(hojas_creadas) > MAX_ITEMS:
        raise RustExpectedSheetsError("hojas_creadas budget exceeded.")
    normalized: list[str | None] = []
    for item in hojas_creadas:
        if item is None:
            normalized.append(None)
        elif type(item) is str:
            normalized.append(item)
        else:
            raise RustExpectedSheetsError("hojas_creadas entries must be strings or None.")
    return normalized


def _validate_expected_sheets(hojas_esperadas: Any) -> list[str]:
    if not isinstance(hojas_esperadas, Sequence) or isinstance(hojas_esperadas, (str, bytes)):
        raise RustExpectedSheetsError("hojas_esperadas must be a sequence of strings.")
    if len(hojas_esperadas) > MAX_ITEMS:
        raise RustExpectedSheetsError("hojas_esperadas budget exceeded.")
    out: list[str] = []
    for item in hojas_esperadas:
        if type(item) is not str:
            raise RustExpectedSheetsError("hojas_esperadas entries must be strings.")
        out.append(item)
    return out


def cargar_hojas_native(
    override_path: Path | None = None,
    default_sheets: Sequence[str] | None = None,
) -> list[str]:
    target = (
        override_path
        if override_path is not None
        else _REPO_ROOT / "config" / "hojas_esperadas.local.json"
    )
    if not isinstance(target, Path):
        raise RustExpectedSheetsError("override_path must be a Path.")
    _check_path_budget(str(target))
    _check_path_hierarchy(target)
    override_exists = False
    override_readable = False
    override_text = ""
    if target.exists():
        override_exists = True
        try:
            st = target.lstat()
        except OSError:
            st = None
        if st is not None:
            if stat.S_ISLNK(st.st_mode) or _is_junction(target):
                raise RustExpectedSheetsError("Expected sheets override must not be a symlink.")
            if stat.S_ISREG(st.st_mode):
                if st.st_size > MAX_FILE_BYTES:
                    raise RustExpectedSheetsError(
                        "Expected sheets override exceeds its byte budget."
                    )
                try:
                    with target.open("rb") as stream:
                        raw = _bounded_read(stream, MAX_FILE_BYTES)
                    override_text = raw.decode("utf-8")
                    override_readable = True
                except RustExpectedSheetsError:
                    raise
                except (OSError, UnicodeDecodeError):
                    override_readable = False
                    override_text = ""
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "op": "cargar_hojas",
        "override_exists": override_exists,
        "override_readable": override_readable,
        "override_text": override_text,
    }
    if default_sheets is not None:
        request["default_sheets"] = _validate_expected_sheets(default_sheets)
    resp = parse_response(_invoke(_encode_request(request)))
    if set(resp) != {"protocol", "status", "hojas"}:
        raise RustExpectedSheetsError("Expected sheets cargar_hojas response shape invalid.")
    return _verify_str_list(resp["hojas"], "hojas")


def normalizar_native(nombre: str) -> str:
    if type(nombre) is not str:
        raise RustExpectedSheetsError("nombre must be a string.")
    resp = parse_response(
        _invoke(
            _encode_request(
                {
                    "protocol": PROTOCOL,
                    "op": "normalizar",
                    "nombre": nombre,
                }
            )
        )
    )
    if set(resp) != {"protocol", "status", "normalizado"} or type(resp["normalizado"]) is not str:
        raise RustExpectedSheetsError("Expected sheets normalizar response shape invalid.")
    return resp["normalizado"]


def obtener_hojas_faltantes_native(
    hojas_creadas: Sequence[Any],
    hojas_esperadas: Sequence[str] | None = None,
) -> list[str]:
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "op": "obtener_hojas_faltantes",
        "hojas_creadas": _validate_created_sheets(hojas_creadas),
    }
    if hojas_esperadas is not None:
        request["hojas_esperadas"] = _validate_expected_sheets(hojas_esperadas)
    resp = parse_response(_invoke(_encode_request(request)))
    if set(resp) != {"protocol", "status", "faltantes"}:
        raise RustExpectedSheetsError("Expected sheets faltantes response shape invalid.")
    return _verify_str_list(resp["faltantes"], "faltantes")


def obtener_hojas_extras_native(
    hojas_creadas: Sequence[Any],
    hojas_esperadas: Sequence[str] | None = None,
) -> list[str]:
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "op": "obtener_hojas_extras",
        "hojas_creadas": _validate_created_sheets(hojas_creadas),
    }
    if hojas_esperadas is not None:
        request["hojas_esperadas"] = _validate_expected_sheets(hojas_esperadas)
    resp = parse_response(_invoke(_encode_request(request)))
    if set(resp) != {"protocol", "status", "extras"}:
        raise RustExpectedSheetsError("Expected sheets extras response shape invalid.")
    return _verify_str_list(resp["extras"], "extras")


def extraer_hojas_esperadas_native(source_path: str | Path) -> list[str]:
    _resolved, xml = load_workbook_xml(source_path)
    resp = parse_response(
        _invoke(
            _encode_request(
                {
                    "protocol": PROTOCOL,
                    "op": "extraer_hojas_esperadas",
                    "xml": xml,
                }
            )
        )
    )
    if set(resp) != {"protocol", "status", "hojas"}:
        raise RustExpectedSheetsError("Expected sheets extraer_hojas response shape invalid.")
    return _verify_str_list(resp["hojas"], "hojas")


extract_expected_sheets_native = extraer_hojas_esperadas_native


def _equal(left: Any, right: Any) -> bool:
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return list(left) == list(right) and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    if isinstance(left, tuple) and isinstance(right, tuple):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_equal)


def dispatch_cargar_hojas(
    override_path: Path,
    default_sheets: Sequence[str],
    oracle: Callable[[], list[str]],
) -> list[str]:
    return _dispatch(
        oracle,
        lambda: cargar_hojas_native(override_path, default_sheets),
    )


def dispatch_normalizar(
    nombre: str,
    oracle: Callable[[str], str],
) -> str:
    return _dispatch(
        lambda: oracle(nombre),
        lambda: normalizar_native(nombre),
    )


def dispatch_obtener_hojas_faltantes(
    hojas_creadas: list[Any],
    hojas_esperadas: Sequence[str],
    oracle: Callable[[list[Any]], list[str]],
) -> list[str]:
    return _dispatch(
        lambda: oracle(hojas_creadas),
        lambda: obtener_hojas_faltantes_native(hojas_creadas, hojas_esperadas),
    )


def dispatch_obtener_hojas_extras(
    hojas_creadas: list[Any],
    hojas_esperadas: Sequence[str],
    oracle: Callable[[list[Any]], list[str]],
) -> list[str]:
    return _dispatch(
        lambda: oracle(hojas_creadas),
        lambda: obtener_hojas_extras_native(hojas_creadas, hojas_esperadas),
    )


def dispatch_extraer_hojas_esperadas(
    source_path: str | Path,
    oracle: Callable[[str | Path], list[str]],
) -> list[str]:
    return _dispatch(
        lambda: oracle(source_path),
        lambda: extraer_hojas_esperadas_native(source_path),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ARCHIVE_BYTES",
    "MAX_FILE_BYTES",
    "MAX_ITEMS",
    "MAX_PATH_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustExpectedSheetsError",
    "TIMEOUT_SECONDS",
    "cargar_hojas_native",
    "configured_binary",
    "configured_mode",
    "dispatch_cargar_hojas",
    "dispatch_extraer_hojas_esperadas",
    "dispatch_normalizar",
    "dispatch_obtener_hojas_extras",
    "dispatch_obtener_hojas_faltantes",
    "extract_expected_sheets_native",
    "extraer_hojas_esperadas_native",
    "load_workbook_xml",
    "normalizar_native",
    "obtener_hojas_extras_native",
    "obtener_hojas_faltantes_native",
    "parse_response",
]
