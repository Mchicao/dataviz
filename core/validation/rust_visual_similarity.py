from __future__ import annotations

import base64
import json
import logging
import os
import stat
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from core.rust_binary import workspace_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge
from core.validation.visual_similarity import (
    ComparisonStatus,
    RegionComparison,
    VisualComparison,
    VisualRegion,
)

PROTOCOL = "dataviz.visual_similarity.v1"
MODE_ENV = "DATAVIZ_VISUAL_SIMILARITY_MODE"
BINARY_ENV = "DATAVIZ_VISUAL_SIMILARITY_BINARY"
MAX_BUFFER_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 48 * 1024 * 1024
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_REGIONS = 4096
MAX_RESPONSE_DEPTH = 8
TIMEOUT_SECONDS = 10.0

_RESULT_STATUSES = frozenset({"passed", "warning", "failed"})
_RESPONSE_KEYS = frozenset({"protocol", "status", "result"})
_RESULT_KEYS = frozenset({"page_id", "status", "regions"})
_REGION_KEYS = frozenset({"name", "status", "mean_difference", "changed_ratio", "ink_loss"})
_logger = logging.getLogger(__name__)


class RustVisualSimilarityError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        None,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_visual_similarity",
    "visual similarity",
    RustVisualSimilarityError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def _fail(message: str) -> RustVisualSimilarityError:
    return RustVisualSimilarityError(f"visual similarity {message}")


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _default_binary() -> Path:
    return workspace_binary("dataviz-visual-similarity")


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if BINARY_ENV in os.environ and (not raw or "\x00" in raw):
        raise _fail("binary requires an absolute regular executable.")
    binary = Path(raw) if raw else _default_binary()
    if not binary.is_absolute() or binary.is_symlink() or _is_junction(binary):
        raise _fail("binary requires an absolute non-symlink executable path.")
    try:
        st = binary.lstat()
    except OSError:
        raise _fail("binary does not exist.") from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise _fail("binary must be a regular file.")
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise _fail("binary must be a .exe on Windows.")
    elif not os.access(binary, os.X_OK):
        raise _fail("binary must be executable.")
    return binary


def _buffer(value: Any, label: str) -> bytes | bytearray | memoryview:
    if isinstance(value, (bytes, bytearray)):
        return value
    if isinstance(value, memoryview):
        try:
            usable = value.format == "B" and value.ndim == 1 and value.c_contiguous
        except ValueError:
            usable = False
        if usable:
            return value
    raise _fail(f"{label} must be bytes, bytearray or a contiguous byte memoryview.")


def _size(value: bytes | bytearray | memoryview) -> int:
    return value.nbytes if isinstance(value, memoryview) else len(value)


def _int(value: Any, label: str) -> int:
    if type(value) is not int:
        raise _fail(f"{label} must be an int.")
    return value


def _ratio(value: Any, label: str) -> float:
    if type(value) not in (int, float) or not 0.0 <= value <= 1.0:
        raise _fail(f"{label} must be a number in [0, 1].")
    return float(value)


def _region(region: Any, width: int, height: int) -> dict[str, Any]:
    if not isinstance(region, VisualRegion):
        raise _fail("regions must contain VisualRegion items.")
    if type(region.name) is not str or not region.name.strip():
        raise _fail("region name is required.")
    x = _int(region.x, "region x")
    y = _int(region.y, "region y")
    region_width = _int(region.width, "region width")
    region_height = _int(region.height, "region height")
    if min(x, y) < 0 or min(region_width, region_height) <= 0:
        raise _fail("region coordinates must be non-negative and sized.")
    if x + region_width > width or y + region_height > height:
        raise _fail(f"region {region.name!r} exceeds the image bounds.")
    return {
        "name": region.name,
        "x": x,
        "y": y,
        "width": region_width,
        "height": region_height,
        "max_mean_difference": _ratio(region.max_mean_difference, "max_mean_difference"),
        "max_changed_ratio": _ratio(region.max_changed_ratio, "max_changed_ratio"),
        "max_ink_loss": _ratio(region.max_ink_loss, "max_ink_loss"),
    }


def _request(
    reference: Any,
    actual: Any,
    *,
    width: Any,
    height: Any,
    regions: Any,
    channels: Any,
    changed_channel_delta: Any,
    background_floor: Any,
    page_id: Any,
) -> bytes:
    ref = _buffer(reference, "reference")
    act = _buffer(actual, "actual")
    width = _int(width, "width")
    height = _int(height, "height")
    channels = _int(channels, "channels")
    delta = _int(changed_channel_delta, "changed_channel_delta")
    floor = _int(background_floor, "background_floor")
    if type(page_id) is not str:
        raise _fail("page_id must be a str.")
    if width <= 0 or height <= 0 or channels not in {3, 4}:
        raise _fail("width/height must be positive and channels must be 3 or 4.")
    expected = width * height * channels
    if expected > MAX_BUFFER_BYTES:
        raise _fail("buffer budget exceeded.")
    if _size(ref) != expected or _size(act) != expected:
        raise _fail(f"buffer length must be {expected} bytes.")
    if not 0 <= delta <= 255:
        raise _fail("changed_channel_delta must be in [0, 255].")
    if not 0 <= floor <= 255:
        raise _fail("background_floor must be in [0, 255].")
    if not isinstance(regions, (tuple, list)) or not regions:
        raise _fail("at least one visual region is required.")
    if len(regions) > MAX_REGIONS:
        raise _fail("region budget exceeded.")
    meta = {
        "protocol": PROTOCOL,
        "page_id": page_id,
        "width": width,
        "height": height,
        "channels": channels,
        "changed_channel_delta": delta,
        "background_floor": floor,
        "regions": [_region(region, width, height) for region in regions],
    }
    try:
        head = json.dumps(meta, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode(
            "utf-8"
        )
    except (TypeError, ValueError, UnicodeEncodeError, RecursionError):
        raise _fail("request is not encodable.") from None
    ref_b64 = base64.b64encode(ref)
    act_b64 = base64.b64encode(act)
    if len(head) + len(ref_b64) + len(act_b64) + 32 > MAX_REQUEST_BYTES:
        raise _fail("request budget exceeded.")
    return b"".join((head[:-1], b',"reference":"', ref_b64, b'","actual":"', act_b64, b'"}'))


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def _response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _status(value: Any) -> ComparisonStatus:
    if type(value) is not str or value not in _RESULT_STATUSES:
        raise _fail("response status is invalid.")
    return ComparisonStatus(value)


def _metric(value: Any) -> float:
    if type(value) is not float or not 0.0 <= value <= 1.0:
        raise _fail("response metric is invalid.")
    return value


def _region_result(item: Any, name: str) -> RegionComparison:
    if type(item) is not dict or set(item) != _REGION_KEYS or item["name"] != name:
        raise _fail("response region schema mismatch.")
    return RegionComparison(
        name=name,
        status=_status(item["status"]),
        mean_difference=_metric(item["mean_difference"]),
        changed_ratio=_metric(item["changed_ratio"]),
        ink_loss=_metric(item["ink_loss"]),
    )


def _reconstruct(response: dict[str, Any], page_id: str, names: list[str]) -> VisualComparison:
    if response.get("status") != "ok":
        _BRIDGE.rejected(response)
    if set(response) != _RESPONSE_KEYS:
        raise _fail("worker returned an unsupported response.")
    result = response["result"]
    if type(result) is not dict or set(result) != _RESULT_KEYS or result["page_id"] != page_id:
        raise _fail("response result schema mismatch.")
    items = result["regions"]
    if type(items) is not list or len(items) != len(names):
        raise _fail("response region count mismatch.")
    regions = tuple(_region_result(item, name) for item, name in zip(items, names, strict=True))
    page = _status(result["status"])
    statuses = {region.status for region in regions}
    expected = (
        ComparisonStatus.FAILED
        if ComparisonStatus.FAILED in statuses
        else ComparisonStatus.WARNING
        if ComparisonStatus.WARNING in statuses
        else ComparisonStatus.PASSED
    )
    if page is not expected:
        raise _fail("response page status is inconsistent.")
    return VisualComparison(page_id=page_id, status=page, regions=regions)


def compare_rgb_buffers_native(
    reference: bytes | bytearray | memoryview,
    actual: bytes | bytearray | memoryview,
    *,
    width: int,
    height: int,
    regions: tuple[VisualRegion, ...],
    channels: int = 3,
    changed_channel_delta: int = 12,
    background_floor: int = 245,
    page_id: str = "",
) -> VisualComparison:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request(
        reference,
        actual,
        width=width,
        height=height,
        regions=regions,
        channels=channels,
        changed_channel_delta=changed_channel_delta,
        background_floor=background_floor,
        page_id=page_id,
    )
    response = _response(_invoke(payload, deadline))
    return _reconstruct(response, page_id, [region.name for region in regions])


def _same(left: VisualComparison, right: VisualComparison) -> bool:
    return (
        left.page_id == right.page_id
        and left.status is right.status
        and len(left.regions) == len(right.regions)
        and all(
            a.name == b.name
            and a.status is b.status
            and float(a.mean_difference).hex() == float(b.mean_difference).hex()
            and float(a.changed_ratio).hex() == float(b.changed_ratio).hex()
            and float(a.ink_loss).hex() == float(b.ink_loss).hex()
            for a, b in zip(left.regions, right.regions, strict=True)
        )
    )


def dispatch_compare_rgb_buffers(
    oracle: Callable[..., VisualComparison],
    reference: bytes | bytearray | memoryview,
    actual: bytes | bytearray | memoryview,
    *,
    width: int,
    height: int,
    regions: tuple[VisualRegion, ...],
    channels: int = 3,
    changed_channel_delta: int = 12,
    background_floor: int = 245,
    page_id: str = "",
) -> VisualComparison:
    def call(function: Callable[..., VisualComparison]) -> VisualComparison:
        return function(
            reference,
            actual,
            width=width,
            height=height,
            regions=regions,
            channels=channels,
            changed_channel_delta=changed_channel_delta,
            background_floor=background_floor,
            page_id=page_id,
        )

    return _BRIDGE.dispatch(
        configured_mode(),
        lambda: call(oracle),
        lambda: call(compare_rgb_buffers_native),
        equivalent=_same,
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustVisualSimilarityError",
    "compare_rgb_buffers_native",
    "configured_binary",
    "configured_mode",
    "dispatch_compare_rgb_buffers",
]
