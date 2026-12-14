
from __future__ import annotations

from collections.abc import Callable
from contextvars import ContextVar
from datetime import UTC, datetime
from typing import Any

from mcp.server.transport_security import TransportSecuritySettings
from starlette.responses import JSONResponse
from starlette.types import ASGIApp, Receive, Scope, Send

from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.mcp.stdio import build_server
from apps.dataviz_service.security.identity import JWTVerifier, OIDCTokenError, Principal

_principal: ContextVar[Principal | None] = ContextVar("dataviz_mcp_principal", default=None)


class _RequestAdapter:
    def __init__(self, factory: Callable[[Principal], DataVizMCPAdapter]) -> None:
        self._factory = factory

    def call(self, name: str, **kwargs: Any) -> Any:
        principal = _principal.get()
        if principal is None:
            raise RuntimeError("MCP request has no authenticated identity")
        return self._factory(principal).call(name, **kwargs)

    def authorize_read_delivery(self, project_id: str, version_id: str | None = None) -> None:
        principal = _principal.get()
        if principal is None:
            raise RuntimeError("MCP request has no authenticated identity")
        self._factory(principal).authorize_read_delivery(project_id, version_id)

    def authorize_authoring_delivery(self, project_id: str) -> None:
        principal = _principal.get()
        if principal is None:
            raise RuntimeError("MCP request has no authenticated identity")
        self._factory(principal).authorize_authoring_delivery(project_id)


class AuthenticatedMCP:

    def __init__(self, app: ASGIApp, verifier: JWTVerifier) -> None:
        self.app = app
        self._verifier = verifier

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        headers = [value for key, value in scope["headers"] if key.lower() == b"authorization"]
        try:
            if len(headers) != 1:
                raise OIDCTokenError()
            scheme, separator, token = headers[0].decode("ascii").partition(" ")
            if scheme.lower() != "bearer" or not separator or not token.strip():
                raise OIDCTokenError()
            principal = self._verifier.verify(token)
            expiry = principal.expires_at
            if (expiry.replace(tzinfo=UTC) if expiry.tzinfo is None else expiry) <= datetime.now(UTC):
                raise OIDCTokenError()
        except (OIDCTokenError, UnicodeError):
            response = JSONResponse(
                {"error": "OIDC_TOKEN_INVALID"}, status_code=401,
                headers={"WWW-Authenticate": "Bearer"},
            )
            await response(scope, receive, send)
            return
        binding = _principal.set(principal)
        try:
            await self.app(scope, receive, send)
        finally:
            _principal.reset(binding)


def build_http_app(*, verifier: JWTVerifier,
                   adapter_factory: Callable[[Principal], DataVizMCPAdapter],
                   allowed_hosts: tuple[str, ...],
                   allowed_origins: tuple[str, ...] = (),
                   path: str = "/mcp") -> AuthenticatedMCP:
    if not allowed_hosts or "*" in allowed_hosts or "*" in allowed_origins:
        raise ValueError("MCP remoto requiere hosts y orígenes explícitos")
    server = build_server(_RequestAdapter(adapter_factory))
    app = server.streamable_http_app(
        streamable_http_path=path, json_response=True, stateless_http=True,
        max_request_body_size=1_048_576,
        transport_security=TransportSecuritySettings(
            enable_dns_rebinding_protection=True,
            allowed_hosts=list(allowed_hosts), allowed_origins=list(allowed_origins),
        ),
    )
    return AuthenticatedMCP(app, verifier)
