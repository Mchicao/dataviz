
import shutil
import tempfile
from collections.abc import Generator
from pathlib import Path
from unittest.mock import patch

import pytest

from apps.dataviz_service.api import DataVizApi
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    Project,
    RequestContext,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
    Tenant,
    Version,
)
from apps.dataviz_service.jobs import StateStore


@pytest.fixture
def temp_store_dir() -> Generator[Path, None, None]:
    tmpdir = tempfile.mkdtemp()
    yield Path(tmpdir)
    shutil.rmtree(tmpdir)


@pytest.fixture
def store(temp_store_dir: Path) -> StateStore:
    return StateStore(base_dir=temp_store_dir)


@pytest.fixture
def api(store: StateStore) -> DataVizApi:
    return DataVizApi(store)


def test_api_project_crud_and_scopes(api: DataVizApi, store: StateStore) -> None:
    tenant_id = "tenant-api-test"
    project_id = "proj-123"

    ctx_read = RequestContext(tenant_id=tenant_id, scopes={Scope.READ})
    ctx_write = RequestContext(tenant_id=tenant_id, scopes={Scope.WRITE})
    ctx_no_scope = RequestContext(tenant_id=tenant_id, scopes=set())

    project = Project(id=project_id, tenant_id=tenant_id, name="Visual Project")

    with pytest.raises(AccessDeniedError):
        api.create_project(ctx_read, project)

    with pytest.raises(AccessDeniedError):
        api.create_project(ctx_no_scope, project)

    res_create = api.create_project(ctx_write, project)
    assert res_create.id == project_id

    with pytest.raises(AccessDeniedError):
        api.get_project(ctx_no_scope, project_id)

    res_get = api.get_project(ctx_read, project_id)
    assert res_get.name == "Visual Project"


def test_api_cross_tenant_isolation_bola(api: DataVizApi, store: StateStore) -> None:
    tenant_a = "tenant-A"
    tenant_b = "tenant-B"

    ctx_a = RequestContext(tenant_id=tenant_a, scopes={Scope.READ, Scope.WRITE})
    ctx_b = RequestContext(tenant_id=tenant_b, scopes={Scope.READ, Scope.WRITE})

    project_b = Project(id="proj-b", tenant_id=tenant_b, name="Private Project B")
    api.create_project(ctx_b, project_b)

    with pytest.raises(ResourceNotFoundError):
        api.get_project(ctx_a, "proj-b")

    with pytest.raises(ResourceNotFoundError):
        api.list_versions(ctx_a, "proj-b")


def test_api_tenant_suspension(api: DataVizApi, store: StateStore) -> None:
    tenant_id = "suspended-tenant"
    ctx_run = RequestContext(tenant_id=tenant_id, scopes={Scope.RUN})

    suspended_tenant = Tenant(id=tenant_id, name="Suspended Company", status="suspended")
    store.save_tenant(suspended_tenant)

    proj = Project(id="proj-1", tenant_id=tenant_id, name="P1")
    store.save_project(tenant_id, proj)

    valid_checksum = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    ver = Version(id="v-1", project_id="proj-1", version_number=1, checksum=valid_checksum)
    store.save_version(tenant_id, ver)

    with pytest.raises(AccessDeniedError) as exc:
        api.submit_job(
            context=ctx_run,
            project_id="proj-1",
            version_id="v-1",
            job_type="TABLEAU_IMPORT",
            idempotency_key="key-suspension",
        )
    assert "Tenant is suspended" in str(exc.value)


def test_api_health_contract(api: DataVizApi) -> None:
    res = api.get_health()
    assert res["status"] == "healthy"
    assert res["service"] == "dataviz_service"


def test_api_unexpected_error_sanitization(api: DataVizApi) -> None:
    tenant_id = "tenant-err-test"
    ctx_read = RequestContext(tenant_id=tenant_id, scopes={Scope.READ})

    with patch.object(
        api.store, "get_project", side_effect=OSError("Disk full or corrupted sector at 0x4F3")
    ):
        with pytest.raises(SanitizedServiceError) as exc_info:
            api.get_project(ctx_read, "any-id")

        assert exc_info.value.status_code == 500
        assert exc_info.value.error_code == "INTERNAL_SERVER_ERROR"
        assert "unexpected error occurred" in exc_info.value.message
        assert "0x4F3" not in exc_info.value.message
        assert exc_info.value.correlation_id is not None
