from __future__ import annotations

import json
import logging
import time
from collections.abc import Mapping
from datetime import datetime, timedelta
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.contracts.fidelity import FidelityReport
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge
from core.validation.visual_similarity import VisualComparison

if TYPE_CHECKING:
    from core.validation.fidelity_gate import (
        DegradationEntry,
        EvidenceEnvelope,
        FidelityGateDecision,
        VisualLiveness,
    )

PROTOCOL = "dataviz.fidelity_gate.v1"
MODE_ENV = "DATAVIZ_FIDELITY_GATE_MODE"
BINARY_ENV = "DATAVIZ_FIDELITY_GATE_BINARY"
MAX_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 32
MAX_NODES = 20_000
MAX_STRING = 16_384
MAX_ITEMS = 4_096
TIMEOUT_SECONDS = 5.0
_STATUSES = frozenset({"planned", "ready", "blocked", "accepted"})
_logger = logging.getLogger(__name__)


class RustFidelityGateError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_BYTES,
        MAX_BYTES,
        MAX_DEPTH,
        None,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_fidelity_gate",
    "Fidelity gate",
    RustFidelityGateError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-fidelity-gate", BINARY_ENV, RustFidelityGateError, "Fidelity gate",
        check_override_parents=False,
    )


def _check_text(value: Any, label: str) -> str:
    if type(value) is not str:
        raise RustFidelityGateError(f"Fidelity gate {label} must be a string.")
    if len(value) > MAX_STRING:
        raise RustFidelityGateError(f"Fidelity gate {label} exceeds string bound.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustFidelityGateError(f"Fidelity gate {label} contains invalid UTF-8.") from None
    if len(encoded) > MAX_STRING:
        raise RustFidelityGateError(f"Fidelity gate {label} exceeds byte bound.")
    return value


def _check_nonneg_int(value: Any, label: str) -> int:
    if type(value) is not int or value < 0 or value >= 2**64:
        raise RustFidelityGateError(f"Fidelity gate {label} must be an unsigned 64-bit int.")
    return value


def _build_request(
    report: FidelityReport,
    *,
    evidence: EvidenceEnvelope | None,
    expected_hashes: Mapping[str, str] | None,
    liveness: tuple[VisualLiveness, ...],
    degradations: tuple[DegradationEntry, ...],
    comparisons: tuple[VisualComparison, ...],
    now: datetime | None,
    max_evidence_age: timedelta,
) -> bytes:
    if not isinstance(report, FidelityReport):
        raise TypeError("report must be a FidelityReport")
    if now is not None and not isinstance(now, datetime):
        raise TypeError("now must be a datetime or None")
    if not isinstance(max_evidence_age, timedelta):
        raise TypeError("max_evidence_age must be a timedelta")
    if len(liveness) > MAX_ITEMS or len(degradations) > MAX_ITEMS or len(comparisons) > MAX_ITEMS:
        raise RustFidelityGateError("Fidelity gate collection budget exceeded.")

    evidence_payload: dict[str, Any] | None = None
    if evidence is not None:
        if len(evidence.hashes) > MAX_ITEMS:
            raise RustFidelityGateError("Fidelity gate evidence hash count exceeded.")
        exp_map = expected_hashes or {}
        if len(exp_map) > MAX_ITEMS:
            raise RustFidelityGateError("Fidelity gate expected hash count exceeded.")
        evidence_payload = {
            "hashes": {
                _check_text(str(k), "hash key"): _check_text(str(v).lower(), "hash value")
                for k, v in evidence.hashes.items()
            },
            "expected_hashes": {
                _check_text(str(k), "expected key"): _check_text(str(v).lower(), "expected value")
                for k, v in exp_map.items()
            },
            "captured_at": _check_text(evidence.captured_at, "captured_at"),
        }

    age_micros = (
        max_evidence_age.days * 86_400 + max_evidence_age.seconds
    ) * 1_000_000 + max_evidence_age.microseconds
    if age_micros < -(2**63) or age_micros >= 2**63:
        raise RustFidelityGateError("Fidelity gate max_evidence_age out of bounds.")

    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "report": {
            "total": _check_nonneg_int(report.summary.total, "report.summary.total"),
            "unsupported": _check_nonneg_int(
                report.summary.unsupported, "report.summary.unsupported"
            ),
            "manual_review": _check_nonneg_int(
                report.summary.manual_review, "report.summary.manual_review"
            ),
            "accepted": bool(report.accepted),
        },
        "evidence": evidence_payload,
        "liveness": [
            {
                "visual_id": _check_text(item.visual_id, "liveness.visual_id"),
                "policy": _check_text(item.policy.value, "liveness.policy"),
                "row_count": _check_nonneg_int(item.row_count, "liveness.row_count"),
                "mark_count": _check_nonneg_int(item.mark_count, "liveness.mark_count"),
                "error": _check_text(item.error, "liveness.error"),
            }
            for item in liveness
        ],
        "degradations": [
            {
                "category": _check_text(item.category, "degradation.category"),
                "element_id": _check_text(item.element_id, "degradation.element_id"),
                "reason": _check_text(item.reason, "degradation.reason"),
                "source_ref": _check_text(item.source_ref, "degradation.source_ref"),
                "severity": _check_text(item.severity.value, "degradation.severity"),
                "waiver_id": _check_text(item.waiver_id, "degradation.waiver_id"),
            }
            for item in degradations
        ],
        "comparisons": [
            {
                "page_id": _check_text(item.page_id, "comparison.page_id"),
                "status": _check_text(item.status.value, "comparison.status"),
            }
            for item in comparisons
        ],
        "now": None if now is None else _check_text(now.isoformat(), "now"),
        "max_evidence_age_micros": age_micros,
    }
    try:
        payload = json.dumps(
            request, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode("utf-8")
    except (TypeError, ValueError, RecursionError):
        raise RustFidelityGateError("Fidelity gate request is not serializable.") from None
    if len(payload) > MAX_BYTES:
        raise RustFidelityGateError("Fidelity gate request budget exceeded.")
    return payload


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    status = envelope.get("status")
    if status == "error":
        if set(envelope) != {"protocol", "status", "code", "message"}:
            raise RustFidelityGateError("Fidelity gate error shape is invalid.")
        code = envelope["code"]
        message = envelope["message"]
        if code == "invalid_input" and type(message) is str:
            raise ValueError(message)
        raise RustFidelityGateError("Fidelity gate worker rejected the request.")
    if status != "ok" or set(envelope) != {"protocol", "status", "decision"}:
        raise RustFidelityGateError("Fidelity gate response shape is invalid.")
    decision = envelope["decision"]
    if not isinstance(decision, dict):
        raise RustFidelityGateError("Fidelity gate decision payload is invalid.")
    return decision


def _str_tuple(value: Any, label: str) -> tuple[str, ...]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustFidelityGateError(f"Fidelity gate {label} must be a bounded list.")
    items: list[str] = []
    seen: set[str] = set()
    for entry in value:
        text = _check_text(entry, label)
        if text in seen:
            raise RustFidelityGateError(f"Fidelity gate {label} contains duplicates.")
        seen.add(text)
        items.append(text)
    return tuple(items)


def _verify_and_build(
    decision: dict[str, Any],
    report: FidelityReport,
    degradations: tuple[DegradationEntry, ...],
) -> FidelityGateDecision:
    from core.validation.fidelity_gate import FidelityGateDecision, GateStatus

    expected_keys = {
        "status",
        "accepted",
        "blockers",
        "pending",
        "warnings",
        "degradation_count",
        "metadata",
    }
    if set(decision) != expected_keys:
        raise RustFidelityGateError("Fidelity gate decision schema mismatch.")
    raw_status = decision["status"]
    if type(raw_status) is not str or raw_status not in _STATUSES:
        raise RustFidelityGateError("Fidelity gate decision status is invalid.")
    status = GateStatus(raw_status)
    accepted = decision["accepted"]
    if type(accepted) is not bool or accepted != (status is GateStatus.ACCEPTED):
        raise RustFidelityGateError("Fidelity gate accepted flag disagrees with status.")
    blockers = _str_tuple(decision["blockers"], "blockers")
    pending = _str_tuple(decision["pending"], "pending")
    warnings = _str_tuple(decision["warnings"], "warnings")
    degradation_count = decision["degradation_count"]
    if type(degradation_count) is not int:
        raise RustFidelityGateError("Fidelity gate degradation_count is invalid.")
    metadata = decision["metadata"]
    if metadata != {"source_report_accepted": bool(report.accepted)}:
        raise RustFidelityGateError("Fidelity gate decision metadata disagrees.")

    if report.summary.total == 0:
        if (
            status is not GateStatus.PLANNED
            or blockers
            or warnings
            or pending != ("no assessed capability verdicts",)
            or degradation_count != 0
        ):
            raise RustFidelityGateError("Fidelity gate planned decision invariants failed.")
        return FidelityGateDecision(status=status, pending=pending)

    expected_degradations = len({item.key for item in degradations})
    if degradation_count != expected_degradations:
        raise RustFidelityGateError("Fidelity gate degradation_count mismatch.")
    expected_status = (
        GateStatus.BLOCKED if blockers else (GateStatus.READY if pending else GateStatus.ACCEPTED)
    )
    if status is not expected_status:
        raise RustFidelityGateError("Fidelity gate status disagrees with blockers/pending.")
    return FidelityGateDecision(
        status=status,
        blockers=blockers,
        pending=pending,
        warnings=warnings,
        degradation_count=degradation_count,
        metadata=dict(metadata),
    )


def derive_native(
    report: FidelityReport,
    *,
    evidence: EvidenceEnvelope | None = None,
    expected_hashes: Mapping[str, str] | None = None,
    liveness: tuple[VisualLiveness, ...] = (),
    degradations: tuple[DegradationEntry, ...] = (),
    comparisons: tuple[VisualComparison, ...] = (),
    now: datetime | None = None,
    max_evidence_age: timedelta = timedelta(hours=24),
) -> FidelityGateDecision:
    payload = _build_request(
        report,
        evidence=evidence,
        expected_hashes=expected_hashes,
        liveness=liveness,
        degradations=degradations,
        comparisons=comparisons,
        now=now,
        max_evidence_age=max_evidence_age,
    )
    decision = parse_response(_invoke(payload))
    return _verify_and_build(decision, report, degradations)


def dispatch(
    report: FidelityReport,
    *,
    evidence: EvidenceEnvelope | None = None,
    expected_hashes: Mapping[str, str] | None = None,
    liveness: tuple[VisualLiveness, ...] = (),
    degradations: tuple[DegradationEntry, ...] = (),
    comparisons: tuple[VisualComparison, ...] = (),
    now: datetime | None = None,
    max_evidence_age: timedelta = timedelta(hours=24),
) -> FidelityGateDecision:
    from core.validation.fidelity_gate import _derive_fidelity_gate_python

    oracle = partial(
        _derive_fidelity_gate_python,
        report,
        evidence=evidence,
        expected_hashes=expected_hashes,
        liveness=liveness,
        degradations=degradations,
        comparisons=comparisons,
        now=now,
        max_evidence_age=max_evidence_age,
    )
    native = partial(
        derive_native,
        report,
        evidence=evidence,
        expected_hashes=expected_hashes,
        liveness=liveness,
        degradations=degradations,
        comparisons=comparisons,
        now=now,
        max_evidence_age=max_evidence_age,
    )
    return _BRIDGE.dispatch(
        configured_mode(),
        oracle,
        native,
        equivalent=lambda left, right: left.to_dict() == right.to_dict(),
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustFidelityGateError",
    "configured_binary",
    "configured_mode",
    "derive_native",
    "dispatch",
    "parse_response",
]
