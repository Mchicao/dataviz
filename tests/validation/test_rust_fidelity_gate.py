from __future__ import annotations

import logging
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest

from core.contracts.capabilities import (
    SCHEMA_VERSION,
    CapabilityVerdict,
    DestinationProfile,
    EvidenceRef,
    ReasonCode,
    SourceElementRef,
    SupportLevel,
)
from core.contracts.fidelity import FidelityReport
from core.rust_binary import workspace_binary
from core.validation import fidelity_gate, rust_fidelity_gate
from core.validation.fidelity_gate import (
    DegradationEntry,
    DegradationSeverity,
    EvidenceEnvelope,
    GateStatus,
    LivenessPolicy,
    VisualLiveness,
    derive_fidelity_gate,
    derive_fidelity_gate_from_manifest,
)
from core.validation.rust_fidelity_gate import (
    BINARY_ENV,
    MODE_ENV,
    RustFidelityGateError,
)
from core.validation.visual_similarity import (
    ComparisonStatus,
    RegionComparison,
    VisualComparison,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
RELEASE_BINARY = (
    workspace_binary("dataviz-fidelity-gate")
)
HASHES = {name: char * 64 for name, char in zip(("source", "dataset", "ir", "render_plan"), "abcd")}


def _report(
    *,
    accepted: bool = False,
    total: int = 1,
    support_level: SupportLevel = SupportLevel.NATIVE,
    manual_review: bool = False,
) -> FidelityReport:
    if total == 0:
        profile = DestinationProfile(
            schema_version=SCHEMA_VERSION,
            destination="dataviz_web",
            origin="tableau",
            verdicts=(),
        )
        return FidelityReport.from_profile(profile, accepted=accepted)
    verdict = CapabilityVerdict(
        element=SourceElementRef("visual", "Sales", "v1"),
        destination="dataviz_web",
        support_level=support_level,
        reason_code=ReasonCode.NONE
        if support_level is SupportLevel.NATIVE
        else ReasonCode.NO_NATIVE_EQUIVALENT,
        reason="" if support_level is SupportLevel.NATIVE else "unsupported visual",
        manual_review=manual_review,
        evidence=(EvidenceRef("screenshot", "evidence/sales.png"),),
    )
    profile = DestinationProfile(
        schema_version=SCHEMA_VERSION,
        destination="dataviz_web",
        origin="tableau",
        verdicts=(verdict,),
    )
    return FidelityReport.from_profile(profile, accepted=accepted)


def _evidence(*, captured_at: str = "2026-08-09T20:00:00-04:00") -> EvidenceEnvelope:
    return EvidenceEnvelope(
        hashes=HASHES,
        frontend_build_id="web-1",
        captured_at=captured_at,
        viewport_width=1280,
        viewport_height=720,
        locale="es-CL",
        timezone="America/Santiago",
    )


def _comparison(
    status: ComparisonStatus = ComparisonStatus.PASSED, page_id: str = "Overview"
) -> VisualComparison:
    return VisualComparison(
        page_id=page_id,
        status=status,
        regions=(RegionComparison("chart", status, 0.0, 0.0, 0.0),),
    )


def test_rust_mode_fails_closed_without_python_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    monkeypatch.setattr(
        fidelity_gate,
        "_derive_fidelity_gate_python",
        lambda *args, **kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    with pytest.raises(RustFidelityGateError):
        derive_fidelity_gate(_report(), now=datetime(2026, 8, 10, tzinfo=UTC))


def test_verify_rejects_tampered_decisions() -> None:
    report = _report(accepted=True)
    bad = {
        "status": "accepted",
        "accepted": False,
        "blockers": [],
        "pending": [],
        "warnings": [],
        "degradation_count": 0,
        "metadata": {"source_report_accepted": True},
    }
    with pytest.raises(RustFidelityGateError):
        rust_fidelity_gate._verify_and_build(bad, report, ())
    wrong_count = {
        "status": "accepted",
        "accepted": True,
        "blockers": [],
        "pending": [],
        "warnings": [],
        "degradation_count": 3,
        "metadata": {"source_report_accepted": True},
    }
    with pytest.raises(RustFidelityGateError):
        rust_fidelity_gate._verify_and_build(wrong_count, report, ())


def test_rust_mode_matches_python_across_all_scenarios(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    scenarios = [
        dict(report=_report(total=0, accepted=False)),
        dict(
            report=_report(accepted=True),
            evidence=_evidence(),
            expected_hashes=HASHES,
            liveness=(VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS),),
            comparisons=(_comparison(),),
            now=datetime(2026, 8, 10, tzinfo=UTC),
        ),
        dict(
            report=_report(),
            evidence=_evidence(),
            expected_hashes=HASHES,
            liveness=(VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 1, 5),),
            degradations=(
                DegradationEntry("style", "v1", "minor", severity=DegradationSeverity.WARNING),
                DegradationEntry("style", "v1", "minor", severity=DegradationSeverity.WARNING),
                DegradationEntry("info", "v1", "note", severity=DegradationSeverity.INFO),
                DegradationEntry(
                    "blocker",
                    "v2",
                    "waived",
                    severity=DegradationSeverity.BLOCKING,
                    waiver_id="W-1",
                ),
            ),
            comparisons=(_comparison(ComparisonStatus.WARNING, ""),),
            now=datetime(2026, 8, 10, tzinfo=UTC),
        ),
        dict(
            report=_report(support_level=SupportLevel.UNSUPPORTED, manual_review=True),
            evidence=_evidence(captured_at="2026-08-01T00:00:00Z"),
            expected_hashes={"source": "F" * 64},
            liveness=(VisualLiveness("v1", LivenessPolicy.DECORATIVE, 0, 0, error="crash"),),
            degradations=(
                DegradationEntry("data", "v1", "unwaived", severity=DegradationSeverity.BLOCKING),
            ),
            comparisons=(
                _comparison(ComparisonStatus.FAILED, "P1"),
                _comparison(ComparisonStatus.PENDING, "P2"),
            ),
            now=datetime(2026, 8, 10, tzinfo=UTC),
            max_evidence_age=timedelta(hours=12),
        ),
        dict(
            report=_report(),
            evidence=_evidence(captured_at="2026-08-10T01:00:00Z"),
            expected_hashes=HASHES,
            liveness=(VisualLiveness("v1", LivenessPolicy.ALLOWS_EMPTY_STATE, 0, 0),),
            now=datetime(2026, 8, 10, tzinfo=UTC),
        ),
    ]
    expected_decisions = [derive_fidelity_gate(**kwargs).to_dict() for kwargs in scenarios]

    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    monkeypatch.setattr(
        fidelity_gate,
        "_derive_fidelity_gate_python",
        lambda *args, **kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    for kwargs, expected in zip(scenarios, expected_decisions, strict=True):
        assert derive_fidelity_gate(**kwargs).to_dict() == expected


def test_rust_mode_manifest_and_naive_now_error_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    decision = derive_fidelity_gate_from_manifest(
        _report(),
        {
            "expected_hashes": HASHES,
            "evidence": {
                "hashes": HASHES,
                "frontend_build_id": "web-1",
                "captured_at": "2026-08-09T20:00:00-04:00",
                "viewport_width": 1280,
                "viewport_height": 720,
                "locale": "es-CL",
                "timezone": "America/Santiago",
            },
            "liveness": [
                {"visual_id": "v1", "policy": "requires_marks", "row_count": 1, "mark_count": 1}
            ],
        },
        now=datetime(2026, 8, 10, tzinfo=UTC),
    )
    assert decision.status is GateStatus.READY
    assert decision.pending == ("visual comparison pending",)
    with pytest.raises(ValueError, match="timezone"):
        derive_fidelity_gate(
            _report(),
            evidence=_evidence(),
            expected_hashes=HASHES,
            now=datetime(2026, 8, 10),
        )


def test_shadow_mode_logs_match_rejected_and_python_error(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    caplog.set_level(logging.INFO, logger=rust_fidelity_gate.__name__)
    monkeypatch.setenv(MODE_ENV, "shadow")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    res = derive_fidelity_gate(
        _report(),
        evidence=_evidence(),
        expected_hashes=HASHES,
        liveness=(VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 1, 1),),
        comparisons=(_comparison(),),
        now=datetime(2026, 8, 10, tzinfo=UTC),
    )
    assert res.status is GateStatus.ACCEPTED
    assert "rust_fidelity_gate status=match" in caplog.text

    caplog.clear()
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    res2 = derive_fidelity_gate(
        _report(),
        evidence=_evidence(),
        expected_hashes=HASHES,
        liveness=(VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 1, 1),),
        comparisons=(_comparison(),),
        now=datetime(2026, 8, 10, tzinfo=UTC),
    )
    assert res2.status is GateStatus.ACCEPTED
    assert "rust_fidelity_gate status=rejected" in caplog.text

    caplog.clear()
    with pytest.raises(ValueError, match="timezone"):
        derive_fidelity_gate(
            _report(),
            evidence=_evidence(),
            expected_hashes=HASHES,
            now=datetime(2026, 8, 10),
        )
    assert "rust_fidelity_gate status=python_error" in caplog.text
