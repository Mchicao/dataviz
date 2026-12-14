from __future__ import annotations

import json
import os
import threading
from dataclasses import replace
from pathlib import Path

import pytest

import core.authoring.custom_visual_cost as cost_module
from core.authoring import rust_engine
from core.authoring.custom_visual_cost import (
    COST_MODE_ENV,
    SOURCE_SCAN_COST_WARNING,
    estimate_custom_visual,
    estimate_presentation_operations,
)
from core.authoring.presentation_operations import (
    PresentationOperation,
    add_page,
    add_visual,
    remove_visual,
    update_visual,
)
from core.authoring.rust_engine import SemanticAuthoringEngineError
from core.contracts.coherence import validate_cross_ir_coherence
from core.contracts.custom_visual import CustomVisualSpec
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, Entity, Field, SemanticModel
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
EXE = ".exe" if os.name == "nt" else ""


@pytest.fixture(scope="module")
def native_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-semantic-authoring")
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring and set DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY.")
    return path.resolve()


@pytest.fixture()
def cost_mode(monkeypatch, native_binary):
    def use(mode: str, binary: str | Path | None = native_binary) -> None:
        monkeypatch.setenv(COST_MODE_ENV, mode)
        if binary is None:
            monkeypatch.delenv(cost_module.COST_BINARY_ENV, raising=False)
        else:
            monkeypatch.setenv(cost_module.COST_BINARY_ENV, str(binary))

    return use


def _spec_dict(
    max_data_points: int, layers: list[dict[str, object]] | None = None
) -> dict[str, object]:
    if layers is None:
        layers = [{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis"}]
    return {
        "schema_version": "1.0.0",
        "max_data_points": max_data_points,
        "layers": layers,
    }


def _spec(
    points: int,
    layers: list[dict[str, object]] | None = None,
) -> CustomVisualSpec:
    if layers is None:
        layers = [{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis"}]
    return CustomVisualSpec.from_dict(_spec_dict(points, layers))


def _custom_visual(
    visual_id: str = "viz-1",
    spec: dict[str, object] | None = None,
    intent: VisualIntentKind = VisualIntentKind.CUSTOM_VISUAL,
) -> VisualPresentation:
    properties = {} if spec is None else {"custom_visual_spec": spec}
    return VisualPresentation(
        visual_id=visual_id,
        intent=intent,
        bindings=(
            DataBinding(binding_id="bx", field_name="Region", role=FieldRole.X_AXIS),
            DataBinding(binding_id="by", field_name="Sales", role=FieldRole.Y_AXIS),
        ),
        properties=properties,
    )


def _plain_visual(visual_id: str = "plain") -> VisualPresentation:
    return VisualPresentation(
        visual_id=visual_id,
        intent=VisualIntentKind.BAR,
        bindings=(DataBinding(binding_id="b1", field_name="Region", role=FieldRole.X_AXIS),),
    )


@pytest.fixture()
def oracle_patched_out(monkeypatch):
    monkeypatch.setattr(
        cost_module, "_python_estimate_custom_visual", lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("python cost oracle must not run in rust mode")
        )
    )


def _v2_cost_spec() -> dict[str, object]:
    return {
        "schema_version": "2.0.0",
        "max_data_points": 1000,
        "selection": {"role": "label"},
        "axes": {"left": {"format": "currency"}, "right": {"format": "percent"}},
        "layers": [
            {"mark": "line", "x_role": "x_axis", "y_role": "y_axis",
             "show_points": True, "label_role": "label", "axis": "right"},
            {"mark": "rect", "x_role": "x_axis", "y_role": "y_axis", "y2_role": "value"},
            {"mark": "rule", "y_role": "value", "x_role": "x_axis"},
            {"mark": "rule", "value": 0},
            {"mark": "rect", "y_min": -1.5, "y_max": 0},
        ],
    }


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_arc_cost_distinct_roles_and_label_budget(mode, monkeypatch, request) -> None:
    if mode == "rust":
        monkeypatch.setenv(cost_module.COST_BINARY_ENV, str(request.getfixturevalue("native_binary")))
    monkeypatch.setenv(COST_MODE_ENV, mode)
    arc = {"mark": "arc", "theta_role": "value", "color_role": "series"}
    spec = CustomVisualSpec.from_dict({
        "schema_version": "2.0.0",
        "max_data_points": 1667,
        "layers": [
            arc,
            {**arc, "inner_radius": 0.5, "label_role": "label", "tooltip_role": "tooltip"},
        ],
    })
    estimate = estimate_custom_visual(spec, page_id="p", visual_id="v", operation="add")
    assert estimate.referenced_roles == ("label", "series", "tooltip", "value")
    assert estimate.estimated_query_cells == 6668
    assert estimate.estimated_render_units == 5001
    assert estimate.requires_user_confirmation


def test_v2_python_cost_counts_constant_layers_once(monkeypatch) -> None:
    monkeypatch.setenv(COST_MODE_ENV, "python")
    estimate = estimate_custom_visual(
        CustomVisualSpec.from_dict(_v2_cost_spec()), page_id="p", visual_id="v", operation="add"
    )
    assert estimate.referenced_roles == ("label", "value", "x_axis", "y_axis")
    assert estimate.estimated_query_cells == 4000
    assert estimate.estimated_render_units == 5002
    assert estimate.requires_user_confirmation
    constants = {**_v2_cost_spec(), "max_data_points": 50000, "layers": [{"mark": "rule", "value": 0}]}
    del constants["selection"]
    estimate = estimate_custom_visual(
        CustomVisualSpec.from_dict(constants), page_id="p", visual_id="v", operation="add"
    )
    assert (estimate.estimated_query_cells, estimate.estimated_render_units) == (0, 1)
    assert not estimate.requires_user_confirmation


@pytest.mark.parametrize("mode", ["python", "rust", "shadow"])
def test_v2_cost_and_coherence_parity(mode, monkeypatch, caplog, request) -> None:
    if mode != "python":
        binary = str(request.getfixturevalue("native_binary"))
        monkeypatch.setenv(rust_engine.BINARY_ENV, binary)
        monkeypatch.setenv(cost_module.COST_BINARY_ENV, binary)
    monkeypatch.setenv(rust_engine.MODE_ENV, mode)
    monkeypatch.setenv(COST_MODE_ENV, mode)
    model = SemanticModel(
        MODEL_SCHEMA_VERSION, "Model", entities=[Entity("Orders", [Field("Sales"), Field("Region")])]
    )
    incomplete = _custom_visual("v", spec=_v2_cost_spec())
    visual = replace(incomplete, bindings=incomplete.bindings + (
        DataBinding("bl", "Region", FieldRole.LABEL), DataBinding("bv", "Sales", FieldRole.VALUE),
    ))
    page = PagePresentation(page_id="p", name="P", visuals=(visual,))
    operations = [add_visual("p", visual)]
    spec = CustomVisualSpec.from_dict(_v2_cost_spec())
    with caplog.at_level("INFO", logger="core.authoring.rust_engine"):
        validate_cross_ir_coherence(model, PresentationIR(pages=(page,)))
        with pytest.raises(ValueError, match="label.*value"):
            validate_cross_ir_coherence(
                model, PresentationIR(pages=(replace(page, visuals=(incomplete,)),))
            )
        estimate = estimate_custom_visual(spec, page_id="p", visual_id="v", operation="add")
        assert estimate.estimated_query_cells == 4000
        assert estimate.estimated_render_units == 5002
        report = estimate_presentation_operations(operations)
        assert report.estimates == (estimate,)
        assert report.requires_user_confirmation
    if mode == "shadow":
        outcomes = [record.semantic_authoring_shadow["outcome"] for record in caplog.records
                    if hasattr(record, "semantic_authoring_shadow")]
        assert outcomes == ["match"] * 4


def test_v2_forged_low_cost_response_fails_closed(monkeypatch) -> None:
    spec = CustomVisualSpec.from_dict(_v2_cost_spec())
    monkeypatch.setenv(COST_MODE_ENV, "python")
    forged = estimate_custom_visual(spec, page_id="p", visual_id="v", operation="add").to_dict()
    forged.update(estimated_render_units=5000, level="normal", requires_user_confirmation=False)
    monkeypatch.setattr(cost_module, "_cost_call", lambda *args: {"estimate": forged})
    monkeypatch.setenv(COST_MODE_ENV, "rust")
    with pytest.raises(SemanticAuthoringEngineError) as error:
        estimate_custom_visual(spec, page_id="p", visual_id="v", operation="add")
    assert error.value.code == "unverified_cost_response"


class TestNativeEstimateCustomVisual:
    def test_all_marks_and_overlays(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        for mark in ("bar", "line"):
            layer: dict[str, object] = {"mark": mark, "x_role": "x_axis", "y_role": "y_axis"}
            estimate = estimate_custom_visual(
                _spec(1000, [layer]), page_id="p", visual_id="v", operation="add"
            )
            assert estimate.estimated_query_cells == 2000
            assert estimate.estimated_render_units == 1000
        overlay = {
            "mark": "line",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "show_points": True,
        }
        assert (
            estimate_custom_visual(
                _spec(1000, [overlay]), page_id="p", visual_id="v", operation="add"
            ).estimated_render_units
            == 2000
        )
        overlay_bar = {
            "mark": "bar",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "show_points": True,
        }
        assert (
            estimate_custom_visual(
                _spec(1000, [overlay_bar]), page_id="p", visual_id="v", operation="add"
            ).estimated_render_units
            == 1000
        )

    def test_duplicate_roles_dedup_and_sorted_order(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        layers = [
            {"mark": "bar", "x_role": "y_axis", "y_role": "x_axis"},
            {"mark": "line", "x_role": "x_axis", "y_role": "color", "show_points": True},
        ]
        estimate = estimate_custom_visual(
            _spec(300, layers), page_id="p", visual_id="v", operation="update"
        )
        assert estimate.referenced_roles == ("color", "x_axis", "y_axis")
        assert estimate.estimated_query_cells == 300 * 3
        assert estimate.estimated_render_units == 300 * 3
        assert estimate.layer_count == 2

    def test_exact_threshold_policy_strictly_greater(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        at_budget = estimate_custom_visual(
            _spec(2500, [{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": True}]),
            page_id="p",
            visual_id="v",
            operation="add",
        )
        assert at_budget.estimated_render_units == 5000
        assert at_budget.level == "normal"
        assert at_budget.requires_user_confirmation is False
        over = estimate_custom_visual(
            _spec(2501, [{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": True}]),
            page_id="p",
            visual_id="v",
            operation="add",
        )
        assert over.estimated_render_units == 5002
        assert over.level == "high"
        assert over.requires_user_confirmation is True
        query_over = estimate_custom_visual(
            _spec(10001), page_id="p", visual_id="v", operation="add"
        )
        assert query_over.estimated_query_cells == 20002
        assert query_over.level == "high"

    def test_unicode_ids_roundtrip(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        estimate = estimate_custom_visual(
            _spec(10),
            page_id="página-ñ",
            visual_id="viz-日本語",
            operation="add",
        )
        assert estimate.page_id == "página-ñ"
        assert estimate.visual_id == "viz-日本語"
        assert estimate.to_dict()["page_id"] == "página-ñ"

    def test_custom_budgets_are_echoed_not_trusted_from_worker(
        self, cost_mode, oracle_patched_out
    ) -> None:
        cost_mode("rust")
        estimate = estimate_custom_visual(
            _spec(10),
            page_id="p",
            visual_id="v",
            operation="add",
            render_unit_budget=1,
            query_cell_budget=10**18,
        )
        assert estimate.render_unit_budget == 1
        assert estimate.query_cell_budget == 10**18
        assert estimate.level == "high"

    def test_bigint_budget_beyond_i64_fails_closed(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_custom_visual(
                _spec(10),
                page_id="p",
                visual_id="v",
                operation="add",
                query_cell_budget=2**63,
            )
        assert raised.value.code == "budget_out_of_range"

    def test_bool_budget_fails_closed(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_custom_visual(
                _spec(10),
                page_id="p",
                visual_id="v",
                operation="add",
                render_unit_budget=True,
            )


class TestNativeEstimatePresentationOperations:
    def test_page_visuals_order_removals_and_totals(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        page = PagePresentation(
            page_id="page-a",
            name="A",
            visuals=(
                _custom_visual("viz-low", spec=_spec_dict(100)),
                _custom_visual("viz-high", spec=_spec_dict(50_000)),
            ),
        )
        operations = [
            add_page(page),
            add_visual("page-b", _custom_visual("viz-c", spec=_spec_dict(
                10, [{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": True}]
            ))),
            remove_visual("page-a", "viz-low"),
            add_visual("page-c", _plain_visual()),
        ]
        report = estimate_presentation_operations(operations)
        data = report.to_dict()
        assert isinstance(data["visuals"], list)
        assert isinstance(data["totals"], dict)
        assert isinstance(data["warnings"], list)
        assert [visual["visual_id"] for visual in data["visuals"]] == [
            "viz-low",
            "viz-high",
            "viz-c",
        ]
        assert data["visuals"][0]["operation"] == "add"
        assert data["visuals"][2]["operation"] == "add"
        assert data["totals"]["custom_visual_count"] == 3
        assert data["totals"]["estimated_query_cells"] == 100_200 + 20
        assert data["totals"]["estimated_render_units"] == 50_100 + 20
        assert data["level"] == "high"
        assert data["requires_user_confirmation"] is True
        assert SOURCE_SCAN_COST_WARNING in data["warnings"]
        json.dumps(data, allow_nan=False)

    def test_empty_and_generator_operations(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        empty = estimate_presentation_operations([])
        assert empty.to_dict()["visuals"] == []
        assert empty.to_dict()["warnings"] == []
        generated = estimate_presentation_operations(
            add_visual("p", _custom_visual(spec=_spec_dict(50))) for _ in range(2)
        )
        assert len(generated.estimates) == 2

    def test_smuggled_spec_on_ordinary_intent_excluded(self, cost_mode, oracle_patched_out) -> None:
        cost_mode("rust")
        smuggled = _custom_visual(
            "bar-smuggled", spec=_spec_dict(50_000), intent=VisualIntentKind.BAR
        )
        report = estimate_presentation_operations([add_visual("p", smuggled)])
        assert report.to_dict()["visuals"] == []

    def test_ops_budget_is_bounded(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        operations = [add_visual("p", _custom_visual(spec=_spec_dict(10)))] * 5
        monkeypatch.setattr(cost_module, "_MAX_COST_OPERATIONS", 4)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations(operations)
        assert raised.value.code == "operations"


def _forge(monkeypatch, payload: dict) -> None:
    encoded = json.dumps({"protocol": rust_engine.PROTOCOL, **payload}).encode()

    def fake_invoke(binary, request):
        return encoded

    monkeypatch.setattr(rust_engine, "_invoke", fake_invoke)


def _valid_report_payload() -> dict:
    estimate = {
        "page_id": "p",
        "visual_id": "v",
        "operation": "add",
        "max_data_points": 10,
        "layer_count": 1,
        "referenced_roles": ["x_axis", "y_axis"],
        "estimated_query_cells": 20,
        "estimated_render_units": 10,
        "render_unit_budget": 5000,
        "query_cell_budget": 20000,
        "level": "normal",
        "requires_user_confirmation": False,
    }
    return {
        "status": "ok",
        "report": {
            "basis": "declared_output_cardinality",
            "level": "normal",
            "requires_user_confirmation": False,
            "budgets": {"render_units": 5000, "query_cells": 20000},
            "totals": {
                "custom_visual_count": 1,
                "estimated_query_cells": 20,
                "estimated_render_units": 10,
            },
            "visuals": [estimate],
            "warnings": [SOURCE_SCAN_COST_WARNING],
        },
    }


class TestForgedWorkerResponses:
    def _operations(self):
        return [add_visual("p", _custom_visual("v", spec=_spec_dict(10)))]

    def test_valid_forged_response_is_accepted(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        _forge(monkeypatch, _valid_report_payload())
        report = estimate_presentation_operations(self._operations())
        assert sum(estimate.estimated_query_cells for estimate in report.estimates) == 20

    def test_underreported_cost_is_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["estimated_query_cells"] = 1
        payload["report"]["totals"]["estimated_query_cells"] = 1
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_inflated_budget_hiding_high_cost_is_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["render_unit_budget"] = 10**9
        payload["report"]["budgets"]["render_units"] = 10**9
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_forged_normal_status_on_high_cost_is_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["max_data_points"] = 50_000
        payload["report"]["visuals"][0]["estimated_query_cells"] = 100_000
        payload["report"]["visuals"][0]["estimated_render_units"] = 50_000
        payload["report"]["totals"]["estimated_query_cells"] = 100_000
        payload["report"]["totals"]["estimated_render_units"] = 50_000
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_wrong_typed_fields_are_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["estimated_query_cells"] = 20.0
        payload["report"]["totals"]["estimated_query_cells"] = 20
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_unknown_and_missing_keys_are_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["extra"] = 1
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())
        payload = _valid_report_payload()
        del payload["report"]["totals"]
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_altered_identity_is_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"][0]["visual_id"] = "other"
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_missing_visual_entry_is_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        payload = _valid_report_payload()
        payload["report"]["visuals"] = []
        payload["report"]["totals"]["custom_visual_count"] = 0
        payload["report"]["warnings"] = []
        _forge(monkeypatch, payload)
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())

    def test_duplicate_json_keys_and_nonfinite_numbers_rejected(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")

        def forge_raw(raw: str) -> None:
            encoded = (raw % rust_engine.PROTOCOL).encode()

            def fake_invoke(binary, request):
                return encoded

            monkeypatch.setattr(rust_engine, "_invoke", fake_invoke)

        forge_raw(
            '{"protocol": "%s", "status": "ok", "report": {"basis": "x", "basis": "y"}}'
        )
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())
        forge_raw('{"protocol": "%s", "status": "ok", "report": {"basis": NaN}}')
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations(self._operations())


class TestModesAndFailClosed:
    def test_default_mode_keeps_python(self, monkeypatch) -> None:
        monkeypatch.delenv(COST_MODE_ENV, raising=False)
        assert cost_module.configured_cost_mode() == "python"
        report = estimate_presentation_operations([add_visual("p", _custom_visual(spec=_spec_dict(10)))])
        assert len(report.estimates) == 1

    def test_invalid_mode_fails_closed(self, monkeypatch) -> None:
        monkeypatch.setenv(COST_MODE_ENV, "turbo")
        with pytest.raises(SemanticAuthoringEngineError):
            estimate_presentation_operations([])

    def test_rust_mode_requires_binary(self, monkeypatch) -> None:
        monkeypatch.setenv(COST_MODE_ENV, "rust")
        monkeypatch.delenv(cost_module.COST_BINARY_ENV, raising=False)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([])
        assert raised.value.code == "cost_binary_not_configured"

    def test_engine_failure_propagates_without_fallback(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")

        def failing_invoke(binary, request):
            raise SemanticAuthoringEngineError("exit_status")

        monkeypatch.setattr(rust_engine, "_invoke", failing_invoke)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([])
        assert raised.value.code == "exit_status"

    def test_shadow_returns_oracle_and_logs_status(
        self, cost_mode, monkeypatch, caplog
    ) -> None:
        cost_mode("shadow")
        with caplog.at_level("INFO", logger="core.authoring.rust_engine"):
            report = estimate_presentation_operations(
                [add_visual("p", _custom_visual(spec=_spec_dict(10)))]
            )
        assert len(report.estimates) == 1
        records = [
            record
            for record in caplog.records
            if record.getMessage() == "semantic_authoring_shadow"
        ]
        assert records
        assert all("semantic_authoring_shadow" in record.__dict__ for record in records)

    def test_semantic_authoring_rust_mode_alone_does_not_switch_cost(
        self, monkeypatch, native_binary
    ) -> None:
        monkeypatch.setenv(rust_engine.MODE_ENV, "rust")
        monkeypatch.setenv(rust_engine.BINARY_ENV, str(native_binary))
        monkeypatch.delenv(COST_MODE_ENV, raising=False)
        monkeypatch.delenv(cost_module.COST_BINARY_ENV, raising=False)
        report = estimate_presentation_operations([add_visual("p", _custom_visual(spec=_spec_dict(10)))])
        assert len(report.estimates) == 1

    def test_concurrent_native_calls(self, cost_mode) -> None:
        cost_mode("rust")
        operations = [add_visual("p", _custom_visual(spec=_spec_dict(10)))]
        results: list = []
        errors: list = []

        def worker() -> None:
            try:
                results.append(estimate_presentation_operations(operations))
            except Exception as exc:
                errors.append(exc)

        threads = [threading.Thread(target=worker) for _ in range(3)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        assert not errors
        assert all(
            report.to_dict()["totals"]["estimated_query_cells"] == 20 for report in results
        )

    def test_public_callers_consume_same_contract(self, cost_mode) -> None:
        cost_mode("rust")
        operations: list[PresentationOperation] = [
            update_visual("p", _custom_visual("v", spec=_spec_dict(100)))
        ]
        report = estimate_presentation_operations(operations)
        data = report.to_dict()
        assert isinstance(data["visuals"], list)
        assert data["visuals"][0]["operation"] == "update"
        assert data["budgets"] == {"render_units": 5000, "query_cells": 20000}


@pytest.mark.parametrize("mutation", ["count_bool", "total_float", "budget_float", "confirmation_int"])
def test_report_rejects_equal_but_wrong_typed_metadata(cost_mode, monkeypatch, mutation):
    cost_mode("rust")
    payload = _valid_report_payload()
    report = payload["report"]
    if mutation == "count_bool":
        report["totals"]["custom_visual_count"] = True
    elif mutation == "total_float":
        report["totals"]["estimated_query_cells"] = 20.0
    elif mutation == "budget_float":
        report["budgets"]["render_units"] = 5000.0
    else:
        report["requires_user_confirmation"] = 0
    _forge(monkeypatch, payload)
    with pytest.raises(SemanticAuthoringEngineError):
        estimate_presentation_operations([add_visual("p", _custom_visual("v", _spec_dict(10)))])


def test_native_bounds_generator_consumption_before_materialization(cost_mode, monkeypatch):
    cost_mode("rust")
    monkeypatch.setattr(cost_module, "_MAX_COST_OPERATIONS", 2)
    consumed = []

    def operations():
        for i in range(4):
            consumed.append(i)
            if i == 3:
                raise AssertionError("Generator consumed past the admission bound.")
            yield remove_visual("p", "v")

    with pytest.raises(SemanticAuthoringEngineError) as caught:
        estimate_presentation_operations(operations())
    assert caught.value.code == "operations"
    assert consumed == [0, 1, 2]


@pytest.mark.parametrize("mode", ["python", "shadow"])
def test_python_authority_preserves_lazy_input_and_native_bound_independence(cost_mode, monkeypatch, mode):
    cost_mode(mode)
    monkeypatch.setattr(cost_module, "_MAX_COST_OPERATIONS", 1)
    consumed = []
    original = cost_module._python_estimate_custom_visual

    def estimate(*args, **kwargs):
        assert consumed == [0]
        return original(*args, **kwargs)

    def operations():
        consumed.append(0)
        yield add_visual("p", _custom_visual("v", _spec_dict(10)))
        consumed.append(1)
        yield remove_visual("p", "v")

    monkeypatch.setattr(cost_module, "_python_estimate_custom_visual", estimate)
    result = estimate_presentation_operations(operations())
    assert consumed == [0, 1]
    assert len(result.estimates) == 1


def _forbid_encoding(monkeypatch):
    def boom(self):
        raise AssertionError("to_dict must not run when preflight rejects")

    monkeypatch.setattr(VisualPresentation, "to_dict", boom)
    monkeypatch.setattr(PagePresentation, "to_dict", boom)

    def no_worker(binary, request):
        raise AssertionError("worker must not be spawned when preflight rejects")

    monkeypatch.setattr(rust_engine, "_invoke", no_worker)


class TestCostPreflight:
    def test_deep_properties_rejected_before_encoding_and_worker(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        nested: dict = {"leaf": 1}
        for _ in range(300):
            nested = {"child": nested}
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["deep"] = nested
        _forbid_encoding(monkeypatch)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "depth"

    def test_cyclic_properties_rejected_in_rust_mode_only(
        self, cost_mode, monkeypatch
    ) -> None:
        cycle: dict = {}
        cycle["self"] = cycle
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["c"] = cycle
        _forbid_encoding(monkeypatch)
        cost_mode("rust")
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "cycle"
        cost_mode("python")
        report = estimate_presentation_operations([add_visual("p", visual)])
        assert len(report.estimates) == 1

    def test_huge_int_rejected_before_encoding_and_worker(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["big"] = 2**63
        _forbid_encoding(monkeypatch)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "int_bits"

    def test_long_scalar_rejected_before_encoding_and_worker(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        monkeypatch.setattr(cost_module, "_MAX_COST_SCALAR_BYTES", 64)
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["text"] = "x" * 100
        _forbid_encoding(monkeypatch)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "scalar_bytes"

    def test_oversized_single_nested_page_rejected_vs_operation_count(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        monkeypatch.setattr(cost_module, "_MAX_COST_VISUALS", 2)
        page = PagePresentation(
            page_id="p",
            name="P",
            visuals=tuple(
                _custom_visual(f"v{i}", spec=_spec_dict(10)) for i in range(3)
            ),
        )
        _forbid_encoding(monkeypatch)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_page(page)])
        assert raised.value.code == "visuals"

    def test_unsupported_property_value_rejected(self, cost_mode, monkeypatch) -> None:
        cost_mode("rust")
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["blob"] = b"bytes"
        _forbid_encoding(monkeypatch)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "unsupported_input"


class TestStaleCostMutation:
    def test_spec_mutation_during_request_cannot_produce_accepted_stale_cost(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        encoded = json.dumps(
            {"protocol": rust_engine.PROTOCOL, **_valid_report_payload()}
        ).encode()

        def fake_invoke(binary, request):
            visual.properties["custom_visual_spec"]["max_data_points"] = 10
            return encoded

        visual = _custom_visual("v", spec=_spec_dict(50_000))
        monkeypatch.setattr(rust_engine, "_invoke", fake_invoke)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations([add_visual("p", visual)])
        assert raised.value.code == "unverified_cost_response"

    def test_rust_report_matches_python_exactly_for_mixed_operations(
        self, cost_mode
    ) -> None:
        page = PagePresentation(
            page_id="page-a",
            name="A",
            visuals=(
                _custom_visual("viz-low", spec=_spec_dict(100)),
                _plain_visual("plain"),
            ),
        )
        operations = [
            add_page(page),
            add_visual(
                "page-b",
                _custom_visual(
                    "viz-high",
                    spec=_spec_dict(
                        50_000,
                        [
                            {
                                "mark": "line",
                                "x_role": "x_axis",
                                "y_role": "color",
                                "show_points": True,
                            }
                        ],
                    ),
                ),
            ),
            remove_visual("page-a", "viz-low"),
            add_visual("page-c", _plain_visual("other")),
        ]
        expected = cost_module._python_estimate_presentation_operations(
            operations, render_unit_budget=5000, query_cell_budget=20000
        )
        cost_mode("rust")
        report = estimate_presentation_operations(operations)
        assert report.to_dict() == expected.to_dict()


class TestShadowAdmissionAndIpc:
    def test_shadow_native_admission_failure_reports_bounded_status(
        self, cost_mode, monkeypatch, caplog
    ) -> None:
        cost_mode("shadow")
        visual = _custom_visual(spec=_spec_dict(10))
        visual.properties["big"] = 2**63
        with caplog.at_level("INFO", logger="core.authoring.rust_engine"):
            report = estimate_presentation_operations([add_visual("p", visual)])
        assert len(report.estimates) == 1
        records = [
            record
            for record in caplog.records
            if record.getMessage() == "semantic_authoring_shadow"
        ]
        assert records
        detail = records[0].__dict__["semantic_authoring_shadow"]
        assert detail["outcome"] == "engine_error"
        assert detail["code"] == "int_bits"

    def test_output_limit_kills_worker_and_cleans_up_ipc(
        self, cost_mode, monkeypatch
    ) -> None:
        cost_mode("rust")
        monkeypatch.setattr(rust_engine, "MAX_OUTPUT_BYTES", 64)
        with pytest.raises(SemanticAuthoringEngineError) as raised:
            estimate_presentation_operations(
                [add_visual("p", _custom_visual(spec=_spec_dict(10)))]
            )
        assert raised.value.code == "output_limit"


def test_mutation_from_low_to_high_cost_rejects_stale_normal_report(cost_mode, monkeypatch):
    cost_mode("rust")
    visual = _custom_visual("v", _spec_dict(10))
    response = json.dumps({"protocol": rust_engine.PROTOCOL, **_valid_report_payload()}).encode()

    def mutate(binary, request):
        visual.properties["custom_visual_spec"]["max_data_points"] = 50_000
        return response

    monkeypatch.setattr(rust_engine, "_invoke", mutate)
    with pytest.raises(SemanticAuthoringEngineError) as caught:
        estimate_presentation_operations([add_visual("p", visual)])
    assert caught.value.code == "unverified_cost_response"


def test_preflight_counts_property_key_bytes_before_encoding(cost_mode, monkeypatch):
    cost_mode("rust")
    monkeypatch.setattr(cost_module, "_MAX_COST_SCALAR_BYTES", 1024)
    visual = _custom_visual("v", _spec_dict(10))
    visual.properties["x" * 1024] = None
    _forbid_encoding(monkeypatch)
    with pytest.raises(SemanticAuthoringEngineError) as caught:
        estimate_presentation_operations([add_visual("p", visual)])
    assert caught.value.code == "scalar_bytes"


def test_preflight_does_not_copy_wide_containers_before_node_budget(cost_mode, monkeypatch):
    cost_mode("rust")
    monkeypatch.setattr(cost_module, "_MAX_COST_NODES", 100)

    class WideList(list):
        def __iter__(self):
            for i in range(1000):
                if i == 200:
                    raise AssertionError("Wide container expanded before checking the node budget.")
                yield None

    visual = _custom_visual("v", _spec_dict(10))
    visual.properties["wide"] = WideList()
    _forbid_encoding(monkeypatch)
    with pytest.raises(SemanticAuthoringEngineError) as caught:
        estimate_presentation_operations([add_visual("p", visual)])
    assert caught.value.code == "nodes"


def test_single_estimate_bounds_identifier_bytes_before_spec_encoding(cost_mode, monkeypatch):
    cost_mode("rust")
    monkeypatch.setattr(cost_module, "_MAX_COST_SCALAR_BYTES", 1024)
    monkeypatch.setattr(CustomVisualSpec, "to_dict", lambda self: pytest.fail("Encoded before admission."))
    with pytest.raises(SemanticAuthoringEngineError) as caught:
        estimate_custom_visual(_spec(10), page_id="x" * 1024, visual_id="v", operation="add")
    assert caught.value.code == "scalar_bytes"
