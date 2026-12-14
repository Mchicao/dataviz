from __future__ import annotations

import base64
import json
import logging
import os
import sqlite3
import subprocess
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.agent_tools import (
    ApprovalError,
    Proposal,
    ToolError,
    approve_proposal,
)
from apps.dataviz_service.agent_tools.approval import _check_approval_transition
from apps.dataviz_service.agent_tools.dashboard_bridge import (
    _canonical_expression,
    _query_fingerprint,
)
from apps.dataviz_service.agent_tools.proposal import (
    _candidate_checksum,
    proposal_identity_payload,
    proposal_sha256,
)
from apps.dataviz_service.agent_tools.toolkit import (
    _validate_element_name,
    _validate_target,
)
from apps.dataviz_service.authoring_read import (
    HistoryCursor,
    validate_history_limit,
)
from apps.dataviz_service.authoring_read import (
    _identifier as authoring_identifier,
)
from apps.dataviz_service.contracts import Scope, Version
from apps.dataviz_service.security.authorization import AuthorizationService, Role
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.access import (
    AccessMethod,
    SignedAccess,
    SignedAccessError,
    SignedAccessIssuer,
)
from apps.dataviz_service.storage.knowledge_schema import (
    KNOWLEDGE_SCHEMA_VERSION,
    MIGRATIONS,
    _split_statements,
    apply_migrations,
    current_version,
)
from apps.dataviz_service.workspaces.models import InvitationInvalidError, LastOwnerError
from apps.dataviz_service.workspaces.repository import (
    InMemoryWorkspaceRepository,
    check_owner_transition,
)
from apps.dataviz_service.workspaces.service import (
    WorkspaceService,
    _decode_cursor,
    _encode_cursor,
    _page_size,
    _validate_invitation_create,
    _validate_invitation_id,
    _validate_invitation_token,
    _validate_membership_change,
    _validate_project_create,
)
from apps.dataviz_service.workspaces.service import (
    _identifier as workspace_identifier,
)
from core.authoring import add_metric
from core.authoring.diff import SemanticDiff
from core.authoring.interaction_operations import add_page_interactions
from core.authoring.presentation_operations import add_page
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)


def _capture(fn: Callable[[], Any]) -> tuple[str, Any]:
    try:
        return ("ok", fn())
    except Exception as exc:
        return (
            "err",
            (type(exc), exc.args, getattr(exc, "error_code", None)),
        )


def _assert_parity(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    fn: Callable[[], Any],
) -> tuple[str, Any]:
    monkeypatch.setenv(rust_domain_core.MODE_ENV, "python")
    py_outcome = _capture(fn)

    monkeypatch.setenv(rust_domain_core.MODE_ENV, "rust")
    rust_outcome = _capture(fn)
    assert rust_outcome == py_outcome

    caplog.clear()
    with caplog.at_level(logging.INFO, logger=rust_domain_core.__name__):
        monkeypatch.setenv(rust_domain_core.MODE_ENV, "shadow")
        shadow_outcome = _capture(fn)
    assert shadow_outcome == py_outcome
    shadow_logs = [
        record.getMessage()
        for record in caplog.records
        if record.name == rust_domain_core.__name__
    ]
    assert shadow_logs
    assert all("status=match" in message for message in shadow_logs), shadow_logs
    return py_outcome


def _sample_proposal(*, origin: str = "external_agent", with_candidates: bool = True) -> Proposal:
    semantic = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Sales Model",
        entities=[
            Entity(
                name="Orders",
                fields=[Field(name="Amount", data_type=DataType.DECIMAL)],
            )
        ],
        metrics=[
            Metric(
                name="Total Amount",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="Amount", entity="Orders"),),
                ),
                data_type=DataType.DECIMAL,
            )
        ],
    )
    page = PagePresentation(page_id="page-1", name="Overview")
    presentation = PresentationIR(doc_id="doc-1", pages=(page,))
    page_int = PageInteractionSpec(page_id="page-1")
    interaction = InteractionIR(doc_id="doc-1", pages=(page_int,))
    return Proposal(
        proposal_id="prop-001",
        doc_id="doc-1",
        tenant_id="tenant-alpha",
        project_id="proj-1",
        base_version=2,
        base_checksum="a" * 64,
        head_checksum="b" * 64,
        message="Add metric with unicode \u00e9 \U0001f680",
        author="agent-1",
        ops=(add_metric(semantic.metrics[0]),),
        presentation_ops=(add_page(page),),
        interaction_ops=(add_page_interactions(page_int),),
        diff=SemanticDiff(()),
        created_at="2026-01-01T00:00:00+00:00",
        candidate_semantic=semantic if with_candidates else None,
        candidate_presentation=presentation if with_candidates else None,
        candidate_interaction=interaction if with_candidates else None,
        origin=origin,
    )


class TestWorkspacesParity:
    @pytest.mark.parametrize(
        ("owner_count", "current", "new"),
        [
            (0, "owner", "editor"),
            (1, "owner", "editor"),
            (1, "owner", None),
            (1, "owner", "owner"),
            (2, "owner", "editor"),
            (2, "owner", None),
            (1, "editor", "viewer"),
            (0, None, "owner"),
        ],
    )
    def test_check_owner_transition(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        owner_count: int,
        current: str | None,
        new: str | None,
    ) -> None:
        outcome = _assert_parity(
            monkeypatch,
            caplog,
            lambda: check_owner_transition(owner_count, current, new),
        )
        if current == "owner" and new != "owner" and owner_count <= 1:
            assert outcome[0] == "err"
            assert outcome[1][0] is LastOwnerError
        else:
            assert outcome == ("ok", None)

    @pytest.mark.parametrize(
        ("value", "max_length"),
        [
            ("user-1", 200),
            ("a" * 200, 200),
            ("a" * 201, 200),
            ("\u00e9" * 5, 5),
            ("\u00e9" * 6, 5),
            ("", 200),
            (" padded", 200),
            ("padded ", 200),
            ("bad\x00id", 200),
            ("bad\x7fid", 200),
            ("bad\nid", 200),
            (123, 200),
            (None, 200),
            (object(), 200),
        ],
    )
    def test_workspace_identifier(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        value: Any,
        max_length: int,
    ) -> None:
        _assert_parity(
            monkeypatch,
            caplog,
            lambda: workspace_identifier(value, max_length=max_length),
        )

    @pytest.mark.parametrize(
        "payload",
        [
            "user-1",
            ["Alpha \u00e9", "prj_001"],
            {"b": 1, "a": [1.0, -0.0, 1e16, 1e-5, True, None]},
        ],
    )
    def test_workspace_cursor_roundtrip(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        payload: Any,
    ) -> None:
        kind, encoded = _assert_parity(
            monkeypatch,
            caplog,
            lambda: _encode_cursor(payload),
        )
        assert kind == "ok"
        dec_kind, decoded = _assert_parity(
            monkeypatch,
            caplog,
            lambda: _decode_cursor(encoded),
        )
        assert dec_kind == "ok"
        assert decoded == payload

    @pytest.mark.parametrize(
        "cursor",
        [
            None,
            "",
            "x" * 601,
            "not-valid-json",
            "!!!",
            "====",
            "\u00e9",
            base64.urlsafe_b64encode(b'{"a":1,"a":2}').decode().rstrip("="),
        ],
    )
    def test_workspace_decode_cursor_edge_cases(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        cursor: str | None,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: _decode_cursor(cursor))

    @pytest.mark.parametrize(
        "limit",
        [1, 50, 100, 0, -1, 101, True, False, 1.5, "10", None],
    )
    def test_workspace_page_size(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        limit: Any,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: _page_size(limit))

    @pytest.mark.parametrize(
        ("member_id", "require_role", "role", "expected_role"),
        [
            ("user-1", True, "editor", "viewer"),
            ("user-1", False, None, None),
            (" bad ", True, "editor", None),
            ("user-1", True, "admin", None),
            ("user-1", True, "bad'role", None),
            ("user-1", False, None, "superuser"),
        ],
    )
    def test_membership_validation(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        member_id: Any,
        require_role: bool,
        role: Any,
        expected_role: Any,
    ) -> None:
        _assert_parity(
            monkeypatch,
            caplog,
            lambda: _validate_membership_change(
                member_id,
                require_role=require_role,
                role=role,
                expected_role=expected_role,
            ),
        )

    @pytest.mark.parametrize(
        ("role", "ttl_hours", "invitee", "label"),
        [
            ("viewer", 72, None, "  Q1 Review  "),
            ("editor", 168, "user-2", None),
            ("owner", 24, None, None),
            ("viewer", 0, None, None),
            ("viewer", 169, None, None),
            ("viewer", True, None, None),
            ("viewer", 24, " bad ", None),
            ("viewer", 24, None, "x" * 121),
            ("viewer", 24, None, "bad\tlabel"),
            ("viewer", 24, None, "   "),
        ],
    )
    def test_invitation_create_validation(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        role: Any,
        ttl_hours: Any,
        invitee: Any,
        label: Any,
    ) -> None:
        _assert_parity(
            monkeypatch,
            caplog,
            lambda: _validate_invitation_create(role, ttl_hours, invitee, label),
        )

    @pytest.mark.parametrize(
        "invitation_id",
        [
            "inv_" + "a" * 32,
            "inv_" + "A" * 32,
            "inv_short",
            "bad_" + "a" * 32,
            "inv_" + "a" * 32 + "\n",
        ],
    )
    def test_invitation_id_validation(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        invitation_id: str,
    ) -> None:
        outcome = _assert_parity(
            monkeypatch,
            caplog,
            lambda: _validate_invitation_id(invitation_id),
        )
        if invitation_id == "inv_" + "a" * 32:
            assert outcome == ("ok", None)
        else:
            assert outcome[0] == "err"
            assert outcome[1][0] is InvitationInvalidError

    @pytest.mark.parametrize(
        "token",
        [
            "A" * 32,
            "abcDEF0123456789_-abcDEF0123456789_-",
            "short",
            "A" * 129,
            "invalid!token" + "A" * 32,
            12345,
        ],
    )
    def test_invitation_token_validation(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        token: Any,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: _validate_invitation_token(token))

    @pytest.mark.parametrize(
        ("name", "description", "idem_key"),
        [
            ("  Sales Q1  ", "  Quarterly summary  ", "idem-1"),
            ("Valid", "   ", "idem-2"),
            ("   ", None, "idem-3"),
            ("x" * 101, None, "idem-4"),
            ("Valid", "d" * 501, "idem-5"),
            ("Valid", None, " bad "),
        ],
    )
    def test_project_create_validation(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        name: str,
        description: str | None,
        idem_key: str,
    ) -> None:
        _assert_parity(
            monkeypatch,
            caplog,
            lambda: _validate_project_create("tenant-1", "user-1", name, description, idem_key),
        )

    def test_workspace_service_end_to_end_in_rust_mode(
        self, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        monkeypatch.setenv(rust_domain_core.MODE_ENV, "rust")
        repo = InMemoryWorkspaceRepository()
        repo.add_tenant("t-1", "Acme")
        repo.roles[("t-1", "owner-1", "organization", "t-1")] = Role.OWNER.value
        repo.roles[("t-1", "member-1", "organization", "t-1")] = Role.VIEWER.value
        service = WorkspaceService(
            repository=repo,
            authorization=AuthorizationService(repo),
        )
        owner = Principal(
            id="owner-1",
            tenant_id="t-1",
            issuer="https://auth.example",
            audiences=frozenset({"dataviz"}),
            scopes=frozenset({Scope.READ, Scope.WRITE, Scope.ADMIN}),
            roles=frozenset(),
            expires_at=datetime.now(UTC) + timedelta(hours=1),
        )
        created = service.create_project(
            owner, "t-1", name=" Revenue ", description=" Annual ", idempotency_key="key-1"
        )
        assert created.project.name == "Revenue"
        page = service.list_projects(owner, "t-1", limit=1)
        assert len(page.items) == 1
        assert page.next_cursor is not None
        page2 = service.list_projects(owner, "t-1", limit=1, cursor=page.next_cursor)
        assert page2.items == ()
        issued = service.create_invitation(owner, "t-1", None, role="editor", ttl_hours=24)
        service.revoke_invitation(owner, "t-1", None, invitation_id=issued.invitation.id)
        with pytest.raises(LastOwnerError):
            service.set_member_role(
                owner, "t-1", None, member_id="owner-1", role="editor", expected_role="owner"
            )


class TestAuthoringReadParity:
    @pytest.mark.parametrize(
        "value",
        ["proj-1", "  proj-1\u3000 ", "", "   ", "bad\x00id", 42, None],
    )
    def test_authoring_identifier(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        value: Any,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: authoring_identifier(value))

    @pytest.mark.parametrize(
        "limit",
        [1, 50, 100, 0, -5, 101, True, False, 10.0, "10"],
    )
    def test_validate_history_limit(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        limit: Any,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: validate_history_limit(limit))

    def test_history_cursor_encode_decode_unicode_and_errors(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
    ) -> None:
        cursor = HistoryCursor("tenant-\u00e9", "proj-\U0001f680", "ver-9", 9, 4)
        kind, encoded = _assert_parity(monkeypatch, caplog, cursor.encode)
        assert kind == "ok"
        dec_kind, decoded = _assert_parity(
            monkeypatch,
            caplog,
            lambda: HistoryCursor.decode(encoded, "tenant-\u00e9", "proj-\U0001f680"),
        )
        assert dec_kind == "ok"
        assert decoded == cursor

        _assert_parity(
            monkeypatch,
            caplog,
            lambda: HistoryCursor.decode(encoded, "other-tenant", "proj-\U0001f680"),
        )

        dup_raw = (
            b'{"tenant_id":"t","tenant_id":"t","project_id":"p",'
            b'"anchor_id":"a","anchor_number":2,"before_number":1}'
        )
        dup_cursor = "v1." + base64.urlsafe_b64encode(dup_raw).decode("ascii").rstrip("=")
        bad_range_raw = (
            b'{"tenant_id":"t","project_id":"p",'
            b'"anchor_id":"a","anchor_number":2,"before_number":3}'
        )
        bad_range = "v1." + base64.urlsafe_b64encode(bad_range_raw).decode("ascii").rstrip("=")
        oversized = HistoryCursor("t" * 2000, "p" * 2000, "a" * 500, 2, 1)
        _assert_parity(monkeypatch, caplog, oversized.encode)
        for bad in [
            "v2.abc",
            "v1.abc!",
            "v1." + "a" * 4096,
            dup_cursor,
            bad_range,
            123,
        ]:
            _assert_parity(
                monkeypatch,
                caplog,
                lambda b=bad: HistoryCursor.decode(b, "t", "p"),
            )


class TestStorageAccessParity:
    @pytest.mark.parametrize(
        ("key", "method"),
        [
            (b"0123456789abcdef", AccessMethod.READ),
            (b"k" * 131, AccessMethod.WRITE),
        ],
    )
    def test_signed_access_issue_and_verify(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        key: bytes,
        method: AccessMethod,
    ) -> None:
        now = datetime(2026, 6, 1, 12, 0, 0, tzinfo=UTC)
        expiry = now + timedelta(minutes=30)
        issuer = SignedAccessIssuer(signing_key=key, clock=lambda: now)

        kind, grant = _assert_parity(
            monkeypatch,
            caplog,
            lambda: issuer.issue(
                tenant_id="tenant-A",
                object_key="org/proj/ver/file.parquet",
                method=method,
                expires_at=expiry,
            ),
        )
        assert kind == "ok"
        assert isinstance(grant, SignedAccess)

        verify_ok = _assert_parity(monkeypatch, caplog, lambda: issuer.verify(grant))
        assert verify_ok == ("ok", None)

        tampered = grant.model_copy(update={"token": grant.token[:-1] + ("0" if grant.token[-1] != "0" else "1")})
        verify_bad = _assert_parity(monkeypatch, caplog, lambda: issuer.verify(tampered))
        assert verify_bad[0] == "err"
        assert verify_bad[1][0] is SignedAccessError

        wrong_tenant = grant.model_copy(update={"tenant_id": "tenant-B"})
        verify_cross = _assert_parity(monkeypatch, caplog, lambda: issuer.verify(wrong_tenant))
        assert verify_cross[0] == "err"
        assert verify_cross[1][0] is SignedAccessError


class TestKnowledgeSchemaParity:
    @pytest.mark.parametrize("version,sql", MIGRATIONS)
    def test_split_statements_all_migrations(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        version: int,
        sql: str,
    ) -> None:
        kind, stmts = _assert_parity(monkeypatch, caplog, lambda: _split_statements(sql))
        assert kind == "ok"
        assert len(stmts) >= 1
        assert version >= 1

    @pytest.mark.parametrize(
        "sql",
        [
            "",
            "   -- only comment",
            "/* unclosed block",
            "SELECT 'a;b;c'; SELECT 2 -- trailing comment",
            "CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 1; SELECT 'end;inside'; END; SELECT 3;",
            "SELECT 'unterminated",
        ],
    )
    def test_split_statements_edge_cases(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        sql: str,
    ) -> None:
        _assert_parity(monkeypatch, caplog, lambda: _split_statements(sql))

    def test_apply_migrations_in_rust_mode(self, monkeypatch: pytest.MonkeyPatch) -> None:
        monkeypatch.setenv(rust_domain_core.MODE_ENV, "rust")
        conn = sqlite3.connect(":memory:")
        try:
            conn.execute("PRAGMA foreign_keys = ON")
            applied = apply_migrations(conn)
            assert applied == list(range(1, KNOWLEDGE_SCHEMA_VERSION + 1))
            assert current_version(conn) == KNOWLEDGE_SCHEMA_VERSION
        finally:
            conn.close()


class TestAgentToolsParity:
    @pytest.mark.parametrize(
        ("origin", "with_candidates"),
        [
            ("external_agent", True),
            ("native_agent", True),
            ("external_agent", False),
        ],
    )
    def test_proposal_checksum_identity_and_sha256(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        origin: str,
        with_candidates: bool,
    ) -> None:
        proposal = _sample_proposal(origin=origin, with_candidates=with_candidates)
        _assert_parity(monkeypatch, caplog, lambda: _candidate_checksum(proposal))
        _assert_parity(monkeypatch, caplog, lambda: proposal_identity_payload(proposal))
        _assert_parity(monkeypatch, caplog, lambda: proposal_sha256(proposal))
        _assert_parity(monkeypatch, caplog, proposal.summary)

    def test_approval_validation_and_transitions(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
    ) -> None:
        class _Repo:
            def approve_agent_proposal_to_draft(
                self,
                tenant_id: str,
                proposal_id: str,
                *,
                approver_id: str,
                confirm_destructive: bool = False,
                confirm_high_cost: bool = False,
            ) -> Version:
                return Version(
                    id=f"{tenant_id}:{proposal_id}:{approver_id}",
                    project_id="proj-1",
                    version_number=2,
                    status="draft",
                    checksum="c" * 64,
                    created_at=datetime(2026, 1, 1, tzinfo=UTC),
                )

        repo = _Repo()
        cases: list[dict[str, Any]] = [
            {
                "proposal_id": " prop-1 ",
                "tenant_id": " tenant-1 ",
                "approver_id": " human-1 ",
                "confirm_destructive": True,
                "confirm_high_cost": False,
            },
            {"proposal_id": "p", "tenant_id": "   ", "approver_id": "h"},
            {"proposal_id": "", "tenant_id": "t", "approver_id": "h"},
            {"proposal_id": "p", "tenant_id": "t", "approver_id": None},
            {
                "proposal_id": "p",
                "tenant_id": "t",
                "approver_id": "h",
                "confirm_destructive": "yes",
            },
            {
                "proposal_id": "p",
                "tenant_id": "t",
                "approver_id": "h",
                "confirm_high_cost": 1,
            },
        ]
        for kwargs in cases:
            _assert_parity(
                monkeypatch,
                caplog,
                lambda kw=kwargs: approve_proposal(repo, **kw),
            )

        for current_status, target_status in [
            ("pending", "approved"),
            ("pending", "rejected"),
            ("approved", "rejected"),
            ("rejected", "approved"),
            ("pending", "pending"),
            ("bogus", "approved"),
        ]:
            outcome = _assert_parity(
                monkeypatch,
                caplog,
                lambda cs=current_status, ts=target_status: _check_approval_transition(cs, ts),
            )
            if current_status == "pending" and target_status in ("approved", "rejected"):
                assert outcome == ("ok", None)
            else:
                assert outcome[0] == "err"
                assert outcome[1][0] is ApprovalError

    def test_dashboard_canonical_expression_and_fingerprint(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
    ) -> None:
        expr = Expression(
            kind="binary",
            op="add",
            children=(
                Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="Amount", entity="Orders"),),
                ),
                Expression(kind="literal", value=12.5),
            ),
        )
        _assert_parity(monkeypatch, caplog, lambda: _canonical_expression(expr))
        opaque = Expression(kind="opaque", name="dax", value="SUM([Amount])")
        kind, canonical_opaque = _assert_parity(
            monkeypatch, caplog, lambda: _canonical_expression(opaque)
        )
        assert kind == "ok"
        assert canonical_opaque["value"] is None

        query = QuerySpec(
            from_datasource="Orders",
            select=[
                SelectItem(
                    expression=Expression(kind="field_ref", name="Region", entity="Orders"),
                    alias="Region",
                ),
                SelectItem(
                    expression=Expression(
                        kind="agg",
                        name="sum",
                        children=(Expression(kind="field_ref", name="Amount", entity="Orders"),),
                    ),
                    alias="Total",
                ),
            ],
            group_by=[Expression(kind="field_ref", name="Region", entity="Orders")],
            filters=[
                Predicate(
                    op="in",
                    expression=Expression(kind="field_ref", name="Region", entity="Orders"),
                    values=["North", "South"],
                )
            ],
            limit=250,
        )
        _assert_parity(monkeypatch, caplog, lambda: _query_fingerprint(query))

    @pytest.mark.parametrize(
        "name",
        [
            "Total Sales (USD)",
            "Gross_Margin % / Net-1 & Co.",
            "",
            "x" * 513,
            "__secret__",
            "bad$char",
            "quote'name",
            'both\'"quotes',
            "newline\nname",
            123,
            None,
        ],
    )
    def test_toolkit_validate_element_name(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        name: Any,
    ) -> None:
        outcome = _assert_parity(monkeypatch, caplog, lambda: _validate_element_name(name))
        if outcome[0] == "err":
            assert outcome[1][0] is ToolError
            assert outcome[1][2] == "TOOL_BAD_NAME"

    @pytest.mark.parametrize(
        "target",
        [
            "entity",
            "metric",
            "parameter",
            "filter",
            "relationship",
            "rls_intent",
            "dashboard",
            "bad'target",
            123,
            None,
        ],
    )
    def test_toolkit_validate_target(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        target: Any,
    ) -> None:
        outcome = _assert_parity(monkeypatch, caplog, lambda: _validate_target(target))
        if outcome[0] == "err":
            assert outcome[1][0] is ToolError
            assert outcome[1][2] == "TOOL_BAD_TARGET"


class TestBridgeHardeningAndBudgets:
    def test_invalid_mode_fails_closed(self, monkeypatch: pytest.MonkeyPatch) -> None:
        monkeypatch.setenv(rust_domain_core.MODE_ENV, "auto")
        with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
            rust_domain_core.configured_mode()

    def test_invalid_binary_paths_fail_closed(
        self, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
    ) -> None:
        for bad in ["", "relative/bin.exe", str(tmp_path / ".." / "x.exe")]:
            monkeypatch.setenv(rust_domain_core.BINARY_ENV, bad)
            with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
                rust_domain_core.configured_binary()

        monkeypatch.setattr(
            rust_domain_core.os,
            "environ",
            {rust_domain_core.BINARY_ENV: "bad\x00path"},
        )
        with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
            rust_domain_core.configured_binary()
        monkeypatch.undo()

        missing = tmp_path / "missing.exe"
        monkeypatch.setenv(rust_domain_core.BINARY_ENV, str(missing))
        with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
            rust_domain_core.configured_binary()

        if os.name == "nt":
            wrong_ext = tmp_path / "worker.bin"
            wrong_ext.write_bytes(b"binary")
            monkeypatch.setenv(rust_domain_core.BINARY_ENV, str(wrong_ext))
            with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
                rust_domain_core.configured_binary()

    def test_parse_response_rejects_malformed_and_budget_violations(self) -> None:
        deep = b"[" * (rust_domain_core.MAX_RESPONSE_DEPTH + 1) + b"]" * (
            rust_domain_core.MAX_RESPONSE_DEPTH + 1
        )
        cases = [
            b"",
            b"{",
            b'{"protocol":"wrong","status":"ok","result":1}',
            b'{"protocol":"dataviz.service_domain_core.v1","status":"ok","result":NaN}',
            b'{"protocol":"dataviz.service_domain_core.v1","status":"ok","result":1,"result":2}',
            deep,
        ]
        for raw in cases:
            with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
                rust_domain_core.parse_response(raw)

    def test_encode_request_hardening(self) -> None:
        with pytest.raises(rust_domain_core.RustServiceDomainCoreError):
            rust_domain_core.encode_request("workspace_page_size", {"limit": {1: "bad"}})

        payload_err_req = json.loads(
            rust_domain_core.encode_request(
                "proposal_canonical_sha256",
                {"payload": rust_domain_core.CanonicalPayload({"v": float("nan")})},
            )
        )
        assert payload_err_req["payload_error"] is True

    def test_rust_binary_rejects_bad_protocol_and_duplicate_keys(self) -> None:
        binary = rust_domain_core.configured_binary()
        for raw_req, expected_reason in [
            (
                b'{"protocol":"bad","op":"workspace_page_size","limit":1}',
                "bad_protocol",
            ),
            (
                b'{"protocol":"dataviz.service_domain_core.v1","op":"unknown_op"}',
                "unsupported_op",
            ),
            (
                b'{"protocol":"dataviz.service_domain_core.v1","op":"workspace_page_size","limit":1,"limit":2}',
                "json_duplicate_key",
            ),
            (
                b'{"protocol":"dataviz.service_domain_core.v1","op":"workspace_page_size","limit":1} trailing',
                "json_trailing_data",
            ),
        ]:
            proc = subprocess.run(
                [str(binary)],
                input=raw_req,
                capture_output=True,
                check=False,
                env={},
                timeout=10,
            )
            assert proc.returncode == 0
            response = json.loads(proc.stdout.decode("utf-8"))
            assert response["protocol"] == rust_domain_core.PROTOCOL
            assert response["status"] == "rejected"
            assert response["reason"] == expected_reason

    def test_shadow_mode_falls_back_when_binary_unavailable(
        self,
        monkeypatch: pytest.MonkeyPatch,
        caplog: pytest.LogCaptureFixture,
        tmp_path: Path,
    ) -> None:
        monkeypatch.setenv(rust_domain_core.MODE_ENV, "shadow")
        monkeypatch.setenv(rust_domain_core.BINARY_ENV, str(tmp_path / "missing.exe"))
        with caplog.at_level(logging.INFO, logger=rust_domain_core.__name__):
            assert _page_size(25) == 25
        assert any("status=rejected" in rec.getMessage() for rec in caplog.records)
