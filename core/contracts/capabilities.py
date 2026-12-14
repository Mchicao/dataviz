
from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass
from enum import StrEnum
from typing import Any, TypeVar

from core import rust_core_contracts_engine as engine
from core.contracts.provenance import OriginKind, sanitize_relative_path

SCHEMA_VERSION: str = "1.0.0"
_E = TypeVar("_E", bound=StrEnum)


class SupportLevel(StrEnum):

    NATIVE = "native"
    EXTENDED = "extended"
    APPROXIMATE = "approximate"
    UNSUPPORTED = "unsupported"

_SUPPORT_RANK: dict[SupportLevel, int] = {
    SupportLevel.NATIVE: 0,
    SupportLevel.EXTENDED: 1,
    SupportLevel.APPROXIMATE: 2,
    SupportLevel.UNSUPPORTED: 3,
}


def support_rank(level: SupportLevel) -> int:
    if not isinstance(level, SupportLevel):
        raise TypeError(f"support_rank expects SupportLevel, got {type(level).__name__}")
    return engine.dispatch(
        "capabilities_support_rank",
        lambda: _SUPPORT_RANK[level],
        lambda: engine.result_as(
            engine.execute("capabilities_support_rank", {"level": level.value}), int,
        ),
    )


class ReasonCode(StrEnum):

    NONE = "none"
    NO_NATIVE_EQUIVALENT = "no_native_equivalent"
    REQUIRES_COMPOSITION = "requires_composition"
    KNOWN_FIDELITY_GAP = "known_fidelity_gap"
    SEMANTIC_MISMATCH = "semantic_mismatch"
    PARTIAL_SUPPORT = "partial_support"
    TARGET_LIMITATION = "target_limitation"
    NEEDS_MANUAL_VERIFICATION = "needs_manual_verification"

SUPPORTED_ELEMENT_KINDS: frozenset[str] = frozenset(
    {
        "dashboard",
        "worksheet",
        "visual",
        "calculation",
        "calculated_field",
        "parameter",
        "filter",
        "datasource",
        "relationship",
        "rls",
        "layout",
    }
)

EVIDENCE_KINDS: frozenset[str] = frozenset(
    {
        "screenshot",
        "structural_audit",
        "test_output",
        "log",
        "source_node",
        "calculation_trace",
        "other",
    }
)

_PATH_EVIDENCE_KINDS: frozenset[str] = frozenset(
    {
        "screenshot",
        "structural_audit",
        "test_output",
        "log",
        "calculation_trace",
    }
)


def _coerce_capability_enum(enum_type: type[_E], value: str, field: str) -> _E:
    def error() -> ValueError:
        return ValueError(
            f"invalid {field}: {value!r} (expected one of {[member.value for member in enum_type]})"
        )

    def python() -> _E:
        try:
            return enum_type(value)
        except ValueError as exc:
            raise error() from exc

    def native() -> _E:
        try:
            result = engine.execute("capabilities_normalize", {"field": field, "value": value})
        except engine.RequestEncodingError:
            return python()
        if result is None:
            try:
                enum_type(value)
            except ValueError as exc:
                raise error() from exc
            raise error()
        return enum_type(engine.result_as(result, str))

    if type(value) is not str:
        return python()
    return engine.dispatch("capabilities_normalize", python, native)


def _coerce_support_level(value: Any) -> SupportLevel:
    if isinstance(value, SupportLevel):
        return value
    if isinstance(value, str):
        return _coerce_capability_enum(SupportLevel, value, "support_level")
    raise TypeError(f"support_level must be str or SupportLevel, not {type(value).__name__}")


def _coerce_reason_code(value: Any) -> ReasonCode:
    if isinstance(value, ReasonCode):
        return value
    if isinstance(value, str):
        return _coerce_capability_enum(ReasonCode, value, "reason_code")
    raise TypeError(f"reason_code must be str or ReasonCode, not {type(value).__name__}")


@dataclass(frozen=True)
class SourceElementRef:

    element_kind: str
    name: str = ""
    source_id: str = ""

    def __post_init__(self) -> None:
        if not isinstance(self.element_kind, str) or not self.element_kind.strip():
            raise ValueError("SourceElementRef.element_kind is required")

    def to_dict(self) -> dict[str, Any]:
        return {
            "element_kind": self.element_kind,
            "name": self.name,
            "source_id": self.source_id,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SourceElementRef:
        return cls(
            element_kind=str(data["element_kind"]),
            name=str(data.get("name", "")),
            source_id=str(data.get("source_id", "")),
        )


@dataclass(frozen=True)
class EvidenceRef:

    kind: str
    locator: str
    description: str = ""

    def __post_init__(self) -> None:
        if self.kind not in EVIDENCE_KINDS:
            raise ValueError(
                f"evidence kind not allowed: {self.kind!r}; allowlist={sorted(EVIDENCE_KINDS)}"
            )
        if not isinstance(self.locator, str) or not self.locator.strip():
            raise ValueError("EvidenceRef.locator is required")
        if self.kind in _PATH_EVIDENCE_KINDS:
            object.__setattr__(self, "locator", sanitize_relative_path(self.locator))

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": self.kind,
            "locator": self.locator,
            "description": self.description,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> EvidenceRef:
        return cls(
            kind=str(data["kind"]),
            locator=str(data["locator"]),
            description=str(data.get("description", "")),
        )


@dataclass(frozen=True)
class CapabilityVerdict:

    element: SourceElementRef
    destination: str
    support_level: SupportLevel
    reason_code: ReasonCode = ReasonCode.NONE
    reason: str = ""
    confidence: float = 1.0
    manual_review: bool = False
    evidence: tuple[EvidenceRef, ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.element, SourceElementRef):
            raise ValueError("CapabilityVerdict.element must be a SourceElementRef")
        if not isinstance(self.destination, str) or not self.destination.strip():
            raise ValueError("CapabilityVerdict.destination is required")
        if not isinstance(self.support_level, SupportLevel):
            object.__setattr__(self, "support_level", _coerce_support_level(self.support_level))
        if not isinstance(self.reason_code, ReasonCode):
            object.__setattr__(self, "reason_code", _coerce_reason_code(self.reason_code))
        if not isinstance(self.evidence, tuple):
            object.__setattr__(self, "evidence", tuple(self.evidence))
        for ev in self.evidence:
            if not isinstance(ev, EvidenceRef):
                raise TypeError("evidence entries must be EvidenceRef")
        c = self.confidence
        if isinstance(c, bool) or not isinstance(c, (int, float)):
            raise TypeError("confidence must be a number in [0.0, 1.0]")
        if not (0.0 <= float(c) <= 1.0):
            raise ValueError(f"confidence must be in [0.0, 1.0], got {c!r}")
        object.__setattr__(self, "confidence", float(c))
        level = self.support_level
        if level is SupportLevel.NATIVE:
            if self.reason_code is not ReasonCode.NONE:
                raise ValueError("a NATIVE verdict must use reason_code NONE")
            if self.reason.strip():
                raise ValueError("a NATIVE verdict must not carry a reason")
        else:
            if self.reason_code is ReasonCode.NONE:
                raise ValueError(
                    f"a {level.value!r} verdict requires a reason_code other than NONE"
                )
            if not self.reason.strip():
                raise ValueError(f"a {level.value!r} verdict requires a reason text")

    def to_dict(self) -> dict[str, Any]:
        return {
            "element": self.element.to_dict(),
            "destination": self.destination,
            "support_level": self.support_level.value,
            "reason_code": self.reason_code.value,
            "reason": self.reason,
            "confidence": self.confidence,
            "manual_review": self.manual_review,
            "evidence": [ev.to_dict() for ev in self.evidence],
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> CapabilityVerdict:
        return cls(
            element=SourceElementRef.from_dict(data["element"]),
            destination=str(data["destination"]),
            support_level=_coerce_support_level(data["support_level"]),
            reason_code=_coerce_reason_code(data.get("reason_code", ReasonCode.NONE.value)),
            reason=str(data.get("reason", "")),
            confidence=float(data.get("confidence", 1.0)),
            manual_review=bool(data.get("manual_review", False)),
            evidence=tuple(EvidenceRef.from_dict(ev) for ev in data.get("evidence", [])),
        )


@dataclass(frozen=True)
class DestinationProfile:

    schema_version: str
    destination: str
    origin: str = OriginKind.UNKNOWN.value
    verdicts: tuple[CapabilityVerdict, ...] = ()
    description: str = ""

    def __post_init__(self) -> None:
        if self.schema_version != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, "
                f"received {self.schema_version!r}"
            )
        if not isinstance(self.destination, str) or not self.destination.strip():
            raise ValueError("DestinationProfile.destination is required")
        allowed = {k.value for k in OriginKind}
        if self.origin not in allowed:
            raise ValueError(f"origin must be one of {sorted(allowed)}, got {self.origin!r}")
        if not isinstance(self.verdicts, tuple):
            object.__setattr__(self, "verdicts", tuple(self.verdicts))
        seen: set[str] = set()
        for v in self.verdicts:
            if not isinstance(v, CapabilityVerdict):
                raise TypeError("verdicts entries must be CapabilityVerdict")
            sid = v.element.source_id
            if sid:
                if sid in seen:
                    raise ValueError(f"duplicate element source_id in profile: {sid!r}")
                seen.add(sid)

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "destination": self.destination,
            "origin": self.origin,
            "description": self.description,
            "verdicts": [v.to_dict() for v in self.verdicts],
        }

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, sort_keys=True, ensure_ascii=False)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DestinationProfile:
        received = data.get("schema_version")
        if received != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, received {received!r}"
            )
        return cls(
            schema_version=SCHEMA_VERSION,
            destination=str(data["destination"]),
            origin=str(data.get("origin", OriginKind.UNKNOWN.value)),
            description=str(data.get("description", "")),
            verdicts=tuple(CapabilityVerdict.from_dict(v) for v in data.get("verdicts", [])),
        )

    @classmethod
    def from_json(cls, text: str) -> DestinationProfile:
        return cls.from_dict(json.loads(text))

__all__ = [
    "SCHEMA_VERSION",
    "CapabilityVerdict",
    "DestinationProfile",
    "EVIDENCE_KINDS",
    "EvidenceRef",
    "ReasonCode",
    "SUPPORTED_ELEMENT_KINDS",
    "SourceElementRef",
    "SupportLevel",
    "support_rank",
]
