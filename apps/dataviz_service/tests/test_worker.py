
import shutil
import tempfile
from collections.abc import Generator
from pathlib import Path
from typing import Any
from unittest.mock import MagicMock, patch

import pytest

from apps.dataviz_service.contracts import (
    Job,
    JobStatus,
    Project,
    Version,
)
from apps.dataviz_service.jobs import StateStore
from apps.dataviz_service.worker import execute_job, start_worker, stop_worker, submit_job


@pytest.fixture
def temp_store_dir() -> Generator[Path, None, None]:
    tmpdir = tempfile.mkdtemp()
    yield Path(tmpdir)
    shutil.rmtree(tmpdir)


@pytest.fixture
def store(temp_store_dir: Path) -> StateStore:
    return StateStore(base_dir=temp_store_dir)


@pytest.fixture
def setup_version_files(store: StateStore) -> tuple[str, str, str]:
    tenant_id = "tenant-worker-test"
    project_id = "proj-1"
    version_id = "v-1"

    proj = Project(id=project_id, tenant_id=tenant_id, name="Project 1")
    store.save_project(tenant_id, proj)

    valid_checksum = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    version = Version(
        id=version_id, project_id=project_id, version_number=1, checksum=valid_checksum
    )
    store.save_version(tenant_id, version)

    ver_dir = store._get_tenant_dir(tenant_id) / "projects" / project_id / "versions" / version_id
    ver_dir.mkdir(parents=True, exist_ok=True)
    source_file = ver_dir / "source.twb"
    with open(source_file, "w") as f:
        f.write("<workbook></workbook>")

    return tenant_id, project_id, version_id


@patch("core.pbip_manager.PBIPManager")
@patch("core.validation.validate_pbip_output.validar_proyecto")
def test_execute_job_happy_path(
    mock_validate: MagicMock,
    mock_pbip_class: MagicMock,
    store: StateStore,
    setup_version_files: tuple[str, str, str],
) -> None:
    tenant_id, project_id, version_id = setup_version_files
    job_id = "job-happy"

    job = Job(
        id=job_id,
        tenant_id=tenant_id,
        project_id=project_id,
        version_id=version_id,
        job_type="TABLEAU_TO_PBIP",
        status=JobStatus.PENDING,
        idempotency_key="idem-happy",
    )
    store.save_job(tenant_id, job)

    mock_manager = MagicMock()
    mock_pbip_class.return_value = mock_manager
    mock_validate.return_value = {"exito": True, "mensaje": "Validation successful"}

    def mock_create_structure(*args: Any, **kwargs: Any) -> None:
        workspace_output = store.get_workspace_dir(tenant_id, job_id) / "output"
        workspace_output.mkdir(parents=True, exist_ok=True)
        with open(workspace_output / "model.bim", "w") as f:
            f.write("{}")

    mock_manager.create_structure.side_effect = mock_create_structure

    execute_job(store, tenant_id, job_id)

    updated_job = store.get_job(tenant_id, job_id)
    assert updated_job.status == JobStatus.COMPLETED
    assert updated_job.completed_at is not None
    assert updated_job.error_code is None

    result_dir = store.get_result_dir(tenant_id, job_id)
    assert result_dir.exists()
    assert (result_dir / "model.bim").exists()

    workspace_dir = store.get_workspace_dir(tenant_id, job_id)
    assert not workspace_dir.exists()


@patch("core.pbip_manager.PBIPManager")
def test_execute_job_cancellation(
    mock_pbip_class: MagicMock, store: StateStore, setup_version_files: tuple[str, str, str]
) -> None:
    tenant_id, project_id, version_id = setup_version_files
    job_id = "job-cancelled"

    job = Job(
        id=job_id,
        tenant_id=tenant_id,
        project_id=project_id,
        version_id=version_id,
        job_type="TABLEAU_TO_PBIP",
        status=JobStatus.PENDING,
        idempotency_key="idem-cancelled",
    )
    store.save_job(tenant_id, job)

    mock_manager = MagicMock()
    mock_pbip_class.return_value = mock_manager

    def simulate_user_cancelling() -> None:
        job_to_cancel = Job(
            id=job_id,
            tenant_id=tenant_id,
            project_id=project_id,
            version_id=version_id,
            job_type="TABLEAU_TO_PBIP",
            status=JobStatus.CANCELLED,
            idempotency_key="idem-cancelled",
        )
        store.save_job(tenant_id, job_to_cancel)

    mock_manager.create_structure.side_effect = simulate_user_cancelling

    execute_job(store, tenant_id, job_id)

    updated_job = store.get_job(tenant_id, job_id)
    assert updated_job.status == JobStatus.CANCELLED
    assert (
        updated_job.error_message is not None
        and "Job cancelled by user." in updated_job.error_message
    )

    workspace_dir = store.get_workspace_dir(tenant_id, job_id)
    assert not workspace_dir.exists()


@patch("core.pbip_manager.PBIPManager")
def test_execute_job_error_sanitization(
    mock_pbip_class: MagicMock, store: StateStore, setup_version_files: tuple[str, str, str]
) -> None:
    tenant_id, project_id, version_id = setup_version_files
    job_id = "job-error"

    job = Job(
        id=job_id,
        tenant_id=tenant_id,
        project_id=project_id,
        version_id=version_id,
        job_type="TABLEAU_TO_PBIP",
        status=JobStatus.PENDING,
        idempotency_key="idem-error",
    )
    store.save_job(tenant_id, job)

    mock_manager = MagicMock()
    mock_pbip_class.return_value = mock_manager
    mock_manager.create_structure.side_effect = ConnectionError(
        "Could not connect to Oracle database user=sa pass=123"
    )

    execute_job(store, tenant_id, job_id)

    updated_job = store.get_job(tenant_id, job_id)
    assert updated_job.status == JobStatus.FAILED
    assert updated_job.error_code == "INTERNAL_SERVER_ERROR"
    assert (
        updated_job.error_message is not None
        and "Could not connect" not in updated_job.error_message
    )
    assert updated_job.error_message is not None and "user=sa" not in updated_job.error_message
    assert updated_job.error_message is not None and "Correlation ID" in updated_job.error_message

    workspace_dir = store.get_workspace_dir(tenant_id, job_id)
    assert not workspace_dir.exists()


@patch("core.pbip_manager.PBIPManager")
@patch("core.validation.validate_pbip_output.validar_proyecto")
def test_worker_asynchronous_queue(
    mock_validate: MagicMock,
    mock_pbip_class: MagicMock,
    store: StateStore,
    setup_version_files: tuple[str, str, str],
) -> None:
    tenant_id, project_id, version_id = setup_version_files
    job_id = "job-async"

    job = Job(
        id=job_id,
        tenant_id=tenant_id,
        project_id=project_id,
        version_id=version_id,
        job_type="TABLEAU_TO_PBIP",
        status=JobStatus.PENDING,
        idempotency_key="idem-async",
    )
    store.save_job(tenant_id, job)

    mock_manager = MagicMock()
    mock_pbip_class.return_value = mock_manager
    mock_validate.return_value = {"exito": True, "mensaje": "Ok"}

    start_worker(store)

    try:
        submit_job(tenant_id, job_id)

        max_attempts = 30
        completed = False
        for _ in range(max_attempts):
            updated_job = store.get_job(tenant_id, job_id)
            if updated_job.status == JobStatus.COMPLETED:
                completed = True
                break
            import time

            time.sleep(0.1)

        assert completed is True

    finally:
        stop_worker()
