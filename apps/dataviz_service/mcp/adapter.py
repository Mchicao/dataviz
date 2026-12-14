
from __future__ import annotations

import json
import logging
import re
from collections.abc import Callable, Mapping
from contextvars import ContextVar
from dataclasses import dataclass, fields, is_dataclass
from datetime import UTC, datetime
from enum import Enum
from itertools import chain
from typing import Any, Literal, Protocol
from uuid import uuid4

from pydantic import BaseModel
from pydantic_core import to_json

from apps.dataviz_service.agent_tools.analysis_agent import NativeAnalysisAgent
from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.agent_tools.proposal import Proposal
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.authoring_read import (
    DEFAULT_HISTORY_LIMIT,
    AuthoringReadError,
    AuthoringReadService,
)
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
    Version,
)
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.documents import EnterpriseKnowledgeService
from apps.dataviz_service.knowledge.read import (
    DEFAULT_LIST_LIMIT,
    MAX_LIST_LIMIT,
    KnowledgeReadService,
)
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    AuthorizationService,
    Permission,
    ResourceRef,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.head import read_authoring_head
from core.authoring.batch import AuthoringBatch
from core.authoring.custom_visual_cost import estimate_presentation_operations
from core.authoring.diff import preview
from core.authoring.interaction_operations import InteractionOperation
from core.authoring.operations import Operation
from core.authoring.presentation_operations import PresentationOperation
from core.contracts.analysis import AnalysisSnapshot
from core.contracts.coherence import validate_cross_ir_coherence, validate_custom_visual_contract
from core.contracts.custom_visual import custom_visual_capabilities
from core.contracts.interaction_ir import InteractionIR
from core.contracts.knowledge import AssetKind
from core.contracts.presentation_ir import (
    PagePresentation,
    PresentationIR,
    VisualPresentation,
)
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import SemanticModel

logger = logging.getLogger("dataviz_service.mcp")

MCP_TOOL_NAMES: frozenset[str] = frozenset(
    {
        "inspect_project",
        "inspect_semantic_element",
        "search_semantic_elements",
        "list_versions",
        "list_versions_page",
        "get_authoring_version",
        "knowledge_list_assets",
        "knowledge_get_asset",
        "knowledge_get_metric",
        "connector_capabilities",
        "validate_operations",
        "preview_operations",
        "request_authoring_proposal",
        "analysis_query",
        "analysis_propose_dashboard",
        "analysis_get_snapshot",
        "analysis_replay",
        "analysis_context",
        "analysis_answer",
        "knowledge_search",
    }
)

MCP_DURABLE_WRITE_TOOLS: frozenset[str] = frozenset(
    {"analysis_propose_dashboard", "request_authoring_proposal"}
)
MCP_AUTHORING_PREVIEW_TOOLS: frozenset[str] = frozenset(
    {"validate_operations", "preview_operations"}
)

_CALLER_IDENTITY_FIELDS: frozenset[str] = frozenset(
    {
        "tenant_id",
        "organization_id",
        "actor",
        "author",
        "approver",
        "approver_id",
        "role",
        "roles",
        "scope",
        "scopes",
        "capability",
        "capabilities",
    }
)

_SERVER_DERIVED_FIELDS: frozenset[str] = frozenset(
    {
        "render_unit_budget",
        "query_cell_budget",
        "cost_report",
        "estimated_query_cells",
        "estimated_render_units",
        "requires_user_confirmation",
        "acknowledge_high_cost",
        "acknowledgement",
        "acknowledgment",
        "confirm_high_cost",
    }
)

_FORBIDDEN_CARRIER_KEYS: frozenset[str] = frozenset(
    {
        "raw_sql",
        "sql",
        "query",
        "native_query",
        "raw_query",
        "python_code",
        "script",
        "secret",
        "password",
        "token",
        "api_key",
        "access_token",
        "refresh_token",
        "connection_string",
        "dsn",
        "credentials",
    }
)

_OUTPUT_SECRET_KEYS: frozenset[str] = frozenset(
    {
        "secret",
        "password",
        "api_key",
        "access_token",
        "refresh_token",
        "connection_string",
        "secret_access_key",
        "session_token",
        "credentials",
    }
)

_SECRET_ASSIGNMENT_RE = re.compile(
    r"\b(password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|connection[_-]?string)\s*[:=]\s*\S+",
    re.IGNORECASE,
)
_USERINFO_RE = re.compile(r"://[^\s/@]+:[^\s/@]+@")
_PRIVATE_KEY_RE = re.compile(r"-----BEGIN [^-]+ PRIVATE KEY-----", re.IGNORECASE)

_MAX_OPERATION_COUNT = 200
_MAX_MESSAGE_LENGTH = 500

_SEMANTIC_SECTION: dict[str, str] = {
    "entity": "entities",
    "metric": "metrics",
    "parameter": "parameters",
    "filter": "filters",
    "relationship": "relationships",
    "rls_intent": "rls_intents",
}

_HEAD_CACHE_MAX_PROJECTS = 8
MCP_RESULT_MAX_BYTES = 65_536
MCP_RESULT_RESERVE_BYTES = 4096


def _sdk_result_fits(candidate: dict[str, Any]) -> bool:
    wire = {"content": [{"type": "text", "text": to_json(candidate, indent=2).decode()}],
            "structuredContent": candidate, "isError": False}
    return len(json.dumps(wire, ensure_ascii=True).encode()) <= (
        MCP_RESULT_MAX_BYTES - MCP_RESULT_RESERVE_BYTES
    )


class MCPStore(Protocol):

    def consume_api_request(self, tenant_id: str) -> None: ...

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]: ...

    def get_version(self, tenant_id: str, version_id: str) -> Any: ...

    def save_agent_proposal(self, proposal: Proposal) -> Proposal: ...

    def apply_authoring_operations_to_draft(
        self,
        tenant_id: str,
        project_id: str,
        *,
        principal_id: str,
        idempotency_key: str,
        base_version: int,
        base_checksum: str,
        semantic_ops: list[Operation],
        presentation_ops: list[PresentationOperation],
        interaction_ops: list[InteractionOperation],
        message: str = "",
        can_manage_rls: bool = False,
        applied_proposal_id: str | None = None,
    ) -> Version: ...


class MCPKnowledgeRepository(Protocol):

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None: ...


class MCPToolError(SanitizedServiceError):

    def __init__(self, message: str, error_code: str, status_code: int = 400) -> None:
        super().__init__(message, status_code=status_code, error_code=error_code)


@dataclass(frozen=True)
class _CanonicalHead:
    project_id: str
    version_id: str
    version_number: int
    checksum: str
    semantic: SemanticModel
    presentation: PresentationIR
    interaction: InteractionIR

    @property
    def doc_id(self) -> str:
        return self.presentation.doc_id


@dataclass(frozen=True)
class _CachedHead:

    identity: tuple[str, int, str]
    head: _CanonicalHead


def _json_safe(value: Any) -> Any:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, datetime):
        return value.isoformat()
    if is_dataclass(value) and not isinstance(value, type):
        return {field.name: _json_safe(getattr(value, field.name)) for field in fields(value)}
    if isinstance(value, Mapping):
        return {str(key): _json_safe(item) for key, item in value.items()}
    if isinstance(value, (list, tuple, set, frozenset)):
        return [_json_safe(item) for item in value]
    return value


def _reject_server_derived_field(key: str) -> None:
    if key in _SERVER_DERIVED_FIELDS:
        raise MCPToolError(
            "Server-derived cost or confirmation parameters are not accepted.",
            "MCP_SERVER_DERIVED_REJECTED",
        )


def _scan_forbidden_carriers(value: Any, *, path: str = "operations") -> None:
    if isinstance(value, Mapping):
        for key, item in value.items():
            if not isinstance(key, str):
                raise ValueError(f"{path} keys must be strings")
            normalized_key = key.casefold()
            _reject_server_derived_field(normalized_key)
            if normalized_key in _FORBIDDEN_CARRIER_KEYS:
                raise ValueError(f"{path} contains a forbidden carrier key")
            _scan_forbidden_carriers(item, path=f"{path}.{key}")
        return
    if isinstance(value, (list, tuple)):
        for index, item in enumerate(value):
            _scan_forbidden_carriers(item, path=f"{path}[{index}]")
        return
    if isinstance(value, str) and (
        _SECRET_ASSIGNMENT_RE.search(value)
        or _USERINFO_RE.search(value)
        or _PRIVATE_KEY_RE.search(value)
    ):
        raise ValueError(f"{path} contains secret-bearing material")


def _assert_output_safe(value: Any) -> Any:

    payload = _json_safe(value)

    def walk(item: Any) -> None:
        if isinstance(item, Mapping):
            for key, child in item.items():
                folded = str(key).casefold()
                if folded in _OUTPUT_SECRET_KEYS:
                    raise MCPToolError(
                        "The tool result was blocked by the output safety policy.",
                        "MCP_OUTPUT_BLOCKED",
                        500,
                    )
                walk(child)
        elif isinstance(item, list):
            for child in item:
                walk(child)
        elif isinstance(item, str) and (
            _SECRET_ASSIGNMENT_RE.search(item)
            or _USERINFO_RE.search(item)
            or _PRIVATE_KEY_RE.search(item)
        ):
            raise MCPToolError(
                "The tool result was blocked by the output safety policy.",
                "MCP_OUTPUT_BLOCKED",
                500,
            )

    walk(payload)
    json.dumps(payload, ensure_ascii=False, allow_nan=False)
    return payload


def _semantic_diff_view(diff: Any) -> dict[str, Any]:
    return {
        "is_empty": bool(diff.is_empty),
        "added": [{"target": change.target, "name": change.name} for change in diff.added],
        "removed": [{"target": change.target, "name": change.name} for change in diff.removed],
        "changed": [{"target": change.target, "name": change.name} for change in diff.changed],
    }


class DataVizMCPAdapter:

    def __init__(
        self,
        *,
        principal: Principal,
        store: MCPStore,
        authorization: AuthorizationService,
        knowledge: KnowledgeReadService | None,
        knowledge_repository: MCPKnowledgeRepository | None,
        connector_registry: Callable[[], dict[str, Any]],
        analysis: AnalysisService | None = None,
        analysis_agent: NativeAnalysisAgent | None = None,
        knowledge_search: Callable[[Principal, str, str, int], dict[str, Any]] | None = None,
        enterprise_knowledge: EnterpriseKnowledgeService | None = None,
        proposal_origin: Literal["external_agent", "native_agent"] = "external_agent",
    ) -> None:
        if not isinstance(principal, Principal):
            raise TypeError("MCP principal must be a verified Principal")
        self._principal = principal
        self._store = store
        self._authorization = authorization
        self._knowledge = knowledge
        self._knowledge_repository = knowledge_repository
        self._connector_registry = connector_registry
        self._analysis = analysis
        self._analysis_agent = analysis_agent
        self._knowledge_search = knowledge_search
        self._enterprise_knowledge = enterprise_knowledge
        if proposal_origin not in {"external_agent", "native_agent"}:
            raise ValueError("invalid server proposal origin")
        self._proposal_origin = proposal_origin
        self._proposal_quota_charged = ContextVar("mcp_proposal_quota_charged", default=False)
        self._head_cache: dict[tuple[str, str], _CachedHead] = {}

    @property
    def principal(self) -> Principal:
        return self._principal

    def analysis_query(
        self, *, project_id: str, query: dict[str, Any], version_id: str | None = None,
    ) -> AnalysisSnapshot:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if self._analysis is None:
            raise MCPToolError("Analysis is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
        return self._analysis.run(
            self._principal, project_id, QuerySpec.from_dict(query), version_id=version_id,
        )

    def analysis_get_snapshot(self, *, project_id: str, snapshot_id: str) -> AnalysisSnapshot:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if self._analysis is None or not self._analysis.persistence_enabled:
            raise MCPToolError("Analysis persistence is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
        return self._analysis.get_snapshot(self._principal, project_id, snapshot_id)

    def analysis_propose_dashboard(
        self, *, project_id: str, query: dict[str, Any], title: str, version_id: str | None = None,
    ) -> dict[str, Any]:
        self._assert_principal_active()
        if not isinstance(title, str) or not title.strip() or len(title) > 200:
            raise ValueError("title must contain between 1 and 200 characters")
        _scan_forbidden_carriers(title.strip(), path="title")
        self._authorize(project_id, Permission.AUTHOR, write_scope=True)
        if self._analysis is None:
            raise MCPToolError("Analysis is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
        quota = self._proposal_quota_charged.set(True)
        try:
            planned = self._analysis.plan_query(QuerySpec.from_dict(query))
            bridge = DashboardProposalBridge(lambda _: self)
            prepared = bridge.prepare(
                self._principal, project_id.strip(), planned, title.strip(), version_id=version_id,
            )
            snapshot = self.analysis_query(
                project_id=project_id, query=query, version_id=prepared.version_id,
            )
            if not snapshot.rows:
                raise ValueError("A dashboard proposal requires observed results")
            assert self._analysis is not None
            self._analysis.validate_snapshot(self._principal, snapshot)
            proposal = bridge(
                self._principal, project_id.strip(), snapshot,
                planned, title.strip(), prepared=prepared,
            )
            self._analysis.validate_snapshot(self._principal, snapshot)
            return {"snapshot": snapshot, **proposal}
        finally:
            self._proposal_quota_charged.reset(quota)

    def analysis_replay(self, *, project_id: str, snapshot_id: str) -> AnalysisSnapshot:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if self._analysis is None or not self._analysis.persistence_enabled:
            raise MCPToolError("Analysis persistence is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
        return self._analysis.replay(self._principal, project_id, snapshot_id)

    def analysis_context(self, *, project_id: str, version_id: str | None = None) -> dict[str, Any]:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if self._analysis is None:
            raise MCPToolError("Analysis is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
        return self._analysis.context(self._principal, project_id, version_id=version_id)

    def analysis_answer(
        self, *, project_id: str, question: str, version_id: str | None = None,
    ) -> dict[str, Any]:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if self._analysis_agent is None:
            raise MCPToolError("Analysis agent is not configured.", "MCP_AGENT_UNAVAILABLE", 503)
        return self._analysis_agent.answer(
            self._principal, project_id, question, version_id=version_id,
        )

    def knowledge_search(self, *, project_id: str, search: str, limit: int = 20) -> dict[str, Any]:
        self._assert_principal_active()
        self._authorize(project_id, Permission.READ, write_scope=False)
        if not isinstance(search, str) or not search.strip() or len(search) > 500:
            raise ValueError("search must contain 1 to 500 characters")
        if not isinstance(limit, int) or isinstance(limit, bool) or not 1 <= limit <= 100:
            raise ValueError("limit must be between 1 and 100")
        if self._enterprise_knowledge is not None:
            result = self._enterprise_knowledge.search(
                self._principal, self._resource(project_id), query=search.strip(), limit=limit,
            ).model_dump(mode="json")
        elif self._knowledge_search is not None:
            result = self._knowledge_search(self._principal, project_id, search.strip(), limit)
        else:
            raise MCPToolError("Knowledge search is not configured.", "MCP_KNOWLEDGE_UNAVAILABLE", 503)
        self._assert_principal_active()
        self._authorize_without_quota(project_id, Permission.READ, write_scope=False)
        return result

    def call(self, name: str, /, **kwargs: Any) -> Any:

        if not isinstance(name, str) or name not in MCP_TOOL_NAMES:
            raise MCPToolError("Tool is not available.", "MCP_TOOL_NOT_ALLOWED", 404)
        if set(kwargs) & _CALLER_IDENTITY_FIELDS:
            raise MCPToolError(
                "Caller-supplied identity or capability fields are not accepted.",
                "MCP_IDENTITY_SPOOF_REJECTED",
                400,
            )
        for key in kwargs:
            _reject_server_derived_field(key.casefold())
        try:
            self._assert_principal_active()
            result = getattr(self, name)(**kwargs)
            payload = _assert_output_safe(result)
            if name in {"list_versions_page", "get_authoring_version"}:
                AuthoringReadService(store=self._store, authorization=self._authorization).authorize_delivery(
                    self._principal, payload["project_id"],
                    payload["version"]["id"] if name == "get_authoring_version" else None,
                )
            return payload
        except MCPToolError:
            raise
        except AccessDeniedError as exc:
            raise MCPToolError("Access denied.", "MCP_ACCESS_DENIED", 403) from exc
        except ResourceNotFoundError as exc:
            raise MCPToolError("Resource is not available.", "MCP_RESOURCE_UNAVAILABLE", 404) from exc
        except AuthoringReadError as exc:
            raise MCPToolError(exc.message, exc.error_code, exc.status_code) from exc
        except IdempotencyConflictError as exc:
            raise MCPToolError(
                "The request conflicts with the current durable state.",
                "MCP_STATE_CONFLICT",
                409,
            ) from exc
        except (KeyError, TypeError, ValueError) as exc:
            raise MCPToolError("Invalid tool arguments.", "MCP_INVALID_ARGUMENT", 400) from exc
        except SanitizedServiceError as exc:
            raise MCPToolError("The request was rejected.", "MCP_REQUEST_REJECTED", 400) from exc
        except Exception as exc:
            logger.error("MCP tool %s failed with %s", name, type(exc).__name__)
            raise MCPToolError("The MCP tool failed.", "MCP_INTERNAL_ERROR", 500) from exc

    def _assert_principal_active(self) -> None:

        expires_at = self._principal.expires_at
        if expires_at.tzinfo is None or expires_at.tzinfo.utcoffset(expires_at) is None:
            expires_at = expires_at.replace(tzinfo=UTC)
        if expires_at <= datetime.now(UTC):
            raise MCPToolError(
                "Authentication has expired.",
                "MCP_AUTH_EXPIRED",
                401,
            )

    def _resource(self, project_id: str) -> ResourceRef:
        if not isinstance(project_id, str) or not project_id.strip():
            raise ValueError("project_id is required")
        clean = project_id.strip()
        return ResourceRef(
            tenant_id=self._principal.tenant_id,
            organization_id=self._principal.tenant_id,
            project_id=clean,
        )

    def _authorize(self, project_id: str, permission: Permission, *, write_scope: bool) -> ResourceRef:
        if self._proposal_origin != "native_agent" and not self._proposal_quota_charged.get():
            self._store.consume_api_request(self._principal.tenant_id)
        return self._authorize_without_quota(project_id, permission, write_scope=write_scope)

    def _authorize_without_quota(
        self, project_id: str, permission: Permission, *, write_scope: bool,
    ) -> ResourceRef:
        expected_scope = Scope.WRITE if write_scope else Scope.READ
        if Scope.ADMIN not in self._principal.scopes and expected_scope not in self._principal.scopes:
            raise AccessDeniedError()
        resource = self._resource(project_id)
        self._authorization.authorize(self._principal, permission, resource)
        return resource

    def _load_head(
        self, project_id: str, *, authoring: bool = False, charge: bool = True,
    ) -> _CanonicalHead:
        permission = Permission.AUTHOR if authoring else Permission.READ
        authorize = self._authorize if charge else self._authorize_without_quota
        authorize(project_id, permission, write_scope=authoring)
        head = read_authoring_head(self._store, self._principal.tenant_id, project_id.strip())
        if not isinstance(head, Mapping):
            raise ValueError("authoring head is missing")
        semantic_raw = head.get("semantic")
        presentation_raw = head.get("presentation")
        interaction_raw = head.get("interaction")
        if not all(isinstance(value, Mapping) for value in (semantic_raw, presentation_raw, interaction_raw)):
            raise ValueError("canonical three-IR head is incomplete")
        checksum = head.get("checksum")
        version_id = head.get("id")
        version_number = head.get("version_number")
        if not isinstance(checksum, str) or len(checksum) != 64:
            raise ValueError("canonical head checksum is invalid")
        if not isinstance(version_id, str) or not version_id:
            raise ValueError("canonical head version id is invalid")
        if not isinstance(version_number, int) or isinstance(version_number, bool) or version_number < 1:
            raise ValueError("canonical head version number is invalid")
        identity = (version_id, version_number, checksum)
        cache_key = (self._principal.tenant_id, project_id.strip())
        cached = self._head_cache.get(cache_key)
        if cached is not None and cached.identity == identity:
            return cached.head
        semantic = SemanticModel.from_dict(semantic_raw)
        presentation = PresentationIR.from_dict(presentation_raw)
        interaction = InteractionIR.from_dict(interaction_raw)
        validate_cross_ir_coherence(semantic, presentation, interaction)
        derived = publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
        )
        if checksum != derived:
            raise IdempotencyConflictError("canonical head checksum mismatch")
        canonical = _CanonicalHead(
            project_id=project_id.strip(),
            version_id=version_id,
            version_number=version_number,
            checksum=checksum,
            semantic=semantic,
            presentation=presentation,
            interaction=interaction,
        )
        self._head_cache[cache_key] = _CachedHead(identity=identity, head=canonical)
        if len(self._head_cache) > _HEAD_CACHE_MAX_PROJECTS:
            self._head_cache.pop(next(iter(self._head_cache)))
        return canonical

    @staticmethod
    def _decode_operations(
        semantic_ops: list[dict[str, Any]] | None,
        presentation_ops: list[dict[str, Any]] | None,
        interaction_ops: list[dict[str, Any]] | None,
    ) -> tuple[list[Operation], list[PresentationOperation], list[InteractionOperation]]:
        raw_groups: tuple[object, ...] = (
            semantic_ops or [],
            presentation_ops or [],
            interaction_ops or [],
        )
        if any(not isinstance(group, list) for group in raw_groups):
            raise TypeError("operation groups must be arrays")
        _scan_forbidden_carriers(raw_groups)
        total = sum(len(group) for group in raw_groups if isinstance(group, list))
        if total < 1:
            raise ValueError("at least one typed operation is required")
        if total > _MAX_OPERATION_COUNT:
            raise ValueError("too many operations")
        semantic = [Operation.from_dict(item) for item in raw_groups[0]]
        presentation = [
            PresentationOperation.from_dict(item) for item in raw_groups[1]
        ]
        for operation in presentation:
            if operation.kind == "remove":
                continue
            payload = operation.payload
            if isinstance(payload, VisualPresentation):
                visuals = (payload,)
                page_id = operation.page_id
            elif isinstance(payload, PagePresentation):
                visuals = payload.visuals
                page_id = payload.page_id
            else:
                continue
            for visual in visuals:
                validate_custom_visual_contract(visual, page_id or "", require_spec=True)
        interaction = [
            InteractionOperation.from_dict(item) for item in raw_groups[2]
        ]
        if any(operation.target == "rls_intent" for operation in semantic):
            raise AccessDeniedError("Agents cannot mutate semantic RLS policy.")
        return semantic, presentation, interaction

    @staticmethod
    def _candidate(
        head: _CanonicalHead,
        semantic_ops: list[Operation],
        presentation_ops: list[PresentationOperation],
        interaction_ops: list[InteractionOperation],
    ) -> tuple[SemanticModel, PresentationIR, InteractionIR, str]:
        batch = AuthoringBatch(
            head.semantic,
            head.presentation,
            head.interaction,
            semantic_ops,
            presentation_ops,
            interaction_ops,
        )
        semantic, presentation, interaction = batch.semantic, batch.presentation, batch.interaction
        if presentation is None or interaction is None:
            raise ValueError("canonical three-IR head is incomplete")
        checksum = publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
        )
        return semantic, presentation, interaction, checksum

    def authoring_head_context(self, *, project_id: str) -> dict[str, Any]:
        self._assert_principal_active()
        resource = self._authorize(project_id, Permission.READ, write_scope=False)
        head = self._load_head(project_id, authoring=True, charge=False)
        self._authorization.authorize(
            self._principal, Permission.READ, resource.model_copy(update={"version_id": head.version_id}),
        )
        return {
            "id": head.version_id, "version_number": head.version_number, "checksum": head.checksum,
            "semantic": head.semantic.to_dict(), "presentation": head.presentation.to_dict(),
            "interaction": head.interaction.to_dict(),
        }

    @staticmethod
    def _assert_expected_base(
        head: _CanonicalHead, *, expected_base_version_id: str | None,
        expected_base_version: int | None, expected_base_checksum: str | None,
    ) -> None:
        if ((expected_base_version_id is not None and head.version_id != expected_base_version_id)
                or (expected_base_version is not None and head.version_number != expected_base_version)
                or (expected_base_checksum is not None and head.checksum != expected_base_checksum)):
            raise IdempotencyConflictError("El proyecto cambió después del preflight o preview.")

    def inspect_project(self, *, project_id: str) -> dict[str, Any]:
        head = self._load_head(project_id)
        model = head.semantic
        return {
            "project_id": head.project_id,
            "doc_id": head.doc_id,
            "custom_visual_capabilities": custom_visual_capabilities(),
            "head": {
                "id": head.version_id,
                "version_number": head.version_number,
                "checksum": head.checksum,
            },
            "semantic": {
                "name": model.name,
                "schema_version": model.schema_version,
                "counts": {
                    attribute: len(getattr(model, attribute))
                    for attribute in _SEMANTIC_SECTION.values()
                },
            },
            "presentation": {
                "schema_version": head.presentation.schema_version,
                "page_count": len(head.presentation.pages),
                "pages": [
                    {"page_id": page.page_id, "name": page.name, "visual_count": len(page.visuals)}
                    for page in head.presentation.pages
                ],
            },
            "interaction": {
                "schema_version": head.interaction.schema_version,
                "page_count": len(head.interaction.pages),
                "global_filter_count": len(head.interaction.global_filters),
            },
        }

    def inspect_semantic_element(self, *, project_id: str, target: str, name: str) -> dict[str, Any]:
        head = self._load_head(project_id)
        if target not in _SEMANTIC_SECTION:
            raise ValueError("unknown semantic target")
        if not isinstance(name, str) or not name.strip():
            raise ValueError("name is required")
        section = getattr(head.semantic, _SEMANTIC_SECTION[target])
        element = next((item for item in section if item.name == name.strip()), None)
        if element is None:
            raise ResourceNotFoundError(target, name.strip())
        return {
            "project_id": head.project_id,
            "version_number": head.version_number,
            "target": target,
            "name": name.strip(),
            "data": element,
        }

    def search_semantic_elements(
        self, *, project_id: str, search: str = "", target: Literal["entity", "field", "metric"] | None = None,
        entity: str | None = None, limit: int = 50, offset: int = 0, version_id: str | None = None,
    ) -> dict[str, Any]:
        if not isinstance(search, str) or len(search) > 200:
            raise ValueError("search must contain at most 200 characters")
        if target is not None and target not in {"entity", "field", "metric"}:
            raise ValueError("unknown discovery target")
        if entity is not None and (not isinstance(entity, str) or not entity.strip() or len(entity) > 512):
            raise ValueError("entity must contain between 1 and 512 characters")
        if not isinstance(limit, int) or isinstance(limit, bool) or not 1 <= limit <= 100:
            raise ValueError("limit must be between 1 and 100")
        if not isinstance(offset, int) or isinstance(offset, bool) or offset < 0:
            raise ValueError("offset must be a nonnegative integer")
        if version_id is not None and (not isinstance(version_id, str) or not version_id.strip()):
            raise ValueError("version_id must not be empty")
        head = self._load_head(project_id)
        if version_id is not None and version_id.strip() != head.version_id:
            if not self._version_belongs_to_project(version_id.strip(), head.project_id):
                raise ResourceNotFoundError("Version", version_id)
            raise IdempotencyConflictError("Discovery requires the current canonical head; restart pagination.")
        needle = search.strip().casefold()
        entity_filter = entity.strip() if entity is not None else None
        candidates = chain(
            (("entity", item.name, item) for item in head.semantic.entities),
            (("field", owner.name, item) for owner in head.semantic.entities for item in owner.fields),
            (("metric", item.entity, item) for item in head.semantic.metrics),
        )
        items: list[dict[str, Any]] = []
        total = 0
        used_bytes = 0
        truncated_by_budget = False
        for kind, owner, item in candidates:
            if (target is not None and kind != target) or (entity_filter is not None and owner != entity_filter):
                continue
            if needle and not any(needle in value.casefold() for value in (item.name, owner, item.description)):
                continue
            total += 1
            if total <= offset or len(items) == limit or truncated_by_budget:
                continue
            summary = {
                "target": kind, "name": item.name, "entity": owner,
                "hidden": item.hidden, "description": item.description[:256],
                "description_truncated": len(item.description) > 256,
            }
            if kind == "entity":
                summary["field_count"] = len(item.fields)
            else:
                summary["data_type"] = item.data_type.value
            size = len(json.dumps(summary, ensure_ascii=False, allow_nan=False).encode("utf-8")) + 2
            if used_bytes + size > 60_000:
                if not items:
                    raise MCPToolError("A semantic identity exceeds the discovery response budget.", "MCP_DISCOVERY_TOO_LARGE", 413)
                truncated_by_budget = True
                continue
            used_bytes += size
            items.append(summary)
        has_more = offset + len(items) < total
        result = {
            "project_id": head.project_id, "version_id": head.version_id,
            "version_number": head.version_number, "checksum": head.checksum,
            "search": search.strip(), "target": target, "entity": entity_filter,
            "limit": limit, "offset": offset, "total": total, "items": items,
            "has_more": has_more, "next_offset": offset + len(items) if has_more else None,
            "truncated_by_budget": truncated_by_budget,
        }
        self._assert_principal_active()
        resource = self._authorize_without_quota(head.project_id, Permission.READ, write_scope=False)
        self._authorization.authorize(self._principal, Permission.READ, resource.model_copy(update={"version_id": head.version_id}))
        def page(count: int) -> dict[str, Any]:
            more = offset + count < total
            return {**result, "items": items[:count], "has_more": more,
                    "next_offset": offset + count if more else None,
                    "truncated_by_budget": truncated_by_budget or count < len(items)}

        if not _sdk_result_fits(result):
            lower, upper = 0, len(items)
            while lower < upper:
                middle = (lower + upper + 1) // 2
                if _sdk_result_fits(page(middle)):
                    lower = middle
                else:
                    upper = middle - 1
            if lower == 0:
                raise MCPToolError("Semantic discovery exceeds the response budget.", "MCP_DISCOVERY_TOO_LARGE", 413)
            result = page(lower)
        return result

    def list_versions(self, *, project_id: str) -> dict[str, Any]:
        self._authorize(project_id, Permission.READ, write_scope=False)
        tenant_id = self._principal.tenant_id
        project_id = project_id.strip()
        get_history = getattr(self._store, "get_authoring_history_summaries", None)
        if callable(get_history):
            state = get_history(tenant_id, project_id)
        else:
            state = self._store.get_authoring_state(tenant_id, project_id)
        history = state.get("history")
        if not isinstance(history, list):
            raise ValueError("version history is invalid")
        result = {
            "project_id": project_id.strip(),
            "published_version": state.get("published_version"),
            "versions": [
                {
                    "id": row.get("id"),
                    "version_number": row.get("version_number"),
                    "checksum": row.get("checksum"),
                    "parent_version_id": row.get("parent_version_id"),
                    "created_by": row.get("created_by"),
                    "message": row.get("message"),
                    "created_at": row.get("created_at"),
                }
                for row in history
                if isinstance(row, Mapping)
            ],
        }
        self.authorize_read_delivery(project_id)
        return result

    def authorize_read_delivery(self, project_id: str, version_id: str | None = None) -> None:
        AuthoringReadService(store=self._store, authorization=self._authorization).authorize_delivery(
            self._principal, project_id, version_id,
        )

    def authorize_authoring_delivery(self, project_id: str) -> None:
        try:
            self._assert_principal_active()
        except MCPToolError as exc:
            raise AccessDeniedError("Authentication has expired.") from exc
        self._authorize_without_quota(project_id, Permission.AUTHOR, write_scope=True)

    def list_versions_page(
        self, *, project_id: str, limit: int = DEFAULT_HISTORY_LIMIT, cursor: str | None = None,
    ) -> dict[str, Any]:
        service = AuthoringReadService(store=self._store, authorization=self._authorization)
        result = _assert_output_safe(service.list_versions_page(
            self._principal, project_id, limit=limit, cursor=cursor,
        ))
        if not _sdk_result_fits(result):
            lower, upper = 0, len(result["versions"])
            while lower < upper:
                middle = (lower + upper + 1) // 2
                candidate = service.resize_page(result, self._principal.tenant_id, middle)
                if _sdk_result_fits(candidate):
                    lower = middle
                else:
                    upper = middle - 1
            if lower == 0:
                raise MCPToolError(
                    "A history identity exceeds the response budget.", "MCP_HISTORY_TOO_LARGE", 413,
                )
            result = service.resize_page(result, self._principal.tenant_id, lower)
        service.authorize_delivery(self._principal, result["project_id"])
        return result

    def get_authoring_version(self, *, project_id: str, version_id: str) -> dict[str, Any]:
        service = AuthoringReadService(store=self._store, authorization=self._authorization)
        result = _assert_output_safe(service.get_authoring_version(self._principal, project_id, version_id))
        if not _sdk_result_fits(result):
            raise MCPToolError(
                "The complete version exceeds the response budget.", "MCP_VERSION_TOO_LARGE", 413,
            )
        service.authorize_delivery(self._principal, result["project_id"], result["version"]["id"])
        return result

    def _version_belongs_to_project(self, version_id: str | None, project_id: str) -> bool:
        if not version_id:
            return False
        try:
            version = self._store.get_version(self._principal.tenant_id, version_id)
        except ResourceNotFoundError:
            return False
        return getattr(version, "project_id", None) == project_id

    def knowledge_list_assets(
        self,
        *,
        project_id: str,
        asset_kind: str | None = None,
        limit: int = DEFAULT_LIST_LIMIT,
        offset: int = 0,
    ) -> dict[str, Any]:

        resource = self._authorize(project_id, Permission.READ, write_scope=False)
        if self._knowledge is None:
            raise MCPToolError("Knowledge is not configured.", "MCP_KNOWLEDGE_UNAVAILABLE", 503)
        kind = None if asset_kind is None else AssetKind(asset_kind)
        if not isinstance(limit, int) or isinstance(limit, bool):
            raise TypeError("limit must be an integer")
        if not isinstance(offset, int) or isinstance(offset, bool):
            raise TypeError("offset must be an integer")
        if offset < 0:
            raise ValueError("offset must be non-negative")
        effective_limit = max(1, min(limit, MAX_LIST_LIMIT))
        envelope = self._knowledge.list_assets(
            self._principal, resource, project_id=project_id.strip(), asset_kind=kind,
            limit=effective_limit, offset=offset,
        )
        return {
            "schema_version": envelope.schema_version,
            "as_of": envelope.as_of,
            "project_id": project_id.strip(),
            "asset_kind": envelope.asset_kind,
            "limit": effective_limit,
            "offset": offset,
            "has_more": envelope.has_more,
            "items": envelope.items,
        }

    def knowledge_get_asset(self, *, project_id: str, asset_id: str) -> dict[str, Any]:
        resource = self._authorize(project_id, Permission.READ, write_scope=False)
        if self._knowledge is None or self._knowledge_repository is None:
            raise MCPToolError("Knowledge is not configured.", "MCP_KNOWLEDGE_UNAVAILABLE", 503)
        version_id = self._knowledge_repository.get_asset_version_ref(
            self._principal.tenant_id, asset_id
        )
        if not self._version_belongs_to_project(version_id, project_id.strip()):
            raise ResourceNotFoundError("asset", asset_id)
        envelope = self._knowledge.get_asset(
            self._principal,
            resource,
            asset_id=asset_id,
        )
        return {
            "schema_version": envelope.schema_version,
            "as_of": envelope.as_of,
            "project_id": project_id.strip(),
            "asset": envelope.asset,
        }

    def knowledge_get_metric(self, *, project_id: str, metric_id: str) -> dict[str, Any]:
        resource = self._authorize(project_id, Permission.READ, write_scope=False)
        if self._knowledge is None:
            raise MCPToolError("Knowledge is not configured.", "MCP_KNOWLEDGE_UNAVAILABLE", 503)
        envelope = self._knowledge.get_metric(
            self._principal,
            resource,
            metric_id=metric_id,
            project_id=project_id.strip(),
        )
        version_id = envelope.metric.get("canonical_version_id")
        if not isinstance(version_id, str) or not self._version_belongs_to_project(
            version_id, project_id.strip()
        ):
            raise ResourceNotFoundError("metric", metric_id)
        return {
            "schema_version": envelope.schema_version,
            "as_of": envelope.as_of,
            "project_id": project_id.strip(),
            "metric": envelope.metric,
            "used_by": envelope.used_by,
            "business_rules": envelope.business_rules,
            "insights": envelope.insights,
            "lineage_depth": envelope.lineage_depth,
            "lineage_truncated": envelope.lineage_truncated,
        }

    def connector_capabilities(self, *, project_id: str) -> dict[str, Any]:
        self._authorize(project_id, Permission.READ, write_scope=False)
        return self._connector_registry()

    def _prepare_operations(
        self,
        project_id: str,
        *,
        semantic_ops: list[dict[str, Any]] | None,
        presentation_ops: list[dict[str, Any]] | None,
        interaction_ops: list[dict[str, Any]] | None,
        expected_base_version_id: str | None = None,
        expected_base_version: int | None = None,
        expected_base_checksum: str | None = None,
    ) -> tuple[
        _CanonicalHead,
        list[Operation],
        list[PresentationOperation],
        list[InteractionOperation],
        SemanticModel,
        PresentationIR,
        InteractionIR,
        str,
    ]:
        head = self._load_head(project_id, authoring=True)
        semantic, presentation, interaction = self._decode_operations(
            semantic_ops, presentation_ops, interaction_ops
        )
        self._assert_expected_base(
            head, expected_base_version_id=expected_base_version_id,
            expected_base_version=expected_base_version, expected_base_checksum=expected_base_checksum,
        )
        candidate_semantic, candidate_presentation, candidate_interaction, checksum = self._candidate(
            head, semantic, presentation, interaction
        )
        return (
            head,
            semantic,
            presentation,
            interaction,
            candidate_semantic,
            candidate_presentation,
            candidate_interaction,
            checksum,
        )

    def validate_operations(
        self,
        *,
        project_id: str,
        semantic_ops: list[dict[str, Any]] | None = None,
        presentation_ops: list[dict[str, Any]] | None = None,
        interaction_ops: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        prepared = self._prepare_operations(
            project_id,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
        )
        head, semantic, presentation, interaction, *_, candidate_checksum = prepared
        return {
            "ok": True,
            "project_id": head.project_id,
            "base_version": head.version_number,
            "base_checksum": head.checksum,
            "candidate_checksum": candidate_checksum,
            "operation_counts": {
                "semantic": len(semantic),
                "presentation": len(presentation),
                "interaction": len(interaction),
            },
            "cost_report": estimate_presentation_operations(presentation).to_dict(),
        }

    def preview_operations(
        self,
        *,
        project_id: str,
        semantic_ops: list[dict[str, Any]] | None = None,
        presentation_ops: list[dict[str, Any]] | None = None,
        interaction_ops: list[dict[str, Any]] | None = None,
        expected_base_version_id: str | None = None,
        expected_base_version: int | None = None,
        expected_base_checksum: str | None = None,
    ) -> dict[str, Any]:
        prepared = self._prepare_operations(
            project_id,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
            expected_base_version_id=expected_base_version_id,
            expected_base_version=expected_base_version,
            expected_base_checksum=expected_base_checksum,
        )
        head, semantic, presentation, interaction, *_, candidate_checksum = prepared
        semantic_diff = preview(head.semantic, semantic)
        return {
            "project_id": head.project_id,
            "base_version": head.version_number,
            "base_checksum": head.checksum,
            "candidate_checksum": candidate_checksum,
            "semantic_diff": _semantic_diff_view(semantic_diff),
            "presentation_operations": [operation.to_dict() for operation in presentation],
            "interaction_operations": [operation.to_dict() for operation in interaction],
            "cost_report": estimate_presentation_operations(presentation).to_dict(),
        }

    def request_authoring_proposal(
        self,
        *,
        project_id: str,
        message: str = "",
        semantic_ops: list[dict[str, Any]] | None = None,
        presentation_ops: list[dict[str, Any]] | None = None,
        interaction_ops: list[dict[str, Any]] | None = None,
        expected_base_checksum: str | None = None,
        expected_base_version_id: str | None = None,
        expected_base_version: int | None = None,
        analysis_snapshot: AnalysisSnapshot | None = None,
    ) -> dict[str, Any]:
        if not isinstance(message, str) or len(message) > _MAX_MESSAGE_LENGTH:
            raise ValueError("invalid proposal message")
        _scan_forbidden_carriers(message, path="message")
        prepared = self._prepare_operations(
            project_id,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
            expected_base_version_id=expected_base_version_id,
            expected_base_version=expected_base_version,
            expected_base_checksum=expected_base_checksum,
        )
        (
            head,
            semantic,
            presentation,
            interaction,
            candidate_semantic,
            candidate_presentation,
            candidate_interaction,
            _,
        ) = prepared
        proposal = Proposal(
            proposal_id=uuid4().hex,
            doc_id=head.doc_id,
            tenant_id=self._principal.tenant_id,
            project_id=head.project_id,
            base_version=head.version_number,
            base_checksum=head.checksum,
            head_checksum=head.checksum,
            message=message,
            ops=tuple(semantic),
            presentation_ops=tuple(presentation),
            interaction_ops=tuple(interaction),
            diff=preview(head.semantic, semantic),
            created_at=datetime.now(UTC).isoformat(),
            author=self._principal.id,
            origin=self._proposal_origin,
            candidate_semantic=candidate_semantic,
            candidate_presentation=candidate_presentation,
            candidate_interaction=candidate_interaction,
        )
        self._validate_authoring_evidence(analysis_snapshot, head.project_id)
        persisted = self._store.save_agent_proposal(proposal)
        summary = persisted.summary()
        cost = estimate_presentation_operations(persisted.presentation_ops)
        cost_report = cost.to_dict()
        if cost.requires_user_confirmation or not self._authorization.is_apply_authoring_authorized(
            self._principal, self._resource(head.project_id)
        ):
            return {"persisted": True, "cost_report": cost_report, **summary}
        applied = self._apply_validated_operations_to_head(
            head, semantic, presentation, interaction, proposal.proposal_id, proposal.message,
            analysis_snapshot=analysis_snapshot,
        )
        return {
            "persisted": True,
            "cost_report": cost_report,
            **summary,
            "status": "applied",
            "applied_version_id": applied.id,
            "applied_version_number": applied.version_number,
            "applied_checksum": applied.checksum,
        }

    def _validate_authoring_evidence(
        self, snapshot: AnalysisSnapshot | None, project_id: str, *, applying: bool = False,
    ) -> None:
        if snapshot is not None:
            if self._analysis is None:
                raise MCPToolError("Analysis is not configured.", "MCP_ANALYSIS_UNAVAILABLE", 503)
            self._analysis.validate_snapshot(self._principal, snapshot)
        resource = self._resource(project_id)
        self._authorization.authorize(self._principal, Permission.AUTHOR, resource)
        if applying:
            self._authorization.authorize_apply_authoring(self._principal, resource)
        if snapshot is not None and snapshot.expires_at <= datetime.now(UTC):
            raise AccessDeniedError()
        self._assert_principal_active()

    def _apply_validated_operations_to_head(
        self,
        head: _CanonicalHead,
        semantic_ops: list[Operation],
        presentation_ops: list[PresentationOperation],
        interaction_ops: list[InteractionOperation],
        proposal_id: str,
        message: str,
        *, analysis_snapshot: AnalysisSnapshot | None = None,
    ) -> Version:
        self._authorization.authorize_apply_authoring(
            self._principal, self._resource(head.project_id)
        )
        self._validate_authoring_evidence(analysis_snapshot, head.project_id, applying=True)
        return self._store.apply_authoring_operations_to_draft(
            self._principal.tenant_id,
            head.project_id,
            principal_id=self._principal.id,
            idempotency_key=f"{APPLY_AUTHORING_PERMISSION}-proposal-{proposal_id}",
            base_version=head.version_number,
            base_checksum=head.checksum,
            semantic_ops=list(semantic_ops),
            presentation_ops=list(presentation_ops),
            interaction_ops=list(interaction_ops),
            message=message,
            can_manage_rls=False,
            applied_proposal_id=proposal_id,
        )

__all__ = [
    "DataVizMCPAdapter",
    "MCPStore",
    "MCPToolError",
    "MCP_TOOL_NAMES",
    "MCP_DURABLE_WRITE_TOOLS",
    "MCP_AUTHORING_PREVIEW_TOOLS",
]
