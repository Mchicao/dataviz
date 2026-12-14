
from __future__ import annotations

import json
import sys
from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import Any

from core import rust_core_pbi_analyzers as rust_analyzers
from core.contracts.capabilities import (
    CapabilityVerdict,
    DestinationProfile,
    EvidenceRef,
    SupportLevel,
)

SCHEMA_VERSION: str = "1.0.0"


@dataclass(frozen=True)
class FidelitySummary:

    total: int = 0
    native: int = 0
    extended: int = 0
    approximate: int = 0
    unsupported: int = 0
    manual_review: int = 0
    reason_code_counts: dict[str, int] = field(default_factory=dict)
    min_confidence: float = 0.0
    mean_confidence: float = 0.0

    def __post_init__(self) -> None:
        if self.total < 0:
            raise ValueError("total must be non-negative")
        for label, value in (
            ("native", self.native),
            ("extended", self.extended),
            ("approximate", self.approximate),
            ("unsupported", self.unsupported),
            ("manual_review", self.manual_review),
        ):
            if value < 0:
                raise ValueError(f"{label} must be non-negative")
        if self.native + self.extended + self.approximate + self.unsupported != self.total:
            raise ValueError("native + extended + approximate + unsupported must equal total")
        if self.manual_review > self.total:
            raise ValueError("manual_review cannot exceed total")
        for c in (self.min_confidence, self.mean_confidence):
            if not (0.0 <= c <= 1.0):
                raise ValueError(f"confidence stats must be in [0.0, 1.0], got {c!r}")

    def fraction(self, level: SupportLevel) -> float:
        count = {
            SupportLevel.NATIVE: self.native,
            SupportLevel.EXTENDED: self.extended,
            SupportLevel.APPROXIMATE: self.approximate,
            SupportLevel.UNSUPPORTED: self.unsupported,
        }[level]
        return count / self.total if self.total else 0.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "total": self.total,
            "native": self.native,
            "extended": self.extended,
            "approximate": self.approximate,
            "unsupported": self.unsupported,
            "manual_review": self.manual_review,
            "reason_code_counts": dict(self.reason_code_counts),
            "min_confidence": self.min_confidence,
            "mean_confidence": self.mean_confidence,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> FidelitySummary:
        return cls(
            total=int(data.get("total", 0)),
            native=int(data.get("native", 0)),
            extended=int(data.get("extended", 0)),
            approximate=int(data.get("approximate", 0)),
            unsupported=int(data.get("unsupported", 0)),
            manual_review=int(data.get("manual_review", 0)),
            reason_code_counts={
                str(k): int(v) for k, v in data.get("reason_code_counts", {}).items()
            },
            min_confidence=float(data.get("min_confidence", 0.0)),
            mean_confidence=float(data.get("mean_confidence", 0.0)),
        )


def compute_summary(
    verdicts: list[CapabilityVerdict] | tuple[CapabilityVerdict, ...],
) -> FidelitySummary:
    def native() -> FidelitySummary:
        result = rust_analyzers.execute("fidelity_compute_summary", {
            "compensated_sum": sys.version_info >= (3, 12),
            "verdicts": [
                {"support_level": v.support_level.value, "reason_code": v.reason_code.value,
                 "manual_review": bool(v.manual_review), "confidence": v.confidence}
                for v in verdicts
            ],
        })
        return FidelitySummary(**rust_analyzers.result_as(result, dict))

    return rust_analyzers.dispatch(
        "fidelity_compute_summary", lambda: _compute_summary_python(verdicts), native
    )


def _compute_summary_python(
    verdicts: list[CapabilityVerdict] | tuple[CapabilityVerdict, ...],
) -> FidelitySummary:
    counts = {
        SupportLevel.NATIVE: 0,
        SupportLevel.EXTENDED: 0,
        SupportLevel.APPROXIMATE: 0,
        SupportLevel.UNSUPPORTED: 0,
    }
    reason: dict[str, int] = {}
    manual = 0
    confs: list[float] = []
    for v in verdicts:
        counts[v.support_level] += 1
        reason[v.reason_code.value] = reason.get(v.reason_code.value, 0) + 1
        if v.manual_review:
            manual += 1
        confs.append(v.confidence)
    total = len(verdicts)
    if confs:
        mn = min(confs)
        mean = sum(confs) / total
    else:
        mn = 0.0
        mean = 0.0
    return FidelitySummary(
        total=total,
        native=counts[SupportLevel.NATIVE],
        extended=counts[SupportLevel.EXTENDED],
        approximate=counts[SupportLevel.APPROXIMATE],
        unsupported=counts[SupportLevel.UNSUPPORTED],
        manual_review=manual,
        reason_code_counts=reason,
        min_confidence=mn,
        mean_confidence=mean,
    )


@dataclass(frozen=True)
class FidelityReport:

    schema_version: str
    profile: DestinationProfile
    summary: FidelitySummary = field(default_factory=FidelitySummary)
    accepted: bool = False
    evidence: tuple[EvidenceRef, ...] = ()
    reviewed_by: str = ""
    notes: str = ""

    def __post_init__(self) -> None:
        if self.schema_version != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, "
                f"received {self.schema_version!r}"
            )
        if not isinstance(self.profile, DestinationProfile):
            raise ValueError("FidelityReport.profile must be a DestinationProfile")
        if not isinstance(self.summary, FidelitySummary):
            raise ValueError("FidelityReport.summary must be a FidelitySummary")
        if not isinstance(self.evidence, tuple):
            object.__setattr__(self, "evidence", tuple(self.evidence))
        for ev in self.evidence:
            if not isinstance(ev, EvidenceRef):
                raise TypeError("evidence entries must be EvidenceRef")
        expected = compute_summary(self.profile.verdicts)
        if self.summary != expected:
            raise ValueError("summary does not match the profile's verdicts")
        if self.accepted and not self.has_evidence():
            raise ValueError(
                "an accepted report requires at least one evidence reference "
                "(report-level or on a verdict)"
            )

    @property
    def destination(self) -> str:
        return self.profile.destination

    @property
    def origin(self) -> str:
        return self.profile.origin

    def has_evidence(self) -> bool:
        if self.evidence:
            return True
        return any(v.evidence for v in self.profile.verdicts)

    @classmethod
    def from_profile(
        cls,
        profile: DestinationProfile,
        *,
        accepted: bool = False,
        evidence: tuple[EvidenceRef, ...] = (),
        reviewed_by: str = "",
        notes: str = "",
    ) -> FidelityReport:
        return cls(
            schema_version=SCHEMA_VERSION,
            profile=profile,
            summary=compute_summary(profile.verdicts),
            accepted=accepted,
            evidence=evidence,
            reviewed_by=reviewed_by,
            notes=notes,
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "profile": self.profile.to_dict(),
            "summary": self.summary.to_dict(),
            "accepted": self.accepted,
            "evidence": [ev.to_dict() for ev in self.evidence],
            "reviewed_by": self.reviewed_by,
            "notes": self.notes,
        }

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, sort_keys=True, ensure_ascii=False)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> FidelityReport:
        received = data.get("schema_version")
        if received != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, received {received!r}"
            )
        profile_raw = data.get("profile")
        if not isinstance(profile_raw, Mapping):
            raise ValueError("FidelityReport.profile must be a mapping")
        profile = DestinationProfile.from_dict(profile_raw)
        summary_raw = data.get("summary")
        if not isinstance(summary_raw, Mapping):
            raise ValueError("FidelityReport.summary is required and must be a mapping")
        summary = FidelitySummary.from_dict(summary_raw)
        return cls(
            schema_version=SCHEMA_VERSION,
            profile=profile,
            summary=summary,
            accepted=bool(data.get("accepted", False)),
            evidence=tuple(EvidenceRef.from_dict(ev) for ev in data.get("evidence", [])),
            reviewed_by=str(data.get("reviewed_by", "")),
            notes=str(data.get("notes", "")),
        )

    @classmethod
    def from_json(cls, text: str) -> FidelityReport:
        return cls.from_dict(json.loads(text))

__all__ = [
    "SCHEMA_VERSION",
    "FidelityReport",
    "FidelitySummary",
    "compute_summary",
]
