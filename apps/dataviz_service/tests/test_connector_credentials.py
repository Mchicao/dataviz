
from __future__ import annotations

import base64
import os
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from pydantic import ValidationError
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import SanitizedServiceError, Scope
from apps.dataviz_service.job_worker import LeaseLostError
from apps.dataviz_service.knowledge.refresh import EnterpriseRefreshHandler, RefreshSchedule
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceScope,
)
from apps.dataviz_service.security.connector_credentials import (
    CONNECTOR_CREDENTIAL_INVALID,
    CONNECTOR_CREDENTIALS_KEY_MISSING,
    CONNECTOR_CREDENTIALS_UNAVAILABLE,
    DEFAULT_KEY_ID,
    MASTER_KEY_ENV_VAR,
    ConnectorCredentialSecret,
    ConnectorCredentialService,
    CredentialCipher,
    StoredCredentialConnectorResolver,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from core.contracts.permissions import Permission
from tests.platform.test_production_worker import FakeStore, _job


def secret_payload(**overrides):
    payload = {
        "base_url": "https://source.example",
        "allowed_principals": ["alice"],
        "scope": "OPS",
        "ttl_seconds": 300,
        "auth_kind": "token_ref",
        "token": "synthetic-token",
    }
    payload.update(overrides)
    return payload


class _MemoryRecords:

    def __init__(self):
        self.rows: dict[tuple[str, str, str], dict] = {}

    def put_connector_credential(self, tenant_id, project_id, source_id, *, key_id,
                                 ciphertext, created_by):
        now = datetime.now(UTC)
        key = (tenant_id, project_id, source_id)
        previous = self.rows.get(key)
        self.rows[key] = {
            "tenant_id": tenant_id, "project_id": project_id, "source_id": source_id,
            "key_id": key_id, "created_by": created_by, "ciphertext": bytes(ciphertext),
            "created_at": previous["created_at"] if previous else now, "updated_at": now,
        }
        return {key_: value for key_, value in self.rows[key].items() if key_ != "ciphertext"}

    def get_connector_credential(self, tenant_id, project_id, source_id, *,
                                 include_ciphertext=False):
        row = self.rows.get((tenant_id, project_id, source_id))
        if row is None:
            return None
        if include_ciphertext:
            return dict(row)
        return {key: value for key, value in row.items() if key != "ciphertext"}

    def list_connector_credentials(self, tenant_id, project_id):
        return tuple(
            {key: value for key, value in row.items() if key != "ciphertext"}
            for (_, _, _), row in sorted(self.rows.items())
            if row["tenant_id"] == tenant_id and row["project_id"] == project_id
        )

    def delete_connector_credential(self, tenant_id, project_id, source_id):
        return self.rows.pop((tenant_id, project_id, source_id), None) is not None

    def corrupt_ciphertext(self, tenant_id, project_id, source_id):
        row = self.rows[(tenant_id, project_id, source_id)]
        flipped = bytearray(row["ciphertext"])
        flipped[-1] ^= 0xFF
        row["ciphertext"] = bytes(flipped)


def make_cipher(key=None):
    material = key or os.urandom(32)
    return CredentialCipher({DEFAULT_KEY_ID: material}, active_key_id=DEFAULT_KEY_ID)


def make_principal(tenant_id="tenant-a", principal_id="alice",
                   scopes=frozenset({Scope.READ, Scope.WRITE})):
    return Principal(id=principal_id, tenant_id=tenant_id, issuer="https://issuer.example",
        audiences=frozenset({"dataviz"}), scopes=frozenset(scopes),
        expires_at=datetime.now(UTC) + timedelta(hours=1))


def make_service(cipher=None):
    records = _MemoryRecords()
    return records, ConnectorCredentialService(records, cipher if cipher is not None else make_cipher())


def test_roundtrip_resolves_the_exact_secret_payload_and_metadata_only():
    _, service = make_service()
    stored = service.save("tenant-a", "alice", "project-a", "jira-a",
                          ConnectorCredentialSecret.model_validate(secret_payload()))
    assert stored["key_id"] == DEFAULT_KEY_ID and stored["created_by"] == "alice"
    assert stored["project_id"] == "project-a"
    assert "ciphertext" not in stored and "token" not in stored
    connector = StoredCredentialConnectorResolver(service)("tenant-a", "project-a", "jira-a")
    assert connector.binding.tenant_id == "tenant-a"
    assert connector.binding.source_id == "jira-a"
    assert connector.binding.allowed_principals == ("alice",)
    assert connector.binding.scope == "OPS" and connector.binding.ttl_seconds == 300
    assert connector.base_url == "https://source.example"
    headers = connector.auth_headers(connector.secret_resolver(connector.binding.credential_ref))
    assert headers == {"Authorization": "Bearer synthetic-token"}


def test_tampered_ciphertext_fails_closed_non_retryable():
    records, service = make_service()
    service.save("tenant-a", "alice", "project-a", "jira-a",
                 ConnectorCredentialSecret.model_validate(secret_payload()))
    records.corrupt_ciphertext("tenant-a", "project-a", "jira-a")
    with pytest.raises(SanitizedServiceError) as failure:
        StoredCredentialConnectorResolver(service)("tenant-a", "project-a", "jira-a")
    assert failure.value.error_code == CONNECTOR_CREDENTIAL_INVALID
    assert failure.value.status_code == 409


def test_wrong_key_and_unknown_key_id_fail_closed():
    records, service = make_service(make_cipher(os.urandom(32)))
    service.save("tenant-a", "alice", "project-a", "jira-a",
                 ConnectorCredentialSecret.model_validate(secret_payload()))
    other = make_cipher()
    with pytest.raises(SanitizedServiceError) as wrong_key:
        ConnectorCredentialService(records, other).resolve("tenant-a", "project-a", "jira-a")
    assert wrong_key.value.error_code == CONNECTOR_CREDENTIAL_INVALID
    records.rows[("tenant-a", "project-a", "jira-a")]["key_id"] = "rotated-away"
    with pytest.raises(SanitizedServiceError) as unknown_key:
        service.resolve("tenant-a", "project-a", "jira-a")
    assert unknown_key.value.error_code == CONNECTOR_CREDENTIAL_INVALID


def test_missing_or_malformed_master_key_fails_closed_with_explicit_codes(monkeypatch):
    monkeypatch.delenv(MASTER_KEY_ENV_VAR, raising=False)
    assert CredentialCipher.from_environment() is None
    records, _ = make_service()
    stale = ConnectorCredentialService(records, None)
    with pytest.raises(SanitizedServiceError) as save_failure:
        stale.save("tenant-a", "alice", "project-a", "jira-a",
                   ConnectorCredentialSecret.model_validate(secret_payload()))
    assert save_failure.value.status_code == 503
    assert save_failure.value.error_code == CONNECTOR_CREDENTIALS_KEY_MISSING
    records.rows[("tenant-a", "project-a", "jira-a")] = {
        "tenant_id": "tenant-a", "project_id": "project-a", "source_id": "jira-a",
        "key_id": DEFAULT_KEY_ID, "created_by": "alice",
        "created_at": datetime.now(UTC), "updated_at": datetime.now(UTC),
        "ciphertext": b"\x00" * 40,
    }
    with pytest.raises(SanitizedServiceError) as resolve_failure:
        stale.resolve("tenant-a", "project-a", "jira-a")
    assert resolve_failure.value.error_code == "REFRESH_CONNECTOR_UNRESOLVED"
    for malformed in ("not-base64!!", base64.b64encode(os.urandom(16)).decode()):
        monkeypatch.setenv(MASTER_KEY_ENV_VAR, malformed)
        with pytest.raises(ValueError):
            CredentialCipher.from_environment()


@pytest.mark.parametrize("payload", [
    secret_payload(extra_field="forbidden"),
    secret_payload(base_url="http://source.example"),
    secret_payload(token="  "),
    secret_payload(token="line\nbreak"),
    secret_payload(ttl_seconds=0),
    secret_payload(auth_kind="password_ref"),
])
def test_payload_contract_is_closed_at_the_boundary(payload):
    with pytest.raises(ValidationError):
        ConnectorCredentialSecret.model_validate(payload)


class _ApiStore:

    def __init__(self, repository):
        self._repository = repository

    def ready(self):
        return True

    def consume_api_request(self, tenant_id):
        pass

    def authorization_grants(self, tenant_id, principal_id, *, organization_id,
                             project_id, version_id):
        return self._repository.authorization_grants(
            tenant_id, principal_id, organization_id=organization_id,
            project_id=project_id, version_id=version_id)


class _Verifier:
    def __init__(self, principal):
        self._principal = principal

    def verify(self, _):
        return self._principal


@pytest.fixture
def credential_api(monkeypatch):
    monkeypatch.setenv(MASTER_KEY_ENV_VAR, base64.b64encode(os.urandom(32)).decode())
    repository = InMemoryAuthorizationRepository()
    authorization = AuthorizationService(repository)
    for principal_id, tenant_id in (("alice", "tenant-a"), ("bob", "tenant-b")):
        for permission in (Permission.READ, Permission.MANAGE_CONNECTIONS):
            authorization.grant_permission(PermissionAssignment(
                tenant_id=tenant_id, principal_id=principal_id, permission=permission,
                scope=ResourceScope.PROJECT, resource_id="project-a"))
    records = _MemoryRecords()
    service = ConnectorCredentialService(records, CredentialCipher.from_environment())
    alice = make_principal()
    client = TestClient(create_app(store=_ApiStore(repository), verifier=_Verifier(alice),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        credentials=service))
    return SimpleNamespace(client=client, records=records, service=service,
                           authorization=authorization, repository=repository, alice=alice,
                           headers={"Authorization": "Bearer synthetic"})


def test_credential_api_roundtrip_never_exposes_secret_or_ciphertext(credential_api):
    api = credential_api
    created = api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                              json=secret_payload(), headers=api.headers)
    assert created.status_code == 201
    body = created.json()
    assert body["source_id"] == "jira-a" and body["key_id"] == DEFAULT_KEY_ID
    assert "created_at" in body and "updated_at" in body
    assert "token" not in created.text and "synthetic-token" not in created.text
    assert "ciphertext" not in created.text
    single = api.client.get("/api/projects/project-a/connector-credentials/jira-a", headers=api.headers)
    assert single.status_code == 200 and single.json()["source_id"] == "jira-a"
    assert "synthetic-token" not in single.text and "ciphertext" not in single.text
    listed = api.client.get("/api/projects/project-a/connector-credentials", headers=api.headers)
    assert listed.status_code == 200
    assert [item["source_id"] for item in listed.json()["credentials"]] == ["jira-a"]
    assert "synthetic-token" not in listed.text
    replaced = api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                               json=secret_payload(token="rotated-token"), headers=api.headers)
    assert replaced.status_code == 201 and replaced.json()["source_id"] == "jira-a"
    connector = api.service.resolve("tenant-a", "project-a", "jira-a")
    assert connector.secret_resolver(connector.binding.credential_ref)["token"] == "rotated-token"


def test_credential_api_delete_then_resolver_fails_closed(credential_api):
    api = credential_api
    assert api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                           json=secret_payload(), headers=api.headers).status_code == 201
    assert api.client.delete("/api/projects/project-a/connector-credentials/jira-a",
                             headers=api.headers).status_code == 200
    assert api.client.get("/api/projects/project-a/connector-credentials/jira-a",
                          headers=api.headers).status_code == 404
    with pytest.raises(SanitizedServiceError) as failure:
        api.service.resolve("tenant-a", "project-a", "jira-a")
    assert failure.value.error_code == "REFRESH_CONNECTOR_UNRESOLVED"
    assert api.client.delete("/api/projects/project-a/connector-credentials/jira-a",
                             headers=api.headers).status_code == 404


def test_credential_api_is_tenant_isolated_end_to_end(credential_api):
    api = credential_api
    api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                    json=secret_payload(), headers=api.headers)
    bob = make_principal(tenant_id="tenant-b", principal_id="bob")
    other = TestClient(create_app(store=_ApiStore(api.repository), verifier=_Verifier(bob),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        credentials=api.service))
    bob_headers = {"Authorization": "Bearer synthetic"}
    assert other.get("/api/projects/project-a/connector-credentials/jira-a",
                     headers=bob_headers).status_code == 404
    assert other.get("/api/projects/project-a/connector-credentials",
                     headers=bob_headers).json()["credentials"] == []
    with pytest.raises(SanitizedServiceError) as failure:
        api.service.resolve("tenant-b", "project-a", "jira-a")
    assert failure.value.error_code == "REFRESH_CONNECTOR_UNRESOLVED"
    assert other.post("/api/projects/project-a/connector-credentials/jira-a",
                      json=secret_payload(token="bob-token"), headers=bob_headers).status_code == 201
    assert [item["source_id"] for item in other.get(
        "/api/projects/project-a/connector-credentials", headers=bob_headers).json()["credentials"]] == ["jira-a"]
    alice_listed = api.client.get("/api/projects/project-a/connector-credentials", headers=api.headers)
    assert [item["source_id"] for item in alice_listed.json()["credentials"]] == ["jira-a"]
    assert "bob-token" not in alice_listed.text
    connector = api.service.resolve("tenant-a", "project-a", "jira-a")
    assert connector.secret_resolver(connector.binding.credential_ref)["token"] == "synthetic-token"


def test_credential_api_is_project_isolated_within_one_tenant(credential_api):
    api = credential_api
    api.authorization.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.MANAGE_CONNECTIONS,
        scope=ResourceScope.PROJECT, resource_id="project-b"))
    api.authorization.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.READ,
        scope=ResourceScope.PROJECT, resource_id="project-b"))
    assert api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                           json=secret_payload(), headers=api.headers).status_code == 201
    foreign_get = api.client.get("/api/projects/project-b/connector-credentials/jira-a",
                                 headers=api.headers)
    assert foreign_get.status_code == 404 and foreign_get.json()["error"] == "RESOURCE_NOT_FOUND"
    assert api.client.get("/api/projects/project-b/connector-credentials",
                          headers=api.headers).json()["credentials"] == []
    with pytest.raises(SanitizedServiceError):
        api.service.resolve("tenant-a", "project-b", "jira-a")
    foreign_delete = api.client.delete("/api/projects/project-b/connector-credentials/jira-a",
                                       headers=api.headers)
    assert foreign_delete.status_code == 404
    assert api.client.get("/api/projects/project-a/connector-credentials/jira-a",
                          headers=api.headers).status_code == 200
    restricted = make_principal(principal_id="carol")
    carol = TestClient(create_app(store=_ApiStore(api.repository), verifier=_Verifier(restricted),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        credentials=api.service))
    carol_headers = {"Authorization": "Bearer synthetic"}
    assert carol.get("/api/projects/project-b/connector-credentials/jira-a",
                     headers=carol_headers).status_code == 403
    assert carol.get("/api/projects/project-b/connector-credentials",
                     headers=carol_headers).status_code == 403


def test_same_source_in_two_projects_stores_two_independent_credentials(credential_api):
    api = credential_api
    api.authorization.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.MANAGE_CONNECTIONS,
        scope=ResourceScope.PROJECT, resource_id="project-b"))
    api.authorization.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.READ,
        scope=ResourceScope.PROJECT, resource_id="project-b"))
    assert api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                           json=secret_payload(token="token-project-a"),
                           headers=api.headers).status_code == 201
    assert api.client.post("/api/projects/project-b/connector-credentials/jira-a",
                           json=secret_payload(token="token-project-b"),
                           headers=api.headers).status_code == 201
    assert [item["project_id"] for item in api.client.get(
        "/api/projects/project-a/connector-credentials", headers=api.headers).json()["credentials"]
    ] == ["project-a"]
    assert [item["project_id"] for item in api.client.get(
        "/api/projects/project-b/connector-credentials", headers=api.headers).json()["credentials"]
    ] == ["project-b"]
    resolve_a = api.service.resolve("tenant-a", "project-a", "jira-a")
    resolve_b = api.service.resolve("tenant-a", "project-b", "jira-a")
    assert resolve_a.secret_resolver(resolve_a.binding.credential_ref)["token"] == "token-project-a"
    assert resolve_b.secret_resolver(resolve_b.binding.credential_ref)["token"] == "token-project-b"
    assert api.client.delete("/api/projects/project-a/connector-credentials/jira-a",
                             headers=api.headers).status_code == 200
    assert api.client.get("/api/projects/project-b/connector-credentials/jira-a",
                          headers=api.headers).status_code == 200
    assert api.client.get("/api/projects/project-a/connector-credentials/jira-a",
                          headers=api.headers).status_code == 404


def test_credential_api_requires_manage_connections_and_write_scope(credential_api):
    api = credential_api
    api.authorization.revoke_permission(tenant_id="tenant-a", principal_id="alice",
        permission=Permission.MANAGE_CONNECTIONS, scope=ResourceScope.PROJECT, resource_id="project-a")
    denied = api.client.post("/api/projects/project-a/connector-credentials/jira-a",
                             json=secret_payload(), headers=api.headers)
    assert denied.status_code == 403 and denied.json()["error"] == "ACCESS_DENIED"
    assert api.client.get("/api/projects/project-a/connector-credentials",
                          headers=api.headers).status_code == 403
    reader = TestClient(create_app(store=_ApiStore(api.repository),
        verifier=_Verifier(make_principal(scopes=frozenset({Scope.READ}))),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        credentials=api.service))
    response = reader.post("/api/projects/project-a/connector-credentials/jira-a",
                           json=secret_payload(), headers=api.headers)
    assert response.status_code == 403 and response.json()["error"] == "ACCESS_DENIED"


@pytest.mark.parametrize("origin,status", [("http://localhost", 200), ("https://untrusted.invalid", 400)])
def test_credential_delete_preflight_keeps_explicit_origin_boundary(credential_api, origin, status):
    response = credential_api.client.options(
        "/api/projects/project-a/connector-credentials/jira-a",
        headers={"Origin": origin, "Access-Control-Request-Method": "DELETE",
                 "Access-Control-Request-Headers": "Authorization"},
    )
    assert response.status_code == status
    assert "access-control-allow-credentials" not in response.headers
    if status == 200:
        assert response.headers["access-control-allow-origin"] == origin
        assert "DELETE" in response.headers["access-control-allow-methods"].split(", ")
    else:
        assert "access-control-allow-origin" not in response.headers


@pytest.mark.parametrize("payload", [secret_payload(extra_field="forbidden")])
def test_credential_api_rejects_invalid_payloads(credential_api, payload):
    response = credential_api.client.post(
        "/api/projects/project-a/connector-credentials/jira-a",
        json=payload, headers=credential_api.headers)
    assert response.status_code == 400
    assert response.json()["error"] == "INVALID_CONNECTOR_CREDENTIAL"


def test_credential_api_without_service_fails_closed_explicitly():
    client = TestClient(create_app(store=_ApiStore(InMemoryAuthorizationRepository()),
        verifier=_Verifier(make_principal()), allowed_hosts=["testserver"],
        allowed_origins=["http://localhost"]))
    response = client.get("/api/projects/project-a/connector-credentials",
                          headers={"Authorization": "Bearer synthetic"})
    assert response.status_code == 503
    assert response.json()["error"] == CONNECTOR_CREDENTIALS_UNAVAILABLE


def test_resolver_feeds_enterprise_refresh_handler_interface():
    records = _MemoryRecords()
    transport = Mock(side_effect=AssertionError("A lost lease must prevent network access."))
    service = ConnectorCredentialService(records, make_cipher(), transport=transport)
    service.save("tenant-a", "alice", "project-a", "jira-a", ConnectorCredentialSecret.model_validate(
        secret_payload(allowed_principals=["alice"])))
    auth = AuthorizationService(InMemoryAuthorizationRepository())
    auth.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.MANAGE_CONNECTIONS,
        scope=ResourceScope.PROJECT, resource_id="project-a"))
    principal = make_principal()
    schedule = RefreshSchedule(tenant_id="tenant-a", id="schedule", project_id="project-a",
        version_id="version-a", source_id="jira-a", principal_id="alice", generation="generation",
        interval_seconds=60, next_due_at=datetime.now(UTC))
    checkpoints = []

    def checkpoint(payload):
        checkpoints.append(payload)
        raise LeaseLostError("Job lease was lost while checkpointing")

    handler = EnterpriseRefreshHandler(
        store=FakeStore(),
        scheduler=SimpleNamespace(get=lambda tenant, identifier: schedule),
        repository=SimpleNamespace(complete_refresh_job=lambda *args, **kwargs: True),
        authorization=auth,
        principal_resolver=lambda tenant, identifier: principal,
        connector_resolver=StoredCredentialConnectorResolver(service),
    )
    with pytest.raises(LeaseLostError, match="while checkpointing"):
        handler(_job(), {"schedule_id": "schedule", "generation": "generation"}, checkpoint)
    assert checkpoints[0] == {"stage": "reading", "source_id": "jira-a"}
    transport.assert_not_called()
