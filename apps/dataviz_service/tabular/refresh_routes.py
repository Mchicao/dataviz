
from __future__ import annotations

import logging
from collections.abc import Awaitable, Callable
from datetime import datetime
from typing import Any, Literal, Protocol

from pydantic import BaseModel, ConfigDict, Field, ValidationError
from starlette.concurrency import run_in_threadpool
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.tabular.refresh import (
    MAX_INTERVAL_SECONDS,
    MAX_RUN_ATTEMPTS,
    MIN_INTERVAL_SECONDS,
    TabularRefreshSchedule,
    TabularRefreshService,
    _authorize_tabular_refresh,
)
from core.contracts.permissions import Permission

logger = logging.getLogger("dataviz_service.tabular.refresh_routes")

_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}
_MAX_BODY_BYTES = 16_384
_MAX_HISTORY_LIMIT = 100


class TokenVerifier(Protocol):
    def verify(self, token: str) -> Principal: ...


class Authorizer(Protocol):
    def authorize(self, principal: Principal, permission: Permission,
                  resource: ResourceRef) -> None: ...


class _Closed(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class SaveScheduleBody(_Closed):

    profile_id: str = Field(min_length=1, max_length=128)
    interval_seconds: int = Field(ge=MIN_INTERVAL_SECONDS, le=MAX_INTERVAL_SECONDS)
    next_due_at: datetime | None = None
    enabled: bool = True
    missed_run_policy: Literal["coalesce", "skip"] = "coalesce"
    max_attempts: int = Field(default=3, ge=1, le=MAX_RUN_ATTEMPTS)


def _error(status: int, code: str) -> JSONResponse:
    return JSONResponse({"error": code}, status_code=status, headers=_HEADERS)


def _schedule_json(schedule: TabularRefreshSchedule) -> dict[str, Any]:
    return schedule.model_dump(mode="json")


def build_tabular_refresh_routes(
    service: TabularRefreshService,
    verifier: TokenVerifier,
    *,
    authorization: Authorizer,
    consume_api_request: Callable[[str], None] | None = None,
) -> list[Route]:

    def authenticate(request: Request) -> Principal:
        scheme, separator, token = request.headers.get("authorization", "").partition(" ")
        if separator != " " or scheme.lower() != "bearer" or not token.strip():
            raise OIDCTokenError()
        return verifier.verify(token.strip())

    def project_resource(principal: Principal, project_id: str) -> ResourceRef:
        return ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                           project_id=project_id)

    def owned_schedule(principal: Principal, project_id: str,
                       schedule_id: str) -> TabularRefreshSchedule:
        schedule = service.scheduler.get(principal.tenant_id, schedule_id)
        if schedule is None or schedule.project_id != project_id:
            raise AccessDeniedError("Schedule is unavailable for this project.")
        return schedule

    def endpoint(write: bool, handler: Callable[[Request, Principal], Awaitable[Response]]
                 ) -> Callable[[Request], Awaitable[Response]]:
        async def run(request: Request) -> Response:
            try:
                principal = authenticate(request)
                if consume_api_request is not None:
                    await run_in_threadpool(consume_api_request, principal.tenant_id)
                allowed = {Scope.ADMIN, Scope.WRITE} if write else {
                    Scope.ADMIN, Scope.WRITE, Scope.READ}
                if not principal.scopes & allowed:
                    return _error(403, "ACCESS_DENIED")
                return await handler(request, principal)
            except ResourceNotFoundError:
                return _error(403, "ACCESS_DENIED")
            except SanitizedServiceError as exc:
                return _error(exc.status_code, exc.error_code)
            except (ValidationError, ValueError, TypeError):
                return _error(400, "INVALID_REFRESH_SCHEDULE_REQUEST")
            except Exception as exc:
                logger.error("refresh_schedule route failed path=%s error=%s", request.url.path,
                             type(exc).__name__)
                return _error(500, "DATASET_REFRESH_REQUEST_FAILED")
        return run

    async def bounded_body(request: Request) -> bytes:
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > _MAX_BODY_BYTES:
                raise ValueError("Request body too large")
            raw.extend(chunk)
        return bytes(raw)

    async def body(request: Request) -> SaveScheduleBody:
        raw = await bounded_body(request)
        return SaveScheduleBody.model_validate_json(raw or b"{}")

    def history_limit(request: Request) -> int:
        params = request.query_params
        if set(params) - {"limit"} or any(len(params.getlist(key)) != 1 for key in params):
            raise ValueError("Unexpected query parameters")
        raw = params.get("limit", "20")
        if not raw.isascii() or not raw.isdecimal() or len(raw) > 3:
            raise ValueError("Invalid limit")
        limit = int(raw)
        if not 1 <= limit <= _MAX_HISTORY_LIMIT:
            raise ValueError("Invalid limit")
        return limit

    def no_query(request: Request) -> None:
        if request.query_params:
            raise ValueError("Unexpected query parameters")

    async def list_schedules(request: Request, principal: Principal) -> Response:
        no_query(request)
        await run_in_threadpool(authorization.authorize, principal, Permission.READ,
                                project_resource(principal, request.path_params["project_id"]))
        items = await run_in_threadpool(service.scheduler.list, principal.tenant_id,
                                        project_id=request.path_params["project_id"])
        return JSONResponse({"items": [_schedule_json(item) for item in items]},
                            headers=_HEADERS)

    async def save_schedule(request: Request, principal: Principal) -> Response:
        no_query(request)
        payload = await body(request)
        schedule = await run_in_threadpool(
            lambda: service.scheduler.save(
                principal, project_id=request.path_params["project_id"],
                profile_id=payload.profile_id, interval_seconds=payload.interval_seconds,
                next_due_at=payload.next_due_at, enabled=payload.enabled,
                missed_run_policy=payload.missed_run_policy, max_attempts=payload.max_attempts))
        return JSONResponse(_schedule_json(schedule), headers=_HEADERS)

    async def cancel_schedule(request: Request, principal: Principal) -> Response:
        no_query(request)
        if (await bounded_body(request)).strip() not in (b"", b"{}"):
            raise ValueError("Cancel does not accept a body")
        project_id = request.path_params["project_id"]
        await run_in_threadpool(_authorize_tabular_refresh, authorization, principal, project_id)
        schedule = await run_in_threadpool(owned_schedule, principal, project_id,
                                           request.path_params["schedule_id"])
        cancelled = await run_in_threadpool(service.scheduler.cancel, principal.tenant_id,
                                            schedule.id)
        if cancelled is None:
            raise AccessDeniedError("Schedule is unavailable for this project.")
        return JSONResponse(_schedule_json(cancelled), headers=_HEADERS)

    async def list_runs(request: Request, principal: Principal) -> Response:
        project_id = request.path_params["project_id"]
        limit = history_limit(request)
        await run_in_threadpool(authorization.authorize, principal, Permission.READ,
                                project_resource(principal, project_id))
        schedule = await run_in_threadpool(owned_schedule, principal, project_id,
                                           request.path_params["schedule_id"])
        runs = await run_in_threadpool(service.repository.list_runs, principal.tenant_id,
                                       schedule_id=schedule.id, limit=limit)
        return JSONResponse({"items": [run.model_dump(mode="json") for run in runs]},
                            headers=_HEADERS)

    base = "/api/projects/{project_id:str}/dataset-refresh-schedules"
    return [
        Route(base, endpoint(False, list_schedules), methods=["GET"]),
        Route(base, endpoint(True, save_schedule), methods=["POST"]),
        Route(base + "/{schedule_id:str}/cancel", endpoint(True, cancel_schedule),
              methods=["POST"]),
        Route(base + "/{schedule_id:str}/runs", endpoint(False, list_runs), methods=["GET"]),
    ]
