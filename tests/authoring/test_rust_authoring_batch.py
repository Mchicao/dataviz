from __future__ import annotations

import json
import logging
import math
import os
import shutil
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.mcp.adapter import MCPToolError
from apps.dataviz_service.tests.test_mcp_adapter import (
    ApplyingStore,
    _adapter,
    _parameter_op,
    _state,
)
from core.authoring import rust_engine
from core.authoring.batch import INTERACTION_REQUIRED, PRESENTATION_REQUIRED, AuthoringBatch
from core.authoring.interaction_operations import (
    add_global_filter,
    remove_global_filter,
    update_page_interactions,
)
from core.authoring.operations import Operation
from core.authoring.presentation_operations import (
    add_page,
    add_visual,
    remove_page,
    remove_visual,
    update_visual,
)
from core.authoring.rust_engine import SemanticAuthoringEngineError
from core.authoring.versioning import (
    AuthoringConflictError,
    Version,
    apply_ops,
    init_document,
    rollback,
)
from core.contracts.interaction_ir import (
    CrossFilterRule,
    DrillSpec,
    FilterCondition,
    FilterOperator,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
EXE = ".exe" if os.name == "nt" else ""
BLOCKED = "report filter has no exact query translation"
BIG = 2**70
MODES = ("python", "rust", "shadow")


@pytest.fixture(scope="module")
def native_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY")
    path = (
        Path(configured)
        if configured
        else workspace_binary("dataviz-semantic-authoring")
    )
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring and set DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY.")
    return path.resolve()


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
def forged(engine, native_binary, tmp_path):
    fixture = native_binary.parent / "examples" / f"authoring_fixture{EXE}"
    if not fixture.is_file():
        pytest.skip(
            "Build rust/semantic-authoring with --all-targets to exercise forged responses."
        )

    def use(behavior: str, mode: str = "rust") -> None:
        target = tmp_path / f"{behavior}{EXE}"
        shutil.copy2(fixture, target)
        engine(mode, target)

    return use


@pytest.fixture()
def invocations(monkeypatch) -> list[str]:
    calls: list[str] = []
    original = rust_engine._invoke

    def record(binary: Path, payload: bytes) -> bytes:
        calls.append(json.loads(payload)["operation"])
        return original(binary, payload)

    monkeypatch.setattr(rust_engine, "_invoke", record)
    return calls


@pytest.fixture()
def shadow_log(caplog):
    caplog.set_level(logging.INFO, logger="core.authoring.rust_engine")
    return lambda: [
        record.semantic_authoring_shadow
        for record in caplog.records
        if hasattr(record, "semantic_authoring_shadow")
    ]


def literal(value: Any) -> Expression:
    return Expression(kind="literal", value=value)


def semantic() -> SemanticModel:
    total = Expression(
        kind="agg",
        name="sum",
        children=(Expression(kind="field_ref", entity="orders", name="Sales"),),
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="batch",
        entities=[
            Entity("orders", [Field("Region"), Field("Sales")]),
            Entity("returns", [Field("Region")]),
        ],
        metrics=[
            Metric("Big", literal(BIG)),
            Metric("Flag", literal(True)),
            Metric("Total", total),
            Metric("Legacy", Expression(kind="opaque", name="dax", value="SUM('orders'[Sales])")),
        ],
    )


def chart() -> VisualPresentation:
    return VisualPresentation(
        "v1",
        VisualIntentKind.BAR,
        geometry=VisualGeometry(x=1, y=2.5),
        bindings=(
            DataBinding("b1", "Region", FieldRole.X_AXIS),
            DataBinding("b2", "Total", FieldRole.Y_AXIS),
        ),
        properties={"count": 1, "ratio": 1.0, "flag": True},
    )


def blocked() -> VisualPresentation:
    return VisualPresentation(
        "v2",
        VisualIntentKind.TABLE,
        bindings=(DataBinding("b3", "orders.Region", FieldRole.ROW),),
        properties={"query_unavailable_reason": BLOCKED},
    )


def overview(**changes) -> PageInteractionSpec:
    page = PageInteractionSpec(
        "p1",
        cross_filters=(CrossFilterRule("c1", "v1", ("v2",)),),
        drills=(DrillSpec("d1", "v1", ("Region",), drill_through_page_id="p2"),),
    )
    return replace(page, **changes)


def returns_filter(filter_id: str = "g1", field: str = "returns.Region") -> FilterCondition:
    return FilterCondition(filter_id, "Returns", field, FilterOperator.IN, (1, 1.0, True))


def document(*, three_ir: bool = True):
    if not three_ir:
        return init_document(semantic(), doc_id="doc")
    presentation = PresentationIR(
        doc_id="doc",
        pages=(
            PagePresentation("p1", "Overview", visuals=(chart(), blocked())),
            PagePresentation("p2", "Detail"),
        ),
    )
    interaction = InteractionIR(
        doc_id="doc", global_filters=(returns_filter(),), pages=(overview(),)
    )
    return init_document(
        semantic(), doc_id="doc", presentation=presentation, interaction=interaction
    )


def snapshot(doc) -> list[Any]:
    return [
        [
            version.number,
            version.parent,
            version.model.to_dict(),
            None if version.presentation is None else version.presentation.to_dict(),
            None if version.interaction is None else version.interaction.to_dict(),
        ]
        for version in doc.versions
    ]


def outcome(call) -> tuple[str, Any]:
    try:
        value = call()
    except SemanticAuthoringEngineError:
        raise
    except TypeError as exc:
        return "TypeError", str(exc)
    except ValueError as exc:
        return "ValueError", str(exc)
    return "ok", json.dumps(snapshot(value))


def every_mode(engine, call) -> tuple[str, Any]:
    results = {}
    for mode in ("python", "rust"):
        engine(mode)
        results[mode] = outcome(call)
    assert results["python"] == results["rust"], results
    return results["python"]


def mixed_ops() -> dict[str, Any]:
    return {
        "ops": [
            Operation(
                "update", "metric", "Total", replace(semantic().metrics[2], format_string="0.0")
            ),
            Operation("add", "metric", "Ratio", Metric("Ratio", literal(0.5))),
            Operation("remove", "metric", "Big"),
            Operation("add", "metric", "Big", Metric("Big", literal(BIG))),
        ],
        "presentation_ops": [
            update_visual("p1", replace(blocked(), title="Edited", properties={})),
            remove_visual("p1", "v1"),
            add_visual("p1", chart()),
            add_page(PagePresentation("p3", "Extra", width=1024, height=768.5)),
        ],
        "interaction_ops": [
            update_page_interactions(overview(drills=())),
            add_global_filter(returns_filter("g2", "orders.Region")),
            remove_global_filter("g1"),
            add_global_filter(returns_filter()),
        ],
    }


def test_mixed_three_ir_batch_matches_hand_expected_state_in_every_mode(engine):
    base = document()
    before = snapshot(base)
    kind, rendered = every_mode(engine, lambda: apply_ops(base, message="mixed", **mixed_ops()))
    assert kind == "ok" and snapshot(base) == before
    head = json.loads(rendered)[-1]
    assert head[:2] == [2, 1]
    metrics = head[2]["metrics"]
    assert [metric["name"] for metric in metrics] == ["Flag", "Total", "Legacy", "Ratio", "Big"]
    assert (
        metrics[-1]["expression"]["value"] == BIG
        and type(metrics[-1]["expression"]["value"]) is int
    )
    assert metrics[0]["expression"]["value"] is True and metrics[3]["expression"]["value"] == 0.5
    assert metrics[1]["format_string"] == "0.0"
    assert (metrics[2]["expression"]["kind"], metrics[2]["expression"]["value"]) == (
        "opaque",
        "SUM('orders'[Sales])",
    )
    pages = head[3]["pages"]
    assert [page["page_id"] for page in pages] == ["p1", "p2", "p3"]
    assert [visual["visual_id"] for visual in pages[0]["visuals"]] == ["v2", "v1"]
    assert pages[0]["visuals"][0]["properties"] == {"query_unavailable_reason": BLOCKED}
    assert pages[0]["visuals"][0]["title"] == "Edited"
    properties = pages[0]["visuals"][1]["properties"]
    assert [(key, type(value)) for key, value in properties.items()] == [
        ("count", int),
        ("ratio", float),
        ("flag", bool),
    ]
    geometry = pages[0]["visuals"][1]["geometry"]
    assert type(geometry["x"]) is int and type(geometry["y"]) is float
    assert pages[2]["height"] == 768.5 and type(pages[2]["width"]) is int
    interaction = head[4]
    assert [item["filter_id"] for item in interaction["global_filters"]] == ["g2", "g1"]
    assert [type(value) for value in interaction["global_filters"][1]["values"]] == [
        int,
        float,
        bool,
    ]
    assert interaction["pages"][0]["drills"] == []
    reloaded = PresentationIR.from_dict(json.loads(json.dumps(head[3])))
    assert reloaded.pages[0].visuals[0].properties == {"query_unavailable_reason": BLOCKED}


def test_transient_cross_ir_inconsistency_is_resolved_by_the_final_snapshot(engine):
    fixed = every_mode(
        engine,
        lambda: apply_ops(
            document(),
            [],
            presentation_ops=[remove_visual("p1", "v2")],
            interaction_ops=[update_page_interactions(overview(cross_filters=()))],
        ),
    )
    assert fixed[0] == "ok"
    base = document()
    before = snapshot(base)
    assert every_mode(
        engine, lambda: apply_ops(base, [], presentation_ops=[remove_visual("p1", "v2")])
    ) == (
        "ValueError",
        "Cross filter 'c1' references nonexistent target visual(s): ['v2'] on page 'p1'",
    )
    assert snapshot(base) == before


@pytest.mark.parametrize(
    "label,kwargs",
    [
        (
            "qualified-field-still-bound",
            {"ops": [Operation("update", "entity", "orders", Entity("orders", [Field("Sales")]))]},
        ),
        ("drill-through-page", {"ops": [], "presentation_ops": [remove_page("p2")]}),
        ("global-filter-field", {"ops": [Operation("remove", "entity", "returns")]}),
        (
            "opaque-body",
            {
                "ops": [
                    Operation(
                        "update",
                        "metric",
                        "Legacy",
                        Metric("Legacy", Expression(kind="opaque", name="dax", value="1")),
                    )
                ]
            },
        ),
        (
            "late-identity-failure",
            {
                "ops": [],
                "interaction_ops": [remove_global_filter("g1"), remove_global_filter("g1")],
            },
        ),
    ],
)
def test_referenced_or_guarded_changes_reject_atomically_without_a_new_version(
    engine, label, kwargs
):
    base = document()
    before = snapshot(base)
    kind, message = every_mode(engine, lambda: apply_ops(base, **kwargs))
    assert kind == "ValueError" and message
    assert snapshot(base) == before


def test_unqualified_same_name_field_stays_resolvable_through_the_other_entity(engine):
    ops = [Operation("update", "entity", "orders", Entity("orders", [Field("Sales")]))]
    presentation_ops = [
        update_visual(
            "p1", replace(blocked(), bindings=(DataBinding("b3", "Region", FieldRole.ROW),))
        )
    ]
    assert (
        every_mode(engine, lambda: apply_ops(document(), ops, presentation_ops=presentation_ops))[0]
        == "ok"
    )


@pytest.mark.parametrize("three_ir,group", [(False, None), (False, "nonempty"), (True, "nonempty")])
def test_optional_documents_distinguish_omitted_empty_and_nonempty_groups(engine, three_ir, group):
    def call(field: str, operation: Any):
        ops: Any = [operation] if group == "nonempty" else group
        if field == "presentation_ops":
            return lambda: apply_ops(document(three_ir=three_ir), [], presentation_ops=ops)
        return lambda: apply_ops(document(three_ir=three_ir), [], interaction_ops=ops)

    presentation = every_mode(
        engine, call("presentation_ops", add_page(PagePresentation("p9", "New")))
    )
    interaction = every_mode(engine, call("interaction_ops", remove_global_filter("g1")))
    if group == "nonempty" and not three_ir:
        assert presentation == ("ValueError", PRESENTATION_REQUIRED)
        assert interaction == ("ValueError", INTERACTION_REQUIRED)
    else:
        assert presentation[0] == interaction[0] == "ok"
    if group == "nonempty" and not three_ir:
        semantic_first = every_mode(
            engine,
            lambda: apply_ops(
                document(three_ir=False),
                [Operation("remove", "metric", "Nope")],
                presentation_ops=[add_page(PagePresentation("p9", "New"))],
            ),
        )
        assert semantic_first == ("ValueError", "cannot remove metric 'Nope': not found")


def test_noop_batch_still_appends_an_identical_version(engine):
    kind, rendered = every_mode(
        engine, lambda: apply_ops(document(), [], presentation_ops=[], interaction_ops=None)
    )
    versions = json.loads(rendered)
    assert kind == "ok" and [version[:2] for version in versions] == [[1, None], [2, 1]]
    assert versions[0][2:] == versions[1][2:]


@pytest.mark.parametrize(
    "mode,expected",
    [("python", []), ("rust", ["materialize_batch"]), ("shadow", ["materialize_batch"])],
)
def test_apply_ops_issues_at_most_one_native_batch_and_no_nested_shadow(
    engine,
    invocations,
    shadow_log,
    mode,
    expected,
):
    engine("python", None)
    base = document()
    rolled = apply_ops(base, [])
    if mode != "python":
        engine(mode)
    invocations.clear()
    result = apply_ops(base, **mixed_ops())
    assert invocations == expected
    assert result.head.number == 2
    entries = shadow_log()
    assert [(entry["operation"], entry["outcome"]) for entry in entries] == (
        [("materialize_batch", "match")] if mode == "shadow" else []
    )
    invocations.clear()
    rollback(rolled, 1)
    init_document(semantic(), doc_id="doc", presentation=base.head.presentation)
    assert invocations == ([] if mode == "python" else ["coherence", "coherence"])


def test_stale_base_and_rls_rejections_happen_before_the_native_worker(engine, invocations):
    engine("rust")
    base = document()
    invocations.clear()
    with pytest.raises(AuthoringConflictError):
        apply_ops(base, [], base_version=7)
    with pytest.raises(ValueError, match="dedicated security capability"):
        apply_ops(base, [Operation("remove", "rls_intent", "policy")], can_manage_rls=False)
    assert invocations == []


@pytest.mark.parametrize("method", ["preview_operations", "request_authoring_proposal"])
@pytest.mark.parametrize(
    "stale",
    [
        {"expected_base_version_id": "missing-version"},
        {"expected_base_version": 999},
        {"expected_base_checksum": "0" * 64},
    ],
)
def test_stale_adapter_request_rejects_before_candidate_computation(
    engine, invocations, method, stale
):
    engine("rust")
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    adapter.call("inspect_project", project_id="project-a")
    invocations.clear()
    with pytest.raises(MCPToolError) as failure:
        adapter.call(
            method, project_id="project-a", semantic_ops=[_parameter_op("Segment")], **stale
        )
    assert failure.value.error_code == "MCP_STATE_CONFLICT"
    assert invocations == []
    assert len(store.versions) == 1


@pytest.mark.parametrize("mode", MODES)
def test_adapter_candidate_uses_one_batch_and_keeps_checksum_approval_and_cas(
    engine, invocations, mode
):
    engine(mode)
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    adapter.call("inspect_project", project_id="project-a")
    groups = {
        "semantic_ops": [_parameter_op("Segment")],
        "presentation_ops": [
            add_visual("page-1", VisualPresentation("kpi", VisualIntentKind.KPI_CARD)).to_dict()
        ],
        "interaction_ops": [update_page_interactions(PageInteractionSpec("page-1")).to_dict()],
    }
    invocations.clear()
    validated = adapter.call("validate_operations", project_id="project-a", **groups)
    assert invocations == ([] if mode == "python" else ["materialize_batch"])
    invocations.clear()
    with pytest.raises(MCPToolError) as denied:
        adapter.call(
            "validate_operations",
            project_id="project-a",
            semantic_ops=[
                {"kind": "remove", "target": "rls_intent", "name": "policy", "payload": None}
            ],
        )
    assert denied.value.error_code == "MCP_ACCESS_DENIED" and invocations == []
    with pytest.raises(MCPToolError) as stale:
        adapter.call(
            "request_authoring_proposal", project_id="project-a", expected_base_version=9, **groups
        )
    assert stale.value.error_code == "MCP_STATE_CONFLICT" and len(store.versions) == 1
    invocations.clear()
    applied = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="batch",
        expected_base_checksum=validated["base_checksum"],
        **groups,
    )
    if mode != "python":
        assert invocations[:2] == ["materialize_batch", "preview"]
        assert invocations.count("materialize_batch") == 1 and "coherence" not in invocations
    assert applied["status"] == "applied" and applied["applied_version_number"] == 2
    assert applied["applied_checksum"] == validated["candidate_checksum"]
    assert store.applied[-1]["can_manage_rls"] is False
    assert [
        visual["visual_id"] for visual in store.versions[2]["presentation"]["pages"][0]["visuals"]
    ] == ["kpi"]


BATCH_FORGERIES = [
    ("batchstale", "unverified_response"),
    ("batchopaque", "unverified_response"),
    ("eraseblock", "unverified_response"),
    ("intfloat", "unverified_response"),
    ("batchextra", "invalid_response"),
    ("dupkey", "duplicate_key"),
    ("nonfinite", "nonfinite_number"),
    ("exit", "exit_status"),
    ("oversize", "output_limit"),
    ("sleep", "timeout"),
]


@pytest.mark.parametrize("behavior,code", BATCH_FORGERIES)
def test_forged_crashed_or_stale_batch_replies_fail_closed_without_a_version(
    forged, monkeypatch, behavior, code
):
    monkeypatch.setattr(rust_engine, "TIMEOUT_SECONDS", 0.3)
    monkeypatch.setattr(rust_engine, "MAX_OUTPUT_BYTES", 1024 * 1024)
    base = document()
    forged(behavior)
    before = snapshot(base)
    ops = mixed_ops()
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        apply_ops(
            base,
            ops["ops"],
            presentation_ops=[update_visual("p1", replace(chart(), title="T"))],
            interaction_ops=ops["interaction_ops"],
        )
    assert failure.value.code == code
    assert not isinstance(failure.value, (ValueError, TypeError))
    assert snapshot(base) == before


@pytest.mark.parametrize(
    "behavior,code", [("batchstale", "unverified_response"), ("exit", "exit_status")]
)
def test_shadow_batch_returns_python_authority_and_logs_one_bounded_entry(
    engine, forged, shadow_log, behavior, code
):
    engine("python")
    base = document()
    expected = snapshot(apply_ops(base, **mixed_ops()))
    forged(behavior, mode="shadow")
    assert snapshot(apply_ops(base, **mixed_ops())) == expected
    entries = shadow_log()
    assert [
        (entry["operation"], entry["outcome"], entry["code"], entry["items"]) for entry in entries
    ] == [("materialize_batch", "engine_error", code, 12)]
    assert "Region" not in json.dumps(entries) and BLOCKED not in json.dumps(entries)


def test_combined_operation_cap_is_checked_before_encoding(engine, monkeypatch):
    base = document()
    engine("rust")
    monkeypatch.setattr(rust_engine, "_encode", lambda *_: pytest.fail("request encoded"))
    third = rust_engine.MAX_OPERATIONS // 3 + 1
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        apply_ops(
            base,
            [Operation("remove", "metric", f"m{index}") for index in range(third)],
            presentation_ops=[remove_page(f"p{index}") for index in range(third)],
            interaction_ops=[remove_global_filter(f"g{index}") for index in range(third)],
        )
    assert failure.value.code == "operations"


def test_version_skips_coherence_only_for_the_exact_batch_outputs(engine, invocations):
    base = document()
    engine("rust")
    batch = AuthoringBatch(base.head.model, base.head.presentation, base.head.interaction)
    assert batch.presentation is not None
    fields = {"number": 2, "status": "draft", "parent": 1, "message": "", "created_at": "now"}
    invocations.clear()
    Version(
        model=batch.semantic,
        presentation=batch.presentation,
        interaction=batch.interaction,
        batch=batch,
        **fields,
    )
    assert invocations == []
    truncated = replace(batch.presentation, pages=batch.presentation.pages[:1])
    with pytest.raises(ValueError, match="drill_through_page_id 'p2'"):
        Version(
            model=batch.semantic,
            presentation=truncated,
            interaction=batch.interaction,
            batch=batch,
            **fields,
        )
    invocations.clear()
    copy = PresentationIR.from_dict(batch.presentation.to_dict())
    Version(
        model=batch.semantic,
        presentation=copy,
        interaction=batch.interaction,
        batch=batch,
        **fields,
    )
    assert invocations == ["coherence"]
    with pytest.raises((TypeError, ValueError)):
        replace(batch, semantic=semantic())
    forged_output: dict[str, Any] = {
        "base_semantic": semantic(),
        "base_presentation": None,
        "base_interaction": None,
        "semantic": semantic(),
    }
    with pytest.raises(TypeError):
        AuthoringBatch(**forged_output)


@pytest.mark.parametrize("mode", ("python", "rust"))
@pytest.mark.parametrize("mutation", ["semantic", "custom"])
def test_version_revalidates_changed_batch_contents(engine, mode, mutation):
    engine(mode)
    base = document()
    operations = []
    if mutation == "custom":
        spec = {
            "schema_version": "1.0.0",
            "max_data_points": 100,
            "layers": [{"mark": "line", "x_role": "x_axis", "y_role": "y_axis"}],
        }
        operations = [
            update_visual(
                "p1",
                replace(
                    chart(),
                    intent=VisualIntentKind.CUSTOM_VISUAL,
                    properties={"custom_visual_spec": spec},
                ),
            )
        ]
    batch = AuthoringBatch(
        base.head.model, base.head.presentation, base.head.interaction, presentation_ops=operations
    )
    if mutation == "semantic":
        batch.semantic.metrics[:] = [
            metric for metric in batch.semantic.metrics if metric.name != "Total"
        ]
        message = "Total"
    else:
        assert batch.presentation is not None
        visual = next(
            item for item in batch.presentation.pages[0].visuals if item.visual_id == "v1"
        )
        visual.properties["custom_visual_spec"]["layers"][0]["x_role"] = "color"
        message = "color"
    with pytest.raises(ValueError, match=message):
        Version(
            2,
            batch.semantic,
            "draft",
            1,
            "",
            "now",
            batch.presentation,
            batch.interaction,
            batch=batch,
        )


@pytest.mark.parametrize("mode", ("rust",))
def test_version_does_not_accept_an_overridden_batch_proof(engine, mode):
    class UntrustedBatch(AuthoringBatch):
        def proves(self, model: object, presentation: object, interaction: object) -> bool:
            return True

    engine(mode)
    base = document()
    batch = UntrustedBatch(base.head.model, base.head.presentation, base.head.interaction)
    changed = replace(
        batch.semantic,
        metrics=[metric for metric in batch.semantic.metrics if metric.name != "Total"],
    )
    with pytest.raises(ValueError, match="Total"):
        Version(
            2, changed, "draft", 1, "", "now", batch.presentation, batch.interaction, batch=batch
        )


def test_python_batch_keeps_legacy_values_without_a_native_fingerprint(engine, invocations):
    engine("python", None)
    base = document()
    invocations.clear()
    result = apply_ops(
        base, [Operation("add", "metric", "LegacyNaN", Metric("LegacyNaN", literal(float("nan"))))]
    )
    value = result.head.model.metrics[-1].expression.value
    assert isinstance(value, float) and math.isnan(value)
    assert result.head.number == 2
    assert invocations == []
