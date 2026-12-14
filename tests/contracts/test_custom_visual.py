import json
from pathlib import Path

import pytest

from core import rust_core_pbi_analyzers as analyzers
from core.authoring import rust_engine
from core.contracts.coherence import validate_cross_ir_coherence
from core.contracts.custom_visual import (
    CustomVisualSpec,
    custom_visual_capabilities,
    layer_render_units,
    referenced_roles,
    spec_from_properties,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel
from core.rust_binary import workspace_binary

XY = {"x_role": "row", "y_role": "value"}
BAR = {"mark": "bar", **XY}
ARC = {"mark": "arc", "theta_role": "value", "color_role": "row"}
RULE = {"mark": "rule", "value": 0}


def _v2(*layers, **options):
    return {
        "schema_version": "2.0.0",
        "max_data_points": 100,
        "layers": list(layers),
        **options,
    }


def test_capabilities_match_rust_descriptor_and_canonical_roles():
    descriptor = Path(__file__).resolve().parents[2] / "rust/custom-visual/src/capabilities.json"
    capabilities = custom_visual_capabilities()
    assert capabilities == json.loads(descriptor.read_text(encoding="utf-8"))
    assert capabilities["roles"] == [role.value for role in FieldRole]
    assert capabilities["polar_marks"] == ["arc"]
    assert capabilities["cartesian_marks"] == ["bar", "line", "area", "point", "text", "rect", "rule"]
    assert capabilities["approval_policy"] == "high_cost_always_pending"


def test_v1_normalized_bytes_and_overlay_policy():
    raw = {
        "layers": [{**BAR, "color": None, "show_points": True}],
        "max_data_points": 1,
        "schema_version": "1.0.0",
    }
    spec = spec_from_properties({"custom_visual_spec": raw})
    assert json.dumps(spec.to_dict(), separators=(",", ":")) == (
        '{"schema_version":"1.0.0","max_data_points":1,"layers":'
        '[{"mark":"bar","x_role":"row","y_role":"value","show_points":true}]}'
    )
    assert layer_render_units(spec.layers[0]) == 1
    for layer in ({**BAR, "axis": "left"}, {**BAR, "mark": "text"}, RULE, ARC):
        with pytest.raises(ValueError):
            CustomVisualSpec.from_dict({**raw, "layers": [layer]})


def _configure_analyzer(mode, monkeypatch):
    monkeypatch.setenv(analyzers.MODE_ENV, mode)
    if mode != "python":
        binary = workspace_binary("dataviz-core-pbi-analyzers")
        if not binary.is_file():
            pytest.skip("Build dataviz-core-pbi-analyzers for native contract checks.")
        monkeypatch.setenv(analyzers.BINARY_ENV, str(binary.resolve()))


@pytest.mark.parametrize("mode", ["python", "rust", "shadow"])
def test_dual_axes_selection_normalization_and_all_role_channels(mode, monkeypatch, caplog):
    _configure_analyzer(mode, monkeypatch)
    if mode == "shadow":
        caplog.set_level("INFO", logger=analyzers.__name__)
    raw = _v2(
        {**BAR, "position": "group", "color": "#aAbB00", "series_role": "series"},
        {
            **XY,
            "mark": "area",
            "axis": "right",
            "position": "stack",
            "show_points": True,
            "label_role": "label",
            "color_role": "color",
            "size_role": "size",
        },
        {**XY, "mark": "rect", "y2_role": "target_metric", "tooltip_role": "tooltip"},
        {"mark": "rect", "y_min": -1.5, "y_max": 0, "label": "Below target"},
        {"mark": "rule", "y_role": "target_metric", "label": "Goal"},
        RULE,
        axes={
            "left": {"format": "currency", "title": "Sales (USD)"},
            "right": {"format": "percent"},
        },
        selection={"role": "tooltip"},
        palette="diverging",
    )
    spec = spec_from_properties({"custom_visual_spec": raw})
    normalized = spec.to_dict()
    assert normalized["layers"] == [{"axis": "left", **layer} for layer in raw["layers"]]
    assert normalized["axes"] == raw["axes"]
    assert normalized["selection"] == raw["selection"]
    assert normalized["palette"] == "diverging"
    assert CustomVisualSpec.from_dict(normalized) == spec
    assert referenced_roles(spec) == {
        "row",
        "value",
        "target_metric",
        "series",
        "label",
        "color",
        "size",
        "tooltip",
    }
    assert [layer_render_units(layer) for layer in spec.layers] == [1, 3, 1, 0, 1, 0]
    if mode == "shadow":
        statuses = [r.getMessage() for r in caplog.records if r.name == analyzers.__name__]
        assert statuses and all("status=match" in status for status in statuses)


@pytest.mark.parametrize("mark", ["bar", "line", "area", "point", "text"])
def test_cartesian_mark_and_label_cost(mark):
    spec = CustomVisualSpec.from_dict(_v2({**XY, "mark": mark, "label_role": "label"}))
    assert layer_render_units(spec.layers[0]) == 2


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_arc_round_trip_roles_and_cost(mode, monkeypatch):
    _configure_analyzer(mode, monkeypatch)
    raw = _v2(
        ARC,
        {**ARC, "inner_radius": 0},
        {
            **ARC,
            "inner_radius": 0.9,
            "color": "#aaCC00",
            "label_role": "label",
            "tooltip_role": "tooltip",
        },
        selection={"role": "value"},
        palette="categorical",
    )
    spec = spec_from_properties({"custom_visual_spec": raw})
    assert spec.to_dict() == raw
    assert referenced_roles(spec) == {"value", "row", "label", "tooltip"}
    assert [layer_render_units(layer) for layer in spec.layers] == [1, 1, 2]


def test_arc_composition_is_polar_only():
    assert len(CustomVisualSpec.from_dict(_v2(*([ARC] * 6))).layers) == 6
    for layers in ([ARC] * 7, [ARC, BAR], [RULE, ARC]):
        with pytest.raises(ValueError):
            CustomVisualSpec.from_dict(_v2(*layers))


@pytest.mark.parametrize(
    "radius", [False, True, None, "0.5", -0.01, 0.9001, float("nan"), float("inf"), 10**400]
)
def test_arc_rejects_invalid_radius(radius):
    with pytest.raises(ValueError, match="inner_radius"):
        CustomVisualSpec.from_dict(_v2({**ARC, "inner_radius": radius}))


@pytest.mark.parametrize(
    "options",
    [
        {"max_data_points": True},
        {"max_data_points": 0},
        {"max_data_points": 50001},
        {"max_data_points": 1.0},
        {"layers": []},
        {"layers": [BAR] * 7},
        {"axes": None},
        {"axes": {"top": {}}},
        {"axes": {"left": {"format": "html"}}},
        {"axes": {"right": {"title": "   "}}},
        {"axes": {"right": {"title": "a" * 81}}},
        {"axes": {"left": {"url": "x"}}},
        {"palette": "rainbow"},
        {"palette": None},
        {"selection": {}},
        {"selection": {"role": "label"}},
        {"selection": {"role": "unknown"}},
        {"selection": {"role": "row", "script": "x"}},
        {"selection": None},
        {"plugin": "x"},
    ],
)
def test_closed_v2_spec(options):
    with pytest.raises((TypeError, ValueError)):
        CustomVisualSpec.from_dict(_v2(BAR, **options))


@pytest.mark.parametrize(
    "layer",
    [
        {},
        {**BAR, "mark": "svg"},
        {**BAR, "axis": "bottom"},
        {**BAR, "position": "float"},
        {**BAR, "mark": "text", "position": "stack"},
        {**BAR, "show_points": False},
        {**BAR, "mark": "line", "show_points": 1},
        {**BAR, "color": None},
        {**BAR, "color": "#11223g"},
        {**BAR, "series_role": "unknown"},
        {**BAR, "y2_role": "value"},
        {**BAR, "tooltip_role": False},
        {**BAR, "size_role": None},
        {**BAR, "code": "x"},
        {**BAR, "theta_role": "value"},
        {**BAR, "inner_radius": 0},
        {"mark": "arc", "theta_role": "value"},
        {"mark": "arc", "color_role": "row"},
        {**ARC, "theta_role": "invalid"},
        {**ARC, "color_role": None},
        {**ARC, "color": "red"},
        {**ARC, "x_role": "row"},
        {**ARC, "axis": "left"},
        {**ARC, "position": "overlay"},
        {**ARC, "show_points": False},
        {"mark": "rect", **XY},
        {"mark": "rect", "y_min": 1, "y_max": 0},
        {"mark": "rect", "y_min": 0, "y_max": 0, **XY},
        {"mark": "rect", "y_min": 1},
        {"mark": "rect", "y_min": False, "y_max": 1},
        {"mark": "rule", "x_role": "row"},
        {**RULE, "y_role": "value"},
        {**RULE, "value": True},
        {**RULE, "value": float("inf")},
        {**RULE, "value": float("nan")},
        {**RULE, "label": "x" * 81},
    ],
)
def test_closed_v2_layers(layer):
    with pytest.raises((TypeError, ValueError)):
        CustomVisualSpec.from_dict(_v2(layer))


@pytest.mark.parametrize(
    "text",
    [
        "<b>Target</b>",
        "javascript:alert(1)",
        "alert(1)",
        "alert (1)",
        "body { color:red }",
        "SELECT 1",
        "DROP TABLE sales",
        "https://example.org",
        "//example.org",
        "target\nline",
    ],
)
def test_only_plain_labels_and_titles(text):
    for raw in (_v2({**RULE, "label": text}), _v2(BAR, axes={"left": {"title": text}})):
        with pytest.raises(ValueError):
            CustomVisualSpec.from_dict(raw)


def test_successful_native_coherence_still_checks_secondary_roles(monkeypatch):
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="Model")
    visual = VisualPresentation(
        visual_id="v",
        intent=VisualIntentKind.CUSTOM_VISUAL,
        bindings=tuple(
            DataBinding(binding_id=r, role=FieldRole(r), field_name="Sales")
            for r in ("row", "value")
        ),
        properties={"custom_visual_spec": _v2({**XY, "mark": "rect", "y2_role": "target_metric"})},
    )
    presentation = PresentationIR(
        pages=(PagePresentation(page_id="p", name="P", visuals=(visual,)),)
    )
    monkeypatch.setattr(rust_engine, "validate_coherence", lambda *args: None)
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(rust_engine.MODE_ENV, mode)
        with pytest.raises(ValueError, match="target_metric"):
            validate_cross_ir_coherence(model, presentation)


def test_stale_native_analyzer_cannot_drop_roles_cost_or_options(monkeypatch):
    raw = _v2({**BAR, "label_role": "label"}, palette="sequential")
    spec = CustomVisualSpec.from_dict(raw)
    monkeypatch.setenv(analyzers.MODE_ENV, "rust")
    for call, stale in (
        (lambda: referenced_roles(spec), ["row", "value"]),
        (lambda: layer_render_units(spec.layers[0]), 1),
        (lambda: spec_from_properties({"custom_visual_spec": raw}), _v2({**BAR, "axis": "left"})),
    ):
        monkeypatch.setattr(analyzers, "execute", lambda *args: stale)
        with pytest.raises(analyzers.RustCorePbiAnalyzersError):
            call()
    with pytest.raises(ValueError, match="unknown field"):
        spec_from_properties({"custom_visual_spec": {**raw, "plugin": "x"}})
