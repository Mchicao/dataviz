
from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Annotated, Any, Literal

from mcp.server import MCPServer
from mcp.server.context import CallNext, HandlerResult, ServerRequestContext
from mcp.server.mcpserver.exceptions import ToolError
from mcp.shared.exceptions import MCPError
from mcp.types import METHOD_NOT_FOUND, CallToolResult, TextContent, ToolAnnotations
from pydantic import Field

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisProvider, NativeAnalysisAgent
from apps.dataviz_service.analysis.repository import AnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.authoring_read import (
    DEFAULT_HISTORY_LIMIT,
    MAX_HISTORY_CURSOR_LENGTH,
    MAX_HISTORY_LIMIT,
)
from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.env_secrets import read_secret
from apps.dataviz_service.knowledge.documents import DocumentRepository, EnterpriseKnowledgeService
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.read import KnowledgeReadService
from apps.dataviz_service.mcp.adapter import (
    MCP_AUTHORING_PREVIEW_TOOLS,
    MCP_DURABLE_WRITE_TOOLS,
    DataVizMCPAdapter,
    MCPToolError,
)
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.security.authorization import AuthorizationService
from apps.dataviz_service.security.identity import JWTVerifier
from apps.dataviz_service.storage.postgres import PostgresStore

MCP_SERVER_VERSION = "1.0.0"


@dataclass(frozen=True)
class MCPSettings:

    database_url: str = field(repr=False)
    jwks_by_issuer: dict[str, dict[str, Any]]
    audiences: tuple[str, ...]
    oidc_token: str = field(repr=False)

    @classmethod
    def from_environment(cls) -> MCPSettings:
        jwks_raw = read_secret("DATAVIZ_JWKS_JSON")
        try:
            jwks = json.loads(jwks_raw)
        except json.JSONDecodeError as exc:
            raise ValueError("DATAVIZ_JWKS_JSON must be valid JSON") from exc
        if not isinstance(jwks, dict) or not jwks:
            raise ValueError("DATAVIZ_JWKS_JSON must map issuers to JWKS documents")
        normalized: dict[str, dict[str, Any]] = {}
        for issuer, document in jwks.items():
            if not isinstance(issuer, str) or not issuer.strip() or not isinstance(document, dict):
                raise ValueError("DATAVIZ_JWKS_JSON must map issuers to JWKS documents")
            normalized[issuer.strip()] = document
        audiences = tuple(
            dict.fromkeys(value.strip() for value in read_secret("DATAVIZ_OIDC_AUDIENCES").split(",") if value.strip())
        )
        if not audiences or "*" in audiences:
            raise ValueError("DATAVIZ_OIDC_AUDIENCES must contain explicit values")
        return cls(
            database_url=read_secret("DATAVIZ_DATABASE_URL"),
            jwks_by_issuer=normalized,
            audiences=audiences,
            oidc_token=read_secret("DATAVIZ_MCP_OIDC_TOKEN"),
        )


def build_production_adapter(
    settings: MCPSettings, *, document_repository: DocumentRepository | None = None,
    analysis_provider: AnalysisProvider | None = None,
    analysis_repository: AnalysisRepository | None = None,
) -> tuple[DataVizMCPAdapter, PostgresStore]:

    verifier = JWTVerifier(
        jwks_by_issuer=settings.jwks_by_issuer,
        trusted_audiences=set(settings.audiences),
    )
    principal = verifier.verify(settings.oidc_token)
    store = PostgresStore(
        settings.database_url,
        require_restricted_runtime_login=True,
    )
    authorization = AuthorizationService(store)
    knowledge_repository = PostgresKnowledgeRegistry(store)
    knowledge = KnowledgeReadService(
        authorization=authorization,
        repository=knowledge_repository,
        project_authority=knowledge_repository,
    )
    analysis = AnalysisService(authorization=authorization, store=store, repository=analysis_repository)
    enterprise_knowledge = EnterpriseKnowledgeService(
        authorization=authorization, repository=document_repository,
    ) if document_repository is not None else None
    analysis_agent = NativeAnalysisAgent(
        analysis=analysis, provider=analysis_provider, enterprise_knowledge=enterprise_knowledge,
    ) if analysis_provider is not None else None
    return (
        DataVizMCPAdapter(
            principal=principal,
            store=store,
            authorization=authorization,
            knowledge=knowledge,
            knowledge_repository=knowledge_repository,
            connector_registry=to_registry_dict,
            analysis=analysis,
            analysis_agent=analysis_agent,
            enterprise_knowledge=enterprise_knowledge,
        ),
        store,
    )


def _invoke(adapter: DataVizMCPAdapter, name: str, /, **kwargs: Any) -> Any:
    try:
        return adapter.call(name, **kwargs)
    except MCPToolError as exc:
        raise ToolError(f"{exc.error_code}: {exc.message}") from None


def build_server(adapter: DataVizMCPAdapter) -> MCPServer:

    read_only = ToolAnnotations(
        read_only_hint=True,
        destructive_hint=False,
        idempotent_hint=True,
        open_world_hint=False,
    )
    read_snapshotting = ToolAnnotations(
        read_only_hint=True,
        destructive_hint=False,
        idempotent_hint=False,
        open_world_hint=False,
    )
    additive_write = ToolAnnotations(
        read_only_hint=False,
        destructive_hint=False,
        idempotent_hint=False,
        open_world_hint=False,
    )

    server = MCPServer(
        name="dataviz",
        title="DataVIZ",
        description=(
            "Governed DataVIZ authoring adapter. Read canonical BI content and Knowledge, "
            "validate/preview typed operations, and request durable proposals."
        ),
        instructions=(
            "DataVIZ governed BI access. Analytical queries run through a closed set of typed "
            "query ASTs only: free-form SQL, secrets, and caller identity are never accepted "
            "(identity comes from the process OIDC token). Read the canonical semantic model, "
            "Knowledge, and immutable analysis snapshots; returned evidence keeps provenance "
            "(source project, version, and snapshot). Validate and preview authoring operations "
            "against the current head, and record mutations as pending proposals awaiting human "
            "approval. Direct draft changes require the explicit apply_authoring grant. "
            "inspect_project returns custom_visual_capabilities. For custom_visual_spec 2.0.0, "
            "declare max_data_points (1–50000) and 1–6 layers. Use Cartesian marks (bar, line, "
            "area, point, text, rect or rule) with left/right axes, or only arc layers with "
            "theta_role and color_role. For arcs, inner_radius is 0 for pie or up to 0.9 for "
            "donut. Optional label_role adds one render unit per row. Bind canonical roles and "
            "set optional selection.role to a layer role. Above 5000 render units or 20000 query "
            "cells per visual, human confirmation is mandatory even with a grant. This server "
            "never publishes, approves, or rolls back changes."
        ),
        version=MCP_SERVER_VERSION,
        subscriptions=False,
    )

    handlers = getattr(server._lowlevel_server, "_request_handlers", None)
    if handlers is not None:
        for method in (
            "prompts/list",
            "prompts/get",
            "resources/list",
            "resources/read",
            "resources/templates/list",
        ):
            handlers.pop(method, None)

    async def reject_unknown_arguments(
        ctx: ServerRequestContext[Any, Any], call_next: CallNext,
    ) -> HandlerResult:
        if ctx.method == "tools/call" and isinstance(ctx.params, dict):
            name = ctx.params.get("name")
            tool = None
            if isinstance(name, str):
                tool = next((tool for tool in await server.list_tools()
                             if tool.name == name), None)
                if tool is None:
                    raise MCPError(code=METHOD_NOT_FOUND, message="Method not found", data=name)
            arguments = ctx.params.get("arguments", {})
            if tool is not None and isinstance(arguments, dict):
                if arguments.keys() - tool.input_schema.get("properties", {}).keys():
                    return CallToolResult(
                        content=[TextContent(type="text", text="MCP_INVALID_ARGUMENT: Unknown tool arguments.")],
                        is_error=True,
                    )
        result = await call_next(ctx)
        if (ctx.method == "tools/call" and isinstance(ctx.params, dict)
                and isinstance(result, dict) and not result.get("isError", False)
                and ctx.params.get("name") not in MCP_DURABLE_WRITE_TOOLS):
            arguments = ctx.params.get("arguments")
            if not isinstance(arguments, dict):
                arguments = {}
            try:
                if ctx.params.get("name") in MCP_AUTHORING_PREVIEW_TOOLS:
                    adapter.authorize_authoring_delivery(arguments.get("project_id", ""))
                else:
                    adapter.authorize_read_delivery(
                        arguments.get("project_id", ""), arguments.get("version_id"))
            except AccessDeniedError:
                return CallToolResult(
                    content=[TextContent(type="text", text="MCP_ACCESS_DENIED: Access denied.")],
                    is_error=True,
                )
        if ctx.method == "tools/list" and isinstance(result, dict):
            for tool in result["tools"]:
                tool["inputSchema"]["additionalProperties"] = False
        return result

    server.middleware.append(reject_unknown_arguments)

    @server.tool(
        name="analysis_query",
        title="Run typed analysis",
        description=(
            "Run a typed QuerySpec with API authorization and RLS; returns rows plus an evidence "
            "snapshot id (persisted when configured). Workflow: call analysis_context first to get "
            "the authorized semantic model and version; reference only fields/entities from it; "
            "then call analysis_query; use analysis_get_snapshot with the returned snapshot_id to "
            "cite evidence. Example query: "
            '{"from_datasource":"orders","select":[{"alias":"region","expression":'
            '{"kind":"field_ref","entity":"orders","name":"region"}},{"alias":"total",'
            '"expression":{"kind":"agg","name":"sum","children":['
            '{"kind":"field_ref","entity":"orders","name":"amount"}]}}],'
            '"group_by":[{"kind":"field_ref","entity":"orders","name":"region"}],"limit":100} '
            "Filters are optional top-level predicates over a field_ref expression with a values "
            "array, combined with AND; no nested boolean trees. Comparisons: eq, ne, gt, gte, lt, lte; "
            "membership: in, not_in; inclusive range: between; text: contains, not_contains, "
            "starts_with, not_starts_with, ends_with, not_ends_with. Null tests is_null/is_not_null "
            "require an empty values array. For a temporal field, relative_date takes "
            "[direction, count, unit, include_today]. Use last/this/next, a positive integer "
            "(one for this), day/week/month/year/calendar_week/calendar_month/calendar_year, "
            "and a boolean. Count cannot exceed 1000. Use this with day or a calendar unit "
            "and true. For other calendar ranges use false. The server anchors "
            "the range to the UTC day. A ratio metric uses kind measure_ref and its metric "
            "name directly, not divided filters."
        ),
        annotations=read_snapshotting,
    )
    def analysis_query(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        query: Annotated[
            dict[str, Any],
            Field(description="Typed QuerySpec dictionary containing from_datasource, select, and optional filters, group_by, and limit."),
        ],
        version_id: Annotated[
            str | None,
            Field(default=None, description="Optional target version identifier; defaults to current canonical head."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_query", project_id=project_id, query=query, version_id=version_id)

    @server.tool(
        name="analysis_propose_dashboard",
        title="Propose dashboard from analysis",
        description=(
            "Run an authorized typed QuerySpec and create a dashboard preview and pending proposal "
            "for human review. Workflow: confirm field/entity names with analysis_context and test "
            "the query with analysis_query first, then propose. Requires read and authoring "
            "permissions. Use simple aggregates with explicit field entities, at most eight columns "
            "and one selected grouping dimension; no parameters, selections or sort. Filter ops "
            "must be eq, ne, in, not_in, gt, lt, between; other analysis filters cannot be "
            "translated to a dashboard proposal. Applies "
            "directly only with the explicit apply_authoring grant; otherwise the proposal stays "
            "pending. Each successful call creates a new proposal; retrying may create duplicates."
        ),
        annotations=additive_write,
    )
    def analysis_propose_dashboard(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        query: Annotated[
            dict[str, Any],
            Field(description="Typed QuerySpec dictionary defining the analysis to convert into a dashboard proposal."),
        ],
        title: Annotated[str, Field(description="Title for the proposed dashboard (1 to 200 characters).")],
        version_id: Annotated[
            str | None,
            Field(default=None, description="Optional target version identifier; defaults to current canonical head."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_propose_dashboard", project_id=project_id,
                       query=query, title=title, version_id=version_id)

    @server.tool(
        name="analysis_get_snapshot",
        title="Read saved analysis",
        description="Recover the caller's immutable snapshot after current authorization, policy and expiry checks.",
        annotations=read_only,
    )
    def analysis_get_snapshot(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        snapshot_id: Annotated[str, Field(description="Immutable analysis snapshot identifier.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_get_snapshot", project_id=project_id, snapshot_id=snapshot_id)

    @server.tool(
        name="analysis_replay",
        title="Replay saved analysis",
        description="Rerun the saved typed query with current RLS; retain the original and create a new snapshot.",
        annotations=read_snapshotting,
    )
    def analysis_replay(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        snapshot_id: Annotated[str, Field(description="Identifier of the saved analysis snapshot to replay.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_replay", project_id=project_id, snapshot_id=snapshot_id)

    @server.tool(
        name="analysis_context",
        title="Inspect analysis schema",
        description="Read the authorized canonical semantic schema before planning a typed query.",
        annotations=read_only,
    )
    def analysis_context(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        version_id: Annotated[
            str | None,
            Field(default=None, description="Optional target version identifier; must match current canonical head if provided."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_context", project_id=project_id, version_id=version_id)

    @server.tool(
        name="analysis_answer",
        title="Ask the DataVIZ analysis agent",
        description=(
            "Ask the configured native agent for a cited natural-language answer; returns checked "
            "citations and snapshots, persisted when configured. The answer must cite observed "
            "evidence ids; use knowledge_search first for business rules or docs."
        ),
        annotations=read_snapshotting,
    )
    def analysis_answer(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        question: Annotated[str, Field(description="Natural-language analytical question for the agent.")],
        version_id: Annotated[
            str | None,
            Field(default=None, description="Optional target version identifier; defaults to current canonical head."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "analysis_answer", project_id=project_id, question=question, version_id=version_id)

    @server.tool(
        name="knowledge_search",
        title="Search enterprise knowledge",
        description=(
            "Search project knowledge (business rules, metric definitions, documentation) through "
            "the configured source ACL boundary, with a bounded page. Use it before answering "
            "questions that depend on governed business rules or docs."
        ),
        annotations=read_only,
    )
    def knowledge_search(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        search: Annotated[str, Field(description="Search text query (1 to 500 characters).")],
        limit: Annotated[
            int,
            Field(default=20, description="Maximum number of search results to return (1 to 100)."),
        ] = 20,
    ) -> dict[str, Any]:
        return _invoke(adapter, "knowledge_search", project_id=project_id, search=search, limit=limit)

    @server.tool(
        name="inspect_project",
        title="Inspect project",
        description="Inspect the authorized project head, component counts and custom_visual_capabilities.",
        annotations=read_only,
    )
    def inspect_project(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "inspect_project", project_id=project_id)

    @server.tool(
        name="inspect_semantic_element",
        title="Inspect semantic element",
        description="Inspect one semantic entity/metric/parameter/filter/relationship by stable name.",
        annotations=read_only,
    )
    def inspect_semantic_element(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        target: Annotated[str, Field(description="Target semantic section kind: entity, metric, parameter, filter, or relationship.")],
        name: Annotated[str, Field(description="Stable name of the semantic element to inspect.")],
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "inspect_semantic_element",
            project_id=project_id,
            target=target,
            name=name,
        )

    @server.tool(
        name="search_semantic_elements",
        title="Discover semantic fields and metrics",
        description=(
            "Search canonical entity, field and metric names and descriptions without returning formulas or data. "
            "Results include exact identities, data types, hidden flags, total matches and next_offset. "
            "Follow next_offset with the returned version_id to pin pages to the current head; restart on conflict. "
            "Tool results may stop early at 64 KiB, including text and structured content, excluding transport envelopes. "
            "Datasource connections are not part of this semantic catalog."
        ),
        annotations=read_only,
    )
    def search_semantic_elements(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        search: Annotated[
            str,
            Field(default="", max_length=200, description="Substring search filter matched against element names and descriptions."),
        ] = "",
        target: Annotated[
            Literal["entity", "field", "metric"] | None,
            Field(default=None, description="Optional filter to restrict results to entities, fields, or metrics."),
        ] = None,
        entity: Annotated[
            str | None,
            Field(default=None, min_length=1, max_length=512, description="Optional entity name to scope field searches."),
        ] = None,
        limit: Annotated[
            int,
            Field(default=50, strict=True, ge=1, le=100, description="Maximum number of items to return (1 to 100)."),
        ] = 50,
        offset: Annotated[
            int,
            Field(default=0, strict=True, ge=0, description="Zero-based index of the first item to return."),
        ] = 0,
        version_id: Annotated[
            str | None,
            Field(default=None, description="Optional version identifier to anchor pagination to a specific head."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "search_semantic_elements", project_id=project_id, search=search,
                       target=target, entity=entity, limit=limit, offset=offset, version_id=version_id)

    @server.tool(
        name="list_versions",
        title="List versions",
        description="List authorized durable version metadata.",
        annotations=read_only,
    )
    def list_versions(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "list_versions", project_id=project_id)

    @server.tool(
        name="list_versions_page",
        title="Read version history page",
        description=(
            "Read bounded version metadata without IR or datasets. Follow next_cursor for an anchored "
            "traversal, not an MVCC snapshot: appended heads appear only after refresh. Publication is "
            "current on each page. Restart if the anchor disappears. The unsigned cursor is a selector, "
            "not an access capability. Results fit 64 KiB including SDK text and structured content; "
            "whole rows may be deferred to the next page. Requires project read permission."
        ),
        annotations=read_only,
    )
    def list_versions_page(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        limit: Annotated[
            int,
            Field(default=DEFAULT_HISTORY_LIMIT, strict=True, ge=1, le=MAX_HISTORY_LIMIT, description="Maximum number of version records to return."),
        ] = DEFAULT_HISTORY_LIMIT,
        cursor: Annotated[
            str | None,
            Field(default=None, strict=True, min_length=1, max_length=MAX_HISTORY_CURSOR_LENGTH, description="Opaque pagination cursor from a previous page's next_cursor."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(adapter, "list_versions_page", project_id=project_id, limit=limit, cursor=cursor)

    @server.tool(
        name="get_authoring_version",
        title="Read exact authoring version",
        description=(
            "Read and verify the complete canonical three-IR snapshot of one exact version. "
            "Accepts exact version read permission or inherited project/organization permission; "
            "does not expose siblings or publication. Missing or invalid snapshots never fall back "
            "to head. A complete detail exceeding the 64 KiB SDK response budget fails explicitly."
        ),
        annotations=read_only,
    )
    def get_authoring_version(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        version_id: Annotated[str, Field(description="Exact version identifier to retrieve.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "get_authoring_version", project_id=project_id, version_id=version_id)

    @server.tool(
        name="knowledge_list_assets",
        title="List Knowledge assets",
        description="List authorized durable Knowledge assets bound to this project.",
        annotations=read_only,
    )
    def knowledge_list_assets(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        asset_kind: Annotated[
            str | None,
            Field(default=None, description="Optional Knowledge asset kind filter (e.g., metric, document)."),
        ] = None,
        limit: Annotated[
            int,
            Field(default=50, description="Maximum number of assets to return (1 to 100)."),
        ] = 50,
        offset: Annotated[
            int,
            Field(default=0, description="Zero-based index offset for pagination."),
        ] = 0,
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "knowledge_list_assets",
            project_id=project_id,
            asset_kind=asset_kind,
            limit=limit,
            offset=offset,
        )

    @server.tool(
        name="knowledge_get_asset",
        title="Get Knowledge asset",
        description="Read one authorized durable Knowledge asset bound to this project.",
        annotations=read_only,
    )
    def knowledge_get_asset(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        asset_id: Annotated[str, Field(description="Unique Knowledge asset identifier.")],
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "knowledge_get_asset",
            project_id=project_id,
            asset_id=asset_id,
        )

    @server.tool(
        name="knowledge_get_metric",
        title="Get governed metric",
        description="Read authorized metric governance, bounded lineage and prior insights.",
        annotations=read_only,
    )
    def knowledge_get_metric(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        metric_id: Annotated[str, Field(description="Governed metric identifier.")],
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "knowledge_get_metric",
            project_id=project_id,
            metric_id=metric_id,
        )

    @server.tool(
        name="connector_capabilities",
        title="Connector capabilities",
        description="Discover actual connector capabilities; roadmap sources remain unsupported.",
        annotations=read_only,
    )
    def connector_capabilities(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
    ) -> dict[str, Any]:
        return _invoke(adapter, "connector_capabilities", project_id=project_id)

    @server.tool(
        name="validate_operations",
        title="Validate authoring operations",
        description="Validate a closed batch of typed Semantic/Presentation/Interaction operations.",
        annotations=read_only,
    )
    def validate_operations(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        semantic_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Semantic operations to validate."),
        ] = None,
        presentation_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Presentation operations to validate."),
        ] = None,
        interaction_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Interaction operations to validate."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "validate_operations",
            project_id=project_id,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
        )

    @server.tool(
        name="preview_operations",
        title="Preview authoring operations",
        description="Preview typed operations against the current canonical head without applying them.",
        annotations=read_only,
    )
    def preview_operations(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        semantic_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Semantic operations to preview."),
        ] = None,
        presentation_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Presentation operations to preview."),
        ] = None,
        interaction_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Interaction operations to preview."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "preview_operations",
            project_id=project_id,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
        )

    @server.tool(
        name="request_authoring_proposal",
        title="Request authoring proposal",
        description=(
            "Persist a typed authoring proposal. Workflow: run validate_operations and "
            "preview_operations first, then submit here. Applies directly to the head only with "
            "the explicit apply_authoring grant and normal cost. High-cost proposals always "
            "stay pending for human review. "
            "Never publishes."
        ),
        annotations=additive_write,
    )
    def request_authoring_proposal(
        project_id: Annotated[str, Field(description="Unique project identifier.")],
        message: Annotated[
            str,
            Field(default="", description="Descriptive commit or proposal message for the authoring change."),
        ] = "",
        semantic_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Semantic operations to submit."),
        ] = None,
        presentation_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Presentation operations to submit."),
        ] = None,
        interaction_ops: Annotated[
            list[dict[str, Any]] | None,
            Field(default=None, description="Batch of typed Interaction operations to submit."),
        ] = None,
        expected_base_checksum: Annotated[
            str | None,
            Field(default=None, description="Expected SHA-256 checksum of current head for optimistic concurrency control."),
        ] = None,
    ) -> dict[str, Any]:
        return _invoke(
            adapter,
            "request_authoring_proposal",
            project_id=project_id,
            message=message,
            semantic_ops=semantic_ops,
            presentation_ops=presentation_ops,
            interaction_ops=interaction_ops,
            expected_base_checksum=expected_base_checksum,
        )

    return server


def main() -> None:

    settings = MCPSettings.from_environment()
    adapter, store = build_production_adapter(settings)
    try:
        build_server(adapter).run(transport="stdio")
    finally:
        store.close()

__all__ = ["MCPSettings", "MCP_SERVER_VERSION", "build_production_adapter", "build_server", "main"]
