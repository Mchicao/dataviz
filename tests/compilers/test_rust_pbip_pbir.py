from __future__ import annotations

import json
import logging
import subprocess
from collections.abc import Mapping
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core.compilers.pbip import pbir
from core.compilers.pbip import rust_pbir as bridge
from core.contracts.presentation_ir import (
    PagePresentation,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-pbip-pbir")
LOGGER = "core.compilers.pbip.rust_pbir"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _exact_same(left: Any, right: Any) -> bool:
    if type(left) is not type(right):
        return False
    if type(left) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping):
        if list(left.keys()) != list(right.keys()):
            return False
        return all(_exact_same(left[k], right[k]) for k in left)
    if type(left) in (list, tuple):
        return len(left) == len(right) and all(
            _exact_same(a, b) for a, b in zip(left, right, strict=True)
        )
    return bool(left == right)


def _check_all_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    fn_name: str,
    oracle_name: str,
    *args: Any,
    **kwargs: Any,
) -> Any:
    fn = getattr(pbir, fn_name)
    oracle = getattr(pbir, oracle_name)
    expected = oracle(*args, **kwargs)

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    assert _exact_same(fn(*args, **kwargs), expected)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_result = fn(*args, **kwargs)
    assert _exact_same(rust_result, expected)

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        shadow_result = fn(*args, **kwargs)
    assert _exact_same(shadow_result, expected)
    assert caplog.messages == ["rust_pbip_pbir status=match"]
    return expected


def test_public_all_matches_seven_functions() -> None:
    assert set(pbir.__all__) == {
        "page_id",
        "visual_id",
        "render_version_json",
        "render_report_json",
        "render_pages_json",
        "render_page_json",
        "render_visual_json",
    }


def test_ids_version_report_pages_and_page_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    _check_all_modes(monkeypatch, caplog, "page_id", "_page_id_python", "Sales Overview \u00e9")
    _check_all_modes(
        monkeypatch, caplog, "visual_id", "_visual_id_python", "Sales Overview", "v_1"
    )
    _check_all_modes(monkeypatch, caplog, "render_version_json", "_render_version_json_python")
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_report_json",
        "_render_report_json_python",
        "Report Name",
        None,
        filters_annotation=[],
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_report_json",
        "_render_report_json_python",
        "Report Name",
        None,
        filters_annotation=[
            {
                "name": "Filter1",
                "displayName": "Region",
                "field": {"Column": {"Expression": {"SourceRef": {"Entity": "customer"}}, "Property": "region"}},
                "type": "Categorical",
                "filter": {"Version": 2, "From": [{"Name": "f", "Entity": "customer", "Type": 0}], "Where": []},
                "howCreated": "User",
            }
        ],
    )
    _check_all_modes(monkeypatch, caplog, "render_pages_json", "_render_pages_json_python", [])
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_pages_json",
        "_render_pages_json_python",
        ["p1", "p2", "p3"],
    )

    page_with_display = PagePresentation(
        page_id="p1",
        name="RawName",
        display_name="Pretty Page",
        width=1280.9,
        height=720.1,
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_page_json",
        "_render_page_json_python",
        page_with_display,
        "pid1",
        bridge_filters=[{"name": "f1", "displayName": "F1"}],
        visual_interactions=[{"source": "a", "target": "b", "type": "DataFilter"}],
    )

    page_fallback_display = PagePresentation(
        page_id="p2",
        name="FallbackName",
        display_name="",
        width=800.0,
        height=600.0,
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_page_json",
        "_render_page_json_python",
        page_fallback_display,
        "pid2",
        bridge_filters=None,
        visual_interactions=None,
    )


def test_bankers_rounding_and_nonfinite_rejection(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    page = PagePresentation(page_id="p1", name="P1")
    bindings = [{"kind": "measure", "table": "sales", "name": "Total", "aggregation": None}]
    tie_cases = [
        (0.5, 1.5, 2.5, 3.5, 0),
        (4.5, 5.5, 10.499, 10.501, 7),
    ]
    for x, y, w, h, z in tie_cases:
        geom = SimpleNamespace(x=x, y=y, width=w, height=h, z_index=z)
        visual = SimpleNamespace(
            visual_id="tie",
            intent=VisualIntentKind.KPI_CARD,
            title="Ties",
            geometry=geom,
        )
        doc, _ = _check_all_modes(
            monkeypatch,
            caplog,
            "render_visual_json",
            "_render_visual_json_python",
            page,
            visual,
            bindings,
        )
        assert doc["position"] == {
            "x": round(x),
            "y": round(y),
            "z": z,
            "width": round(w),
            "height": round(h),
            "tabOrder": 0,
        }

    neg_geom = SimpleNamespace(x=-0.5, y=-1.5, width=-2.5, height=-3.5, z_index=1)
    neg_visual = SimpleNamespace(
        visual_id="neg",
        intent=VisualIntentKind.TEXT_BOX,
        title="",
        geometry=neg_geom,
    )
    neg_doc, _ = _check_all_modes(
        monkeypatch,
        caplog,
        "render_visual_json",
        "_render_visual_json_python",
        page,
        neg_visual,
        [],
    )
    assert neg_doc["position"]["x"] == 0
    assert neg_doc["position"]["y"] == -2
    assert neg_doc["position"]["width"] == -2
    assert neg_doc["position"]["height"] == -4

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for bad_float in (float("nan"), float("inf"), float("-inf")):
        bad_geom = SimpleNamespace(x=bad_float, y=0.0, width=100.0, height=100.0, z_index=0)
        bad_vis: Any = SimpleNamespace(
            visual_id="bad",
            intent=VisualIntentKind.TEXT_BOX,
            title="",
            geometry=bad_geom,
        )
        with pytest.raises(bridge.RustPbipPbirError):
            pbir.render_visual_json(page, bad_vis, [])


def test_all_visual_intents_buckets_aggregations_and_fallbacks(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    page = PagePresentation(page_id="p1", name="SalesPage")
    sample_bindings = [
        {"kind": "column", "table": "customer", "name": "region", "aggregation": None},
        {"kind": "measure", "table": "sales", "name": "revenue", "aggregation": None},
        {"kind": "aggregation", "table": "sales", "name": "qty", "aggregation": "sum"},
        {"kind": "aggregation", "table": "sales", "name": "avg_p", "aggregation": "avg"},
        {"kind": "aggregation", "table": "sales", "name": "cnt_id", "aggregation": "count"},
        {"kind": "aggregation", "table": "sales", "name": "min_p", "aggregation": "min"},
        {"kind": "aggregation", "table": "sales", "name": "max_p", "aggregation": "max"},
        {"kind": "aggregation", "table": "sales", "name": "other_agg", "aggregation": "median"},
        {"kind": "ignored_kind"},
    ]

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for intent in VisualIntentKind:
        visual = VisualPresentation(
            visual_id=f"vis_{intent.value}",
            intent=intent,
            title=f"Title {intent.value}",
            geometry=VisualGeometry(x=12.5, y=24.5, width=320.0, height=180.0, z_index=3),
        )
        filters = None
        if intent in {VisualIntentKind.BAR, VisualIntentKind.KPI_CARD}:
            filters = [{"name": "vf1", "displayName": "Region"}]
        expected = pbir._render_visual_json_python(page, visual, sample_bindings, filters=filters)
        actual = pbir.render_visual_json(page, visual, sample_bindings, filters=filters)
        assert _exact_same(actual, expected), intent

    for intent in (
        VisualIntentKind.BAR,
        VisualIntentKind.TEXT_BOX,
        VisualIntentKind.IMAGE,
        VisualIntentKind.CONTAINER,
        VisualIntentKind.CUSTOM_VISUAL,
    ):
        empty_title_visual = VisualPresentation(
            visual_id=f"empty_{intent.value}",
            intent=intent,
            title="",
            geometry=VisualGeometry(x=0.0, y=0.0, width=100.0, height=100.0),
        )
        bindings = [{"kind": "ignored_only"}]
        expected = pbir._render_visual_json_python(page, empty_title_visual, bindings)
        doc, notes = pbir.render_visual_json(page, empty_title_visual, bindings)
        assert _exact_same((doc, notes), expected), intent
        if intent is not VisualIntentKind.BAR:
            assert doc["visual"]["visualType"] in {"textbox", "image", "group"}
        else:
            assert doc["visual"]["visualType"] == "textbox"
            text_val = doc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0][
                "textRuns"
            ][0]["value"]
            assert "pendiente de autor\xc3\xada" in text_val
            assert notes

    raw_intent_visual = SimpleNamespace(
        visual_id="raw_weird",
        intent="weird'intent\n\u200b\"x",
        title="",
        geometry=VisualGeometry(x=1.5, y=2.5, width=200.0, height=100.0, z_index=0),
    )
    doc, notes = _check_all_modes(
        monkeypatch,
        caplog,
        "render_visual_json",
        "_render_visual_json_python",
        page,
        raw_intent_visual,
        [],
    )
    assert doc["visual"]["visualType"] == "textbox"
    assert notes == [
        f"intent visual desconocido {raw_intent_visual.intent!r}: degradado a textbox"
    ]
    assert (
        doc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][0][
            "value"
        ]
        == f"[bridge] visual neutro '{raw_intent_visual.intent}' pendiente de autor\xc3\xada\n"
        f"[unknown intent {raw_intent_visual.intent!r}]"
    )


def test_python_bridge_bounds_and_hostile_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    cyclic: list[Any] = []
    cyclic.append(cyclic)
    with pytest.raises(bridge.RustPbipPbirError, match="cycle"):
        pbir.render_report_json("R", None, filters_annotation=[{"bad": cyclic}])

    with pytest.raises(bridge.RustPbipPbirError, match="budget"):
        pbir.render_pages_json(["p"] * (bridge.MAX_ITEMS + 1))

    deep: dict[str, Any] = {"leaf": 1}
    for _ in range(bridge.MAX_REQUEST_DEPTH + 2):
        deep = {"nested": deep}
    with pytest.raises(bridge.RustPbipPbirError, match="depth"):
        pbir.render_report_json("R", None, filters_annotation=[deep])

    for bad_payload in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"ok","id":"abc","id":"def"}',
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"ok","id":NaN}',
        b'{"protocol":"wrong","status":"ok","id":"abc"}',
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"ok","id":123}',
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"ok","id":"abc","extra":1}',
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"rejected","reason":"Bad Reason!"}',
        b'{"protocol":"dataviz.pbip_pbir.v1","status":"mystery"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda *_args, raw=bad_payload: raw)
        with pytest.raises(bridge.RustPbipPbirError):
            bridge.page_id_native("P1")

    oversized_depth = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (
        bridge.MAX_RESPONSE_DEPTH + 1
    )
    with pytest.raises(bridge.RustPbipPbirError, match="nesting budget"):
        bridge.parse_response(oversized_depth)


def test_worker_binary_direct_cli_contracts() -> None:
    valid_req = json.dumps(
        {
            "protocol": bridge.PROTOCOL,
            "op": "page_id",
            "page_name": "Overview",
        }
    ).encode("utf-8")
    res = subprocess.run([str(BINARY)], input=valid_req, capture_output=True, check=False)
    assert res.returncode == 0
    assert json.loads(res.stdout) == {
        "protocol": bridge.PROTOCOL,
        "status": "ok",
        "id": pbir._page_id_python("Overview"),
    }

    for payload, expected_reason in (
        (b'{"a":1,"a":2}', "json_duplicate_key"),
        (b'{"a":1} trailing', "json_trailing_data"),
        (b'{"a":"\\ud800"}', "json_lone_surrogate"),
        (b'{"protocol":"wrong","op":"render_version_json"}', "protocol_mismatch"),
        (b'{"protocol":"dataviz.pbip_pbir.v1","op":"nope"}', "unknown_op"),
    ):
        rejected = subprocess.run([str(BINARY)], input=payload, capture_output=True, check=False)
        assert rejected.returncode == 0
        body = json.loads(rejected.stdout)
        assert body["protocol"] == bridge.PROTOCOL
        assert body["status"] == "rejected"
        assert body["reason"] == expected_reason
