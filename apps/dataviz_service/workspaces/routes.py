
from __future__ import annotations

import dataclasses
import logging
from collections.abc import Awaitable, Callable
from datetime import date, datetime
from enum import Enum
from typing import Any, Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, ValidationError
from starlette.concurrency import run_in_threadpool
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from apps.dataviz_service.contracts import ResourceNotFoundError, SanitizedServiceError, Scope
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.workspaces.models import DEFAULT_PAGE_SIZE, MAX_INVITATION_TTL_HOURS
from apps.dataviz_service.workspaces.service import WorkspaceService

logger = logging.getLogger("dataviz_service.workspaces.routes")

_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}
_MAX_BODY_BYTES = 16_384

RoleName = Literal["viewer", "editor", "owner"]


class TokenVerifier(Protocol):
    def verify(self, token: str) -> Principal: ...


class _Closed(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class CreateProjectBody(_Closed):
    name: str = Field(min_length=1, max_length=100)
    description: str | None = Field(default=None, max_length=500)


class SetRoleBody(_Closed):
    principal_id: str = Field(min_length=1, max_length=200)
    role: RoleName
    expected_role: RoleName | None


class RemoveMemberBody(_Closed):
    principal_id: str = Field(min_length=1, max_length=200)
    expected_role: RoleName | None


class CreateInvitationBody(_Closed):
    role: Literal["viewer", "editor"]
    ttl_hours: int = Field(default=72, ge=1, le=MAX_INVITATION_TTL_HOURS)
    invitee_principal_id: str | None = Field(default=None, min_length=1, max_length=200)
    label: str | None = Field(default=None, max_length=120)


class AcceptInvitationBody(_Closed):
    token: str = Field(min_length=32, max_length=128)


def to_json(value: Any) -> Any:
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return {f.name: to_json(getattr(value, f.name)) for f in dataclasses.fields(value)}
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, (datetime, date)):
        return value.isoformat()
    if isinstance(value, (list, tuple)):
        return [to_json(item) for item in value]
    if isinstance(value, dict):
        return {str(k): to_json(v) for k, v in value.items()}
    return value


def _error(status: int, code: str) -> JSONResponse:
    return JSONResponse({"error": code}, status_code=status, headers=_HEADERS)


def _ok(payload: Any, status: int = 200) -> JSONResponse:
    return JSONResponse(to_json(payload), status_code=status, headers=_HEADERS)


def build_workspace_routes(
    service: WorkspaceService,
    verifier: TokenVerifier,
    *,
    consume_api_request: Callable[[str], None] | None = None,
) -> list[Route]:

    def authenticate(request: Request) -> Principal:
        scheme, separator, token = request.headers.get("authorization", "").partition(" ")
        if separator != " " or scheme.lower() != "bearer" or not token.strip():
            raise OIDCTokenError()
        return verifier.verify(token.strip())

    async def body(request: Request, model: type[_Closed]) -> Any:
        from apps.dataviz_service.server import read_bounded_body

        raw = await read_bounded_body(request, _MAX_BODY_BYTES)
        return model.model_validate_json(raw or b"{}")

    def endpoint(write: bool, handler: Callable[[Request, Principal], Awaitable[Response]]
                 ) -> Callable[[Request], Awaitable[Response]]:
        async def run(request: Request) -> Response:
            try:
                principal = authenticate(request)
                if consume_api_request is not None:
                    await run_in_threadpool(consume_api_request, principal.tenant_id)
                allowed = {Scope.ADMIN, Scope.WRITE} if write else {Scope.ADMIN, Scope.WRITE, Scope.READ}
                if not principal.scopes & allowed:
                    return _error(403, "ACCESS_DENIED")
                return await handler(request, principal)
            except ResourceNotFoundError:
                return _error(403, "ACCESS_DENIED")
            except SanitizedServiceError as exc:
                return _error(exc.status_code, exc.error_code)
            except (ValidationError, ValueError, TypeError):
                return _error(400, "INVALID_WORKSPACE_REQUEST")
            except Exception as exc:
                logger.error("workspace route failed path=%s error=%s", request.url.path,
                             type(exc).__name__)
                return _error(500, "WORKSPACE_REQUEST_FAILED")
        return run

    def query(request: Request, allowed: set[str]) -> dict[str, str]:
        params = request.query_params
        if set(params) - allowed or any(len(params.getlist(key)) != 1 for key in params):
            raise ValueError("Unexpected query parameters")
        return dict(params)

    def page_limit(params: dict[str, str]) -> int:
        raw = params.get("limit", str(DEFAULT_PAGE_SIZE))
        if not raw.isascii() or not raw.isdecimal() or len(raw) > 3:
            raise ValueError("Invalid limit")
        return int(raw)

    def ids(request: Request) -> tuple[str, str | None]:
        return request.path_params["workspace_id"], request.path_params.get("project_id")

    async def list_workspaces(request: Request, principal: Principal) -> Response:
        query(request, set())
        items = await run_in_threadpool(service.list_workspaces, principal)
        return _ok({"items": items})

    async def list_projects(request: Request, principal: Principal) -> Response:
        params = query(request, {"limit", "cursor"})
        page = await run_in_threadpool(
            service.list_projects, principal, request.path_params["workspace_id"],
            limit=page_limit(params), cursor=params.get("cursor"))
        return _ok(page)

    async def create_project(request: Request, principal: Principal) -> Response:
        query(request, set())
        key = request.headers.get("idempotency-key", "")
        if not key.strip() or len(key) > 255:
            return _error(400, "INVALID_IDEMPOTENCY_KEY")
        payload = await body(request, CreateProjectBody)
        created = await run_in_threadpool(
            service.create_project, principal, request.path_params["workspace_id"],
            name=payload.name, description=payload.description, idempotency_key=key.strip())
        return _ok(created, status=200 if created.replayed else 201)

    async def list_members(request: Request, principal: Principal) -> Response:
        params = query(request, {"limit", "cursor"})
        workspace_id, project_id = ids(request)
        page = await run_in_threadpool(service.list_members, principal, workspace_id, project_id,
                                       limit=page_limit(params), cursor=params.get("cursor"))
        return _ok(page)

    async def set_role(request: Request, principal: Principal) -> Response:
        query(request, set())
        workspace_id, project_id = ids(request)
        payload = await body(request, SetRoleBody)
        change = await run_in_threadpool(
            lambda: service.set_member_role(principal, workspace_id, project_id,
                                            member_id=payload.principal_id, role=payload.role,
                                            expected_role=payload.expected_role))
        return _ok(change)

    async def remove_member(request: Request, principal: Principal) -> Response:
        query(request, set())
        workspace_id, project_id = ids(request)
        payload = await body(request, RemoveMemberBody)
        change = await run_in_threadpool(
            lambda: service.remove_member(principal, workspace_id, project_id,
                                          member_id=payload.principal_id,
                                          expected_role=payload.expected_role))
        return _ok(change)

    async def list_invitations(request: Request, principal: Principal) -> Response:
        params = query(request, {"limit"})
        workspace_id, project_id = ids(request)
        items = await run_in_threadpool(service.list_invitations, principal, workspace_id, project_id,
                                        limit=page_limit(params))
        return _ok({"items": items})

    async def create_invitation(request: Request, principal: Principal) -> Response:
        query(request, set())
        workspace_id, project_id = ids(request)
        payload = await body(request, CreateInvitationBody)
        issued = await run_in_threadpool(
            lambda: service.create_invitation(principal, workspace_id, project_id, role=payload.role,
                                              ttl_hours=payload.ttl_hours,
                                              invitee_principal_id=payload.invitee_principal_id,
                                              label=payload.label))
        return _ok(issued, status=201)

    async def revoke_invitation(request: Request, principal: Principal) -> Response:
        query(request, set())
        workspace_id, project_id = ids(request)
        await run_in_threadpool(
            lambda: service.revoke_invitation(principal, workspace_id, project_id,
                                              invitation_id=request.path_params["invitation_id"]))
        return _ok({"revoked": True})

    async def accept_invitation(request: Request, principal: Principal) -> Response:
        query(request, set())
        payload = await body(request, AcceptInvitationBody)
        accepted = await run_in_threadpool(service.accept_invitation, principal, payload.token)
        return _ok(accepted)

    ws = "/api/workspaces/{workspace_id:str}"
    project = ws + "/projects/{project_id:str}"
    routes = [
        Route("/api/workspaces", endpoint(False, list_workspaces), methods=["GET"]),
        Route(ws + "/projects", endpoint(False, list_projects), methods=["GET"]),
        Route(ws + "/projects", endpoint(True, create_project), methods=["POST"]),
        Route("/api/workspace-invitations/accept", endpoint(False, accept_invitation), methods=["POST"]),
    ]
    for base in (ws, project):
        routes += [
            Route(base + "/members", endpoint(False, list_members), methods=["GET"]),
            Route(base + "/members/role", endpoint(True, set_role), methods=["POST"]),
            Route(base + "/members/remove", endpoint(True, remove_member), methods=["POST"]),
            Route(base + "/invitations", endpoint(False, list_invitations), methods=["GET"]),
            Route(base + "/invitations", endpoint(True, create_invitation), methods=["POST"]),
            Route(base + "/invitations/{invitation_id:str}/revoke", endpoint(True, revoke_invitation),
                  methods=["POST"]),
        ]
    return routes
