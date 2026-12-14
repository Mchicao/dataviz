from __future__ import annotations

import copy
import logging
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import rust_visual_rubric as bridge
from core.validation import visual_rubric as rubric

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-visual-rubric")
LOGGER = "core.validation.rust_visual_rubric"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_equal_exact(left: Any, right: Any) -> None:
    assert type(left) is type(right)
    if type(left) is float:
        assert left.hex() == right.hex()
    elif isinstance(left, dict):
        assert list(left.keys()) == list(right.keys())
        for key in left:
            _assert_equal_exact(left[key], right[key])
    elif isinstance(left, (list, tuple)):
        assert len(left) == len(right)
        for a, b in zip(left, right, strict=True):
            _assert_equal_exact(a, b)
    else:
        assert left == right


def _assert_dimension_parity(
    monkeypatch: pytest.MonkeyPatch,
    py_fn: Any,
    public_fn: Any,
    *args: Any,
) -> rubric.DimensionScore:
    expected = py_fn(*args)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = public_fn(*args)
    assert type(dispatched) is rubric.DimensionScore
    _assert_equal_exact(dispatched.to_dict(), expected.to_dict())
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_evaluate_parity(
    monkeypatch: pytest.MonkeyPatch,
    case_id: str,
    payload: dict[str, Any] | None,
    reference_payload: dict[str, Any] | None = None,
) -> rubric.RubricEvaluation:
    expected = rubric._evaluate_case_python(case_id, payload, reference_payload)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = rubric.evaluate_case(case_id, payload, reference_payload)
    assert type(dispatched) is rubric.RubricEvaluation
    _assert_equal_exact(dispatched.causes, expected.causes)
    _assert_equal_exact(dispatched.p0_breaches, expected.p0_breaches)
    _assert_equal_exact(dispatched.to_dict(), expected.to_dict())
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _visual(
    name: str,
    kind: str = "bar",
    *,
    x: float = 0.0,
    y: float = 0.0,
    width: float = 100.0,
    height: float = 100.0,
    title: Any = "Título",
    data_roles: dict[str, Any] | None = None,
) -> dict[str, Any]:
    vis: dict[str, Any] = {
        "name": name,
        "kind": kind,
        "geometry": {"x": x, "y": y, "width": width, "height": height},
        "data_roles": {} if data_roles is None else data_roles,
    }
    if title is not None:
        vis["title"] = title
    return vis


def _payload(
    visuals: list[dict[str, Any]],
    *,
    marks: dict[str, int] | None = None,
    interactions: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    results_visuals: dict[str, dict[str, list[int]]] = {}
    for name, count in (marks or {}).items():
        results_visuals[name] = {"measure:Valor": list(range(count))}
    return {
        "plan": {"visuals": visuals, "interactions": interactions or []},
        "results": {"visuals": results_visuals},
    }


def test_shadow_mode_logs_match_mismatch_rejected_and_python_error(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    payload = _payload([_visual("A")], marks={"A": 4})
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)

    res = rubric.evaluate_case("shadow-1", payload, copy.deepcopy(payload))
    assert res.verdict == "design_equivalence"
    assert "rust_visual_rubric status=match" in caplog.text

    caplog.clear()
    fake = rubric.RubricEvaluation(
        case_id=res.case_id,
        dimensions=res.dimensions,
        score_intrinseco=99.0,
        score_fidelidad=res.score_fidelidad,
        verdict=res.verdict,
        causes=res.causes,
        p0_breaches=res.p0_breaches,
    )
    monkeypatch.setattr(bridge, "evaluate_case_native", lambda *_a, **_kw: fake)
    res2 = rubric.evaluate_case("shadow-1", payload, copy.deepcopy(payload))
    assert res2 == res
    assert "rust_visual_rubric status=mismatch" in caplog.text

    caplog.clear()

    def raise_rejected(*_a: Any, **_kw: Any) -> rubric.RubricEvaluation:
        raise bridge.RustVisualRubricError("rejected")

    monkeypatch.setattr(bridge, "evaluate_case_native", raise_rejected)
    res3 = rubric.evaluate_case("shadow-1", payload, copy.deepcopy(payload))
    assert res3 == res
    assert "rust_visual_rubric status=rejected" in caplog.text

    caplog.clear()
    bad_payload: Any = {"plan": ["not_a_dict"]}
    with pytest.raises(AttributeError):
        rubric.evaluate_case("shadow-err", bad_payload)
    assert "rust_visual_rubric status=python_error" in caplog.text


def test_dimension_parity_layout_density_titles_color_interaction(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _assert_dimension_parity(monkeypatch, rubric._score_layout_python, rubric.score_layout, [])
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_layout_python,
        rubric.score_layout,
        [{"name": "bad", "geometry": {"x": 0, "y": 0, "width": -5, "height": 10}}],
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_layout_python,
        rubric.score_layout,
        [
            {"name": "A", "geometry": {"x": "0", "y": "0", "width": "100.0", "height": True}},
            {"name": "B", "geometry": {"x": 50, "y": 0, "width": 100, "height": 1}},
            {"name": "C", "geometry": {"x": 10, "y": 0, "width": 20, "height": 1}},
        ],
    )

    _assert_dimension_parity(
        monkeypatch,
        rubric._score_density_python,
        rubric.score_density,
        [_visual("A")],
        None,
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_density_python,
        rubric.score_density,
        [_visual("S", kind="slicer")],
        {},
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_density_python,
        rubric.score_density,
        [_visual("B"), _visual("A"), _visual("S", kind="text_box")],
        {"A": {"m": [1] * 5001}, "B": {"bad": "not_list"}},
    )

    _assert_dimension_parity(
        monkeypatch,
        rubric._score_titles_python,
        rubric.score_titles,
        [_visual("S", kind="slicer")],
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_titles_python,
        rubric.score_titles,
        [
            _visual("Z", title=0),
            _visual("A", title=False),
            _visual("B", title="  \n\t "),
            _visual("C", title="Valid"),
        ],
    )

    _assert_dimension_parity(
        monkeypatch,
        rubric._score_color_python,
        rubric.score_color,
        [
            _visual("A", data_roles={"color": " "}),
            _visual("B", data_roles={"series": "dim:Region"}),
            _visual("C", data_roles={"color": ""}),
            _visual("S", kind="slicer", data_roles={"color": "dim:X"}),
        ],
    )

    _assert_dimension_parity(
        monkeypatch,
        rubric._score_interaction_python,
        rubric.score_interaction,
        [_visual("A")],
        None,
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_interaction_python,
        rubric.score_interaction,
        [_visual("S", kind="slicer")],
        [],
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_interaction_python,
        rubric.score_interaction,
        [_visual("A"), _visual("B")],
        [
            {"name": "ok", "source": "A", "target": "B"},
            {"source": "A", "target": "missing"},
            {"name": "bad_src", "source": "ghost", "target": "B"},
        ],
    )


def test_fidelity_and_evaluate_case_parity_across_edge_cases(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _assert_evaluate_parity(monkeypatch, "blocked-none", None)
    _assert_evaluate_parity(monkeypatch, "blocked-empty", {})
    _assert_evaluate_parity(monkeypatch, "empty-plan", {"plan": None})

    ref = _payload(
        [
            _visual("V1", kind="bar", title="Straße\u00a0Report", data_roles={"color": "m:Sales"}),
            _visual("V2", kind="line", title="4.  See\n Customer", data_roles={"series": "d:Cat"}),
            _visual("V3", kind="map", x=300, y=0, title="Missing"),
        ],
        marks={"V1": 100, "V2": 200, "V3": 50},
    )
    act = _payload(
        [
            _visual("V1", kind="bar", title="STRASSE Report", data_roles={"color": "m:Sales"}),
            _visual("V2", kind="pie", x=5000, y=5000, title="4. See Customer", data_roles={"series": "d:Region"}),
        ],
        marks={"V1": 5, "V2": 200},
    )
    _assert_dimension_parity(
        monkeypatch,
        rubric._score_fidelity_python,
        rubric.score_fidelity,
        ref,
        act,
    )
    _assert_evaluate_parity(monkeypatch, "edge-breaches", act, ref)

    ref_red = _payload([_visual("A"), _visual("B")], marks={"A": 100, "B": 100})
    act_red = _payload([_visual("A"), _visual("B")], marks={"A": 5, "B": 100})
    res_red = _assert_evaluate_parity(monkeypatch, "edge-mark-reduction", act_red, ref_red)
    assert res_red.verdict == "partial"
    assert any("marks_ratio_median=1.0" in c and "A=0.05" in c for c in res_red.causes)

    ref_weak = _payload(
        [_visual("A", data_roles={"color": "m:Sales"}), _visual("B", data_roles={"color": "m:Profit"})],
        marks={"A": 10, "B": 10},
    )
    act_weak = _payload(
        [_visual("A", data_roles={"color": "m:Cost"}), _visual("B", data_roles={"color": "m:Qty"})],
        marks={"A": 10, "B": 10},
    )
    res_weak = _assert_evaluate_parity(monkeypatch, "edge-weak", act_weak, ref_weak)
    assert res_weak.verdict == "partial"
    assert any("95.0" in c and "color_role_match_ratio=0.0" in c for c in res_weak.causes)

    _assert_evaluate_parity(monkeypatch, "edge-empty-ref", act, {})
