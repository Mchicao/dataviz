import base64
import io
import json
import socket
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from unittest.mock import Mock

import pytest

from apps.dataviz_service.connectors.enterprise import sdk
from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.security import rate_limit
from apps.dataviz_service.security.connector_credentials import (
    KEY_ID_ENV_VAR,
    MASTER_KEYS_ENV_VAR,
    CredentialCipher,
)
from apps.dataviz_service.security.injection import InjectionBoundary, InjectionError
from apps.dataviz_service.security.rls import RLSContractError, RLSContractValidator
from apps.dataviz_service.security.ssrf import SSRFBoundary, SSRFError
from apps.dataviz_service.storage.access import AccessMethod, SignedAccessIssuer
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.contracts.dataset import Dataset


@pytest.mark.parametrize("sql", [
    'UPDATE "users" SET active = 0', "SELECT 1 INTO new_table", "SELECT 1; SELECT 2",
    "UPDATE /* note */ items SET active = 0", "DR/**/OP TABLE items", "TRUNCATE items",
    "GRANT SELECT ON items TO reader", "WITH t AS (DELETE FROM items RETURNING *) SELECT * FROM t",
    "SELECT 1; CALL report()", "SELECT 1; COPY items TO 'out'", "SELECT 1; SET x = 5",
])
def test_read_only_sql_rejects_writes(sql):
    with pytest.raises(InjectionError):
        InjectionBoundary.validate_sql_query(sql)


def test_html_sanitizing_does_not_recreate_a_blocked_tag():
    assert "<script" not in InjectionBoundary.sanitize_html("<scr<script>ipt>text")


@pytest.mark.parametrize("predicate", [
    "region = 'tenant_id'", "tenant_id = 't1' OR 1 < 2", "tenant_id = 't1' OR NOT FALSE",
    "[tenant_id] = \"t1\" || ISBLANK([region])", "tenant_id = 't1';", "tenant_id = 't1')",
    "tenant_id = 't1' UNION SELECT tenant_id",
])
def test_rls_disallows_unscoped_predicates(predicate):
    with pytest.raises(RLSContractError):
        RLSContractValidator.validate_sql_tenant_predicate(predicate)


@pytest.mark.parametrize("host", [
    "100.64.0.1", "192.0.0.9", "198.18.0.1", "[::192.0.2.1]", "[64:ff9b:1::1]",
    "[2002::1]", "[2001::1]", "[ff02::1]",
])
def test_ssrf_blocks_special_use_address_space(host):
    with pytest.raises(SSRFError):
        SSRFBoundary().validate_url(f"https://{host}/")


@pytest.mark.parametrize("legacy_naive", [False, True])
def test_signed_access_default_clock_accepts_utc_expiry(legacy_naive):
    issuer = SignedAccessIssuer(signing_key=b"abcdefghijklmnop")
    expiry = datetime.now(UTC) + timedelta(seconds=60)
    if legacy_naive:
        expiry = expiry.replace(tzinfo=None)
    grant = issuer.issue(
        tenant_id="tenant", object_key="item", method=AccessMethod.READ,
        expires_at=expiry,
    )
    issuer.verify(grant)


def test_transport_pins_socket_and_preserves_tls_and_http_authority(monkeypatch):
    addr = ("93.184.216.34", 443)
    resolver = Mock(return_value=[(socket.AF_INET, socket.SOCK_STREAM, 6, "", addr)])
    sock = Mock()
    sock.makefile.return_value = io.BytesIO(
        b"HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/\r\nContent-Length: 0\r\n\r\n")
    context = Mock()
    context.wrap_socket.return_value = sock
    monkeypatch.setattr(socket, "getaddrinfo", resolver)
    monkeypatch.setattr(socket, "socket", Mock(return_value=sock))
    monkeypatch.setattr("http.client._create_https_context", Mock(return_value=context))

    result = sdk.urllib_transport(sdk.HttpRequest("GET", "https://source.example/data?v=1", {}), 2)

    assert result.status == 302
    resolver.assert_called_once_with("source.example", 443, type=socket.SOCK_STREAM)
    sock.connect.assert_called_once_with(addr)
    context.wrap_socket.assert_called_once_with(sock, server_hostname="source.example")
    assert b"Host: source.example\r\n" in sock.sendall.call_args.args[0]


def test_transport_rejects_the_entire_mixed_address_set_before_connecting(monkeypatch):
    answers = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", (host, 443))
               for host in ("93.184.216.34", "100.64.0.1")]
    monkeypatch.setattr(socket, "getaddrinfo", Mock(return_value=answers))
    create_socket = Mock()
    monkeypatch.setattr(socket, "socket", create_socket)
    with pytest.raises(ValueError, match="private destinations"):
        sdk.urllib_transport(sdk.HttpRequest("GET", "https://source.example/data", {}), 2)
    create_socket.assert_not_called()


def test_credential_rotation_reads_old_ciphertext_and_writes_with_new_key(monkeypatch):
    old = CredentialCipher({"old": b"a" * 32}, active_key_id="old")
    old_id, ciphertext = old.encrypt("tenant", "source", b"fixture")
    monkeypatch.setenv(KEY_ID_ENV_VAR, "new")
    encoded = {name: base64.b64encode(key).decode() for name, key in
               {"old": b"a" * 32, "new": b"b" * 32}.items()}
    monkeypatch.setenv(MASTER_KEYS_ENV_VAR, json.dumps(encoded))

    rotated = CredentialCipher.from_environment()
    assert rotated is not None
    assert rotated.decrypt("tenant", "source", old_id, ciphertext) == b"fixture"
    assert rotated.encrypt("tenant", "source", b"fixture")[0] == "new"


def test_rate_limit_bridge_does_not_hold_bucket_lock_and_evicts_idle_scopes(monkeypatch):
    monkeypatch.setattr(rate_limit, "_MAX_BUCKETS", 2)
    clock = Mock(return_value=100.0)
    monkeypatch.setattr(rate_limit.time, "monotonic", clock)
    limiter = rate_limit.RateLimiter()

    def bridge(**kwargs):
        assert not limiter._lock._is_owned()
        return kwargs.pop("oracle")(**kwargs)

    monkeypatch.setattr(rate_limit, "dispatch_consume_step", bridge)
    for scope in ("first", "second", "third"):
        limiter.check_rate_limit(scope)
    assert list(limiter._buckets) == ["second", "third"]
    clock.return_value = 161.0
    limiter.check_rate_limit("fresh")
    assert list(limiter._buckets) == ["fresh"]


def test_verified_snapshot_cache_reuses_parquet_and_evicts_at_byte_budget(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    first = storage.prepare("tenant", "facts", Dataset.from_records("facts", [{"x": 1}]))
    second = storage.prepare("tenant", "facts", Dataset.from_records("facts", [{"x": 2}]))
    byte_limit = max(item.manifest.files[0].bytes for item in (first, second))
    monkeypatch.setattr("apps.dataviz_service.storage.snapshots._QUERY_CACHE_MAX_BYTES", byte_limit)
    downloader = Mock(wraps=backend.download_to)
    monkeypatch.setattr(backend, "download_to", downloader)

    for item, expected in ((first, 1), (first, 1), (second, 2), (first, 1)):
        dataset = storage.load("tenant", item.manifest, dataset_name="facts",
                               manifest_sha256=item.manifest_sha256, cache_files=True)
        assert dataset.rows == ({"x": expected},)
    assert downloader.call_count == 3


def test_suspended_tenant_cannot_consume_quota_enqueue_or_claim():
    store = object.__new__(PostgresStore)
    cursor = Mock()
    cursor.fetchone.return_value = {"status": "suspended"}

    @contextmanager
    def transaction(tenant_id):
        assert tenant_id == "tenant"
        yield cursor

    store.transaction = transaction
    with pytest.raises(AccessDeniedError, match="Tenant is suspended"):
        store.consume_api_request("tenant")
    with pytest.raises(AccessDeniedError, match="Tenant is suspended"):
        store.enqueue_job(tenant_id="tenant", job_id="job", project_id="project",
                          version_id="version", job_type="test", input_payload={}, idempotency_key="key")
    assert store.claim_job("tenant") is None
    assert cursor.execute.call_count == 3
