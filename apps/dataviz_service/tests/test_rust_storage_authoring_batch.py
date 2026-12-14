from __future__ import annotations

import os
from contextlib import contextmanager
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.agent_tools.proposal import Proposal
from apps.dataviz_service.contracts import IdempotencyConflictError, ResourceNotFoundError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.storage import postgres as pg
from core.authoring import rust_engine
from core.authoring.diff import preview
from core.authoring.interaction_operations import add_page_interactions
from core.authoring.operations import (
    Operation,
    add_entity,
    add_metric,
    add_parameter,
    add_rls_intent,
)
from core.authoring.presentation_operations import add_page, add_visual
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    RLSIntent,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = Path(
    os.environ.get("DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY", str(workspace_binary("dataviz-semantic-authoring")))
).resolve()


def base_irs() -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="synthetic")
    return semantic, PresentationIR(doc_id="doc"), InteractionIR(doc_id="doc")


def mixed_ops() -> tuple[
    list[Operation],
    list[Any],
    list[Any],
    tuple[SemanticModel, PresentationIR, InteractionIR],
]:
    semantic, presentation, interaction = base_irs()
    metric = Metric(
        name="revenue",
        expression=Expression(kind="literal", value=2**65, data_type=DataType.INTEGER),
    )
    parameter = Parameter(name="Region", data_type=DataType.STRING, default_value="EMEA")
    page = PagePresentation(
        page_id="p2",
        name="insights",
        visuals=(
            VisualPresentation(
                visual_id="v1",
                intent=VisualIntentKind.BAR,
                bindings=(
                    DataBinding(binding_id="b1", field_name="revenue", role=FieldRole.Y_AXIS),
                ),
            ),
        ),
    )
    semantic_ops = [add_metric(metric), add_parameter(parameter)]
    presentation_ops = [add_page(page)]
    interaction_ops = [add_page_interactions(PageInteractionSpec(page_id="p2"))]
    expected = (
        replace(semantic, metrics=[metric], parameters=[parameter]),
        replace(presentation, pages=(page,)),
        replace(interaction, pages=(PageInteractionSpec(page_id="p2"),)),
    )
    return semantic_ops, presentation_ops, interaction_ops, expected


def head_row(
    semantic: SemanticModel, presentation: PresentationIR, interaction: InteractionIR
) -> dict[str, Any]:
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    return {
        "id": "base",
        "project_id": "project",
        "version_number": 1,
        "checksum": checksum,
        "semantic_model": semantic.to_dict(),
        "presentation_ir": presentation.to_dict(),
        "interaction_ir": interaction.to_dict(),
        "datasets": None,
        "credential_scan": None,
        "dataset_binding_sha256": None,
        "parent_version_id": None,
        "created_by": "author",
        "message": None,
        "created_at": datetime.now(UTC),
    }


class FakeCursor:
    def __init__(self, script: list[Any]) -> None:
        self.script = list(script)
        self.log: list[tuple[str, Any]] = []
        self._pending: Any = None

    def execute(self, sql: str, params: Any = None) -> None:
        self.log.append((sql, params))
        self._pending = self.script.pop(0) if self.script else None

    def fetchone(self) -> Any:
        return self._pending


def make_store(monkeypatch, script: list[Any]) -> tuple[pg.PostgresStore, FakeCursor]:
    def fail(name: str):
        def raiser(*args: Any, **kwargs: Any):
            raise AssertionError(f"{name} must not be used")

        return raiser

    monkeypatch.setattr(pg.psycopg2, "connect", fail("psycopg2.connect"))
    monkeypatch.setattr(pg, "ThreadedConnectionPool", fail("ThreadedConnectionPool"))
    store = object.__new__(pg.PostgresStore)
    store._snapshot_storage = None
    cursor = FakeCursor(script)

    @contextmanager
    def transaction(tenant_id: str):
        yield cursor

    monkeypatch.setattr(store, "transaction", transaction)
    return store, cursor


def set_mode(monkeypatch, mode: str | None) -> None:
    if mode in {"rust", "shadow"} and not BINARY.is_file():
        pytest.skip("Build rust/semantic-authoring or set DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY.")
    if mode is None:
        monkeypatch.delenv(rust_engine.MODE_ENV, raising=False)
    else:
        monkeypatch.setenv(rust_engine.MODE_ENV, mode)
    monkeypatch.setenv(rust_engine.BINARY_ENV, str(BINARY))


@pytest.fixture
def native_calls(monkeypatch):
    calls: list[str] = []
    real = rust_engine._call

    def counting(request, keys):
        calls.append(request["operation"])
        return real(request, keys)

    monkeypatch.setattr(rust_engine, "_call", counting)
    return calls


def draft_script(
    head: dict[str, Any],
    *,
    replay: dict[str, Any] | None = None,
    project: dict[str, Any] | None = {"id": "project"},
) -> list[Any]:
    return [
        None,
        {"allowed": True},
        project,
        replay,
        head,
        {
            "id": "draft",
            "project_id": "project",
            "version_number": 2,
            "checksum": "c" * 64,
            "is_active": True,
            "created_at": datetime.now(UTC),
        },
        None,
    ]


def apply_draft(
    store: pg.PostgresStore,
    *,
    semantic_ops=None,
    presentation_ops=None,
    interaction_ops=None,
    base_checksum: str | None = None,
    can_manage_rls: bool = False,
    idempotency_key: str = "edit",
):
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    return store.apply_authoring_operations_to_draft(
        "tenant",
        "project",
        principal_id="author",
        idempotency_key=idempotency_key,
        base_version=1,
        base_checksum=head["checksum"] if base_checksum is None else base_checksum,
        semantic_ops=semantic_ops or [],
        presentation_ops=presentation_ops or [],
        interaction_ops=interaction_ops or [],
        can_manage_rls=can_manage_rls,
    )


def inserted_version_params(cursor: FakeCursor) -> Any:
    for sql, params in cursor.log:
        if sql.startswith("INSERT INTO versions"):
            return params
    return None


def test_draft_shadow_mode_runs_single_native_batch_and_returns_legacy_result(
    monkeypatch, native_calls
):
    set_mode(monkeypatch, "shadow")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    store, cursor = make_store(monkeypatch, draft_script(head))
    apply_draft(
        store,
        semantic_ops=semantic_ops,
        presentation_ops=presentation_ops,
        interaction_ops=interaction_ops,
    )
    assert native_calls == ["materialize_batch"]
    params = inserted_version_params(cursor)
    assert params[5].adapted == expected[0].to_dict()
    assert params[6].adapted == expected[1].to_dict()
    assert params[7].adapted == expected[2].to_dict()


def test_draft_rust_mode_single_native_call_without_python_oracle(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()

    def forbidden(**kwargs):
        raise AssertionError("python oracle must not run in rust mode")

    monkeypatch.setattr(pg, "_materialize_candidate_python", forbidden)
    store, cursor = make_store(monkeypatch, draft_script(head))
    draft = apply_draft(
        store,
        semantic_ops=semantic_ops,
        presentation_ops=presentation_ops,
        interaction_ops=interaction_ops,
    )
    assert draft.version_number == 2
    assert native_calls == ["materialize_batch"]
    params = inserted_version_params(cursor)
    assert params[5].adapted == expected[0].to_dict()
    assert params[6].adapted == expected[1].to_dict()
    assert params[7].adapted == expected[2].to_dict()


@pytest.mark.parametrize("code", ["timeout", "exit_status", "output_limit"])
def test_draft_rust_native_failure_aborts_before_any_write(monkeypatch, native_calls, code):
    set_mode(monkeypatch, "rust")

    def failing(request, keys):
        raise rust_engine.SemanticAuthoringEngineError(code)

    monkeypatch.setattr(rust_engine, "_call", failing)
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    semantic_ops, presentation_ops, interaction_ops, _ = mixed_ops()
    store, cursor = make_store(monkeypatch, draft_script(head))
    with pytest.raises(rust_engine.SemanticAuthoringEngineError):
        apply_draft(
            store,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
        )
    assert inserted_version_params(cursor) is None
    assert not any(sql.startswith("INSERT INTO authoring_mutations") for sql, _ in cursor.log)


def test_draft_rust_native_rejection_fails_closed(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")

    def rejecting(request, keys):
        raise rust_engine.SemanticAuthoringRejected("coherence", "unsupported legacy shape")

    monkeypatch.setattr(rust_engine, "_call", rejecting)
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head))
    with pytest.raises(rust_engine.SemanticAuthoringRejected):
        apply_draft(
            store, semantic_ops=[add_parameter(Parameter(name="Region", data_type=DataType.STRING))]
        )
    assert inserted_version_params(cursor) is None


def test_draft_shadow_engine_error_still_returns_legacy_result(monkeypatch, native_calls):
    set_mode(monkeypatch, "shadow")

    def failing(request, keys):
        raise rust_engine.SemanticAuthoringEngineError("exit_status")

    monkeypatch.setattr(rust_engine, "_call", failing)
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head))
    draft = apply_draft(
        store, semantic_ops=[add_parameter(Parameter(name="Region", data_type=DataType.STRING))]
    )
    assert draft.version_number == 2
    assert inserted_version_params(cursor) is not None


@pytest.mark.parametrize("base_checksum", ["0" * 64, None])
def test_draft_stale_or_tampered_base_never_dispatches_native(
    monkeypatch, native_calls, base_checksum
):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    head["checksum"] = "d" * 64 if base_checksum is None else head["checksum"]
    store, cursor = make_store(monkeypatch, draft_script(head))
    with pytest.raises(IdempotencyConflictError, match="stale or has been tampered"):
        apply_draft(store, base_checksum=base_checksum or head["checksum"])
    assert native_calls == []
    assert inserted_version_params(cursor) is None


def test_draft_replay_is_idempotent_without_native_or_writes(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    semantic_ops, presentation_ops, interaction_ops, _ = mixed_ops()
    request_sha = pg._authoring_request_sha256(
        project_id="project",
        base_version=1,
        base_checksum=head["checksum"],
        semantic_ops=semantic_ops,
        presentation_ops=presentation_ops,
        interaction_ops=interaction_ops,
        message="",
    )
    replay_version = {
        "id": "previous",
        "project_id": "project",
        "version_number": 2,
        "checksum": "c" * 64,
        "is_active": True,
        "created_at": datetime.now(UTC),
    }
    store, cursor = make_store(
        monkeypatch,
        [
            None,
            {"allowed": True},
            {"id": "project"},
            {"request_sha256": request_sha, "result_version_id": "previous"},
            replay_version,
        ],
    )
    draft = store.apply_authoring_operations_to_draft(
        "tenant",
        "project",
        principal_id="author",
        idempotency_key="edit",
        base_version=1,
        base_checksum=head["checksum"],
        semantic_ops=semantic_ops,
        presentation_ops=presentation_ops,
        interaction_ops=interaction_ops,
    )
    assert draft.id == "previous"
    assert native_calls == []
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)


def test_draft_replay_with_divergent_request_sha_is_rejected(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(
        monkeypatch,
        [
            None,
            {"allowed": True},
            {"id": "project"},
            {"request_sha256": "0" * 64, "result_version_id": "previous"},
            head,
            None,
            None,
        ],
    )
    with pytest.raises(IdempotencyConflictError, match="bound to different immutable content"):
        apply_draft(store)
    assert native_calls == []


def test_draft_missing_project_fails_before_native(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head, project=None))
    with pytest.raises(ResourceNotFoundError):
        apply_draft(store)
    assert native_calls == []
    assert len(cursor.log) == 3


def test_draft_rls_intent_requires_capability_before_transaction(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head))
    rls_op = add_rls_intent(
        RLSIntent(
            name="tenant_row",
            entity="orders",
            expression=Expression(kind="literal", value=True, data_type=DataType.BOOLEAN),
        )
    )
    with pytest.raises(IdempotencyConflictError, match="RLS policy"):
        apply_draft(store, semantic_ops=[rls_op], can_manage_rls=False)
    assert cursor.log == []
    assert native_calls == []


def test_draft_dangling_interaction_reference_fails_before_insert(monkeypatch, native_calls):
    set_mode(monkeypatch, None)
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head))
    with pytest.raises(ValueError, match="nonexistent presentation page"):
        apply_draft(
            store, interaction_ops=[add_page_interactions(PageInteractionSpec(page_id="ghost"))]
        )
    assert inserted_version_params(cursor) is None


def test_draft_ambiguous_binding_rejected_by_storage_validator(monkeypatch, native_calls):
    set_mode(monkeypatch, None)
    semantic, presentation, interaction = base_irs()
    head = head_row(semantic, presentation, interaction)
    store, cursor = make_store(monkeypatch, draft_script(head))
    entities = [
        add_entity(Entity(name="orders", fields=[Field("amount", DataType.DECIMAL)])),
        add_entity(Entity(name="returns", fields=[Field("amount", DataType.DECIMAL)])),
    ]
    binding_visual = VisualPresentation(
        visual_id="v1",
        intent=VisualIntentKind.BAR,
        bindings=(DataBinding(binding_id="b1", field_name="amount", role=FieldRole.Y_AXIS),),
    )
    presentation_ops = [
        add_page(PagePresentation(page_id="p1", name="page")),
        add_visual("p1", binding_visual),
    ]
    with pytest.raises(ValueError, match="nonexistent semantic field or metric 'amount'"):
        apply_draft(store, semantic_ops=entities, presentation_ops=presentation_ops)
    assert inserted_version_params(cursor) is None


def build_proposal(
    semantic_ops, presentation_ops, interaction_ops, expected, *, doc_id="doc"
) -> Proposal:
    base_semantic, base_presentation, base_interaction = base_irs()
    base_checksum = publication_version_checksum(
        base_semantic.to_dict(), base_presentation.to_dict(), base_interaction.to_dict()
    )
    return Proposal(
        proposal_id="proposal",
        tenant_id="tenant",
        project_id="project",
        doc_id=doc_id,
        base_version=1,
        base_checksum=base_checksum,
        head_checksum=base_checksum,
        message="synthetic",
        ops=tuple(semantic_ops),
        diff=preview(base_semantic, list(semantic_ops)),
        author="agent",
        created_at=datetime.now(UTC).isoformat(),
        presentation_ops=tuple(presentation_ops),
        interaction_ops=tuple(interaction_ops),
        candidate_semantic=expected[0],
        candidate_presentation=expected[1],
        candidate_interaction=expected[2],
    )


def proposal_script(*, existing: dict[str, Any] | None = None, head_version: int = 1) -> list[Any]:
    semantic, presentation, interaction = base_irs()
    base = head_row(semantic, presentation, interaction)
    return [existing, base, {"version_number": head_version, "checksum": base["checksum"]}, None]


def test_proposal_rust_mode_single_native_call(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    proposal = build_proposal(semantic_ops, presentation_ops, interaction_ops, expected)
    store, cursor = make_store(monkeypatch, proposal_script())
    before = len(native_calls)
    assert store.save_agent_proposal(proposal) is proposal
    assert native_calls[before:] == ["materialize_batch"]
    assert any(sql.startswith("INSERT INTO agent_proposals") for sql, _ in cursor.log)


def test_proposal_rust_native_failure_aborts_before_write(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    proposal = build_proposal(semantic_ops, presentation_ops, interaction_ops, expected)

    def failing(request, keys):
        raise rust_engine.SemanticAuthoringEngineError("timeout")

    monkeypatch.setattr(rust_engine, "_call", failing)
    store, cursor = make_store(monkeypatch, proposal_script())
    with pytest.raises(rust_engine.SemanticAuthoringEngineError):
        store.save_agent_proposal(proposal)
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)


def test_proposal_forged_candidate_rejected_before_insert(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    proposal = build_proposal(semantic_ops, presentation_ops, interaction_ops, expected)
    forged = replace(
        proposal,
        candidate_semantic=SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="forged"),
    )
    store, cursor = make_store(monkeypatch, proposal_script())
    with pytest.raises(IdempotencyConflictError, match="does not match its typed operations"):
        store.save_agent_proposal(forged)
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)


@pytest.mark.parametrize("mode", ["python", "rust", "shadow"])
@pytest.mark.parametrize("value,forged_value", [(1, True), (1, 1.0), (0.0, -0.0)])
def test_proposal_rejects_numerically_equal_but_noncanonical_candidate(
    monkeypatch,
    native_calls,
    mode,
    value,
    forged_value,
):
    set_mode(monkeypatch, mode)
    semantic, presentation, interaction = base_irs()
    metric = Metric(name="revenue", expression=Expression(kind="literal", value=value))
    expected = (replace(semantic, metrics=[metric]), presentation, interaction)
    proposal = build_proposal([add_metric(metric)], [], [], expected)
    changed_metric = replace(metric, expression=replace(metric.expression, value=forged_value))
    forged = replace(proposal, candidate_semantic=replace(expected[0], metrics=[changed_metric]))
    store, cursor = make_store(monkeypatch, proposal_script())
    with pytest.raises(IdempotencyConflictError, match="does not match its typed operations"):
        store.save_agent_proposal(forged)
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)


def test_proposal_stale_head_rejected_without_write(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    proposal = build_proposal(semantic_ops, presentation_ops, interaction_ops, expected)
    store, cursor = make_store(monkeypatch, proposal_script(head_version=7))
    with pytest.raises(IdempotencyConflictError, match="stale project head"):
        store.save_agent_proposal(proposal)
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)


def test_proposal_existing_row_replays_without_native_or_write(monkeypatch, native_calls):
    set_mode(monkeypatch, "rust")
    semantic_ops, presentation_ops, interaction_ops, expected = mixed_ops()
    proposal = build_proposal(semantic_ops, presentation_ops, interaction_ops, expected)
    from apps.dataviz_service.agent_tools.proposal import (
        proposal_identity_payload,
        proposal_sha256,
    )

    identity = proposal_identity_payload(proposal)
    stored = {
        "status": "pending",
        "proposal_sha256": proposal_sha256(proposal),
        "proposal_payload": {
            "identity": identity,
            "candidate": {
                "semantic": expected[0].to_dict(),
                "presentation": expected[1].to_dict(),
                "interaction": expected[2].to_dict(),
            },
            "candidate_checksum": identity["candidate_checksum"],
        },
    }
    store, cursor = make_store(monkeypatch, proposal_script(existing=stored))
    before = len(native_calls)
    assert store.save_agent_proposal(proposal) is proposal
    assert native_calls[before:] == []
    assert not any(sql.startswith("INSERT") for sql, _ in cursor.log)
