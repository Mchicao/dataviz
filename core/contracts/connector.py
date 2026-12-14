
from __future__ import annotations

import json
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any

from core import rust_core_contracts_engine as engine

SCHEMA_VERSION: str = "1.2.0"

NEUTRAL_TYPES: frozenset[str] = frozenset(
    {
        "string",
        "boolean",
        "integer",
        "float",
        "decimal",
        "date",
        "datetime",
        "binary",
    }
)

_CONNECTOR_ID_RE = re.compile(r"^[a-z][a-z0-9_]{0,63}$")

_CREDENTIAL_REF_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$")


class SchemaDiscoveryLevel(StrEnum):

    NONE = "none"
    PARTIAL = "partial"
    FULL = "full"


class AuthKind(StrEnum):

    NONE = "none"
    PASSWORD_REF = "password_ref"
    TOKEN_REF = "token_ref"
    API_KEY_REF = "api_key_ref"


class ExecutionMode(StrEnum):

    LIVE = "live"
    EXTRACT = "extract"


class CapabilitySupport(StrEnum):

    UNSUPPORTED = "unsupported"
    PARTIAL = "partial"
    SUPPORTED = "supported"


class QueryKind(StrEnum):

    NONE = "none"
    SQL = "sql"
    API = "api"


class PaginationKind(StrEnum):

    OFFSET = "offset"
    CURSOR = "cursor"
    PAGE = "page"
    TOKEN = "token"


class ErrorCategory(StrEnum):

    INVALID_REQUEST = "invalid_request"
    AUTHENTICATION = "authentication"
    AUTHORIZATION = "authorization"
    NOT_FOUND = "not_found"
    UNSUPPORTED = "unsupported"
    RATE_LIMITED = "rate_limited"
    TIMEOUT = "timeout"
    CANCELLED = "cancelled"
    UNAVAILABLE = "unavailable"
    SOURCE_ERROR = "source_error"


def _parse_semver(value: str) -> tuple[int, int, int]:
    def python() -> list[str] | None:
        if not isinstance(value, str) or not re.fullmatch(
            r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)", value
        ):
            return None
        return value.split(".")

    def native() -> list[str] | None:
        try:
            result = engine.execute("connector_parse_semver", {
                "value": value if isinstance(value, str) else None,
            })
        except engine.RequestEncodingError:
            return python()
        return result if result is None else engine.result_as(result, list)

    parts = python() if isinstance(value, str) and type(value) is not str else engine.dispatch(
        "connector_parse_semver", python, native,
    )
    if parts is None:
        raise ValueError(f"schema_version must be SemVer MAJOR.MINOR.PATCH, got {value!r}")
    major, minor, patch = parts
    return int(major), int(minor), int(patch)


def _capability_check(
    part: str, oracle: Callable[[], str | None], payload: Callable[[], dict[str, Any]],
) -> str | None:
    return engine.validate("connector_validate_capability", oracle, lambda: {"part": part, **payload()})


def _coerce_enum(enum_type: type, value: Any, label: str) -> Any:
    if isinstance(value, enum_type):
        return value
    if isinstance(value, str):
        try:
            return enum_type(value)
        except ValueError as exc:
            allowed = [member.value for member in enum_type]
            raise ValueError(f"invalid {label}: {value!r} (expected one of {allowed})") from exc
    raise TypeError(f"{label} must be str or {enum_type.__name__}, not {type(value).__name__}")


@dataclass(frozen=True)
class CredentialRef:

    value: str

    def __post_init__(self) -> None:
        if not isinstance(self.value, str) or not self.value:
            raise ValueError("CredentialRef.value is required")
        if not _CREDENTIAL_REF_RE.match(self.value):
            raise ValueError(
                f"CredentialRef.value must be an opaque identifier matching "
                f"{_CREDENTIAL_REF_RE.pattern!r} (no whitespace, '=', ':' or '@'), "
                f"got {self.value!r}"
            )

    def to_dict(self) -> dict[str, Any]:
        return {"value": self.value}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> CredentialRef:
        return cls(value=str(data["value"]))


@dataclass(frozen=True)
class AuthSupport:

    kinds: tuple[AuthKind, ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.kinds, tuple):
            object.__setattr__(self, "kinds", tuple(self.kinds))
        coerced = tuple(_coerce_enum(AuthKind, kind, "auth kind") for kind in self.kinds)
        object.__setattr__(self, "kinds", coerced)
        def python() -> str | None:
            if not coerced:
                return "empty"
            return "mixed" if AuthKind.NONE in coerced and len(coerced) > 1 else None

        error = _capability_check("auth", python, lambda: {"kinds": coerced})
        if error == "empty":
            raise ValueError("AuthSupport.kinds must declare at least one AuthKind")
        if error == "mixed":
            raise ValueError("AuthSupport.kinds must not combine NONE with referenced schemes")

    def allows(self, kind: AuthKind) -> bool:
        return kind in self.kinds

    def to_dict(self) -> dict[str, Any]:
        return {"kinds": [kind.value for kind in self.kinds]}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> AuthSupport:
        return cls(kinds=tuple(AuthKind(k) for k in data["kinds"]))


@dataclass(frozen=True)
class PushdownSupport:

    projection: bool = False
    filter: bool = False
    aggregation: bool = False
    limit: bool = False
    dialect: str = ""

    def __post_init__(self) -> None:
        def python() -> str | None:
            if self.dialect and not self.supported:
                return "unused"
            return "required" if self.supported and not self.dialect.strip() else None

        error = _capability_check("pushdown", python, lambda: {
            "dialect": self.dialect, "supported": self.supported,
        }) if type(self.dialect) is str else python()
        if error == "unused":
            raise ValueError("pushdown dialect declared without any pushdown capability")
        if error == "required":
            raise ValueError(
                "pushdown capabilities require a non-empty dialect "
                "(declaring pushdown without a dialect is invalid)"
            )

    @property
    def supported(self) -> bool:
        return bool(self.projection or self.filter or self.aggregation or self.limit)

    def to_dict(self) -> dict[str, Any]:
        return {
            "projection": self.projection,
            "filter": self.filter,
            "aggregation": self.aggregation,
            "limit": self.limit,
            "dialect": self.dialect,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PushdownSupport:
        return cls(
            projection=bool(data.get("projection", False)),
            filter=bool(data.get("filter", False)),
            aggregation=bool(data.get("aggregation", False)),
            limit=bool(data.get("limit", False)),
            dialect=str(data.get("dialect", "")),
        )


@dataclass(frozen=True)
class QuerySupport:

    kind: QueryKind = QueryKind.NONE
    support: CapabilitySupport = CapabilitySupport.UNSUPPORTED
    dialect: str = ""

    def __post_init__(self) -> None:
        object.__setattr__(self, "kind", _coerce_enum(QueryKind, self.kind, "query kind"))
        object.__setattr__(
            self,
            "support",
            _coerce_enum(CapabilitySupport, self.support, "query support"),
        )
        def python() -> str | None:
            if self.support is not CapabilitySupport.UNSUPPORTED and self.kind is QueryKind.NONE:
                return "kind"
            if self.kind is QueryKind.SQL and self.support is not CapabilitySupport.UNSUPPORTED:
                return None if self.dialect.strip() else "required"
            return "unused" if self.dialect else None

        error = _capability_check("query", python, lambda: {
            "kind": self.kind, "support": self.support, "dialect": self.dialect,
        }) if type(self.dialect) is str else python()
        if error == "kind":
            raise ValueError("query support requires query kind 'sql' or 'api'")
        if error == "required":
            raise ValueError("supported SQL query capability requires a dialect")
        if error == "unused":
            raise ValueError("query dialect is only valid for a supported/partial SQL capability")

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": self.kind.value,
            "support": self.support.value,
            "dialect": self.dialect,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> QuerySupport:
        return cls(
            kind=data.get("kind", QueryKind.NONE.value),
            support=data.get("support", CapabilitySupport.UNSUPPORTED.value),
            dialect=str(data.get("dialect", "")),
        )


@dataclass(frozen=True)
class PaginationSupport:

    support: CapabilitySupport = CapabilitySupport.UNSUPPORTED
    kinds: tuple[PaginationKind, ...] = ()

    def __post_init__(self) -> None:
        object.__setattr__(
            self,
            "support",
            _coerce_enum(CapabilitySupport, self.support, "pagination support"),
        )
        if not isinstance(self.kinds, tuple):
            object.__setattr__(self, "kinds", tuple(self.kinds))
        kinds = tuple(
            _coerce_enum(PaginationKind, kind, "pagination kind") for kind in self.kinds
        )
        object.__setattr__(self, "kinds", kinds)
        def python() -> str | None:
            if len(set(kinds)) != len(kinds):
                return "duplicates"
            if self.support is CapabilitySupport.UNSUPPORTED and kinds:
                return "unsupported"
            return "empty" if self.support is not CapabilitySupport.UNSUPPORTED and not kinds else None

        error = _capability_check("pagination", python, lambda: {"support": self.support, "items": kinds})
        if error == "duplicates":
            raise ValueError(f"duplicated pagination kinds: {kinds!r}")
        if error == "unsupported":
            raise ValueError("unsupported pagination cannot declare pagination kinds")
        if error == "empty":
            raise ValueError("partial/supported pagination must declare at least one kind")

    def to_dict(self) -> dict[str, Any]:
        return {"support": self.support.value, "kinds": [kind.value for kind in self.kinds]}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PaginationSupport:
        return cls(
            support=data.get("support", CapabilitySupport.UNSUPPORTED.value),
            kinds=tuple(data.get("kinds", ())),
        )

_COST_METADATA_FIELDS = frozenset(
    {"estimated_rows", "estimated_bytes", "source_cost_units", "currency"}
)


@dataclass(frozen=True)
class CostMetadataSupport:

    support: CapabilitySupport = CapabilitySupport.UNSUPPORTED
    fields: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        object.__setattr__(
            self,
            "support",
            _coerce_enum(CapabilitySupport, self.support, "cost metadata support"),
        )
        if not isinstance(self.fields, tuple):
            object.__setattr__(self, "fields", tuple(self.fields))
        def unknown_fields() -> list[str]:
            return [name for name in self.fields if name not in _COST_METADATA_FIELDS]

        def python() -> str | None:
            if unknown_fields():
                return "unknown"
            if len(set(self.fields)) != len(self.fields):
                return "duplicates"
            if self.support is CapabilitySupport.UNSUPPORTED and self.fields:
                return "unsupported"
            return "empty" if self.support is not CapabilitySupport.UNSUPPORTED and not self.fields else None

        error = _capability_check("cost", python, lambda: {
            "support": self.support, "items": self.fields,
        }) if all(type(name) is str for name in self.fields) else python()
        if error == "unknown":
            unknown = unknown_fields()
            raise ValueError(f"unsupported cost metadata fields: {unknown}")
        if error == "duplicates":
            raise ValueError(f"duplicated cost metadata fields: {self.fields!r}")
        if error == "unsupported":
            raise ValueError("unsupported cost metadata cannot declare fields")
        if error == "empty":
            raise ValueError("partial/supported cost metadata must declare at least one field")

    def to_dict(self) -> dict[str, Any]:
        return {"support": self.support.value, "fields": list(self.fields)}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> CostMetadataSupport:
        return cls(
            support=data.get("support", CapabilitySupport.UNSUPPORTED.value),
            fields=tuple(str(field_name) for field_name in data.get("fields", ())),
        )


@dataclass(frozen=True)
class ErrorSemantics:

    support: CapabilitySupport = CapabilitySupport.UNSUPPORTED
    categories: tuple[ErrorCategory, ...] = ()
    retryable: tuple[ErrorCategory, ...] = ()

    def __post_init__(self) -> None:
        object.__setattr__(
            self,
            "support",
            _coerce_enum(CapabilitySupport, self.support, "error semantics support"),
        )
        if not isinstance(self.categories, tuple):
            object.__setattr__(self, "categories", tuple(self.categories))
        if not isinstance(self.retryable, tuple):
            object.__setattr__(self, "retryable", tuple(self.retryable))
        categories = tuple(
            _coerce_enum(ErrorCategory, category, "error category") for category in self.categories
        )
        retryable = tuple(
            _coerce_enum(ErrorCategory, category, "retryable error category")
            for category in self.retryable
        )
        object.__setattr__(self, "categories", categories)
        object.__setattr__(self, "retryable", retryable)
        def python() -> str | None:
            if len(set(categories)) != len(categories):
                return "duplicates"
            if len(set(retryable)) != len(retryable):
                return "duplicate_retryable"
            if self.support is CapabilitySupport.UNSUPPORTED and (categories or retryable):
                return "unsupported"
            if self.support is not CapabilitySupport.UNSUPPORTED and not categories:
                return "empty"
            return None if set(retryable).issubset(categories) else "subset"

        error = _capability_check("errors", python, lambda: {
            "support": self.support, "items": categories, "retryable": retryable,
        })
        if error == "duplicates":
            raise ValueError(f"duplicated error categories: {categories!r}")
        if error == "duplicate_retryable":
            raise ValueError(f"duplicated retryable error categories: {retryable!r}")
        if error == "unsupported":
            raise ValueError("unsupported error semantics cannot declare categories")
        if error == "empty":
            raise ValueError("partial/supported error semantics must declare categories")
        if error == "subset":
            raise ValueError("retryable error categories must be a subset of declared categories")

    def to_dict(self) -> dict[str, Any]:
        return {
            "support": self.support.value,
            "categories": [category.value for category in self.categories],
            "retryable": [category.value for category in self.retryable],
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ErrorSemantics:
        return cls(
            support=data.get("support", CapabilitySupport.UNSUPPORTED.value),
            categories=tuple(data.get("categories", ())),
            retryable=tuple(data.get("retryable", ())),
        )


@dataclass(frozen=True)
class LimitsSupport:

    row_limit: bool = False
    time_limit: bool = False
    cost_limit: bool = False

    def to_dict(self) -> dict[str, Any]:
        return {
            "row_limit": self.row_limit,
            "time_limit": self.time_limit,
            "cost_limit": self.cost_limit,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> LimitsSupport:
        return cls(
            row_limit=bool(data.get("row_limit", False)),
            time_limit=bool(data.get("time_limit", False)),
            cost_limit=bool(data.get("cost_limit", False)),
        )


@dataclass(frozen=True)
class FreshnessPolicy:

    ttl_seconds: int = 0

    def __post_init__(self) -> None:
        ttl = self.ttl_seconds

        def python() -> str | None:
            if isinstance(ttl, bool) or not isinstance(ttl, int):
                return "type"
            return "range" if ttl < 1 else None

        error = python() if isinstance(ttl, int) and type(ttl) not in (int, bool) else _capability_check(
            "freshness", python, lambda: {"ttl_seconds": ttl if type(ttl) is int else None},
        )
        if error == "type":
            raise TypeError(f"ttl_seconds must be an int, got {self.ttl_seconds!r}")
        if error == "range":
            raise ValueError(f"ttl_seconds must be >= 1, got {self.ttl_seconds!r}")

    def to_dict(self) -> dict[str, Any]:
        return {"ttl_seconds": self.ttl_seconds}

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> FreshnessPolicy:
        return cls(ttl_seconds=int(data["ttl_seconds"]))


@dataclass(frozen=True)
class ConnectorCapabilityContract:

    schema_version: str
    connector_id: str
    implementation: CapabilitySupport = CapabilitySupport.SUPPORTED
    schema_discovery: SchemaDiscoveryLevel = SchemaDiscoveryLevel.NONE
    supported_types: tuple[str, ...] = ()
    auth: AuthSupport = field(default_factory=lambda: AuthSupport(kinds=(AuthKind.NONE,)))
    query: QuerySupport = field(default_factory=QuerySupport)
    pagination: PaginationSupport = field(default_factory=PaginationSupport)
    pushdown: PushdownSupport = field(default_factory=PushdownSupport)
    streaming_row_chunkable: bool = False
    cancelable: bool = False
    limits: LimitsSupport = field(default_factory=LimitsSupport)
    cost_metadata: CostMetadataSupport = field(default_factory=CostMetadataSupport)
    error_semantics: ErrorSemantics = field(default_factory=ErrorSemantics)
    native_rls: bool = False
    execution_modes: tuple[ExecutionMode, ...] = ()
    freshness: FreshnessPolicy | None = None
    requires_network: bool = False
    description: str = ""

    def __post_init__(self) -> None:
        current_major, current_minor, _ = _parse_semver(SCHEMA_VERSION)
        major, minor, _ = _parse_semver(self.schema_version)
        if major != current_major or minor > current_minor:
            raise ValueError(
                f"schema_version incompatible: reader={SCHEMA_VERSION!r}, "
                f"received={self.schema_version!r}"
            )
        if self.schema_version != SCHEMA_VERSION:
            object.__setattr__(self, "schema_version", SCHEMA_VERSION)
        id_error = _capability_check(
            "id",
            lambda: None if isinstance(self.connector_id, str) and _CONNECTOR_ID_RE.match(self.connector_id) else "id",
            lambda: {"value": self.connector_id if isinstance(self.connector_id, str) else None},
        )
        if id_error is not None:
            raise ValueError(
                f"connector_id must match {_CONNECTOR_ID_RE.pattern!r}, got {self.connector_id!r}"
            )
        object.__setattr__(
            self,
            "implementation",
            _coerce_enum(CapabilitySupport, self.implementation, "implementation support"),
        )
        object.__setattr__(
            self,
            "schema_discovery",
            _coerce_enum(SchemaDiscoveryLevel, self.schema_discovery, "schema_discovery"),
        )
        if not isinstance(self.supported_types, tuple):
            object.__setattr__(self, "supported_types", tuple(self.supported_types))
        types = self.supported_types

        def type_check() -> str | None:
            if not types and self.implementation is not CapabilitySupport.UNSUPPORTED:
                return "empty"
            if any(t not in NEUTRAL_TYPES for t in types):
                return "unknown"
            return "duplicates" if len(set(types)) != len(types) else None

        type_error = _capability_check("types", type_check, lambda: {
            "implementation": self.implementation, "types": types,
        }) if all(type(t) is str for t in types) else type_check()
        if type_error == "empty":
            raise ValueError("implemented connectors must declare at least one neutral type")
        if type_error == "unknown":
            unknown = [t for t in types if t not in NEUTRAL_TYPES]
            raise ValueError(
                f"unsupported neutral types: {unknown} (allowlist={sorted(NEUTRAL_TYPES)})"
            )
        if type_error == "duplicates":
            raise ValueError(f"duplicated supported types: {types!r}")
        if not isinstance(self.auth, AuthSupport):
            object.__setattr__(self, "auth", AuthSupport.from_dict(self.auth))
        if not isinstance(self.query, QuerySupport):
            object.__setattr__(self, "query", QuerySupport.from_dict(self.query))
        if not isinstance(self.pagination, PaginationSupport):
            object.__setattr__(self, "pagination", PaginationSupport.from_dict(self.pagination))
        if not isinstance(self.pushdown, PushdownSupport):
            object.__setattr__(self, "pushdown", PushdownSupport.from_dict(self.pushdown))
        if not isinstance(self.limits, LimitsSupport):
            object.__setattr__(self, "limits", LimitsSupport.from_dict(self.limits))
        if not isinstance(self.cost_metadata, CostMetadataSupport):
            object.__setattr__(
                self, "cost_metadata", CostMetadataSupport.from_dict(self.cost_metadata)
            )
        if not isinstance(self.error_semantics, ErrorSemantics):
            object.__setattr__(
                self, "error_semantics", ErrorSemantics.from_dict(self.error_semantics)
            )
        if not isinstance(self.execution_modes, tuple):
            object.__setattr__(self, "execution_modes", tuple(self.execution_modes))
        modes = tuple(
            _coerce_enum(ExecutionMode, mode, "execution mode") for mode in self.execution_modes
        )
        object.__setattr__(self, "execution_modes", modes)
        error = _capability_check("runtime", lambda: self._runtime_error(modes), lambda: {
            "modes": modes,
            "freshness": self.freshness is not None,
            "implementation": self.implementation,
            **self._runtime_flags(),
        })
        if error is not None:
            raise ValueError(error)
        if not isinstance(self.description, str) or not self.description.strip():
            object.__setattr__(self, "description", f"{self.connector_id} connector")

    def _runtime_flags(self) -> dict[str, bool]:
        if self.implementation is not CapabilitySupport.UNSUPPORTED:
            return {}
        return {
            "query": self.query.support is not CapabilitySupport.UNSUPPORTED,
            "pagination": self.pagination.support is not CapabilitySupport.UNSUPPORTED,
            "pushdown": self.pushdown.supported,
            "runtime": bool(self.streaming_row_chunkable or self.cancelable),
            "limits": bool(self.limits.row_limit or self.limits.time_limit or self.limits.cost_limit),
            "native_rls": bool(self.native_rls),
        }

    def _runtime_error(self, modes: tuple[ExecutionMode, ...]) -> str | None:
        if not modes and self.implementation is not CapabilitySupport.UNSUPPORTED:
            return "implemented connectors must declare at least one execution_modes value"
        if ExecutionMode.EXTRACT in modes and self.freshness is None:
            return (
                "execution mode 'extract' requires a FreshnessPolicy "
                "(extract requires a freshness policy)"
            )
        if self.freshness is not None and ExecutionMode.EXTRACT not in modes:
            return "FreshnessPolicy declared without the 'extract' execution mode"
        if self.implementation is CapabilitySupport.UNSUPPORTED:
            if self.query.support is not CapabilitySupport.UNSUPPORTED:
                return "an unavailable connector cannot claim query support"
            if self.pagination.support is not CapabilitySupport.UNSUPPORTED:
                return "an unavailable connector cannot claim pagination support"
            if self.pushdown.supported:
                return "an unavailable connector cannot claim pushdown support"
            if self.streaming_row_chunkable or self.cancelable:
                return "an unavailable connector cannot claim runtime streaming/cancellation"
            if self.limits.row_limit or self.limits.time_limit or self.limits.cost_limit:
                return "an unavailable connector cannot claim enforceable query limits"
            if self.native_rls:
                return "an unavailable connector cannot claim runtime native RLS enforcement"
            if modes:
                return "an unavailable connector cannot declare operational execution modes"
        return None

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "connector_id": self.connector_id,
            "implementation": self.implementation.value,
            "schema_discovery": self.schema_discovery.value,
            "supported_types": list(self.supported_types),
            "auth": self.auth.to_dict(),
            "query": self.query.to_dict(),
            "pagination": self.pagination.to_dict(),
            "pushdown": self.pushdown.to_dict(),
            "streaming_row_chunkable": self.streaming_row_chunkable,
            "cancelable": self.cancelable,
            "limits": self.limits.to_dict(),
            "cost_metadata": self.cost_metadata.to_dict(),
            "error_semantics": self.error_semantics.to_dict(),
            "native_rls": self.native_rls,
            "execution_modes": [mode.value for mode in self.execution_modes],
            "freshness": self.freshness.to_dict() if self.freshness else None,
            "requires_network": self.requires_network,
            "description": self.description,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ConnectorCapabilityContract:
        freshness = data.get("freshness")
        return cls(
            schema_version=str(data["schema_version"]),
            connector_id=str(data["connector_id"]),
            implementation=data.get("implementation", CapabilitySupport.SUPPORTED.value),
            schema_discovery=_coerce_enum(
                SchemaDiscoveryLevel, data.get("schema_discovery", "none"), "schema_discovery"
            ),
            supported_types=tuple(str(t) for t in data.get("supported_types", ())),
            auth=(
                AuthSupport.from_dict(data["auth"])
                if "auth" in data
                else AuthSupport(kinds=(AuthKind.NONE,))
            ),
            query=QuerySupport.from_dict(data.get("query", {})),
            pagination=PaginationSupport.from_dict(data.get("pagination", {})),
            pushdown=PushdownSupport.from_dict(data.get("pushdown", {})),
            streaming_row_chunkable=bool(data.get("streaming_row_chunkable", False)),
            cancelable=bool(data.get("cancelable", False)),
            limits=LimitsSupport.from_dict(data.get("limits", {})),
            cost_metadata=CostMetadataSupport.from_dict(data.get("cost_metadata", {})),
            error_semantics=ErrorSemantics.from_dict(data.get("error_semantics", {})),
            native_rls=bool(data.get("native_rls", False)),
            execution_modes=tuple(ExecutionMode(m) for m in data.get("execution_modes", ())),
            freshness=FreshnessPolicy.from_dict(freshness) if freshness else None,
            requires_network=bool(data.get("requires_network", False)),
            description=str(data.get("description", "")),
        )

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, sort_keys=True, ensure_ascii=False)

    @classmethod
    def from_json(cls, text: str) -> ConnectorCapabilityContract:
        return cls.from_dict(json.loads(text))

__all__ = [
    "AuthKind",
    "AuthSupport",
    "CapabilitySupport",
    "ConnectorCapabilityContract",
    "CostMetadataSupport",
    "CredentialRef",
    "ErrorCategory",
    "ErrorSemantics",
    "ExecutionMode",
    "FreshnessPolicy",
    "LimitsSupport",
    "NEUTRAL_TYPES",
    "PaginationKind",
    "PaginationSupport",
    "PushdownSupport",
    "QueryKind",
    "QuerySupport",
    "SCHEMA_VERSION",
    "SchemaDiscoveryLevel",
]
