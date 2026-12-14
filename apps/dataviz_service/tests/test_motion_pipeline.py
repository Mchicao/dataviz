
from datetime import UTC, datetime, timedelta

from apps.dataviz_service.motion.compiler import snapshot_hash
from apps.dataviz_service.motion.worker import MotionWorker
from core.contracts.analysis import AnalysisEvidence, AnalysisSnapshot
from core.contracts.motion import MotionBinding, MotionScene, MotionSpec


def _snapshot() -> AnalysisSnapshot:
    now = datetime(2026, 10, 8, tzinfo=UTC)
    return AnalysisSnapshot(
        snapshot_id="snapshot-a",
        tenant_id="tenant-a",
        project_id="project-a",
        query_hash="a" * 64,
        version_ref="v1",
        created_at=now,
        expires_at=now + timedelta(minutes=30),
        source_refs=("dataset-a",),
        policy_ref="policy-1",
        columns=("revenue",),
        rows=({"revenue": 42},),
        evidence=(
            AnalysisEvidence(
                evidence_id="evidence-a",
                source_ref="dataset-a",
                observed_at=now,
                content_hash="b" * 64,
            ),
        ),
        freshness="fresh",
    )


def _spec(snapshot: AnalysisSnapshot, **changes) -> MotionSpec:
    scene = MotionScene(
        scene_id="revenue",
        title="Ingresos",
        annotation="Periodo observado",
        binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
    )
    data = dict(
        motion_id="revenue_video",
        title="Resumen",
        snapshot_id=snapshot.snapshot_id,
        snapshot_hash=snapshot_hash(snapshot),
        scenes=(scene,),
    )
    data.update(changes)
    return MotionSpec(**data)


def _worker(tmp_path, snapshot, authorize=lambda _: True, **changes):
    font = tmp_path / "font.ttf"
    font.write_bytes(b"server-configured-font-fixture")
    options = {
        "approve_render": lambda _: False,
        "font_file": font,
        "font_family": "Inter",
        "clock": lambda: snapshot.created_at,
    } | changes
    return MotionWorker(tmp_path / "jobs", authorize=authorize, **options)
