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

from apps.dataviz_service.bookmarks.models import (
    DEFAULT_BOOKMARK_LIMIT,
    MAX_BOOKMARK_BODY_BYTES,
    MAX_SHARED_RECIPIENTS,
    BookmarkValidationError,
)
from apps.dataviz_service.bookmarks.service import UNSET, BookmarkService
from apps.dataviz_service.contracts import ResourceNotFoundError, SanitizedServiceError, Scope
from apps.dataviz_service.security.identity import OIDCTokenError, Principal

logger = logging.getLogger("dataviz_service.bookmarks.routes")

_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}


class TokenVerifier(Protocol):
    def verify(self, token: str) -> Principal: ...


class _Closed(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class CreateBookmarkBody(_Closed):
    name: str = Field(min_length=1, max_length=120)
    description: str | None = Field(default=None, max_length=500)
    visibility: Literal["private", "shared", "version"] = "private"
    shared_with: list[str] = Field(default_factory=list, max_length=MAX_SHARED_RECIPIENTS)
    state: dict[str, Any]


class UpdateBookmarkBody(_Closed):
    name: str | None = Field(default=None, min_length=1, max_length=120)
    description: str | None = Field(default=None, max_length=500)
    visibility: Literal["private", "shared", "version"] | None = None
    shared_with: list[str] | None = Field(default=None, max_length=MAX_SHARED_RECIPIENTS)
    state: dict[str, Any] | None = None


class ShareBookmarkBody(_Closed):
    visibility: Literal["private", "shared", "version"]
    shared_with: list[str] = Field(default_factory=list, max_length=MAX_SHARED_RECIPIENTS)


def _to_json(value: Any) -> Any:
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return {f.name: _to_json(getattr(value, f.name)) for f in dataclasses.fields(value)}
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, (datetime, date)):
        return value.isoformat()
    if isinstance(value, (list, tuple)):
        return [_to_json(item) for item in value]
    if isinstance(value, dict):
        return {str(k): _to_json(v) for k, v in value.items()}
    return value


def _error(status: int, code: str) -> JSONResponse:
    return JSONResponse({"error": code}, status_code=status, headers=_HEADERS)


def _ok(payload: Any, status: int = 200) -> JSONResponse:
    return JSONResponse(_to_json(payload), status_code=status, headers=_HEADERS)


def build_bookmark_routes(
    service: BookmarkService,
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

        raw = await read_bounded_body(request, MAX_BOOKMARK_BODY_BYTES)
        return model.model_validate_json(raw or b"{}")

    def query(request: Request, allowed: set[str]) -> dict[str, str]:
        params = request.query_params
        if set(params) - allowed or any(len(params.getlist(key)) != 1 for key in params):
            raise ValueError("Unexpected query parameters")
        return dict(params)

    def endpoint(
        handler: Callable[[Request, Principal], Awaitable[Response]],
    ) -> Callable[[Request], Awaitable[Response]]:
        async def run(request: Request) -> Response:
            try:
                principal = authenticate(request)
                if consume_api_request is not None:
                    await run_in_threadpool(consume_api_request, principal.tenant_id)
                if not principal.scopes & {Scope.ADMIN, Scope.WRITE, Scope.READ}:
                    return _error(403, "ACCESS_DENIED")
                return await handler(request, principal)
            except ResourceNotFoundError:
                return _error(403, "ACCESS_DENIED")
            except SanitizedServiceError as exc:
                return _error(exc.status_code, exc.error_code)
            except (ValidationError, ValueError, TypeError):
                return _error(400, "INVALID_BOOKMARK_REQUEST")
            except Exception as exc:
                logger.error(
                    "bookmark route failed path=%s error=%s",
                    request.url.path,
                    type(exc).__name__,
                )
                return _error(500, "BOOKMARK_REQUEST_FAILED")

        return run

    async def list_bookmarks(request: Request, principal: Principal) -> Response:
        params = query(request, {"include_shared", "limit"})
        raw_include = params.get("include_shared", "true")
        if raw_include not in {"true", "false"}:
            raise ValueError("Invalid include_shared")
        raw_limit = params.get("limit", str(DEFAULT_BOOKMARK_LIMIT))
        if not raw_limit.isascii() or not raw_limit.isdecimal() or len(raw_limit) > 3:
            raise ValueError("Invalid limit")
        items = await run_in_threadpool(
            lambda: service.list_bookmarks(
                principal,
                request.path_params["version_id"],
                include_shared=(raw_include == "true"),
                limit=int(raw_limit),
            )
        )
        return _ok({"items": items})

    async def get_bookmark(request: Request, principal: Principal) -> Response:
        query(request, set())
        item = await run_in_threadpool(
            service.get_bookmark,
            principal,
            request.path_params["version_id"],
            request.path_params["bookmark_id"],
        )
        return _ok(item)

    async def create_bookmark(request: Request, principal: Principal) -> Response:
        query(request, set())
        payload = await body(request, CreateBookmarkBody)
        created = await run_in_threadpool(
            lambda: service.create_bookmark(
                principal,
                request.path_params["version_id"],
                name=payload.name,
                description=payload.description,
                visibility=payload.visibility,
                shared_with=payload.shared_with,
                state=payload.state,
            )
        )
        return _ok(created, status=201)

    async def update_bookmark(request: Request, principal: Principal) -> Response:
        query(request, set())
        payload = await body(request, UpdateBookmarkBody)
        if not payload.model_fields_set:
            raise BookmarkValidationError("At least one bookmark field must be updated.")
        for non_null_field in ("name", "visibility", "shared_with", "state"):
            if non_null_field in payload.model_fields_set and getattr(payload, non_null_field) is None:
                raise BookmarkValidationError(f"Invalid {non_null_field}.")
        description_arg = payload.description if "description" in payload.model_fields_set else UNSET
        updated = await run_in_threadpool(
            lambda: service.update_bookmark(
                principal,
                request.path_params["version_id"],
                request.path_params["bookmark_id"],
                name=payload.name,
                description=description_arg,
                state=payload.state,
                visibility=payload.visibility,
                shared_with=payload.shared_with,
            )
        )
        return _ok(updated)

    async def share_bookmark(request: Request, principal: Principal) -> Response:
        query(request, set())
        payload = await body(request, ShareBookmarkBody)
        updated = await run_in_threadpool(
            lambda: service.share_bookmark(
                principal,
                request.path_params["version_id"],
                request.path_params["bookmark_id"],
                visibility=payload.visibility,
                shared_with=payload.shared_with,
            )
        )
        return _ok(updated)

    async def delete_bookmark(request: Request, principal: Principal) -> Response:
        query(request, set())
        bookmark_id = request.path_params["bookmark_id"]
        await run_in_threadpool(
            service.delete_bookmark,
            principal,
            request.path_params["version_id"],
            bookmark_id,
        )
        return _ok({"deleted": True, "id": bookmark_id})

    base = "/api/versions/{version_id:str}/bookmarks"
    return [
        Route(base, endpoint(list_bookmarks), methods=["GET"]),
        Route(base, endpoint(create_bookmark), methods=["POST"]),
        Route(base + "/{bookmark_id:str}", endpoint(get_bookmark), methods=["GET"]),
        Route(base + "/{bookmark_id:str}", endpoint(update_bookmark), methods=["PATCH"]),
        Route(base + "/{bookmark_id:str}", endpoint(delete_bookmark), methods=["DELETE"]),
        Route(base + "/{bookmark_id:str}/share", endpoint(share_bookmark), methods=["POST"]),
    ]
