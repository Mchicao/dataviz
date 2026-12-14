from __future__ import annotations

import copy
import hashlib
import logging
import math
import re
import stat
import time
import zipfile
import zlib
from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary, workspace_binary
from core.rust_bridge import BridgeLimits, RustBridge

PROTOCOL = "dataviz.visual_origin_oracle.v1"
MODE_ENV = "DATAVIZ_VISUAL_ORIGIN_ORACLE_MODE"
BINARY_ENV = "DATAVIZ_VISUAL_ORIGIN_ORACLE_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_MEMBER_BYTES = 4096
MAX_RESPONSE_DEPTH = 16
MAX_RESPONSE_NODES = 4_000_000
TIMEOUT_SECONDS = 15.0

_REPO_ROOT = Path(__file__).resolve().parents[2]
_XML_DECLARATION = re.compile(
    rb"<\?xml[^>]*?\bencoding\s*=\s*[\"']([A-Za-z][A-Za-z0-9._-]*)[\"']", re.DOTALL
)
_INVALID_XML_CHAR = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f￾￿]")
_UTF8_NAMES = frozenset({"utf-8", "utf8"})
_ASCII_COMPATIBLE_NAMES = frozenset(
    {"us-ascii", "ascii", "iso-8859-1", "latin-1", "latin1", "windows-1252", "cp1252"}
)
_PLAN_KEYS = ("schema_version", "description", "pages", "visuals", "interactions", "metadata")
_PAGE_KEYS = ("name", "page_id", "visuals_count")
_VISUAL_KEYS = ("name", "kind", "page", "title", "data_roles", "geometry")
_GEOMETRY_KEYS = ("x", "y", "width", "height", "z_index", "layout_mode")
_METADATA_KEYS = ("oracle_source", "workbook_member", "source_counts", "not_evaluable")
_COUNT_KEYS = ("dashboards", "worksheets", "stories", "parameters", "visuals")
_ISSUE_KEYS = ("fact", "scope", "status", "cause")
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustVisualOriginOracleError(ValueError):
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
    "rust_visual_origin_oracle",
    "Visual origin oracle",
    RustVisualOriginOracleError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _default_binary() -> Path:
    return workspace_binary("dataviz-visual-origin-oracle")


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-visual-origin-oracle", BINARY_ENV, RustVisualOriginOracleError, "Visual origin oracle",
        check_override_parents=False,
    )


def _source_path(source_path: str | Path) -> Path:
    path = Path(source_path).resolve()
    if not path.is_file():
        raise FileNotFoundError(f"Archivo fuente Tableau no encontrado: {path}")
    return path


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    try:
        with path.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
    except OSError:
        raise RustVisualOriginOracleError(
            "Visual origin oracle could not hash the source."
        ) from None
    return digest.hexdigest()


def _bounded_read(stream: Any) -> bytes:
    data = stream.read(MAX_XML_BYTES + 1)
    if len(data) > MAX_XML_BYTES:
        raise RustVisualOriginOracleError("Visual origin oracle XML exceeds its byte budget.")
    return data


def _read_workbook_bytes(path: Path) -> tuple[bytes, str]:
    try:
        if path.suffix.lower() == ".twbx":
            with zipfile.ZipFile(path) as archive:
                members = sorted(
                    (name for name in archive.namelist() if name.lower().endswith(".twb")),
                    key=lambda name: (len(Path(name).parts), name.casefold()),
                )
                if not members:
                    raise RustVisualOriginOracleError(f"TWBX sin workbook TWB: {path}")
                member = members[0]
                if archive.getinfo(member).file_size > MAX_XML_BYTES:
                    raise RustVisualOriginOracleError(
                        "Visual origin oracle XML exceeds its byte budget."
                    )
                with archive.open(member) as stream:
                    return _bounded_read(stream), member
        st = path.stat()
        if not stat.S_ISREG(st.st_mode):
            raise RustVisualOriginOracleError("Visual origin oracle source must be a regular file.")
        if st.st_size > MAX_XML_BYTES:
            raise RustVisualOriginOracleError("Visual origin oracle XML exceeds its byte budget.")
        with path.open("rb") as stream:
            return _bounded_read(stream), path.name
    except RustVisualOriginOracleError:
        raise
    except (UnicodeError, zipfile.BadZipFile) as exc:
        raise RustVisualOriginOracleError(f"Artefacto Tableau no parseable: {path}: {exc}") from exc
    except (OSError, RuntimeError, NotImplementedError, EOFError, zlib.error):
        raise RustVisualOriginOracleError(
            f"Artefacto Tableau no parseable: {path}: workbook could not be read"
        ) from None


def _decode_workbook(data: bytes, path: Path) -> str:
    unparseable = f"Artefacto Tableau no parseable: {path}"
    bom = data.startswith(b"\xef\xbb\xbf")
    body = data[3:] if bom else data
    if body.startswith((b"\xff\xfe", b"\xfe\xff")) or b"\x00" in body[:4]:
        raise RustVisualOriginOracleError(f"{unparseable}: unsupported encoding")
    declared = _XML_DECLARATION.match(body)
    if declared is not None:
        name = declared.group(1).decode("ascii").lower()
        if name not in _UTF8_NAMES and (
            bom or name not in _ASCII_COMPATIBLE_NAMES or not body.isascii()
        ):
            raise RustVisualOriginOracleError(f"{unparseable}: unsupported encoding")
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        raise RustVisualOriginOracleError(f"{unparseable}: invalid UTF-8") from None
    if _INVALID_XML_CHAR.search(text):
        raise RustVisualOriginOracleError(f"{unparseable}: invalid XML character")
    return text


def _load_workbook(path: Path) -> tuple[str, str]:
    data, member = _read_workbook_bytes(path)
    if len(member.encode("utf-8", "surrogatepass")) > MAX_MEMBER_BYTES:
        raise RustVisualOriginOracleError("Visual origin oracle workbook member name is too long.")
    return _decode_workbook(data, path), member


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any], path: Path, result_key: str) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    status = response.get("status")
    if status == "ok" and set(response) == {"protocol", "status", result_key}:
        return response[result_key]
    if status == "rejected" and set(response) == {"protocol", "status", "reason"}:
        if response["reason"] == "invalid_xml":
            raise RustVisualOriginOracleError(
                f"Artefacto Tableau no parseable: {path}: invalid XML"
            )
    _BRIDGE.rejected(response)


def _invalid(detail: str) -> RustVisualOriginOracleError:
    return RustVisualOriginOracleError(f"Visual origin oracle response {detail} is invalid.")


def _require_keys(value: Any, keys: tuple[str, ...], detail: str) -> dict[str, Any]:
    if type(value) is not dict or tuple(value) != keys:
        raise _invalid(detail)
    return value


def _require_list(value: Any, detail: str) -> list[Any]:
    if type(value) is not list:
        raise _invalid(detail)
    return value


def _require_count(value: Any, detail: str) -> int:
    if type(value) is not int or value < 0:
        raise _invalid(detail)
    return value


def _require_text_map(value: Any, detail: str, *, nonempty: bool) -> dict[str, str]:
    if type(value) is not dict:
        raise _invalid(detail)
    for key, item in value.items():
        if type(item) is not str or (nonempty and (not key or not item)):
            raise _invalid(detail)
    return value


def _validate_geometry(value: Any) -> None:
    if value == {} and type(value) is dict:
        return
    geometry = _require_keys(value, _GEOMETRY_KEYS, "geometry")
    for key in ("x", "y", "width", "height"):
        if type(geometry[key]) is not float or not math.isfinite(geometry[key]):
            raise _invalid("geometry")
    if geometry["width"] <= 0 or geometry["height"] <= 0:
        raise _invalid("geometry")
    if type(geometry["z_index"]) is not int or geometry["layout_mode"] not in {"floating", "tiled"}:
        raise _invalid("geometry")


def _validate_plan(value: Any, member: str) -> dict[str, Any]:
    plan = _require_keys(value, _PLAN_KEYS, "plan")
    if (
        plan["schema_version"] != "1.0.0"
        or plan["description"] != "Tableau origin visual oracle reference payload"
        or plan["interactions"] != []
        or type(plan["interactions"]) is not list
    ):
        raise _invalid("plan")
    pages = _require_list(plan["pages"], "pages")
    visuals = _require_list(plan["visuals"], "visuals")
    page_total = 0
    for page in pages:
        _require_keys(page, _PAGE_KEYS, "page")
        if type(page["name"]) is not str or page["page_id"] != page["name"]:
            raise _invalid("page")
        page_total += _require_count(page["visuals_count"], "page")
    for visual in visuals:
        _require_keys(visual, _VISUAL_KEYS, "visual")
        if any(type(visual[key]) is not str for key in ("name", "kind", "page", "title")):
            raise _invalid("visual")
        _require_text_map(visual["data_roles"], "data_roles", nonempty=False)
        _validate_geometry(visual["geometry"])
    metadata = _require_keys(plan["metadata"], _METADATA_KEYS, "metadata")
    if metadata["oracle_source"] != "raw_twb_xml" or metadata["workbook_member"] != member:
        raise _invalid("metadata")
    counts = _require_keys(metadata["source_counts"], _COUNT_KEYS, "source_counts")
    for key in _COUNT_KEYS:
        _require_count(counts[key], "source_counts")
    if counts["visuals"] != len(visuals) or page_total != len(visuals):
        raise _invalid("source_counts")
    for item in _require_list(metadata["not_evaluable"], "not_evaluable"):
        _require_keys(item, _ISSUE_KEYS, "not_evaluable")
        if any(type(item[key]) is not str for key in _ISSUE_KEYS):
            raise _invalid("not_evaluable")
        if item["status"] != "not_evaluable":
            raise _invalid("not_evaluable")
    return plan


def parameter_captions_native(source_path: str | Path) -> dict[str, str]:
    path = _source_path(source_path)
    xml, _ = _load_workbook(path)
    captions = _execute(
        {"protocol": PROTOCOL, "op": "parameter_captions", "xml": xml}, path, "captions"
    )
    return _require_text_map(captions, "captions", nonempty=True)


def patch_parameter_control_titles_native(
    reference_payload: dict[str, Any],
    source_path: str | Path,
    apply: Callable[[dict[str, Any], dict[str, str]], dict[str, Any]],
) -> dict[str, Any]:
    patched = copy.deepcopy(reference_payload)
    return apply(patched, parameter_captions_native(source_path))


def extract_origin_oracle_native(
    source_path: str | Path,
    *,
    case_id: str | None = None,
    workspace_root: str | Path | None = None,
) -> dict[str, Any]:
    path = _source_path(source_path)
    source_sha256 = _sha256(path)
    cid = case_id or path.stem
    xml, member = _load_workbook(path)
    plan = _validate_plan(
        _execute(
            {
                "protocol": PROTOCOL,
                "op": "extract_origin_plan",
                "xml": xml,
                "workbook_member": member,
            },
            path,
            "plan",
        ),
        member,
    )
    provenance_root = Path(workspace_root).resolve() if workspace_root else _REPO_ROOT
    source_artifact = (
        path.relative_to(provenance_root) if path.is_relative_to(provenance_root) else path
    )
    return {
        "case_id": cid,
        "source_artifact": str(source_artifact).replace("\\", "/"),
        "source_sha256": source_sha256,
        "generated_at": datetime.now(UTC).isoformat(),
        "origin": "tableau",
        "plan": plan,
        "results": {
            "visuals": {},
        },
    }


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    visited: set[tuple[int, int]] = set()
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if isinstance(a, (Mapping, list, tuple)):
            pair = (id(a), id(b))
            if pair in visited:
                continue
            visited.add(pair)
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if list(a) != list(b):
                return False
            pending.extend((a[key], b[key]) for key in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def _same_payload(left: Any, right: Any) -> bool:
    if type(left) is not dict or type(right) is not dict:
        return _same(left, right)
    if "generated_at" not in left or "generated_at" not in right:
        return _same(left, right)
    if type(left["generated_at"]) is not str or type(right["generated_at"]) is not str:
        return False
    return _same({**left, "generated_at": ""}, {**right, "generated_at": ""})


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[Any, Any], bool] = _same,
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=same)


def dispatch_parameter_captions(
    source_path: str | Path,
    oracle: Callable[[str | Path], dict[str, str]],
) -> dict[str, str]:
    return _dispatch(
        lambda: oracle(source_path),
        lambda: parameter_captions_native(source_path),
    )


def dispatch_patch_parameter_control_titles(
    reference_payload: dict[str, Any],
    source_path: str | Path,
    oracle: Callable[[dict[str, Any], str | Path], dict[str, Any]],
    apply: Callable[[dict[str, Any], dict[str, str]], dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(reference_payload, source_path),
        lambda: patch_parameter_control_titles_native(reference_payload, source_path, apply),
    )


def dispatch_extract_origin_oracle(
    source_path: str | Path,
    *,
    case_id: str | None,
    workspace_root: str | Path | None,
    oracle: Callable[..., dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(source_path, case_id=case_id, workspace_root=workspace_root),
        lambda: extract_origin_oracle_native(
            source_path, case_id=case_id, workspace_root=workspace_root
        ),
        _same_payload,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_MEMBER_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustVisualOriginOracleError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_extract_origin_oracle",
    "dispatch_parameter_captions",
    "dispatch_patch_parameter_control_titles",
    "extract_origin_oracle_native",
    "parameter_captions_native",
    "parse_response",
    "patch_parameter_control_titles_native",
]
