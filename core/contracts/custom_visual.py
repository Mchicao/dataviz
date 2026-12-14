from __future__ import annotations

import math
import re
from collections.abc import Mapping, Sized
from dataclasses import dataclass
from enum import StrEnum
from types import MappingProxyType
from typing import Any

from core import rust_core_pbi_analyzers as rust_analyzers
from core.contracts.presentation_ir import FieldRole

CUSTOM_VISUAL_SPEC_SCHEMA_VERSION: str = "1.0.0"
CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2: str = "2.0.0"

CUSTOM_VISUAL_SPEC_PROPERTY: str = "custom_visual_spec"

MIN_DATA_POINTS: int = 1
MAX_DATA_POINTS: int = 50_000

MIN_LAYERS: int = 1
MAX_LAYERS: int = 6

DEFAULT_RENDER_UNIT_BUDGET: int = 5_000

DEFAULT_QUERY_CELL_BUDGET: int = 20_000

COST_MARKS_WITH_POINT_OVERLAY: frozenset[str] = frozenset({"line", "area"})


class CustomVisualMark(StrEnum):
    BAR = "bar"
    LINE = "line"
    AREA = "area"
    POINT = "point"
    TEXT = "text"
    RECT = "rect"
    RULE = "rule"
    ARC = "arc"


_HEX_COLOR = re.compile(r"#[0-9A-Fa-f]{6}")
_UNSAFE_TEXT = re.compile(
    r"[<>{}\[\];:=`\\]|//|/\*|\*/|--|\b(?:www\.|(?:[a-z0-9-]+\.)+[a-z]{2,}\b|(?:select|insert|update|delete|merge|create|drop|alter|truncate|exec|execute|grant|revoke|union|import|export|function|const|var|let|throw)\s+|(?:alert|confirm|prompt|eval|fetch|url|expression)\s*\()|[a-z_$][a-z0-9_$.]*\(",
    re.IGNORECASE,
)
_ROLE_KEYS = (
    "theta_role",
    "x_role",
    "y_role",
    "y2_role",
    "series_role",
    "color_role",
    "size_role",
    "label_role",
    "tooltip_role",
)
_LAYER_FIELDS = (
    *_ROLE_KEYS,
    "color",
    "show_points",
    "axis",
    "position",
    "value",
    "y_min",
    "y_max",
    "label",
    "inner_radius",
)
_XY = frozenset({"mark", "x_role", "y_role"})
_SPEC_KEYS = frozenset({"schema_version", "max_data_points", "layers"})
_V2_OPTIONS = frozenset({"axes", "palette", "selection"})
_V1_MARKS = frozenset({"area", "bar", "line", "point"})
_ROLE_VALUES = frozenset(role.value for role in FieldRole)
_NUMERIC_FIELDS = ("value", "y_min", "y_max", "inner_radius")
_AXES_FORMATS = ("number", "currency", "percent", "compact")
_PALETTES = ("categorical", "sequential", "diverging")
_POSITIONS = ("group", "stack", "overlay")


def custom_visual_capabilities() -> dict[str, Any]:
    return {
        "schema_versions": [CUSTOM_VISUAL_SPEC_SCHEMA_VERSION, CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2],
        "cartesian_marks": [mark.value for mark in CustomVisualMark if mark != CustomVisualMark.ARC],
        "polar_marks": [CustomVisualMark.ARC.value],
        "roles": [role.value for role in FieldRole],
        "axes_formats": list(_AXES_FORMATS),
        "palettes": list(_PALETTES),
        "positions": list(_POSITIONS),
        "budgets": {
            "max_data_points": MAX_DATA_POINTS,
            "max_layers": MAX_LAYERS,
            "render_unit_budget": DEFAULT_RENDER_UNIT_BUDGET,
            "query_cell_budget": DEFAULT_QUERY_CELL_BUDGET,
        },
        "approval_policy": "high_cost_always_pending",
    }


def _keys(
    data: Mapping[str, Any],
    name: str,
    required: frozenset[str],
    optional: set[str] | frozenset[str],
) -> None:
    if not isinstance(data, Mapping):
        raise TypeError(f"{name} must be an object")
    if unknown := set(data) - required - optional:
        raise ValueError(f"{name} contains unknown field(s): {sorted(unknown)}")
    if missing := required - set(data):
        raise ValueError(f"{name} is missing required field(s): {sorted(missing)}")


def _parse_role(raw: object, key: str) -> FieldRole:
    if not isinstance(raw, str):
        raise TypeError(f"custom visual layer {key} must be a string")
    if raw not in _ROLE_VALUES:
        raise ValueError(f"custom visual layer {key} {raw!r} is not a canonical binding role")
    return FieldRole(raw)


def _plain_text(value: object, key: str) -> None:
    if (
        not isinstance(value, str)
        or len(value) > 80
        or (key == "title" and not value.strip())
        or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in value)
        or _UNSAFE_TEXT.search(value)
    ):
        raise ValueError(f"invalid custom visual {key}")


def _check_layer_keys(data: Mapping[str, Any], version: str) -> None:
    if version == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION:
        _keys(data, "custom visual layer", _XY, {"color", "show_points"})
        return
    if version != CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2:
        raise ValueError("invalid custom visual schema_version")
    mark = data.get("mark")
    if not isinstance(mark, str):
        raise TypeError("custom visual layer mark must be a string")
    optional = {"axis", "color"}
    if mark in _V1_MARKS or mark == "text":
        required = _XY
        optional.update(("series_role", "color_role", "size_role", "label_role", "tooltip_role"))
        if mark in ("bar", "area"):
            optional.add("position")
        if mark in COST_MARKS_WITH_POINT_OVERLAY:
            optional.add("show_points")
    elif mark == "arc":
        required = frozenset({"mark", "theta_role", "color_role"})
        optional = {"label_role", "tooltip_role", "inner_radius", "color"}
    elif mark == "rect":
        if "y_min" in data or "y_max" in data:
            required = frozenset({"mark", "y_min", "y_max"})
            optional.add("label")
        else:
            required = _XY | {"y2_role"}
            optional.update(("series_role", "color_role", "tooltip_role"))
    elif mark == "rule":
        optional.add("label")
        if "value" in data:
            required = frozenset({"mark", "value"})
        else:
            required = frozenset({"mark", "y_role"})
            optional.add("x_role")
    else:
        raise ValueError("invalid custom visual mark")
    _keys(data, "custom visual layer", required, optional)


@dataclass(frozen=True)
class CustomVisualLayer:
    mark: CustomVisualMark
    x_role: FieldRole | None = None
    y_role: FieldRole | None = None
    color: str | None = None
    show_points: bool | None = None
    y2_role: FieldRole | None = None
    series_role: FieldRole | None = None
    color_role: FieldRole | None = None
    size_role: FieldRole | None = None
    label_role: FieldRole | None = None
    tooltip_role: FieldRole | None = None
    axis: str | None = None
    position: str | None = None
    value: int | float | None = None
    y_min: int | float | None = None
    y_max: int | float | None = None
    label: str | None = None
    schema_version: str = CUSTOM_VISUAL_SPEC_SCHEMA_VERSION
    theta_role: FieldRole | None = None
    inner_radius: int | float | None = None

    def __post_init__(self) -> None:
        if not isinstance(self.mark, str):
            raise TypeError("custom visual layer mark must be a string")
        if self.schema_version == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION and self.mark not in _V1_MARKS:
            raise ValueError(
                f"custom visual layer mark must be one of {sorted(_V1_MARKS)}, got {self.mark!r}"
            )
        _check_layer_keys(self._fields(), self.schema_version)
        object.__setattr__(self, "mark", CustomVisualMark(self.mark))
        if self.schema_version == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2:
            if self.axis is None and self.mark != CustomVisualMark.ARC:
                object.__setattr__(self, "axis", "left")
            self._validate_v2()
        if self.color is not None and (
            not isinstance(self.color, str) or not _HEX_COLOR.fullmatch(self.color)
        ):
            raise ValueError(f"custom visual layer color must be '#RRGGBB', got {self.color!r}")
        if self.show_points is not None and not isinstance(self.show_points, bool):
            raise TypeError("custom visual layer show_points must be a bool")
        for key in _ROLE_KEYS:
            if (role := getattr(self, key)) is not None:
                object.__setattr__(self, key, _parse_role(role, key))

    def _validate_v2(self) -> None:
        if self.axis is not None and self.axis not in ("left", "right"):
            raise ValueError("invalid custom visual axis")
        if self.position is not None and self.position not in _POSITIONS:
            raise ValueError("invalid custom visual position")
        if self.label is not None:
            _plain_text(self.label, "label")
        for key in _NUMERIC_FIELDS:
            value = getattr(self, key)
            if value is None:
                continue
            try:
                finite = type(value) in (int, float) and math.isfinite(value)
            except OverflowError:
                finite = False
            if not finite:
                raise ValueError(f"custom visual {key} must be a finite number")
        if self.inner_radius is not None and not 0 <= self.inner_radius <= 0.9:
            raise ValueError("custom visual inner_radius must be in [0, 0.9]")
        if self.y_min is not None and self.y_max is not None and self.y_min > self.y_max:
            raise ValueError("custom visual y_min must be <= y_max")

    def _fields(self) -> dict[str, Any]:
        return {
            "mark": self.mark,
            **{key: value for key in _LAYER_FIELDS if (value := getattr(self, key)) is not None},
        }

    def to_dict(self) -> dict[str, Any]:
        return {
            key: value.value if isinstance(value, StrEnum) else value
            for key, value in self._fields().items()
        }

    @classmethod
    def from_dict(
        cls, data: Mapping[str, Any], schema_version: str = CUSTOM_VISUAL_SPEC_SCHEMA_VERSION
    ) -> CustomVisualLayer:
        if not isinstance(data, Mapping):
            raise TypeError("custom visual layer must be an object")
        _check_layer_keys(data, schema_version)
        for key, value in data.items():
            if value is None and not (
                schema_version == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION
                and key in ("show_points", "color")
            ):
                if key in _ROLE_KEYS or key == "mark":
                    raise TypeError(f"custom visual layer {key} must be a string")
                if key == "show_points":
                    raise TypeError("custom visual layer show_points must be a bool")
                if key == "color":
                    raise ValueError("custom visual layer color must be '#RRGGBB', got None")
                if key in _NUMERIC_FIELDS:
                    raise ValueError(f"custom visual {key} must be a finite number")
                raise ValueError(f"invalid custom visual {key}")
        return cls(**data, schema_version=schema_version)


def _axes(data: Mapping[str, Mapping[str, str]]) -> Mapping[str, Mapping[str, str]]:
    _keys(data, "custom visual axes", frozenset(), {"left", "right"})
    result = {}
    for side, axis in data.items():
        _keys(axis, "custom visual axis", frozenset(), {"format", "title"})
        if "format" in axis and axis["format"] not in _AXES_FORMATS:
            raise ValueError("invalid custom visual format")
        if "title" in axis:
            _plain_text(axis["title"], "title")
        result[side] = MappingProxyType(dict(axis))
    return MappingProxyType(result)


def _validate_header(version: object, points: object, layers: Sized) -> None:
    if version not in (CUSTOM_VISUAL_SPEC_SCHEMA_VERSION, CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2):
        raise ValueError(
            f"custom_visual_spec schema_version must be '1.0.0' or '2.0.0', got {version!r}"
        )
    if not isinstance(points, int) or isinstance(points, bool):
        raise TypeError("custom_visual_spec.max_data_points must be an int")
    if not MIN_DATA_POINTS <= points <= MAX_DATA_POINTS:
        raise ValueError(
            f"custom_visual_spec.max_data_points must be in "
            f"[{MIN_DATA_POINTS}, {MAX_DATA_POINTS}], got {points}"
        )
    if not MIN_LAYERS <= len(layers) <= MAX_LAYERS:
        raise ValueError(
            f"custom_visual_spec.layers must contain between {MIN_LAYERS} and "
            f"{MAX_LAYERS} layers, got {len(layers)}"
        )


@dataclass(frozen=True)
class CustomVisualSpec:
    max_data_points: int
    layers: tuple[CustomVisualLayer, ...]
    schema_version: str = CUSTOM_VISUAL_SPEC_SCHEMA_VERSION

    axes: Mapping[str, Mapping[str, str]] | None = None
    palette: str | None = None
    selection: Mapping[str, str] | None = None

    def __post_init__(self) -> None:
        layers = tuple(self.layers)
        _validate_header(self.schema_version, self.max_data_points, layers)
        object.__setattr__(self, "layers", layers)
        for layer in layers:
            if not isinstance(layer, CustomVisualLayer):
                raise TypeError(
                    "custom_visual_spec.layers must contain CustomVisualLayer instances"
                )
            if layer.schema_version != self.schema_version:
                raise ValueError("custom visual layer version does not match its spec")
        if self.schema_version == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION:
            if any(option is not None for option in (self.axes, self.palette, self.selection)):
                raise ValueError("custom visual options require schema_version 2.0.0")
            return
        polar = layers[0].mark == CustomVisualMark.ARC
        if any((layer.mark == CustomVisualMark.ARC) != polar for layer in layers):
            raise ValueError("custom visual cannot mix polar and Cartesian layers")
        if self.axes is not None:
            object.__setattr__(self, "axes", _axes(self.axes))
        if self.palette is not None and self.palette not in _PALETTES:
            raise ValueError("invalid custom visual palette")
        if self.selection is not None:
            _keys(self.selection, "custom visual selection", frozenset({"role"}), set())
            role = _parse_role(self.selection["role"], "role")
            if role not in _referenced_roles_python(self):
                raise ValueError("custom visual selection must reference a layer role")
            object.__setattr__(self, "selection", MappingProxyType({"role": role.value}))

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "schema_version": self.schema_version,
            "max_data_points": self.max_data_points,
            "layers": [layer.to_dict() for layer in self.layers],
        }
        if self.axes is not None:
            result["axes"] = {key: dict(axis) for key, axis in self.axes.items()}
        if self.palette is not None:
            result["palette"] = self.palette
        if self.selection is not None:
            result["selection"] = dict(self.selection)
        return result

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> CustomVisualSpec:
        if not isinstance(data, Mapping):
            raise TypeError("custom_visual_spec must be an object")
        options = (
            _V2_OPTIONS
            if data.get("schema_version") == CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2
            else frozenset()
        )
        _keys(data, "custom_visual_spec", _SPEC_KEYS, options)
        version = data["schema_version"]
        points = data["max_data_points"]
        layers_raw = data["layers"]
        if not isinstance(layers_raw, list):
            raise TypeError("custom_visual_spec.layers must be a list")
        _validate_header(version, points, layers_raw)
        layers = tuple(CustomVisualLayer.from_dict(layer, version) for layer in layers_raw)
        for key in ("axes", "palette", "selection"):
            if key in data and data[key] is None:
                if key != "palette":
                    raise TypeError(f"custom visual {key} must be an object")
                raise ValueError(f"invalid custom visual {key}")
        return cls(
            max_data_points=points,
            layers=layers,
            schema_version=version,
            axes=data.get("axes"),
            palette=data.get("palette"),
            selection=data.get("selection"),
        )


def referenced_roles(spec: CustomVisualSpec) -> frozenset[str]:
    expected = _referenced_roles_python(spec)

    def native() -> frozenset[str]:
        result = rust_analyzers.result_as(
            rust_analyzers.execute(
                "custom_visual_validate_and_cost",
                {"action": "referenced_roles", "spec": spec.to_dict()},
            ),
            list,
        )
        if result != sorted(expected):
            raise rust_analyzers.RustCorePbiAnalyzersError("Invalid custom visual roles response.")
        return expected

    return rust_analyzers.dispatch("custom_visual_validate_and_cost", lambda: expected, native)


def _referenced_roles_python(spec: CustomVisualSpec) -> frozenset[str]:
    return frozenset(
        role.value
        for layer in spec.layers
        for key in _ROLE_KEYS
        if (role := getattr(layer, key)) is not None
    )


def layer_render_units(layer: CustomVisualLayer) -> int:
    expected = _layer_render_units_python(layer)

    def native() -> int:
        result = rust_analyzers.result_as(
            rust_analyzers.execute(
                "custom_visual_validate_and_cost",
                {
                    "action": "layer_render_units",
                    "layer": layer.to_dict(),
                    "schema_version": layer.schema_version,
                },
            ),
            int,
        )
        if result != expected:
            raise rust_analyzers.RustCorePbiAnalyzersError("Invalid custom visual render units.")
        return result

    return rust_analyzers.dispatch("custom_visual_validate_and_cost", lambda: expected, native)


def _layer_render_units_python(layer: CustomVisualLayer) -> int:
    if layer.value is not None or layer.y_min is not None:
        return 0
    overlay = layer.mark in COST_MARKS_WITH_POINT_OVERLAY and layer.show_points is True
    return 1 + int(overlay) + int(layer.label_role is not None)


def spec_from_properties(properties: Mapping[str, Any]) -> CustomVisualSpec | None:
    raw = properties.get(CUSTOM_VISUAL_SPEC_PROPERTY)
    if raw is None:
        return None
    expected = CustomVisualSpec.from_dict(raw)

    def native() -> CustomVisualSpec:
        result = rust_analyzers.execute(
            "custom_visual_validate_and_cost",
            {"action": "spec_from_properties", "spec": expected.to_dict()},
        )
        candidate = CustomVisualSpec.from_dict(rust_analyzers.result_as(result, dict))
        if candidate != expected or result != expected.to_dict():
            raise rust_analyzers.RustCorePbiAnalyzersError("Invalid custom visual spec response.")
        return candidate

    return rust_analyzers.dispatch("custom_visual_validate_and_cost", lambda: expected, native)


__all__ = [
    "COST_MARKS_WITH_POINT_OVERLAY",
    "CUSTOM_VISUAL_SPEC_PROPERTY",
    "CUSTOM_VISUAL_SPEC_SCHEMA_VERSION",
    "CUSTOM_VISUAL_SPEC_SCHEMA_VERSION_V2",
    "CustomVisualLayer",
    "CustomVisualMark",
    "CustomVisualSpec",
    "DEFAULT_QUERY_CELL_BUDGET",
    "DEFAULT_RENDER_UNIT_BUDGET",
    "MAX_DATA_POINTS",
    "MAX_LAYERS",
    "MIN_DATA_POINTS",
    "MIN_LAYERS",
    "custom_visual_capabilities",
    "layer_render_units",
    "referenced_roles",
    "spec_from_properties",
]
