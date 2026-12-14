from __future__ import annotations

import json
import logging
import os
import shutil
import threading
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.agent_tools.toolkit import AgentToolkit
from core.authoring import rust_engine
from core.authoring.diff import diff, preview
from core.authoring.interaction_operations import (
    InteractionOperation,
    add_global_filter,
    materialize_interactions,
    remove_global_filter,
    update_global_filter,
    update_page_interactions,
)
from core.authoring.operations import Operation, materialize
from core.authoring.presentation_operations import (
    PresentationOperation,
    add_page,
    add_visual,
    materialize_presentation,
    remove_page,
    remove_visual,
    update_page,
    update_visual,
)
from core.authoring.rust_engine import SemanticAuthoringEngineError
from core.authoring.versioning import apply_ops, init_document
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.coherence import validate_cross_ir_coherence
from core.contracts.interaction_ir import (
    CrossFilterRule,
    DrillSpec,
    FilterCondition,
    FilterOperator,
    InteractionIR,
    NavigationAction,
    NavigationKind,
    PageInteractionSpec,
    SelectionContract,
    TooltipSpec,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
    _scan_property_value,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
EXE = ".exe" if os.name == "nt" else ""
BLOCKED = "report filter has no exact query translation"
SPEC = {
    "schema_version": "1.0.0",
    "max_data_points": 500,
    "layers": [{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "color": "#00AAFF", "show_points": True}],
}


@pytest.fixture(scope="module")
def native_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-semantic-authoring")
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring and set DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY.")
    return path.resolve()


@pytest.fixture(scope="module")
def fixture_binary(native_binary) -> Path:
    path = native_binary.parent / "examples" / f"authoring_fixture{EXE}"
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring with --all-targets to exercise forged responses.")
    return path


@pytest.fixture()
def engine(monkeypatch, native_binary):
    def use(mode: str, binary: Path | None = native_binary) -> None:
        monkeypatch.setenv(rust_engine.MODE_ENV, mode)
        if binary is None:
            monkeypatch.delenv(rust_engine.BINARY_ENV, raising=False)
        else:
            monkeypatch.setenv(rust_engine.BINARY_ENV, str(binary))

    return use


@pytest.fixture()
def forged(engine, fixture_binary, tmp_path):
    def use(behavior: str, mode: str = "rust") -> None:
        target = tmp_path / f"{behavior}{EXE}"
        shutil.copy2(fixture_binary, target)
        engine(mode, target)

    return use


@pytest.fixture()
def shadow_log(caplog):
    caplog.set_level(logging.INFO, logger="core.authoring.rust_engine")

    def records() -> list[dict[str, object]]:
        return [record.semantic_authoring_shadow for record in caplog.records
                if hasattr(record, "semantic_authoring_shadow")]

    return records


def ref(entity: str, name: str) -> Expression:
    return Expression(kind="field_ref", entity=entity, name=name)


def semantic_model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="synthetic",
        entities=[Entity("orders", [Field("Region"), Field("Sales")]), Entity("returns", [Field("Region")])],
        metrics=[Metric("Total", Expression(kind="agg", name="sum", children=(ref("orders", "Sales"),)))],
        parameters=[Parameter("Threshold", DataType.DECIMAL, default_value=1.5)],
    )


def binding(binding_id: str, field_name: str, role: FieldRole, **extra) -> DataBinding:
    return DataBinding(binding_id, field_name, role, **extra)


def visuals() -> tuple[VisualPresentation, ...]:
    return (
        VisualPresentation(
            "v1", VisualIntentKind.BAR, title="Sales by region",
            geometry=VisualGeometry(x=1, y=2.5, width=400, height=300.0, z_index=2),
            bindings=(binding("b1", "Region", FieldRole.X_AXIS),
                      binding("b2", "Total", FieldRole.Y_AXIS, format_string="#,0.00", aggregation="sum")),
            properties={"editor_show_title": True, "threshold": 1, "ratio": 1.0},
        ),
        VisualPresentation(
            "v2", VisualIntentKind.TABLE, is_visible=False,
            bindings=(binding("b3", "orders.Region", FieldRole.ROW),),
            properties={"query_unavailable_reason": BLOCKED},
        ),
        VisualPresentation(
            "cv", VisualIntentKind.CUSTOM_VISUAL,
            bindings=(binding("b4", "Region", FieldRole.X_AXIS), binding("b5", "Total", FieldRole.Y_AXIS)),
            properties={"custom_visual_spec": SPEC},
        ),
    )


def presentation_ir() -> PresentationIR:
    return PresentationIR(
        doc_id="doc",
        pages=(
            PagePresentation("p1", "Overview", visuals=visuals()),
            PagePresentation("p2", "Detail", is_hidden=True,
                             visuals=(VisualPresentation("v3", VisualIntentKind.KPI_CARD),)),
        ),
    )


def global_filter(filter_id: str = "g1", values: tuple = (1, 1.0, True, "x", None)) -> FilterCondition:
    return FilterCondition(filter_id, "Global", "returns.Region", FilterOperator.IN, values,
                           target_visual_ids=("v1", "v3"))


def overview_interactions(**changes) -> PageInteractionSpec:
    page = PageInteractionSpec(
        page_id="p1",
        selections=(SelectionContract("s1", "v1", "Region", selected_values=(1, 1.0, False)),),
        filters=(FilterCondition("f1", "Region", "orders.Region", FilterOperator.EQUALS, ("West",),
                                 target_visual_ids=("v1", "v2")),),
        cross_filters=(CrossFilterRule("c1", "v1", ("v2", "cv")),),
        drills=(DrillSpec("d1", "v1", ("Region",), drill_through_page_id="p2"),),
        tooltips=(TooltipSpec("t1", "v1", fields=("Total",), target_page_id="p2"),),
        navigations=(NavigationAction("n1", "v1", NavigationKind.PAGE_NAV, target_page_id="p2",
                                      parameters={"keep": 1}),),
    )
    return replace(page, **changes)


def interaction_ir() -> InteractionIR:
    return InteractionIR(doc_id="doc", global_filters=(global_filter(),), pages=(overview_interactions(),))


def canonical(value: Any) -> Any:
    if value is None:
        return None
    if hasattr(value, "changes"):
        return [(change.target, change.name, change.kind) for change in value.changes]
    if hasattr(value, "head"):
        head = value.head
        return [head.number, head.model.to_dict(), head.presentation.to_dict(), head.interaction.to_dict()]
    return json.dumps(value.to_dict(), sort_keys=True)


def outcome(call) -> tuple[str, Any]:
    try:
        value = call()
    except SemanticAuthoringEngineError:
        raise
    except TypeError as exc:
        return "TypeError", str(exc)
    except ValueError as exc:
        return "ValueError", str(exc)
    return "ok", canonical(value)


def modes(engine, call, selected=("python", "rust")) -> dict[str, tuple[str, Any]]:
    results = {}
    for mode in selected:
        engine(mode)
        results[mode] = outcome(call)
    return results


def assert_parity(engine, call) -> tuple[str, Any]:
    results = modes(engine, call)
    assert results["rust"] == results["python"], results
    return results["python"]


def presentation_cases() -> list[tuple[str, list[PresentationOperation]]]:
    v1, v2, cv = visuals()
    return [
        ("replace-blocked-visual-keeps-reason", [update_visual("p1", replace(v2, title="Renamed", properties={}))]),
        ("replace-page-keeps-nested-query-reason", [update_page(PagePresentation("p1", "Renamed",
                                                                               visuals=(cv, replace(v2, properties={}), v1)))]),
        ("remove-readd-moves-to-end", [remove_visual("p1", "v1"), add_visual("p1", v1)]),
        ("add-page", [add_page(PagePresentation("p3", "Extra", width=1024, height=768.5))]),
        ("duplicate-visual", [add_visual("p1", v1)]),
        ("late-failure-is-atomic", [remove_visual("p1", "v1"), remove_visual("p1", "v1")]),
    ]


@pytest.mark.parametrize("label,ops", presentation_cases(), ids=lambda value: value if isinstance(value, str) else "")
def test_presentation_materialization_matches_python_oracle_in_every_mode(engine, label, ops):
    base = presentation_ir()
    snapshot = base.to_dict()
    result = assert_parity(engine, lambda: materialize_presentation(base, ops))
    assert base.to_dict() == snapshot
    if result[0] == "ok":
        blocked = [visual for page in json.loads(result[1])["pages"] for visual in page["visuals"]
                   if visual["visual_id"] == "v2"]
        assert all(visual["properties"]["query_unavailable_reason"] == BLOCKED for visual in blocked)


@pytest.mark.parametrize("mode", ["python", "rust"])
@pytest.mark.parametrize("replace_page", [False, True])
def test_replaced_query_guard_remains_nonexecutable_after_reload(engine, mode, replace_page):
    engine(mode)
    replacement = replace(visuals()[1], is_visible=True, properties={"edited": True})
    operation = (
        update_page(PagePresentation("p1", "Edited", visuals=(replacement,)))
        if replace_page else update_visual("p1", replacement)
    )
    updated = materialize_presentation(presentation_ir(), [operation])
    loaded = PresentationIR.from_dict(json.loads(json.dumps(updated.to_dict())))
    plan = DataVIZRenderPlanCompiler().compile(semantic_model(), loaded)
    visual = next(item for item in plan.body["visuals"] if item["name"] == "v2")
    assert visual["query"] is None
    assert any(
        "source query has no exact translation" in item["reason"]
        for item in plan.body["metadata"]["diagnostics"]
    )
    assert replacement.properties == {"edited": True}


def interaction_cases() -> list[tuple[str, list[InteractionOperation]]]:
    return [
        ("update-global", [update_global_filter(global_filter(values=(2, 2.0, False)))]),
        ("remove-readd-global", [remove_global_filter("g1"), add_global_filter(global_filter())]),
        ("update-page", [update_page_interactions(overview_interactions(drills=()))]),
        ("missing-global", [update_global_filter(global_filter("g9"))]),
    ]


@pytest.mark.parametrize("label,ops", interaction_cases(), ids=lambda value: value if isinstance(value, str) else "")
def test_interaction_materialization_matches_python_oracle_in_every_mode(engine, label, ops):
    base = interaction_ir()
    snapshot = base.to_dict()
    assert_parity(engine, lambda: materialize_interactions(base, ops))
    assert base.to_dict() == snapshot


def with_page(presentation: PresentationIR, page_id: str, **changes) -> PresentationIR:
    return replace(presentation, pages=tuple(
        replace(page, **changes) if page.page_id == page_id else page for page in presentation.pages
    ))


def with_custom_spec(spec: object, intent: VisualIntentKind = VisualIntentKind.CUSTOM_VISUAL) -> PresentationIR:
    v1, v2, cv = visuals()
    custom = replace(cv, intent=intent, properties={"custom_visual_spec": spec})
    return with_page(presentation_ir(), "p1", visuals=(v1, v2, custom))


def coherence_cases():
    model, presentation, interaction = semantic_model(), presentation_ir(), interaction_ir()
    v1, v2, cv = visuals()
    drill = overview_interactions().drills[0]
    spec = dict(SPEC)

    def drill_through(value):
        return replace(interaction, pages=(overview_interactions(drills=(replace(drill, drill_through_page_id=value),)),))

    return [
        ("coherent", model, presentation, interaction),
        ("deleted-drill-through-page", model, replace(presentation, pages=presentation.pages[:1]), interaction),
        ("deleted-cross-filter-target", model, with_page(presentation, "p1", visuals=(v1, cv)), interaction),
        ("doc-id-mismatch", model, replace(presentation, doc_id="other"), interaction),
        ("deleted-semantic-field", replace(model, entities=[Entity("orders", [Field("Sales")])]), presentation, interaction),
        ("drill-through-zero-is-falsy", model, presentation, drill_through(0)),
        ("drill-through-unhashable", model, presentation, drill_through([1])),
        ("custom-spec-non-int-points", model, with_custom_spec({**spec, "max_data_points": 5.0}), None),
        ("custom-spec-unknown-layer-key", model,
         with_custom_spec({**spec, "layers": [{**spec["layers"][0], "html": "<b>x</b>"}]}), None),
        ("custom-spec-missing-role-binding", model, with_custom_spec(
            {**spec, "layers": [{"mark": "bar", "x_role": "x_axis", "y_role": "size"}]}), None),
    ]


@pytest.mark.parametrize("label,model,presentation,interaction", coherence_cases(),
                         ids=lambda value: value if isinstance(value, str) else "")
def test_cross_ir_coherence_matches_python_oracle_in_every_mode(engine, label, model, presentation, interaction):
    result = assert_parity(engine, lambda: validate_cross_ir_coherence(model, presentation, interaction))
    if label in {"coherent", "ambiguous-unqualified-field-accepted", "drill-through-zero-is-falsy",
                 "missing-doc-id-is-lenient", "tooltip-target-empty"}:
        assert result == ("ok", None)
    if label == "drill-through-unhashable":
        assert result[0] == "TypeError"


def three_ir_document():
    return init_document(semantic_model(), doc_id="doc", presentation=presentation_ir(),
                         interaction=interaction_ir())


def test_versioned_three_ir_batches_match_python_and_round_trip_exact_state(engine):
    v1, v2, cv = visuals()
    edited = replace(v1, geometry=VisualGeometry(x=5, y=6.25), properties={"threshold": 2, "ratio": 2.0, "flag": True})
    result = assert_parity(engine, lambda: apply_ops(
        three_ir_document(),
        [Operation("update", "metric", "Total", replace(semantic_model().metrics[0], format_string="0.0"))],
        presentation_ops=[update_visual("p1", edited)],
        interaction_ops=[update_global_filter(global_filter(values=(0, 0.0, False, "")))],
    ))
    number, _, presentation, interaction = result[1]
    assert number == 2
    first = presentation["pages"][0]["visuals"][0]
    assert first["geometry"]["x"] == 5 and type(first["geometry"]["x"]) is int
    assert first["properties"] == {"threshold": 2, "ratio": 2.0, "flag": True}
    assert [type(value) for value in first["properties"].values()] == [int, float, bool]
    assert presentation["pages"][0]["visuals"][2]["properties"]["custom_visual_spec"] == SPEC
    assert [type(value) for value in interaction["global_filters"][0]["values"]] == [int, float, bool, str]
    engine("rust")
    native = apply_ops(three_ir_document(), [], presentation_ops=[update_visual("p1", edited)])
    assert native.head.presentation is not None
    assert native.head.presentation.pages[0].visuals[0] is edited


def test_rejected_final_snapshot_leaves_source_and_document_head_unchanged(engine):
    for mode in ("rust", "shadow"):
        engine(mode)
        document = three_ir_document()
        head = canonical(document)
        with pytest.raises(ValueError, match="drill_through_page_id 'p2'"):
            apply_ops(document, [], presentation_ops=[remove_page("p2")])
        with pytest.raises(ValueError, match="references nonexistent semantic field or metric 'Region'"):
            apply_ops(document, [Operation("update", "entity", "orders", Entity("orders", [Field("Sales")])),
                                 Operation("remove", "entity", "returns")])
        with pytest.raises(ValueError, match="cannot remove visual 'v1' on page 'p1': not found"):
            apply_ops(document, [], presentation_ops=[remove_visual("p1", "v1"), remove_visual("p1", "v1")])
        assert len(document.versions) == 1 and canonical(document) == head


def test_toolkit_preview_and_validation_match_across_modes(engine):
    metric = replace(semantic_model().metrics[0], description="authored")

    def toolkit_call():
        toolkit = AgentToolkit(document=three_ir_document(), tenant_id="tenant-a")
        ops = [Operation("update", "metric", "Total", metric), Operation("remove", "parameter", "Threshold")]
        return toolkit.preview_operations(ops=ops), toolkit.validate_operations(ops=ops)

    observed = {}
    for mode in ("python", "rust", "shadow"):
        engine(mode)
        observed[mode] = json.dumps(toolkit_call(), sort_keys=True, default=str)
    assert observed["python"] == observed["rust"] == observed["shadow"]


@pytest.mark.parametrize("behavior,call,code", [
    ("okcoherence", "coherence", "unverified_response"),
    ("stalecount", "coherence", "unverified_response"),
    ("dupkey", "coherence", "duplicate_key"),
    ("nonfinite", "coherence", "nonfinite_number"),
    ("hugefloat", "coherence", "nonfinite_number"),
    ("dropvisual", "presentation", "unverified_response"),
    ("reorder", "presentation", "unverified_response"),
    ("intfloat", "presentation", "unverified_response"),
    ("eraseblock", "presentation", "unverified_response"),
    ("dropfilter", "interaction", "unverified_response"),
    ("garbage", "presentation", "invalid_response"),
    ("exit", "interaction", "exit_status"),
])
def test_forged_or_stale_worker_responses_fail_closed(forged, behavior, call, code):
    forged(behavior)
    calls = {
        "coherence": lambda: validate_cross_ir_coherence(semantic_model(), presentation_ir(), interaction_ir()),
        "presentation": lambda: materialize_presentation(presentation_ir(), [update_visual("p1", visuals()[0])]),
        "interaction": lambda: materialize_interactions(interaction_ir(), [update_global_filter(global_filter())]),
    }
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        calls[call]()
    assert failure.value.code == code
    assert not isinstance(failure.value, (ValueError, TypeError))


def test_shadow_returns_python_authority_when_native_is_forged_or_missing(forged, engine, shadow_log):
    ops = [update_visual("p1", replace(visuals()[0], title="Shadowed"))]
    engine("python")
    expected = canonical(materialize_presentation(presentation_ir(), ops))
    forged("dropvisual", mode="shadow")
    assert canonical(materialize_presentation(presentation_ir(), ops)) == expected
    engine("shadow", None)
    assert canonical(materialize_presentation(presentation_ir(), ops)) == expected
    assert [(entry["outcome"], entry["code"]) for entry in shadow_log()] == [
        ("engine_error", "unverified_response"), ("engine_error", "binary_not_configured")]


def test_shadow_preserves_python_exception_identity_and_logs_bounded_status(forged, engine, shadow_log):
    def failing():
        return validate_cross_ir_coherence(semantic_model(), with_custom_spec({**SPEC, "max_data_points": 5.0}), None)

    engine("python")
    with pytest.raises(TypeError) as oracle:
        failing()
    engine("shadow")
    with pytest.raises(TypeError) as shadowed:
        failing()
    assert type(shadowed.value) is type(oracle.value) and str(shadowed.value) == str(oracle.value)
    assert not isinstance(shadowed.value, rust_engine.SemanticAuthoringTypeRejected)
    forged("garbage", mode="shadow")
    with pytest.raises(ValueError, match="cannot add visual 'v1' on page 'p1': already exists") as rejected:
        materialize_presentation(presentation_ir(), [add_visual("p1", visuals()[0])])
    assert type(rejected.value) is ValueError
    entries = shadow_log()
    assert [(entry["outcome"], entry["oracle"], entry["native"], entry["code"]) for entry in entries] == [
        ("match", "error", "rejected", "coherence_type"),
        ("engine_error", "error", "error", "invalid_response"),
    ]
    for entry in entries:
        assert set(entry) == {"operation", "outcome", "oracle", "native", "code", "items"}
        assert "v1" not in json.dumps(entry) and "Region" not in json.dumps(entry)


def test_concurrent_shadow_calls_keep_python_authority_and_environment(engine, shadow_log):
    engine("python")
    expected = canonical(apply_ops(three_ir_document(), [], presentation_ops=[update_visual("p1", replace(visuals()[0], title="T"))]))
    engine("shadow")
    environment = dict(os.environ)
    results: list[object] = []
    errors: list[BaseException] = []

    def work():
        try:
            results.append(canonical(apply_ops(three_ir_document(), [], presentation_ops=[update_visual("p1", replace(visuals()[0], title="T"))])))
        except BaseException as exc:
            errors.append(exc)

    threads = [threading.Thread(target=work) for _ in range(3)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(60)
    assert not errors and results == [expected] * 3
    assert dict(os.environ) == environment
    outcomes = {entry["outcome"] for entry in shadow_log()}
    assert outcomes <= {"match", "capacity"} and "match" in outcomes


def test_semantic_shadow_reports_the_intentional_bool_number_strictness(engine, shadow_log):
    one = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="m", entities=[Entity("t", [Field("x")])],
                        metrics=[Metric("M", Expression(kind="literal", value=1))])
    flag = replace(one, metrics=[Metric("M", Expression(kind="literal", value=True))])
    engine("shadow")
    assert diff(one, flag).is_empty
    assert preview(one, [Operation("update", "metric", "M", flag.metrics[0])]).is_empty
    assert materialize(one, []) == one
    assert [(entry["operation"], entry["outcome"]) for entry in shadow_log()] == [
        ("diff", "mismatch"), ("preview", "mismatch"), ("materialize", "match")]


def test_operation_caps_are_checked_before_request_encoding(engine, monkeypatch):
    engine("rust")
    monkeypatch.setattr(rust_engine, "_encode", lambda *_: pytest.fail("request encoded"))
    ops = [remove_visual("p1", f"v{index}") for index in range(rust_engine.MAX_OPERATIONS + 1)]
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        materialize_presentation(presentation_ir(), ops)
    assert failure.value.code == "operations"


def test_streaming_encoder_stops_at_the_input_cap(engine, monkeypatch):
    engine("rust")
    monkeypatch.setattr(rust_engine, "MAX_INPUT_BYTES", 256)
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        validate_cross_ir_coherence(semantic_model(), presentation_ir(), interaction_ir())
    assert failure.value.code == "input_limit"


SCANNED_VALUES = [
    "Sales by region",
    "select region from orders",
    "password = hunter2",
    "api-key: abc",
    "https://user:pw@example.invalid",
    "-----BEGIN RSA PRIVATE KEY-----",
    "\N{LATIN SMALL LETTER LONG S}elect a from b",
    "\N{LATIN SMALL LETTER DOTLESS I}nsert\N{NO-BREAK SPACE}into t",
    "p\N{CYRILLIC SMALL LETTER A}ssword=x",
    {"\N{LATIN SMALL LETTER LONG S}ecret": 1},
    {"to\N{KELVIN SIGN}en": 1},
    [{"nested": ["drop table ledger"]}],
]


@pytest.mark.parametrize("value", SCANNED_VALUES, ids=lambda value: str(len(json.dumps(value))))
def test_native_property_scanner_matches_python_carrier_policy(engine, value):
    try:
        _scan_property_value({"carrier": value}, "presentation metadata")
        expected = None
    except ValueError as exc:
        expected = str(exc)
    engine("rust")
    document = {"schema_version": "1.0.0", "metadata": {"carrier": value}}
    try:
        rust_engine._call({"operation": "materialize_presentation", "presentation": document, "ops": []},
                          frozenset({"presentation"}))
        observed = None
    except SemanticAuthoringEngineError as exc:
        observed = exc.code
    assert (expected is None) == (observed is None), (expected, observed)
    if expected is not None:
        assert observed == "invalid_presentation"


@pytest.mark.parametrize("behavior,code", [
    ("exit", "exit_status"), ("oversize", "output_limit"), ("sleep", "timeout"),
])
def test_shadow_survives_native_crash_overflow_and_timeout(forged, engine, monkeypatch, shadow_log, behavior, code):
    ops = [update_global_filter(global_filter(values=(3,)))]
    engine("python")
    expected = canonical(materialize_interactions(interaction_ir(), ops))
    monkeypatch.setattr(rust_engine, "TIMEOUT_SECONDS", 0.3)
    monkeypatch.setattr(rust_engine, "MAX_OUTPUT_BYTES", 1024)
    forged(behavior, mode="shadow")
    assert canonical(materialize_interactions(interaction_ir(), ops)) == expected
    assert [(entry["outcome"], entry["code"]) for entry in shadow_log()] == [("engine_error", code)]
