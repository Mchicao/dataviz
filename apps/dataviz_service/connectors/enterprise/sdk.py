
from __future__ import annotations

import hashlib
import ipaddress
import json
import math
import socket
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from email.utils import parsedate_to_datetime
from http.client import HTTPException, HTTPSConnection
from typing import Literal, Protocol
from urllib.error import URLError
from urllib.parse import urlencode, urlsplit

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.security.ssrf import SSRFBoundary, SSRFError
from core.contracts.connector import (
    SCHEMA_VERSION,
    AuthKind,
    AuthSupport,
    CapabilitySupport,
    ConnectorCapabilityContract,
    CredentialRef,
    ErrorCategory,
    ExecutionMode,
    FreshnessPolicy,
    LimitsSupport,
    PaginationKind,
    PaginationSupport,
    QueryKind,
    QuerySupport,
    SchemaDiscoveryLevel,
)
from core.contracts.enterprise_source import (
    EnterpriseBinding,
    EnterpriseEvidence,
    EnterpriseReadContext,
    EnterpriseReadResult,
)

JsonObject = dict[str, object]
SecretResolver = Callable[[CredentialRef], Mapping[str, str]]


class EnterpriseConnectorError(Exception):
    def __init__(self, category: ErrorCategory, connector_id: str, status: int | None = None):
        self.category = category
        self.status = status
        super().__init__(f"{connector_id}: {category.value}" + (f" (HTTP {status})" if status else ""))


@dataclass(frozen=True)
class HttpRequest:
    method: str
    url: str
    headers: Mapping[str, str] = field(repr=False)
    body: JsonObject | None = field(default=None, repr=False)


@dataclass(frozen=True)
class HttpResponse:
    status: int
    payload: object = field(repr=False)
    headers: Mapping[str, str] = field(default_factory=dict, repr=False)


class HttpTransport(Protocol):
    def __call__(self, request: HttpRequest, timeout_seconds: float) -> HttpResponse: ...


class _PinnedHTTPSConnection(HTTPSConnection):
    def __init__(self, host: str, addresses: list[tuple], timeout: float) -> None:
        super().__init__(host, port=443, timeout=timeout)
        self._addresses = addresses
        self._create_connection = self._connect_address

    def _connect_address(self, _address, _timeout, _source_address):
        deadline = time.monotonic() + self.timeout
        last_error = None
        for family, kind, protocol, _, sockaddr in self._addresses:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("source connection deadline exceeded")
            sock = socket.socket(family, kind, protocol)
            try:
                sock.settimeout(remaining)
                sock.connect(sockaddr)
            except OSError as exc:
                sock.close()
                last_error = exc
            else:
                return sock
        raise last_error or OSError("no source address available")

def urllib_transport(request: HttpRequest, timeout_seconds: float) -> HttpResponse:
    parsed = urlsplit(request.url)
    host = parsed.hostname
    if (not host or parsed.scheme != "https" or parsed.port not in (None, 443)
            or parsed.username is not None or parsed.password is not None or parsed.fragment):
        raise ValueError("source requires an HTTPS origin")
    host = host.encode("idna").decode("ascii")
    started = time.monotonic()
    addresses = socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)
    if not addresses:
        raise OSError("no source address available")
    for *_, sockaddr in addresses:
        ip = ipaddress.ip_address(sockaddr[0])
        try:
            SSRFBoundary.check_ip(ip)
        except SSRFError:
            raise ValueError("private destinations require a separate approved transport") from None
        if not ip.is_global or ip.is_reserved:
            raise ValueError("private destinations require a separate approved transport")
    remaining = timeout_seconds - (time.monotonic() - started)
    if remaining <= 0:
        raise TimeoutError("source connection deadline exceeded")
    keys = list(request.headers)
    hosts = set(_header_positions(keys, "host"))
    headers = {key: request.headers[key] for i, key in enumerate(keys) if i not in hosts}
    target = (parsed.path or "/") + ("?" + parsed.query if parsed.query else "")
    body = json.dumps(request.body).encode() if request.body is not None else None
    connection = _PinnedHTTPSConnection(host, addresses, remaining)
    try:
        connection.request(request.method, target, body=body, headers=headers)
        with connection.getresponse() as response:
            response_headers = dict(response.headers)
            if not 200 <= response.status < 300:
                return HttpResponse(response.status, None, response_headers)
            raw = response.read(4 * 1024 * 1024 + 1)
            if len(raw) > 4 * 1024 * 1024:
                raise ValueError("source response exceeds byte budget")
            return HttpResponse(response.status, json.loads(raw), response_headers)
    except HTTPException as exc:
        raise OSError("source HTTP response failed") from exc
    finally:
        connection.close()


def as_object(value: object) -> JsonObject:
    if not isinstance(value, dict) or any(not isinstance(key, str) for key in value):
        raise ValueError("source payload must be an object")
    return value


def object_list(value: object) -> list[JsonObject]:
    if not isinstance(value, list):
        raise ValueError("source collection must be an array")
    return [as_object(item) for item in value]


def text(value: object) -> str:
    return value if isinstance(value, str) else ""


def _header_positions(keys: list[str], name: str) -> list[int]:
    return runtime_bridge.dispatch(
        "header_positions", lambda: {"keys": keys, "name": name},
        lambda: [i for i, key in enumerate(keys) if key.lower() == name],
        lambda value: runtime_bridge.index_list_result(value, upper_bound=len(keys)),
    )


def _retry_delay(headers: Mapping[str, str], attempt: int, now: Callable[[], datetime]) -> float:
    keys = list(headers)
    matches = _header_positions(keys, "retry-after")
    retry_after = headers[keys[matches[0]]] if matches else "1"
    parsed = None
    try:
        parsed = float(retry_after)
    except ValueError:
        try:
            parsed = (parsedate_to_datetime(retry_after) - now()).total_seconds()
        except (ValueError, TypeError, OverflowError):
            pass
    if parsed == math.inf:
        return math.inf
    if parsed is not None and not math.isfinite(parsed):
        parsed = 0.0
    return runtime_bridge.dispatch(
        "retry_delay", lambda: {"attempt": attempt, "seconds": parsed},
        lambda: float(2**attempt) if parsed is None else max(0.0, parsed),
        lambda value: runtime_bridge.result_as(value, float),
    )


def _http_outcome(status: int, attempt: int, max_retries: int) -> str:
    def python() -> str:
        if status in (429, 502, 503, 504) and attempt < max_retries:
            return "retry"
        return {401: ErrorCategory.AUTHENTICATION.value, 403: ErrorCategory.AUTHORIZATION.value,
                404: ErrorCategory.NOT_FOUND.value, 429: ErrorCategory.RATE_LIMITED.value}.get(
                    status, ErrorCategory.SOURCE_ERROR.value)

    return runtime_bridge.text(
        "http_outcome", python, status=status, attempt=attempt, max_retries=max_retries,
    )


def _cursor_repeated(cursor: str, seen: set[str]) -> bool:
    def fingerprint(value: str) -> str:
        return hashlib.sha256(value.encode("utf-8", "surrogatepass")).hexdigest()

    return runtime_bridge.dispatch(
        "cursor_repeated", lambda: {"cursor": fingerprint(cursor), "seen": [fingerprint(value) for value in seen]},
        lambda: cursor in seen, lambda value: runtime_bridge.result_as(value, bool),
    )


class EnterpriseConnector:
    connector_id = "enterprise"
    description = "Scoped read, remote ACL discovery is not implemented"
    pagination_kind = PaginationKind.CURSOR

    def __init__(
        self,
        binding: EnterpriseBinding,
        base_url: str,
        allowed_hosts: tuple[str, ...],
        secret_resolver: SecretResolver,
        *,
        transport: HttpTransport = urllib_transport,
        clock: Callable[[], float] = time.monotonic,
        sleep: Callable[[float], None] = time.sleep,
        now: Callable[[], datetime] = lambda: datetime.now(UTC),
    ) -> None:
        parsed = urlsplit(base_url)
        if (
            parsed.scheme != "https"
            or parsed.hostname not in allowed_hosts
            or parsed.username or parsed.password or parsed.query or parsed.fragment
            or parsed.port not in (None, 443)
        ):
            raise ValueError("base URL must be an explicitly allowed HTTPS origin")
        self.binding = binding
        self.base_url = base_url.rstrip("/")
        self.secret_resolver = secret_resolver
        self.transport = transport
        self.clock, self.sleep, self.now = clock, sleep, now

    @property
    def capabilities(self) -> ConnectorCapabilityContract:
        return ConnectorCapabilityContract(
            schema_version=SCHEMA_VERSION,
            connector_id=self.connector_id,
            implementation=CapabilitySupport.PARTIAL,
            schema_discovery=SchemaDiscoveryLevel.PARTIAL,
            supported_types=("string", "datetime"),
            auth=AuthSupport((AuthKind.TOKEN_REF,)),
            query=QuerySupport(QueryKind.API, CapabilitySupport.PARTIAL),
            pagination=PaginationSupport(CapabilitySupport.SUPPORTED, (self.pagination_kind,)),
            cancelable=True,
            limits=LimitsSupport(row_limit=True, time_limit=True),
            execution_modes=(ExecutionMode.EXTRACT,),
            freshness=FreshnessPolicy(self.binding.ttl_seconds),
            requires_network=True,
            description=self.description,
        )

    def authorize(self, context: EnterpriseReadContext) -> None:
        if context.tenant_id != self.binding.tenant_id or context.principal_id not in self.binding.allowed_principals:
            raise EnterpriseConnectorError(ErrorCategory.AUTHORIZATION, self.connector_id)

    def auth_headers(self, secrets: Mapping[str, str]) -> dict[str, str]:
        token = secrets["token"]
        if not token or any(char in token for char in "\r\n"):
            raise ValueError("invalid credential")
        return {"Authorization": f"Bearer {token}"}

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        raise NotImplementedError

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        raise NotImplementedError

    def normalize(self, item: JsonObject, observed: datetime) -> EnterpriseEvidence:
        raise NotImplementedError

    def evidence(
        self, record_id: str, kind: Literal["document", "event", "metric", "metadata"], title: str, content: str, url: str,
        observed: datetime, updated: str | None = None,
    ) -> EnterpriseEvidence:
        if not record_id:
            raise ValueError("source record identity is required")
        return EnterpriseEvidence(
            tenant_id=self.binding.tenant_id, source_id=self.binding.source_id,
            connector_id=self.connector_id, record_id=record_id, kind=kind,
            title=title, text=content, source_url=url, observed_at=observed,
            source_updated_at=updated, expires_at=observed + timedelta(seconds=self.binding.ttl_seconds),
            allowed_principals=self.binding.allowed_principals, scope=self.binding.scope,
            content_hash=hashlib.sha256(json.dumps([record_id, title, content, updated], ensure_ascii=False).encode()).hexdigest(),
        )

    def get(self, path: str, params: Mapping[str, object], headers: Mapping[str, str]) -> HttpRequest:
        return HttpRequest("GET", self.base_url + path + ("?" + urlencode(params) if params else ""), headers)

    def read(
        self, context: EnterpriseReadContext, *, cancelled: Callable[[], bool] = lambda: False,
    ) -> EnterpriseReadResult:
        self.authorize(context)
        if cancelled():
            return EnterpriseReadResult((), False, "cancelled", 0)
        started, observed = self.clock(), self.now()
        records: list[EnterpriseEvidence] = []
        cursor: str | None = None
        seen_cursors: set[str] = set()
        headers = {"Accept": "application/json", "Content-Type": "application/json"}
        try:
            headers.update(self.auth_headers(self.secret_resolver(self.binding.credential_ref)))
        except Exception:
            raise EnterpriseConnectorError(ErrorCategory.AUTHENTICATION, self.connector_id) from None
        for page in range(context.max_pages):
            if cancelled():
                return EnterpriseReadResult(tuple(records), False, "cancelled", page)
            try:
                request = self.page_request(cursor, min(100, context.max_records - len(records)), headers)
                for attempt in range(context.max_retries + 1):
                    remaining = context.timeout_seconds - (self.clock() - started)
                    if remaining <= 0:
                        return EnterpriseReadResult(tuple(records), False, "time_limit", page)
                    if cancelled():
                        return EnterpriseReadResult(tuple(records), False, "cancelled", page)
                    response = self.transport(request, remaining)
                    if response.status == 200:
                        break
                    outcome = _http_outcome(response.status, attempt, context.max_retries)
                    if outcome != "retry":
                        break
                    delay = _retry_delay(response.headers, attempt, self.now)
                    remaining = context.timeout_seconds - (self.clock() - started)
                    if delay >= remaining:
                        return EnterpriseReadResult(tuple(records), False, "time_limit", page)
                    self.sleep(delay)
                if self.clock() - started >= context.timeout_seconds:
                    return EnterpriseReadResult(tuple(records), False, "time_limit", page + 1)
                if cancelled():
                    return EnterpriseReadResult(tuple(records), False, "cancelled", page + 1)
                if response.status != 200:
                    raise EnterpriseConnectorError(ErrorCategory(outcome), self.connector_id, response.status)
                items, cursor = self.parse_page(response.payload)
                for index, item in enumerate(items):
                    if index % 64 == 0 and cancelled():
                        return EnterpriseReadResult(tuple(records), False, "cancelled", page + 1)
                    if self.clock() - started >= context.timeout_seconds:
                        return EnterpriseReadResult(tuple(records), False, "time_limit", page + 1)
                    if len(records) >= context.max_records:
                        return EnterpriseReadResult(tuple(records), False, "record_limit", page + 1)
                    records.append(self.normalize(item, observed))
                if self.clock() - started >= context.timeout_seconds:
                    return EnterpriseReadResult(tuple(records), False, "time_limit", page + 1)
                if cancelled():
                    return EnterpriseReadResult(tuple(records), False, "cancelled", page + 1)
            except EnterpriseConnectorError:
                raise
            except TimeoutError:
                raise EnterpriseConnectorError(ErrorCategory.TIMEOUT, self.connector_id) from None
            except (URLError, OSError):
                raise EnterpriseConnectorError(ErrorCategory.UNAVAILABLE, self.connector_id) from None
            except (ValueError, KeyError, TypeError):
                raise EnterpriseConnectorError(ErrorCategory.SOURCE_ERROR, self.connector_id) from None
            if cursor is None:
                return EnterpriseReadResult(tuple(records), True, "complete", page + 1)
            if len(records) >= context.max_records:
                return EnterpriseReadResult(tuple(records), False, "record_limit", page + 1)
            if _cursor_repeated(cursor, seen_cursors):
                raise EnterpriseConnectorError(ErrorCategory.SOURCE_ERROR, self.connector_id)
            seen_cursors.add(cursor)
        return EnterpriseReadResult(tuple(records), False, "page_limit", context.max_pages)
