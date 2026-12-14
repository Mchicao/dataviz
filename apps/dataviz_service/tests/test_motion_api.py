from datetime import UTC, datetime, timedelta

from starlette.testclient import TestClient

from apps.dataviz_service.analysis.freshness import SourceObservation
from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.motion_api import build_motion_worker
from apps.dataviz_service.security.authorization import ResourceScope, Role, RoleAssignment
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query


def motion_client(tmp_path):
    store, authorization, principal, _ = analysis_fixture()
    authorization.grant(RoleAssignment(principal_id=principal.id, tenant_id=principal.tenant_id,
        role=Role.EDITOR, scope=ResourceScope.PROJECT, resource_id="project"))
    principal = principal.model_copy(update={"scopes": frozenset({Scope.READ, Scope.WRITE})})
    now = datetime.now(UTC)
    observation = SourceObservation(version_id="version", datasource="orders",
        checked_at=now - timedelta(minutes=1), valid_until=now + timedelta(hours=1))
    analysis = AnalysisService(authorization=authorization, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend())),
        source_observer=lambda *_: observation)
    font = tmp_path / "fixture.ttf"
    font.write_bytes(b"fixture font; no rendering is performed in API lifecycle tests")
    lock = tmp_path / "Cargo.lock"
    lock.write_text("version = 4\n", encoding="utf-8")
    worker = build_motion_worker(analysis, root=tmp_path / "jobs", font_file=font,
                                font_family="Fixture", cargo_lock=lock)
    class Verifier:
        def verify(self, token):
            return principal if token == "owner" else principal.model_copy(update={"id": "other"})
    client = TestClient(create_app(store=store, verifier=Verifier(), allowed_origins=["http://localhost"],
        allowed_hosts=["testserver"], analysis=analysis, motion_worker=worker))
    return client, worker, analysis, principal, store, authorization


def test_prepare_cancel_retry_and_revision_approval_are_authenticated(tmp_path):
    client, _, analysis, principal, _, _ = motion_client(tmp_path)
    snapshot = analysis.run(principal, "project", sum_query())
    headers = {"Authorization": "Bearer owner"}
    base = "/api/projects/project/motion"
    draft = client.post(base + "/draft", headers=headers, json={"snapshot_id": snapshot.snapshot_id})
    assert draft.status_code == 200
    spec = draft.json()["spec"]
    assert spec["scenes"][0]["binding"]["column"] == "total"
    prepared = client.post(base, headers=headers, json={"snapshot_id": snapshot.snapshot_id, "spec": spec})
    assert prepared.status_code == 200
    job = prepared.json()
    assert job["status"] == "prepared"
    route = base + "/" + job["job_id"]
    assert client.post(route + "/render", headers=headers, json={"spec_hash": "f" * 64}).status_code == 400
    cancelled = client.post(route + "/cancel", headers=headers, json={"spec_hash": job["spec_hash"]})
    assert cancelled.json()["status"] == "cancelled"
    retry = client.post(route + "/retry", headers=headers, json={"spec_hash": job["spec_hash"]})
    assert retry.status_code == 200
    assert retry.json()["status"] == "prepared"
    assert retry.json()["job_id"] != job["job_id"]
    assert client.get(route + "/video", headers=headers).status_code == 503


def test_captions_are_served_only_to_the_owner(tmp_path):
    client, _, analysis, principal, _, authorization = motion_client(tmp_path)
    snapshot = analysis.run(principal, "project", sum_query())
    headers = {"Authorization": "Bearer owner"}
    base = "/api/projects/project/motion"
    spec = client.post(base + "/draft", headers=headers, json={"snapshot_id": snapshot.snapshot_id}).json()["spec"]
    job = client.post(base, headers=headers, json={"snapshot_id": snapshot.snapshot_id, "spec": spec}).json()
    route = base + "/" + job["job_id"]
    captions = client.get(route + "/captions", headers=headers)
    assert captions.status_code == 200
    assert captions.headers["content-type"].startswith("text/vtt")
    assert "WEBVTT" in captions.text
    authorization.grant(RoleAssignment(principal_id="other", tenant_id=principal.tenant_id,
        role=Role.EDITOR, scope=ResourceScope.PROJECT, resource_id="project"))
    assert client.get(route + "/captions", headers={"Authorization": "Bearer other"}).status_code == 403
    assert client.get(route + "/captions").status_code == 401


def test_injected_spec_fields_are_rejected_before_preparation(tmp_path):
    client, _, analysis, principal, _, _ = motion_client(tmp_path)
    snapshot = analysis.run(principal, "project", sum_query())
    headers = {"Authorization": "Bearer owner"}
    base = "/api/projects/project/motion"
    spec = client.post(base + "/draft", headers=headers, json={"snapshot_id": snapshot.snapshot_id}).json()["spec"]
    poisoned = dict(spec)
    poisoned["rust_source"] = "fn main() { std::process::exit(1); }"
    response = client.post(base, headers=headers,
                           json={"snapshot_id": snapshot.snapshot_id, "spec": poisoned})
    assert response.status_code == 400
    assert response.json()["error"] == "INVALID_MOTION_REQUEST"
    assert not (tmp_path / "jobs").exists()


def test_other_reader_and_revocation_do_not_expose_jobs_or_video(tmp_path):
    client, _, analysis, principal, store, authorization = motion_client(tmp_path)
    snapshot = analysis.run(principal, "project", sum_query())
    owner = {"Authorization": "Bearer owner"}
    base = "/api/projects/project/motion"
    spec = client.post(base + "/draft", headers=owner, json={"snapshot_id": snapshot.snapshot_id}).json()["spec"]
    job = client.post(base, headers=owner, json={"snapshot_id": snapshot.snapshot_id, "spec": spec}).json()
    route = base + "/" + job["job_id"]
    authorization.grant(RoleAssignment(principal_id="other", tenant_id="tenant", role=Role.EDITOR,
        scope=ResourceScope.PROJECT, resource_id="project"))
    assert client.get(route, headers={"Authorization": "Bearer other"}).status_code == 403
    assert client.get(route).status_code == 401
    store.roles.clear()
    assert client.get(route, headers=owner).status_code == 403
