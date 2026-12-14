from __future__ import annotations

import json
from collections.abc import Callable, Coroutine
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict
from starlette.concurrency import run_in_threadpool
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.mcp.adapter import (
    MCP_AUTHORING_PREVIEW_TOOLS,
    MCP_DURABLE_WRITE_TOOLS,
    DataVizMCPAdapter,
    MCPStore,
    MCPToolError,
)
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.security.authorization import AuthorizationService
from apps.dataviz_service.security.identity import JWTVerifier, Principal

AuthoringTool = Literal[
    "validate_operations", "preview_operations", "request_authoring_proposal",
    "analysis_propose_dashboard",
]

_PRIVATE_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}

_HTTP_ERRORS: dict[str, tuple[int, str]] = {
    "MCP_AUTH_EXPIRED": (401, "OIDC_TOKEN_INVALID"),
    "MCP_ACCESS_DENIED": (403, "ACCESS_DENIED"),
    "MCP_INVALID_ARGUMENT": (400, "INVALID_AUTHORING_REQUEST"),
    "MCP_REQUEST_REJECTED": (400, "INVALID_AUTHORING_REQUEST"),
    "MCP_RESOURCE_UNAVAILABLE": (404, "RESOURCE_NOT_FOUND"),
    "MCP_STATE_CONFLICT": (409, "AUTHORING_CONFLICT"),
    "MCP_ANALYSIS_UNAVAILABLE": (503, "ANALYSIS_UNAVAILABLE"),
}


class _OperationBatch(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    semantic_ops: list[dict[str, Any]] | None = None
    presentation_ops: list[dict[str, Any]] | None = None
    interaction_ops: list[dict[str, Any]] | None = None


class _ProposalRequest(_OperationBatch):
    message: str = ""
    expected_base_checksum: str | None = None


class _DashboardProposalRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    query: dict[str, Any]
    title: str
    version_id: str | None = None


_REQUESTS: dict[str, type[BaseModel]] = {
    "validate_operations": _OperationBatch,
    "preview_operations": _OperationBatch,
    "request_authoring_proposal": _ProposalRequest,
    "analysis_propose_dashboard": _DashboardProposalRequest,
}


def build_authoring_mcp_routes(
    *, store: MCPStore, verifier: JWTVerifier, authorization: AuthorizationService,
    analysis: AnalysisService | None,
) -> list[Route]:
    from apps.dataviz_service import server

    def execute(principal: Principal, project_id: str, name: AuthoringTool, body: bytes) -> Response:
        try:
            arguments = _REQUESTS[name].model_validate(json.loads(body))
        except (KeyError, TypeError, ValueError, RecursionError):
            return server._error(400, "INVALID_AUTHORING_REQUEST")
        adapter = DataVizMCPAdapter(
            principal=principal, store=store, authorization=authorization, analysis=analysis,
            knowledge=None, knowledge_repository=None, connector_registry=to_registry_dict,
        )
        try:
            result = adapter.call(name, project_id=project_id, **arguments.model_dump())
            if name in MCP_AUTHORING_PREVIEW_TOOLS:
                adapter.authorize_authoring_delivery(project_id)
        except MCPToolError as exc:
            return server._error(
                *_HTTP_ERRORS.get(exc.error_code, (exc.status_code, "AUTHORING_TOOL_FAILED"))
            )
        except AccessDeniedError:
            return server._error(403, "ACCESS_DENIED")
        return JSONResponse(result, headers=_PRIVATE_HEADERS,
                            status_code=201 if name in MCP_DURABLE_WRITE_TOOLS else 200)

    def tool(name: AuthoringTool) -> Callable[[Request], Coroutine[Any, Any, Response]]:
        async def authoring_tool(request: Request) -> Response:
            principal = server._authenticate(request, verifier)
            await run_in_threadpool(store.consume_api_request, principal.tenant_id)
            if Scope.ADMIN not in principal.scopes and Scope.WRITE not in principal.scopes:
                return server._error(403, "ACCESS_DENIED")
            project_id = request.path_params["project_id"]
            if project_id != project_id.strip() or "\x00" in project_id:
                return server._error(400, "INVALID_PROJECT_ID")
            body = await server.read_bounded_body(request)
            return await run_in_threadpool(execute, principal, project_id, name, body)

        return authoring_tool

    prefix = "/api/projects/{project_id:str}"
    return [
        Route(f"{prefix}/authoring/operations/validate", tool("validate_operations"), methods=["POST"]),
        Route(f"{prefix}/authoring/operations/preview", tool("preview_operations"), methods=["POST"]),
        Route(f"{prefix}/agent/proposals", tool("request_authoring_proposal"), methods=["POST"]),
        Route(f"{prefix}/agent/dashboard-proposals", tool("analysis_propose_dashboard"), methods=["POST"]),
    ]


__all__ = ["AuthoringTool", "build_authoring_mcp_routes"]
