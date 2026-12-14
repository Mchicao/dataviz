
from __future__ import annotations

import base64
import hashlib
import json
import logging
from datetime import datetime, timedelta
from typing import Any

import pytest

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    Scope,
)
from apps.dataviz_service.security.authorization import ResourceRef, ResourceScope
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.access import (
    AccessMethod,
    SignedAccess,
    SignedAccessError,
    SignedAccessIssuer,
)
from apps.dataviz_service.storage.artifacts import (
    ArtifactImmutableError,
    ArtifactRef,
    ArtifactService,
    ArtifactVersion,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.credentials import (
    CredentialResolverError,
    EphemeralCredentials,
    StaticCredentialResolver,
)
from apps.dataviz_service.storage.postgres import _deserialize_datasets, _serialize_datasets
from core.contracts.dataset import Dataset


def test_legacy_dataset_json_keeps_strings_numbers_and_row_order():
    legacy = {"orders": {"name": "orders", "columns": ["day", "amount"],
                         "rows": [{"day": "2026-10-29", "amount": 12.5},
                                  {"day": None, "amount": 0}]}}
    restored = _deserialize_datasets(json.loads(json.dumps(legacy)))
    assert restored["orders"] == Dataset(
        name="orders", columns=("day", "amount"), rows=tuple(legacy["orders"]["rows"]))
    assert _serialize_datasets(restored) == legacy


@pytest.mark.parametrize("metadata", [
    {"scalar_encoding_version": 2, "scalar_types": {}},
    {"scalar_encoding_version": 1, "scalar_types": {"0": {"value": "custom"}}},
    {"scalar_encoding_version": 1, "scalar_types": {"1": {"value": "date"}}},
    {"scalar_encoding_version": 1, "scalar_types": []},
    {"scalar_encoding_version": 1, "scalar_types": {"0": []}},
    {"scalar_encoding_version": 1, "scalar_types": {"0": {"value": "decimal"}}},
])
def test_dataset_scalar_metadata_fails_closed(metadata):
    raw = {"name": "dates", "columns": ["value"], "rows": [{"value": "2026-10-29"}], **metadata}
    with pytest.raises(ValueError):
        _deserialize_datasets({"dates": raw})

TENANT_A = "tenant-A"
TENANT_B = "tenant-B"
ORG_A = "org-A"
ORG_B = "org-B"
SIGNING_KEY = b"test-signing-key-0123456789abcdef"
EPHEMERAL_SECRET = "TOPSECRET-LEAK-CHECK-DO-NOT-LOG"


@pytest.fixture()
def now() -> datetime:
    return datetime(2026, 1, 1, 12, 0, 0)


@pytest.fixture()
def clock(now: datetime) -> list[datetime]:
    return [now]


@pytest.fixture()
def clock_fn(clock: list[datetime]):
    def _t() -> datetime:
        return clock[0]

    return _t


def make_principal(tenant_id: str = TENANT_A, subject: str = "user-1") -> Principal:
    return Principal(
        id=subject,
        tenant_id=tenant_id,
        issuer="https://auth.dataviz.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        roles=frozenset(),
        expires_at=datetime(2026, 1, 1, 13, 0, 0),
    )


def make_ref(
    tenant: str = TENANT_A,
    org: str = ORG_A,
    project: str = "proj-1",
    version: str = "v-1",
    name: str = "report.json",
) -> ArtifactRef:
    return ArtifactRef(
        resource=ResourceRef(
            tenant_id=tenant,
            organization_id=org,
            project_id=project,
            version_id=version,
        ),
        name=name,
    )


def make_ephemeral(
    secret: str = EPHEMERAL_SECRET,
    expires_at: datetime | None = None,
) -> EphemeralCredentials:
    return EphemeralCredentials(
        access_key_id="AKIA-EPHEMERAL",
        secret_access_key=secret,
        session_token="SESSION-EPHEMERAL",
        expires_at=expires_at or datetime(2026, 1, 1, 13, 0, 0),
    )


@pytest.fixture()
def backend() -> InMemoryObjectBackend:
    return InMemoryObjectBackend()


@pytest.fixture()
def service(backend: InMemoryObjectBackend, clock_fn) -> ArtifactService:
    return ArtifactService(backend, clock=clock_fn)


@pytest.fixture()
def issuer(clock_fn) -> SignedAccessIssuer:
    return SignedAccessIssuer(signing_key=SIGNING_KEY, clock=clock_fn, max_ttl_seconds=3600)


@pytest.fixture()
def resolver(clock_fn) -> StaticCredentialResolver:
    return StaticCredentialResolver(make_ephemeral(), clock=clock_fn, max_ttl_seconds=3600)


class TestTenantPrefixIsolation:
    def test_object_key_is_tenant_led(self, make_ref=make_ref) -> None:
        ref = make_ref(tenant=TENANT_A)
        assert ref.object_key.startswith(f"{TENANT_A}/")
        assert ref.object_key == f"{TENANT_A}/{ORG_A}/proj-1/v-1/report.json"

    def test_principal_writes_under_own_tenant(
        self, service: ArtifactService, backend: InMemoryObjectBackend
    ) -> None:
        principal = make_principal(TENANT_A)
        version = service.put(principal, make_ref(), b'{"ok": true}')

        assert isinstance(version, ArtifactVersion)
        assert version.object_key in [k for k in backend.list(f"{TENANT_A}/")]
        assert backend.exists(version.object_key)

    def test_cross_tenant_put_denied_and_not_persisted(
        self, service: ArtifactService, backend: InMemoryObjectBackend
    ) -> None:
        principal_a = make_principal(TENANT_A)
        ref_b = make_ref(tenant=TENANT_B, org=ORG_B)

        with pytest.raises(AccessDeniedError):
            service.put(principal_a, ref_b, b"data")

        assert backend.list(TENANT_B) == []
        assert backend.list(TENANT_A) == []

    def test_cross_tenant_get_denied(self, service: ArtifactService) -> None:
        principal_b = make_principal(TENANT_B)
        service.put(principal_b, make_ref(tenant=TENANT_B, org=ORG_B), b"secret-of-b")

        principal_a = make_principal(TENANT_A)
        with pytest.raises(AccessDeniedError):
            service.get(principal_a, make_ref(tenant=TENANT_B, org=ORG_B))

    def test_cross_tenant_list_denied(self, service: ArtifactService) -> None:
        principal_b = make_principal(TENANT_B)
        service.put(principal_b, make_ref(tenant=TENANT_B, org=ORG_B), b"x")

        principal_a = make_principal(TENANT_A)
        with pytest.raises(AccessDeniedError):
            service.list(principal_a, ResourceRef(tenant_id=TENANT_B, organization_id=ORG_B))

    def test_cross_tenant_delete_denied(self, service: ArtifactService) -> None:
        principal_b = make_principal(TENANT_B)
        service.put(principal_b, make_ref(tenant=TENANT_B, org=ORG_B), b"x")

        principal_a = make_principal(TENANT_A)
        with pytest.raises(AccessDeniedError):
            service.delete(principal_a, make_ref(tenant=TENANT_B, org=ORG_B))

    def test_list_never_leaks_foreign_tenant_objects(self, service: ArtifactService) -> None:
        service.put(make_principal(TENANT_A), make_ref(name="a.json"), b"a")
        service.put(make_principal(TENANT_A), make_ref(name="b.json"), b"b")
        service.put(
            make_principal(TENANT_B), make_ref(tenant=TENANT_B, org=ORG_B, name="c.json"), b"c"
        )

        keys = service.list(
            make_principal(TENANT_A), ResourceRef(tenant_id=TENANT_A, organization_id=ORG_A)
        )
        assert all(k.startswith(f"{TENANT_A}/") for k in keys)
        assert not any(TENANT_B in k for k in keys)
        assert len(keys) == 2


@pytest.mark.parametrize(
    "bad_name",
    ["../escape", "..", ".", "a/b", "a\\b", "", "   ", "a\nb"],
    ids=["dotdot-slash", "dotdot", "dot", "slash", "backslash", "empty", "blank", "newline"],
)
class TestKeySegmentHardening:
    def test_malicious_name_rejected_at_construction(self, bad_name: str) -> None:
        with pytest.raises(ValueError):
            make_ref(name=bad_name)


class TestImmutableVersions:
    def test_put_then_get_roundtrip(self, service: ArtifactService) -> None:
        principal = make_principal(TENANT_A)
        version = service.put(principal, make_ref(), b"payload-bytes")

        assert service.get(principal, make_ref()) == b"payload-bytes"
        assert version.size_bytes == len(b"payload-bytes")
        assert version.checksum == hashlib.sha256(b"payload-bytes").hexdigest()

    def test_overwrite_existing_version_rejected(self, service: ArtifactService) -> None:
        principal = make_principal(TENANT_A)
        service.put(principal, make_ref(), b"first")

        with pytest.raises(ArtifactImmutableError):
            service.put(principal, make_ref(), b"second")

        assert service.get(principal, make_ref()) == b"first"

    def test_delete_existing_version_rejected(self, service: ArtifactService) -> None:
        principal = make_principal(TENANT_A)
        service.put(principal, make_ref(), b"keep")

        with pytest.raises(ArtifactImmutableError):
            service.delete(principal, make_ref())

        assert service.get(principal, make_ref()) == b"keep"

    def test_delete_missing_object_is_404(self, service: ArtifactService) -> None:
        with pytest.raises(ResourceNotFoundError):
            service.delete(make_principal(TENANT_A), make_ref())

    def test_get_missing_object_is_404(self, service: ArtifactService) -> None:
        with pytest.raises(ResourceNotFoundError):
            service.get(make_principal(TENANT_A), make_ref())

    def test_distinct_versions_coexist(self, service: ArtifactService) -> None:
        principal = make_principal(TENANT_A)
        service.put(principal, make_ref(version="v-1"), b"one")
        service.put(principal, make_ref(version="v-2"), b"two")

        assert service.get(principal, make_ref(version="v-1")) == b"one"
        assert service.get(principal, make_ref(version="v-2")) == b"two"

    def test_artifact_version_is_frozen(self, service: ArtifactService) -> None:
        version = service.put(make_principal(TENANT_A), make_ref(), b"x")
        with pytest.raises(Exception):
            version.object_key = "mutated"


class TestSignedAccessAcceptance:
    def test_issue_returns_scoped_grant(self, issuer: SignedAccessIssuer, now: datetime) -> None:
        access = issuer.issue(
            tenant_id=TENANT_A,
            object_key=f"{TENANT_A}/{ORG_A}/proj-1/v-1/report.json",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=15),
        )
        assert isinstance(access, SignedAccess)
        assert access.token
        issuer.verify(access)

    def test_issue_rejects_past_expiry(self, issuer: SignedAccessIssuer, now: datetime) -> None:
        with pytest.raises(SignedAccessError):
            issuer.issue(
                tenant_id=TENANT_A,
                object_key="k",
                method=AccessMethod.READ,
                expires_at=now - timedelta(seconds=1),
            )

    def test_issue_rejects_excessive_ttl(self, issuer: SignedAccessIssuer, now: datetime) -> None:
        with pytest.raises(SignedAccessError):
            issuer.issue(
                tenant_id=TENANT_A,
                object_key="k",
                method=AccessMethod.WRITE,
                expires_at=now + timedelta(hours=24),
            )


def _flip_last(token: str) -> str:
    last = token[-1]
    flipped = "a" if last != "a" else "b"
    return token[:-1] + flipped


def _mut_expired(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    clk[0] = clk[0] + timedelta(hours=2)
    return access


def _mut_tampered_token(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    return access.model_copy(update={"token": _flip_last(access.token)})


def _mut_altered_tenant(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    return access.model_copy(update={"tenant_id": TENANT_B})


def _mut_altered_method(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    return access.model_copy(update={"method": AccessMethod.WRITE})


def _mut_altered_object(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    return access.model_copy(update={"object_key": "other/key"})


def _mut_forged(access: SignedAccess, clk: list[datetime]) -> SignedAccess:
    return access.model_copy(update={"token": _forged_token()})


def _forged_token() -> str:
    payload = "\n".join([TENANT_A, "k", AccessMethod.READ.value, "1970-01-01T00:00:00"]).encode()
    payload_b64 = base64.urlsafe_b64encode(payload).decode("ascii")
    return f"{payload_b64}.deadbeef"


@pytest.mark.parametrize(
    "name, mutate",
    [
        ("expired", _mut_expired),
        ("tampered_token", _mut_tampered_token),
        ("altered_tenant", _mut_altered_tenant),
        ("altered_method", _mut_altered_method),
        ("altered_object_key", _mut_altered_object),
        ("forged_payload", _mut_forged),
    ],
    ids=[
        "expired",
        "tampered_token",
        "altered_tenant",
        "altered_method",
        "altered_object_key",
        "forged_payload",
    ],
)
class TestSignedAccessRejection:
    def test_verify_rejects(
        self,
        issuer: SignedAccessIssuer,
        clock: list[datetime],
        now: datetime,
        name: str,
        mutate: Any,
    ) -> None:
        access = issuer.issue(
            tenant_id=TENANT_A,
            object_key=f"{TENANT_A}/{ORG_A}/v-1/report.json",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=15),
        )
        access = mutate(access, clock)
        with pytest.raises(SignedAccessError):
            issuer.verify(access)


def test_verify_rejects_with_wrong_signing_key(now: datetime) -> None:
    issuer_a = SignedAccessIssuer(signing_key=SIGNING_KEY, clock=lambda: now)
    issuer_b = SignedAccessIssuer(signing_key=b"different-key-0123456789abcdef", clock=lambda: now)

    access = issuer_a.issue(
        tenant_id=TENANT_A,
        object_key="k",
        method=AccessMethod.READ,
        expires_at=now + timedelta(minutes=5),
    )
    with pytest.raises(SignedAccessError):
        issuer_b.verify(access)


class TestEphemeralCredentials:
    def test_resolver_returns_ttl_clamped_credentials(
        self, resolver: StaticCredentialResolver, now: datetime
    ) -> None:
        creds = resolver.resolve(tenant_id=TENANT_A, scope=ResourceScope.VERSION, ttl_seconds=60)
        assert isinstance(creds, EphemeralCredentials)
        assert creds.expires_at <= now + timedelta(seconds=60)

    def test_resolver_clamps_to_max_ttl(
        self, resolver: StaticCredentialResolver, now: datetime
    ) -> None:
        creds = resolver.resolve(
            tenant_id=TENANT_A, scope=ResourceScope.ORGANIZATION, ttl_seconds=99_999
        )
        assert creds.expires_at <= now + timedelta(seconds=3600)

    def test_resolver_rejects_empty_tenant(self, resolver: StaticCredentialResolver) -> None:
        with pytest.raises(CredentialResolverError):
            resolver.resolve(tenant_id="  ", scope=ResourceScope.VERSION, ttl_seconds=60)

    def test_resolver_rejects_non_positive_ttl(self, resolver: StaticCredentialResolver) -> None:
        with pytest.raises(CredentialResolverError):
            resolver.resolve(tenant_id=TENANT_A, scope=ResourceScope.VERSION, ttl_seconds=0)

    def test_resolver_rejects_expired_source(self, clock: list[datetime], now: datetime) -> None:
        expired = make_ephemeral(expires_at=now - timedelta(seconds=1))

        def _clock() -> datetime:
            return clock[0]

        resolver = StaticCredentialResolver(expired, clock=_clock)
        with pytest.raises(CredentialResolverError):
            resolver.resolve(tenant_id=TENANT_A, scope=ResourceScope.VERSION, ttl_seconds=60)


class TestSecretsHygiene:
    def test_ephemeral_credentials_repr_redacts_secret(self) -> None:
        creds = make_ephemeral()
        for rendering in (repr(creds), str(creds), format(creds)):
            assert EPHEMERAL_SECRET not in rendering
            assert "redacted" in rendering

    def test_ephemeral_credentials_session_token_redacted(self) -> None:
        creds = make_ephemeral()
        assert "SESSION-EPHEMERAL" not in repr(creds)
        assert "SESSION-EPHEMERAL" not in str(creds)

    def test_signing_key_never_embedded_in_token(
        self, issuer: SignedAccessIssuer, now: datetime
    ) -> None:
        access = issuer.issue(
            tenant_id=TENANT_A,
            object_key="some/key",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=5),
        )
        token_bytes = access.token.encode("utf-8")
        assert SIGNING_KEY not in token_bytes
        assert SIGNING_KEY.decode("utf-8", errors="ignore") not in access.token
        payload_b64 = access.token.split(".", 1)[0]
        decoded = base64.urlsafe_b64decode(payload_b64.encode("ascii")).decode("utf-8")
        assert SIGNING_KEY.decode("utf-8", errors="ignore") not in decoded

    def test_signed_access_object_holds_no_signing_key(
        self, issuer: SignedAccessIssuer, now: datetime
    ) -> None:
        access = issuer.issue(
            tenant_id=TENANT_A,
            object_key="k",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=5),
        )
        assert not hasattr(access, "signing_key")
        dumped = access.model_dump()
        assert "signing_key" not in dumped
        assert SIGNING_KEY.decode("utf-8", errors="ignore") not in str(dumped)

    def test_secrets_never_appear_in_logs(
        self,
        issuer: SignedAccessIssuer,
        resolver: StaticCredentialResolver,
        now: datetime,
        caplog: pytest.LogCaptureFixture,
    ) -> None:
        access = issuer.issue(
            tenant_id=TENANT_A,
            object_key=f"{TENANT_A}/{ORG_A}/v-1/report.json",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=5),
        )
        with caplog.at_level(logging.DEBUG, logger="dataviz_service.storage"):
            issuer.issue(
                tenant_id=TENANT_A,
                object_key="k",
                method=AccessMethod.WRITE,
                expires_at=now + timedelta(minutes=5),
            )
            issuer.verify(access)
            resolver.resolve(tenant_id=TENANT_A, scope=ResourceScope.VERSION, ttl_seconds=60)

        blob = "\n".join(r.getMessage() for r in caplog.records)
        assert EPHEMERAL_SECRET not in blob
        assert "SESSION-EPHEMERAL" not in blob
        assert SIGNING_KEY.decode("utf-8", errors="ignore") not in blob
        assert access.token not in blob

    def test_secrets_never_persisted_into_artifact_bytes(
        self,
        service: ArtifactService,
        backend: InMemoryObjectBackend,
        issuer: SignedAccessIssuer,
        resolver: StaticCredentialResolver,
        now: datetime,
    ) -> None:
        service.put(make_principal(TENANT_A), make_ref(name="ir.json"), b'{" visualization": {} }')
        issuer.issue(
            tenant_id=TENANT_A,
            object_key="k",
            method=AccessMethod.READ,
            expires_at=now + timedelta(minutes=5),
        )
        resolver.resolve(tenant_id=TENANT_A, scope=ResourceScope.VERSION, ttl_seconds=60)

        for key, value in backend._snapshot().items():
            assert SIGNING_KEY not in value
            assert EPHEMERAL_SECRET.encode() not in value
            assert b"SESSION-EPHEMERAL" not in value
