from __future__ import annotations

import json
import logging
import math
import re
import uuid
from collections.abc import Callable, Mapping, Sequence
from datetime import UTC, datetime
from typing import Any, cast

from apps.dataviz_service.bookmarks.models import (
    DEFAULT_BOOKMARK_LIMIT,
    MAX_ANALYSIS_TREE_NODES,
    MAX_BOOKMARK_STATE_BYTES,
    MAX_BOOKMARK_STATE_ENTRIES,
    MAX_BOOKMARKS_PER_USER_VERSION,
    MAX_SHARED_RECIPIENTS,
    UNSET,
    VALID_VISIBILITIES,
    BookmarkRecord,
    BookmarkValidationError,
    BookmarkView,
    BookmarkVisibility,
    _UnsetType,
    clean_identifier,
    has_disallowed_control_chars,
    validate_bookmark_limit,
    validate_visibility_and_recipients,
)
from apps.dataviz_service.bookmarks.repository import BookmarkRepository
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.identity import Principal

logger = logging.getLogger("dataviz_service.bookmarks")

_MIN_INT64 = -(1 << 63)
_MAX_INT64 = (1 << 63) - 1
_BOOKMARK_ID_RE = re.compile(r"^bm_[0-9a-f]{32}$")
_FORBIDDEN_KEY_RE = re.compile(
    r"(token|secret|password|passwd|pwd|api[_-]?key|authorization|bearer|credential|dsn)",
    re.IGNORECASE,
)
_PROTOTYPE_KEYS = frozenset({"__proto__", "constructor", "prototype"})
_ALLOWED_STATE_KEYS = frozenset({
    "schema_version",
    "target_page_id",
    "active_filters",
    "active_selections",
    "parameter_states",
    "active_drills",
    "slicer_values",
    "navigator_selections",
    "navigator_mark_selections",
    "analysis",
    "map_views",
})
_ALLOWED_FILTER_KEYS = frozenset({
    "filter_id",
    "name",
    "target_field",
    "target_entity",
    "operator",
    "values",
    "scope",
    "target_visual_ids",
    "is_interactive_slicer",
})
_ALLOWED_SELECTION_KEYS = frozenset({
    "selection_id",
    "source_visual_id",
    "target_field",
    "selected_values",
    "behavior",
    "mode",
    "is_cleared_on_deselect",
})
_ALLOWED_DRILL_KEYS = frozenset({
    "drill_id",
    "target_visual_id",
    "hierarchy_levels",
    "current_level_index",
    "allow_drill_down",
    "allow_drill_up",
    "drill_through_page_id",
})
_ALLOWED_NAV_MARK_KEYS = frozenset({"fieldRef", "value"})
_ALLOWED_MAP_MODES = frozenset({"polygons", "points", "heatmap"})
_ALLOWED_MAP_VIEW_KEYS = frozenset({
    "mode",
    "zoom",
    "centerLon",
    "center_lon",
    "centerLat",
    "center_lat",
    "clustering",
})
_ALLOWED_ANALYSIS_KEYS = frozenset({"path", "tree", "mode", "target", "question", "context"})
_ALLOWED_QA_CONTEXT_KEYS = frozenset({"measure", "group_by", "filters", "top"})
_ALLOWED_QA_REF_KEYS = frozenset({"name", "entity"})
_ALLOWED_QA_GROUP_BY_KEYS = frozenset({"name", "entity", "grain"})
_ALLOWED_QA_FILTER_KEYS = frozenset({"name", "entity", "values"})
_ALLOWED_QA_GRAINS = frozenset({"year", "quarter", "month"})
_ALLOWED_QA_DIRECTIONS = frozenset({"asc", "desc"})


def _clean_text(value: object, *, min_len: int, max_len: int, field: str) -> str:
    if not isinstance(value, str):
        raise BookmarkValidationError(f"Invalid {field}.")
    stripped = value.strip()
    if not min_len <= len(stripped) <= max_len:
        raise BookmarkValidationError(f"Invalid {field} length.")
    if has_disallowed_control_chars(stripped):
        raise BookmarkValidationError(f"Invalid control character in {field}.")
    return stripped


def _clean_optional_description(description: object) -> str | None:
    if description is None:
        return None
    if not isinstance(description, str):
        raise BookmarkValidationError("Invalid description.")
    if not description.strip():
        return None
    return _clean_text(description, min_len=1, max_len=500, field="description")


def _validate_bookmark_id(bookmark_id: object) -> str:
    if not isinstance(bookmark_id, str) or not _BOOKMARK_ID_RE.fullmatch(bookmark_id):
        raise BookmarkValidationError("Invalid bookmark identifier.")
    return bookmark_id


def _is_safe_scalar(value: object) -> bool:
    if value is None or isinstance(value, bool):
        return True
    if isinstance(value, int):
        return _MIN_INT64 <= value <= _MAX_INT64
    if isinstance(value, float):
        return math.isfinite(value)
    if isinstance(value, str):
        return len(value) <= 1000 and not has_disallowed_control_chars(
            value, allow_whitespace_controls=True
        )
    return False


def _reject_forbidden_key(key: str) -> None:
    if key in _PROTOTYPE_KEYS or _FORBIDDEN_KEY_RE.search(key):
        raise BookmarkValidationError("Forbidden key in bookmark state.")


def _clean_state_key(key: object, *, max_len: int = 200) -> str:
    if not isinstance(key, str) or not 1 <= len(key) <= max_len or has_disallowed_control_chars(key):
        raise BookmarkValidationError("Invalid key in bookmark state.")
    _reject_forbidden_key(key)
    return key


def _clean_state_string(
    value: object,
    *,
    min_len: int = 1,
    max_len: int = 200,
    check_forbidden: bool = False,
    allow_whitespace_controls: bool = False,
) -> str:
    if (
        not isinstance(value, str)
        or not min_len <= len(value) <= max_len
        or has_disallowed_control_chars(value, allow_whitespace_controls=allow_whitespace_controls)
    ):
        raise BookmarkValidationError("Invalid string in bookmark state.")
    if check_forbidden:
        _reject_forbidden_key(value)
    return value


def _validate_scalar_dict(raw: object, *, max_entries: int = MAX_BOOKMARK_STATE_ENTRIES) -> dict[str, str]:
    if not isinstance(raw, Mapping) or len(raw) > max_entries:
        raise BookmarkValidationError("Invalid string map in bookmark state.")
    result: dict[str, str] = {}
    for key, value in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        clean_val = _clean_state_string(
            value, min_len=0, max_len=500, allow_whitespace_controls=True
        )
        result[clean_key] = clean_val
    return result


def _validate_parameters(raw: object) -> dict[str, Any]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid parameter_states.")
    result: dict[str, Any] = {}
    for key, value in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if _is_safe_scalar(value):
            result[clean_key] = value
        elif isinstance(value, list) and len(value) <= 128 and all(_is_safe_scalar(item) for item in value):
            result[clean_key] = list(value)
        else:
            raise BookmarkValidationError("Invalid parameter value.")
    return result


def _validate_filters(raw: object) -> dict[str, dict[str, Any]]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid active_filters.")
    result: dict[str, dict[str, Any]] = {}
    for key, item in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if not isinstance(item, Mapping) or set(item) - _ALLOWED_FILTER_KEYS:
            raise BookmarkValidationError("Invalid filter entry.")
        filter_id = _clean_state_string(
            item.get("filter_id"), min_len=1, max_len=200, check_forbidden=True
        )
        target_field = _clean_state_string(
            item.get("target_field"), min_len=1, max_len=200, check_forbidden=True
        )
        operator = _clean_state_string(item.get("operator"), min_len=1, max_len=64)
        clean_filter: dict[str, Any] = {
            "filter_id": filter_id,
            "target_field": target_field,
            "operator": operator,
        }
        if "name" in item:
            clean_filter["name"] = _clean_state_string(item["name"], min_len=0, max_len=200)
        if "target_entity" in item:
            clean_filter["target_entity"] = _clean_state_string(
                item["target_entity"], min_len=0, max_len=200, check_forbidden=True
            )
        if "scope" in item:
            clean_filter["scope"] = _clean_state_string(item["scope"], min_len=1, max_len=64)
        if "is_interactive_slicer" in item:
            if not isinstance(item["is_interactive_slicer"], bool):
                raise BookmarkValidationError("Invalid filter flag.")
            clean_filter["is_interactive_slicer"] = item["is_interactive_slicer"]
        if "target_visual_ids" in item:
            visual_ids = item["target_visual_ids"]
            if not isinstance(visual_ids, list) or len(visual_ids) > 128:
                raise BookmarkValidationError("Invalid filter target_visual_ids.")
            clean_filter["target_visual_ids"] = [
                _clean_state_string(vid, min_len=1, max_len=200) for vid in visual_ids
            ]
        if "values" in item:
            values = item["values"]
            if not isinstance(values, list) or len(values) > 128 or not all(_is_safe_scalar(v) for v in values):
                raise BookmarkValidationError("Invalid filter values.")
            clean_filter["values"] = list(values)
        result[clean_key] = clean_filter
    return result


def _validate_selections(raw: object) -> dict[str, Any]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid active_selections.")
    result: dict[str, Any] = {}
    for key, item in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if _is_safe_scalar(item):
            result[clean_key] = item
            continue
        if not isinstance(item, Mapping) or set(item) - _ALLOWED_SELECTION_KEYS:
            raise BookmarkValidationError("Invalid selection value.")
        selection_id = _clean_state_string(item.get("selection_id"), min_len=1, max_len=200)
        source_visual_id = _clean_state_string(item.get("source_visual_id"), min_len=1, max_len=200)
        target_field = _clean_state_string(
            item.get("target_field"), min_len=1, max_len=200, check_forbidden=True
        )
        selected_values = item.get("selected_values")
        if (
            not isinstance(selected_values, list)
            or len(selected_values) > 128
            or not all(_is_safe_scalar(val) for val in selected_values)
        ):
            raise BookmarkValidationError("Invalid active selection object.")
        clean_sel: dict[str, Any] = {
            "selection_id": selection_id,
            "source_visual_id": source_visual_id,
            "target_field": target_field,
            "selected_values": list(selected_values),
        }
        if "behavior" in item:
            clean_sel["behavior"] = _clean_state_string(item["behavior"], min_len=1, max_len=64)
        if "mode" in item:
            clean_sel["mode"] = _clean_state_string(item["mode"], min_len=1, max_len=64)
        if "is_cleared_on_deselect" in item:
            if not isinstance(item["is_cleared_on_deselect"], bool):
                raise BookmarkValidationError("Invalid active selection flag.")
            clean_sel["is_cleared_on_deselect"] = item["is_cleared_on_deselect"]
        result[clean_key] = clean_sel
    return result


def _validate_drills(raw: object) -> dict[str, dict[str, Any]]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid active_drills.")
    result: dict[str, dict[str, Any]] = {}
    for key, item in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if not isinstance(item, Mapping) or set(item) - _ALLOWED_DRILL_KEYS:
            raise BookmarkValidationError("Invalid drill entry.")
        drill_id = _clean_state_string(item.get("drill_id"), min_len=1, max_len=200)
        target_visual_id = _clean_state_string(item.get("target_visual_id"), min_len=1, max_len=200)
        levels = item.get("hierarchy_levels")
        level_index = item.get("current_level_index")
        if (
            not isinstance(levels, list)
            or len(levels) > 32
            or isinstance(level_index, bool)
            or not isinstance(level_index, int)
            or level_index < 0
        ):
            raise BookmarkValidationError("Invalid drill state.")
        clean_levels = [
            _clean_state_string(lvl, min_len=1, max_len=200, check_forbidden=True)
            for lvl in levels
        ]
        if clean_levels:
            if level_index >= len(clean_levels):
                raise BookmarkValidationError("Invalid drill level index.")
        elif level_index != 0:
            raise BookmarkValidationError("Invalid drill level index.")
        clean_drill: dict[str, Any] = {
            "drill_id": drill_id,
            "target_visual_id": target_visual_id,
            "hierarchy_levels": clean_levels,
            "current_level_index": level_index,
        }
        if "allow_drill_down" in item:
            if not isinstance(item["allow_drill_down"], bool):
                raise BookmarkValidationError("Invalid drill flag.")
            clean_drill["allow_drill_down"] = item["allow_drill_down"]
        if "allow_drill_up" in item:
            if not isinstance(item["allow_drill_up"], bool):
                raise BookmarkValidationError("Invalid drill flag.")
            clean_drill["allow_drill_up"] = item["allow_drill_up"]
        if "drill_through_page_id" in item:
            page_id = item["drill_through_page_id"]
            if page_id is None:
                clean_drill["drill_through_page_id"] = None
            else:
                clean_drill["drill_through_page_id"] = _clean_state_string(
                    page_id, min_len=1, max_len=200
                )
        result[clean_key] = clean_drill
    return result


def _validate_nav_marks(raw: object) -> dict[str, dict[str, Any]]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid navigator_mark_selections.")
    result: dict[str, dict[str, Any]] = {}
    for key, item in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if not isinstance(item, Mapping) or set(item) - _ALLOWED_NAV_MARK_KEYS:
            raise BookmarkValidationError("Invalid navigator mark.")
        field_ref = _clean_state_string(
            item.get("fieldRef"), min_len=1, max_len=200, check_forbidden=True
        )
        value = item.get("value")
        if isinstance(value, bool) or not isinstance(value, (str, int, float)) or not _is_safe_scalar(value):
            raise BookmarkValidationError("Invalid navigator mark payload.")
        result[clean_key] = {"fieldRef": field_ref, "value": value}
    return result


def _validate_analysis_tree(raw_tree: object) -> list[dict[str, Any]]:
    if not isinstance(raw_tree, list) or len(raw_tree) > MAX_ANALYSIS_TREE_NODES:
        raise BookmarkValidationError("Invalid analysis tree.")
    nodes: list[dict[str, Any]] = []
    by_key: dict[str, str | None] = {}
    for raw_node in raw_tree:
        if not isinstance(raw_node, Mapping):
            raise BookmarkValidationError("Invalid analysis tree node.")
        if set(raw_node) - {"key", "alias", "value", "parent"}:
            raise BookmarkValidationError("Unexpected analysis tree node key.")
        node_key = _clean_state_string(
            raw_node.get("key"), min_len=1, max_len=120, check_forbidden=True
        )
        alias = _clean_state_string(
            raw_node.get("alias"), min_len=1, max_len=200, check_forbidden=True
        )
        parent = raw_node.get("parent")
        if node_key in by_key:
            raise BookmarkValidationError("Duplicate analysis tree node key.")
        if parent is not None:
            parent = _clean_state_string(parent, min_len=1, max_len=120)
        clean_node: dict[str, Any] = {"key": node_key, "alias": alias}
        if "value" in raw_node:
            if not _is_safe_scalar(raw_node["value"]):
                raise BookmarkValidationError("Invalid analysis tree node value.")
            clean_node["value"] = raw_node["value"]
        if parent is not None:
            clean_node["parent"] = parent
        by_key[node_key] = parent
        nodes.append(clean_node)

    for node_key, parent in by_key.items():
        if parent is not None and parent not in by_key:
            raise BookmarkValidationError("Analysis tree references unknown parent.")
        visited = {node_key}
        cursor = parent
        while cursor is not None:
            if cursor in visited:
                raise BookmarkValidationError("Analysis tree contains a cycle.")
            visited.add(cursor)
            cursor = by_key.get(cursor)
    return nodes


def _validate_analysis_ref(
    raw_ref: object, *, allowed_keys: frozenset[str] = _ALLOWED_QA_REF_KEYS
) -> dict[str, str]:
    if not isinstance(raw_ref, Mapping) or set(raw_ref) - allowed_keys:
        raise BookmarkValidationError("Invalid analysis field reference.")
    ref_name = _clean_state_string(
        raw_ref.get("name"), min_len=1, max_len=256, check_forbidden=True
    )
    ref_entity = _clean_state_string(
        raw_ref.get("entity"), min_len=0, max_len=256, check_forbidden=True
    )
    return {"entity": ref_entity, "name": ref_name}


def _validate_analysis_context(raw_context: object) -> dict[str, Any]:
    if not isinstance(raw_context, Mapping) or set(raw_context) - _ALLOWED_QA_CONTEXT_KEYS:
        raise BookmarkValidationError("Invalid analysis question context.")
    if "measure" not in raw_context or "group_by" not in raw_context or "filters" not in raw_context:
        raise BookmarkValidationError("Missing required keys in analysis question context.")
    measure = _validate_analysis_ref(raw_context["measure"], allowed_keys=_ALLOWED_QA_REF_KEYS)

    raw_group_by = raw_context["group_by"]
    if not isinstance(raw_group_by, list) or len(raw_group_by) > 2:
        raise BookmarkValidationError("Invalid analysis context group_by.")
    clean_group_by: list[dict[str, Any]] = []
    for entry in raw_group_by:
        ref = _validate_analysis_ref(entry, allowed_keys=_ALLOWED_QA_GROUP_BY_KEYS)
        grain = entry.get("grain")
        if grain is not None and (not isinstance(grain, str) or grain not in _ALLOWED_QA_GRAINS):
            raise BookmarkValidationError("Invalid analysis context group_by grain.")
        clean_group_by.append({"entity": ref["entity"], "name": ref["name"], "grain": grain})

    raw_filters = raw_context["filters"]
    if not isinstance(raw_filters, list) or len(raw_filters) > 16:
        raise BookmarkValidationError("Invalid analysis context filters.")
    clean_filters: list[dict[str, Any]] = []
    for entry in raw_filters:
        ref = _validate_analysis_ref(entry, allowed_keys=_ALLOWED_QA_FILTER_KEYS)
        values = entry.get("values")
        if (
            not isinstance(values, list)
            or not 1 <= len(values) <= 500
            or not all(_is_safe_scalar(val) for val in values)
        ):
            raise BookmarkValidationError("Invalid analysis context filter values.")
        clean_filters.append({"entity": ref["entity"], "name": ref["name"], "values": list(values)})

    top_raw = raw_context.get("top")
    clean_top: dict[str, Any] | None = None
    if top_raw is not None:
        if not isinstance(top_raw, Mapping) or set(top_raw) - {"count", "direction"}:
            raise BookmarkValidationError("Invalid analysis context top.")
        count = top_raw.get("count")
        direction = top_raw.get("direction")
        if (
            isinstance(count, bool)
            or not isinstance(count, int)
            or not 1 <= count <= 1000
            or not isinstance(direction, str)
            or direction not in _ALLOWED_QA_DIRECTIONS
        ):
            raise BookmarkValidationError("Invalid analysis context top parameters.")
        clean_top = {"count": count, "direction": direction}

    return {
        "measure": measure,
        "group_by": clean_group_by,
        "filters": clean_filters,
        "top": clean_top,
    }


def _validate_analysis(raw: object) -> dict[str, dict[str, Any]]:
    if not isinstance(raw, Mapping) or len(raw) > MAX_BOOKMARK_STATE_ENTRIES:
        raise BookmarkValidationError("Invalid analysis state.")
    result: dict[str, dict[str, Any]] = {}
    for key, state in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if not isinstance(state, Mapping):
            raise BookmarkValidationError("Invalid analysis entry.")
        if set(state) - _ALLOWED_ANALYSIS_KEYS:
            raise BookmarkValidationError("Unexpected key in analysis entry.")
        clean_entry: dict[str, Any] = {}
        if "path" in state:
            raw_path = state["path"]
            if not isinstance(raw_path, list) or len(raw_path) > MAX_ANALYSIS_TREE_NODES:
                raise BookmarkValidationError("Invalid analysis path.")
            clean_path: list[dict[str, Any]] = []
            for step in raw_path:
                if not isinstance(step, Mapping) or set(step) - {"alias", "value"}:
                    raise BookmarkValidationError("Invalid analysis path step.")
                alias = _clean_state_string(
                    step.get("alias"), min_len=1, max_len=200, check_forbidden=True
                )
                clean_step: dict[str, Any] = {"alias": alias}
                if "value" in step:
                    if not _is_safe_scalar(step["value"]):
                        raise BookmarkValidationError("Invalid analysis path value.")
                    clean_step["value"] = step["value"]
                clean_path.append(clean_step)
            clean_entry["path"] = clean_path
        if "tree" in state:
            clean_entry["tree"] = _validate_analysis_tree(state["tree"])
        if "mode" in state:
            if state["mode"] not in {"high", "low"}:
                raise BookmarkValidationError("Invalid analysis mode.")
            clean_entry["mode"] = state["mode"]
        if "target" in state:
            clean_entry["target"] = _clean_state_string(
                state["target"], min_len=0, max_len=1024
            )
        if "question" in state:
            clean_entry["question"] = _clean_state_string(
                state["question"],
                min_len=0,
                max_len=500,
                allow_whitespace_controls=True,
            )
        if "context" in state:
            clean_entry["context"] = _validate_analysis_context(state["context"])
        if clean_entry:
            result[clean_key] = clean_entry
    return result


def _validate_map_views(raw: object) -> dict[str, dict[str, Any]]:
    if not isinstance(raw, Mapping) or len(raw) > 32:
        raise BookmarkValidationError("Invalid map_views.")
    result: dict[str, dict[str, Any]] = {}
    for key, view in raw.items():
        clean_key = _clean_state_key(key, max_len=200)
        if not isinstance(view, Mapping) or set(view) - _ALLOWED_MAP_VIEW_KEYS:
            raise BookmarkValidationError("Invalid map view entry.")
        if ("centerLon" in view and "center_lon" in view) or (
            "centerLat" in view and "center_lat" in view
        ):
            raise BookmarkValidationError("Duplicate map center coordinates.")
        mode = view.get("mode")
        zoom = view.get("zoom")
        center_lon = view.get("centerLon", view.get("center_lon"))
        center_lat = view.get("centerLat", view.get("center_lat"))
        clustering = view.get("clustering", False)
        if (
            mode not in _ALLOWED_MAP_MODES
            or isinstance(zoom, bool)
            or not isinstance(zoom, (int, float))
            or not math.isfinite(zoom)
            or not 1 <= float(zoom) <= 16
            or isinstance(center_lon, bool)
            or not isinstance(center_lon, (int, float))
            or not math.isfinite(center_lon)
            or not -180 <= float(center_lon) <= 180
            or isinstance(center_lat, bool)
            or not isinstance(center_lat, (int, float))
            or not math.isfinite(center_lat)
            or not -90 <= float(center_lat) <= 90
            or not isinstance(clustering, bool)
        ):
            raise BookmarkValidationError("Invalid map view parameters.")
        result[clean_key] = {
            "mode": mode,
            "zoom": float(zoom),
            "centerLon": float(center_lon),
            "centerLat": float(center_lat),
            "clustering": clustering,
        }
    return result


def validate_bookmark_state(raw_state: Mapping[str, Any]) -> dict[str, Any]:
    if not isinstance(raw_state, Mapping):
        raise BookmarkValidationError("Bookmark state must be an object.")
    unexpected = set(raw_state) - _ALLOWED_STATE_KEYS
    if unexpected:
        raise BookmarkValidationError("Unexpected keys in bookmark state.")

    target_page_id = _clean_text(raw_state.get("target_page_id"), min_len=1, max_len=200, field="target_page_id")
    schema_version = _clean_text(
        raw_state.get("schema_version", "1.0.0"), min_len=1, max_len=32, field="schema_version"
    )

    validated: dict[str, Any] = {
        "schema_version": schema_version,
        "target_page_id": target_page_id,
        "active_filters": _validate_filters(raw_state.get("active_filters", {})),
        "active_selections": _validate_selections(raw_state.get("active_selections", {})),
        "parameter_states": _validate_parameters(raw_state.get("parameter_states", {})),
        "active_drills": _validate_drills(raw_state.get("active_drills", {})),
        "slicer_values": _validate_scalar_dict(raw_state.get("slicer_values", {})),
        "navigator_selections": _validate_scalar_dict(raw_state.get("navigator_selections", {})),
        "navigator_mark_selections": _validate_nav_marks(raw_state.get("navigator_mark_selections", {})),
        "analysis": _validate_analysis(raw_state.get("analysis", {})),
        "map_views": _validate_map_views(raw_state.get("map_views", {})),
    }

    try:
        encoded = json.dumps(
            validated, separators=(",", ":"), ensure_ascii=False, allow_nan=False
        ).encode("utf-8")
    except (TypeError, ValueError, UnicodeEncodeError) as exc:
        raise BookmarkValidationError("Bookmark state cannot be encoded as JSON.") from exc
    if len(encoded) > MAX_BOOKMARK_STATE_BYTES:
        raise BookmarkValidationError("Bookmark state exceeds maximum size.")
    return validated


class BookmarkService:

    def __init__(
        self,
        *,
        repository: BookmarkRepository,
        clock: Callable[[], datetime] = lambda: datetime.now(UTC),
        max_per_owner_version: int = MAX_BOOKMARKS_PER_USER_VERSION,
    ) -> None:
        if (
            isinstance(max_per_owner_version, bool)
            or not isinstance(max_per_owner_version, int)
            or max_per_owner_version < 1
        ):
            raise ValueError("max_per_owner_version must be a positive integer.")
        self._repository = repository
        self._clock = clock
        self._max_per_owner_version = max_per_owner_version

    def _now(self) -> datetime:
        now = self._clock()
        return now if now.tzinfo else now.replace(tzinfo=UTC)

    def _validate_principal_and_version(self, principal: Principal, version_id: str) -> str:
        try:
            clean_identifier(principal.tenant_id, field="tenant_id", max_len=128)
            clean_identifier(principal.id, field="principal_id", max_len=200)
        except BookmarkValidationError as exc:
            raise AccessDeniedError() from exc
        now = self._now()
        expires = principal.expires_at
        if expires.tzinfo is None:
            expires = expires.replace(tzinfo=UTC)
        if expires <= now:
            raise AccessDeniedError()
        if not principal.scopes & {Scope.ADMIN, Scope.WRITE, Scope.READ}:
            raise AccessDeniedError()
        return clean_identifier(version_id, field="version_id")

    @staticmethod
    def _can_view_record(record: BookmarkRecord, principal: Principal, version_id: str) -> bool:
        if record.tenant_id != principal.tenant_id or record.version_id != version_id:
            return False
        if record.owner_principal_id == principal.id:
            return True
        if record.visibility == "version":
            return True
        return record.visibility == "shared" and principal.id in record.shared_with

    @staticmethod
    def _to_view(record: BookmarkRecord, principal: Principal) -> BookmarkView:
        is_owner = record.owner_principal_id == principal.id
        return BookmarkView(
            id=record.id,
            version_id=record.version_id,
            project_id=record.project_id,
            owner_principal_id=record.owner_principal_id,
            is_owner=is_owner,
            name=record.name,
            description=record.description,
            visibility=record.visibility,
            shared_with=record.shared_with if is_owner else (),
            state=record.state,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    def list_bookmarks(
        self,
        principal: Principal,
        version_id: str,
        *,
        include_shared: bool = True,
        limit: int = DEFAULT_BOOKMARK_LIMIT,
    ) -> tuple[BookmarkView, ...]:
        clean_version_id = self._validate_principal_and_version(principal, version_id)
        if not isinstance(include_shared, bool):
            raise BookmarkValidationError("Invalid include_shared.")
        clean_limit = validate_bookmark_limit(limit)
        rows = self._repository.bookmark_list(
            principal.tenant_id,
            clean_version_id,
            principal.id,
            include_shared=include_shared,
            limit=clean_limit,
        )
        return tuple(
            self._to_view(record, principal)
            for record in rows
            if self._can_view_record(record, principal, clean_version_id)
        )

    def get_bookmark(
        self,
        principal: Principal,
        version_id: str,
        bookmark_id: str,
    ) -> BookmarkView:
        clean_version_id = self._validate_principal_and_version(principal, version_id)
        clean_id = _validate_bookmark_id(bookmark_id)
        record = self._repository.bookmark_get(
            principal.tenant_id, clean_version_id, clean_id, principal.id
        )
        if record is None or not self._can_view_record(record, principal, clean_version_id):
            raise AccessDeniedError()
        return self._to_view(record, principal)

    def create_bookmark(
        self,
        principal: Principal,
        version_id: str,
        *,
        name: str,
        state: Mapping[str, Any],
        description: str | None = None,
        visibility: BookmarkVisibility = "private",
        shared_with: Sequence[str] = (),
    ) -> BookmarkView:
        clean_version_id = self._validate_principal_and_version(principal, version_id)
        clean_name = _clean_text(name, min_len=1, max_len=120, field="name")
        clean_description = _clean_optional_description(description)
        clean_visibility, clean_recipients = validate_visibility_and_recipients(
            visibility, shared_with, principal.id
        )
        clean_state = validate_bookmark_state(state)
        bookmark_id = f"bm_{uuid.uuid4().hex}"
        record = self._repository.bookmark_create(
            principal.tenant_id,
            bookmark_id=bookmark_id,
            version_id=clean_version_id,
            owner_principal_id=principal.id,
            name=clean_name,
            description=clean_description,
            visibility=clean_visibility,
            shared_with=clean_recipients,
            state=clean_state,
            now=self._now(),
            max_per_owner=self._max_per_owner_version,
        )
        logger.info(
            "bookmark_created tenant=%s version=%s bookmark=%s owner=%s visibility=%s",
            principal.tenant_id,
            clean_version_id,
            bookmark_id,
            principal.id,
            clean_visibility,
        )
        return self._to_view(record, principal)

    def update_bookmark(
        self,
        principal: Principal,
        version_id: str,
        bookmark_id: str,
        *,
        name: str | None = None,
        description: str | None | _UnsetType = UNSET,
        state: Mapping[str, Any] | None = None,
        visibility: BookmarkVisibility | None = None,
        shared_with: Sequence[str] | None = None,
    ) -> BookmarkView:
        clean_version_id = self._validate_principal_and_version(principal, version_id)
        clean_id = _validate_bookmark_id(bookmark_id)
        if (
            name is None
            and isinstance(description, _UnsetType)
            and state is None
            and visibility is None
            and shared_with is None
        ):
            raise BookmarkValidationError("At least one bookmark field must be updated.")

        next_name: str | _UnsetType = (
            _clean_text(name, min_len=1, max_len=120, field="name")
            if name is not None
            else UNSET
        )
        next_description: str | None | _UnsetType = (
            UNSET
            if isinstance(description, _UnsetType)
            else _clean_optional_description(description)
        )
        next_state: dict[str, Any] | _UnsetType = (
            validate_bookmark_state(state) if state is not None else UNSET
        )

        next_visibility: BookmarkVisibility | _UnsetType
        if visibility is None:
            next_visibility = UNSET
        else:
            if not isinstance(visibility, str) or visibility not in VALID_VISIBILITIES:
                raise BookmarkValidationError("Invalid bookmark visibility.")
            next_visibility = cast(BookmarkVisibility, visibility)

        next_shared: tuple[str, ...] | _UnsetType
        if shared_with is None:
            next_shared = UNSET
        else:
            if not isinstance(shared_with, Sequence) or isinstance(shared_with, (str, bytes)):
                raise BookmarkValidationError("shared_with must be a list of principal IDs.")
            if len(shared_with) > MAX_SHARED_RECIPIENTS:
                raise BookmarkValidationError("Shared bookmarks require between 1 and 50 recipients.")
            next_shared = tuple(
                clean_identifier(raw_recipient, field="shared_with recipient")
                for raw_recipient in shared_with
            )

        if not isinstance(next_visibility, _UnsetType) and not isinstance(next_shared, _UnsetType):
            next_visibility, next_shared = validate_visibility_and_recipients(
                next_visibility, next_shared, principal.id
            )

        updated = self._repository.bookmark_update(
            principal.tenant_id,
            version_id=clean_version_id,
            bookmark_id=clean_id,
            owner_principal_id=principal.id,
            name=next_name,
            description=next_description,
            visibility=next_visibility,
            shared_with=next_shared,
            state=next_state,
            now=self._now(),
        )
        if (
            updated is None
            or updated.tenant_id != principal.tenant_id
            or updated.version_id != clean_version_id
            or updated.owner_principal_id != principal.id
        ):
            raise AccessDeniedError()
        logger.info(
            "bookmark_updated tenant=%s version=%s bookmark=%s owner=%s visibility=%s",
            principal.tenant_id,
            clean_version_id,
            clean_id,
            principal.id,
            updated.visibility,
        )
        return self._to_view(updated, principal)

    def share_bookmark(
        self,
        principal: Principal,
        version_id: str,
        bookmark_id: str,
        *,
        visibility: BookmarkVisibility,
        shared_with: Sequence[str] = (),
    ) -> BookmarkView:
        return self.update_bookmark(
            principal,
            version_id,
            bookmark_id,
            visibility=visibility,
            shared_with=shared_with,
        )

    def delete_bookmark(
        self,
        principal: Principal,
        version_id: str,
        bookmark_id: str,
    ) -> None:
        clean_version_id = self._validate_principal_and_version(principal, version_id)
        clean_id = _validate_bookmark_id(bookmark_id)
        deleted = self._repository.bookmark_delete(
            principal.tenant_id,
            version_id=clean_version_id,
            bookmark_id=clean_id,
            owner_principal_id=principal.id,
        )
        if not deleted:
            raise AccessDeniedError()
        logger.info(
            "bookmark_deleted tenant=%s version=%s bookmark=%s owner=%s",
            principal.tenant_id,
            clean_version_id,
            clean_id,
            principal.id,
        )
