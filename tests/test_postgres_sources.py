
from __future__ import annotations

import copy
import json
from dataclasses import replace
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal
from unittest.mock import patch

import anyio
import pytest

from apps.dataviz_service.contracts import AccessDeniedError, IdempotencyConflictError
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import manifest_from_dict
from apps.dataviz_service.tabular.csv import TabularBudgetExceeded
from apps.dataviz_service.tabular.postgres import (
    PostgresSourceDirectory,
    PostgresSourceProfile,
    SourceReadError,
)
from core.connectors.postgres import PostgresConfig
from core.contracts.connector import CredentialRef
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from tests.platform.test_production_server import FakeVerifier, _request
from tests.test_tabular_sources import TabularRepository

SCHEMA = (DatasetPhysicalField("amount", "decimal", False, precision=24, scale=4),
          DatasetPhysicalField("at", "timestamp", False, time_unit="us", timezone="UTC"))
AT = datetime(2026, 11, 10, 12, 13, 14, 123456, tzinfo=UTC)


def driver_timestamptz(value, cursor):
    if value is None:
        return None
    if value in {"infinity", "-infinity"}:
        return (datetime.max if value == "infinity" else datetime.min).replace(tzinfo=UTC)
    return datetime.fromisoformat(value)


def profile(**changes):
    return PostgresSourceProfile(**{"tenant_id": "tenant-a", "project_id": "project-a", "profile_id": "sales",
        "label": "PostgreSQL sales", "allowed_principals": frozenset({"user-a"}),
        "config": PostgresConfig("synthetic.invalid", 5432, "synthetic", "reader", CredentialRef("test/password")),
        "schema_name": "public", "table_name": "sales", "projection": SCHEMA, **changes})


class Transport:
    def __init__(self):
        self.rows = [(Decimal("12345678901234567890.1234"), AT)]
        self.columns = [("amount", "numeric", "numeric", "NO", 24, 4),
                        ("at", "timestamp with time zone", "timestamptz", "NO", None, None)]
        self.calls = []
        self.connections = self.reads = self.closes = 0
        self.on_fetch = lambda: None
        self.fail = False
        self.typecasters = {}
        self.wire_at = None

    def connect(self, config, password):
        assert config.host == "synthetic.invalid" and password == "synthetic-only"
        self.connections += 1
        owner = self

        class Connection:
            typecasters = owner.typecasters

            def cursor(self, name=None):
                return DriverCursor(owner, name)

            def close(self):
                owner.closes += 1

        return Connection()


class DriverCursor:
    def __init__(self, owner, name):
        self.owner, self.name = owner, name
        self.description = None
        self.offset = 0

    def execute(self, sql, params=()):
        self.owner.calls.append((sql, params))
        if 'FROM "public"."sales"' in sql:
            assert self.name is not None
            assert sql == 'SELECT "amount", "at" FROM "public"."sales"'
            assert not params
            self.owner.reads += 1
            if self.owner.fail:
                raise OSError("driver host/opaque-ref must never reach HTTP")
        elif "information_schema" in sql:
            assert params == ("public", "sales", 129)

    def fetchall(self):
        return self.owner.columns

    def fetchmany(self, size):
        self.description = [("amount",), ("at",)]
        if size == 0:
            return []
        self.owner.on_fetch()
        chunk = self.owner.rows[self.offset:self.offset + size]
        self.offset += len(chunk)
        if self.owner.wire_at is not None:
            caster = self.owner.typecasters.get(1184)
            chunk = [(amount, (caster or driver_timestamptz)(self.owner.wire_at, None)) for amount, _ in chunk]
        return chunk

    def close(self):
        pass


def directory(transport, configured=None):
    return PostgresSourceDirectory([configured or profile()], secret_resolver=lambda ref: "synthetic-only",
                                   connection_factory=transport.connect)


@pytest.fixture(autouse=True)
def register_transport_typecasters(monkeypatch):
    class Typecaster:
        def __init__(self, oids, name, parser):
            self.values, self.parser = oids, parser

        def __call__(self, value, cursor):
            return self.parser(value, cursor)

    def register(caster, connection):
        for oid in caster.values:
            connection.typecasters[oid] = caster
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.register_type", register, raising=False)
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.new_type", Typecaster, raising=False)
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.DATE",
                        lambda value, cursor: date.fromisoformat(value) if value is not None else None, raising=False)
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.PYDATETIME",
                        lambda value, cursor: datetime.fromisoformat(value) if value is not None else None, raising=False)
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.PYDATETIMETZ", driver_timestamptz, raising=False)


@pytest.mark.parametrize("wire", ["infinity", "-infinity"])
def test_infinite_timestamp_cannot_be_committed_as_a_finite_sentinel(tmp_path, wire):
    store, transport = TabularRepository(tmp_path), Transport()
    transport.wire_at = wire
    before = copy.deepcopy((store.versions, store.bindings, store.ledger))
    with pytest.raises(SourceReadError):
        ingest(store, directory(transport))
    assert (store.versions, store.bindings, store.ledger) == before
    assert transport.closes == 1


def test_temporal_casts_are_connection_scoped_and_preserve_finite_boundaries(tmp_path):
    from psycopg2.extensions import string_types
    original = {oid: string_types[oid] for oid in (1082, 1114, 1184)}
    transport = Transport()
    transport.wire_at = "9999-12-31 23:59:59.999999+00"
    store = TabularRepository(tmp_path)
    ingest(store, directory(transport))
    assert len(store.versions) == 2
    for oid in (1082, 1114, 1184):
        caster = transport.typecasters[oid]
        for wire in ("infinity", "-infinity"):
            with pytest.raises(ValueError, match="infinite"):
                caster(wire, None)
        assert caster(None, None) is None
        assert string_types[oid] is original[oid]
    assert transport.typecasters[1082]("9999-12-31", None) == date.max
    assert transport.typecasters[1082]("0001-01-01", None) == date.min
    assert transport.typecasters[1114]("9999-12-31 23:59:59.999999", None) == datetime.max


def test_each_fetch_uses_only_the_remaining_statement_deadline(tmp_path, monkeypatch):
    clock = [0.0]
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres.monotonic", lambda: clock[0])
    transport = Transport()
    transport.on_fetch = lambda: clock.__setitem__(0, 6.0)
    ingest(TabularRepository(tmp_path), directory(transport, profile(max_seconds=10)))
    timeouts = [int(params[0]) for sql, params in transport.calls if "statement_timeout" in sql]
    assert timeouts[0] == 10_000
    assert timeouts[-1] == 4_000


def ingest(store, sources, **changes):
    return store.import_tabular_postgres("tenant-a", "project-a", **{
        "directory": sources, "profile_id": "sales", "mode": "import", "principal_id": "user-a",
        "base_version": 1, "base_checksum": store.versions[0]["checksum"],
        "idempotency_key": "pg-1", "authorize": lambda: None, **changes})


def application(store, sources):
    return create_app(store=store, verifier=FakeVerifier(), allowed_origins=["https://studio.example.test"],
                      allowed_hosts=["testserver"], postgres_sources=sources)


def post(application, payload, *, token="write-token", key="pg-http", disconnect=False):
    async def invoke():
        pending = True
        sent = []

        async def receive():
            nonlocal pending
            if pending:
                pending = False
                return {"type": "http.request", "body": json.dumps(payload).encode(), "more_body": False}
            if disconnect:
                return {"type": "http.disconnect"}
            await anyio.sleep_forever()

        async def send(message):
            sent.append(message)

        path = "/api/projects/project-a/tabular-sources/postgres"
        scope = {"type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": "POST",
            "scheme": "http", "path": path, "raw_path": path.encode(), "query_string": b"", "root_path": "",
            "headers": [(b"host", b"testserver"), (b"authorization", f"Bearer {token}".encode()),
                        (b"content-type", b"application/json"), (b"idempotency-key", key.encode())],
            "client": ("127.0.0.1", 1), "server": ("testserver", 80)}
        await application(scope, receive, send)
        return next(m["status"] for m in sent if m["type"] == "http.response.start"), json.loads(
            b"".join(m.get("body", b"") for m in sent if m["type"] == "http.response.body"))

    return anyio.run(invoke)


def payload(store, **changes):
    return {"profile_id": "sales", "mode": "import", "base_version": 1,
            "base_checksum": store.versions[0]["checksum"], **changes}


def test_directory_scoping_and_no_network_discovery(tmp_path):
    transport = Transport()
    sources = directory(transport)
    assert len(sources.available("tenant-a", "project-a", "user-a")) == 1
    for tenant, project, user in [("tenant-b", "project-a", "user-a"), ("tenant-a", "other", "user-a"),
                                  ("tenant-a", "project-a", "other")]:
        assert sources.available(tenant, project, user) == []
        with pytest.raises(AccessDeniedError):
            sources.resolve(tenant, project, user, "sales")
    store = TabularRepository(tmp_path)
    result = _request(application(store, sources), "/api/projects/project-a/tabular-sources",
                      headers={"authorization": "Bearer write-token"})
    assert result[0] == 200 and result[2]["postgres_profiles"][0]["id"] == "sales"
    assert "synthetic.invalid" not in json.dumps(result[2])
    assert "test/password" not in json.dumps(result[2])
    assert transport.connections == 0


def test_empty_source_still_obeys_the_scan_byte_budget(tmp_path):
    store, transport = TabularRepository(tmp_path), Transport()
    transport.rows = []
    sources = directory(transport, profile(max_bytes=1))
    with pytest.raises(TabularBudgetExceeded, match="byte budget"):
        ingest(store, sources)
    assert transport.connections == 0
    assert len(store.versions) == 1 and not store.ledger


@pytest.mark.parametrize("mode", ["disable", "require", "verify-ca"])
def test_managed_source_cannot_downgrade_verified_tls(mode):
    with pytest.raises(ValueError, match="verified TLS"):
        profile(config=replace(profile().config, sslmode=mode))


@pytest.mark.parametrize("changes", [{"table_name": "replacement"}, {"max_rows": 1},
                                     {"allowed_principals": frozenset({"user-a", "another-author"})}])
def test_profile_replacement_during_extraction_cannot_commit(tmp_path, changes):
    store, transport = TabularRepository(tmp_path), Transport()
    original = profile()
    sources = directory(transport, original)
    before = copy.deepcopy((store.versions, store.bindings, store.ledger))

    def replace_profile():
        sources._profiles[(original.tenant_id, original.project_id, original.profile_id)] = replace(original, **changes)

    transport.on_fetch = replace_profile
    with pytest.raises(AccessDeniedError, match="changed"):
        ingest(store, sources)
    assert (store.versions, store.bindings, store.ledger) == before
    store.allowed = False
    assert _request(application(store, sources), "/api/projects/project-a/tabular-sources",
                    headers={"authorization": "Bearer write-token"})[0] == 403


@pytest.mark.parametrize("changes", [{"table_name": "sales; DROP"}, {"schema_name": "public.other"},
    {"projection": (DatasetPhysicalField("amount--", "int64", False),)}, {"max_rows": True},
    {"max_seconds": float("inf")}, {"allowed_principals": frozenset()}])
def test_unsafe_profile_rejected_before_connection(changes):
    with pytest.raises((ValueError, TypeError)):
        profile(**changes)


def test_import_refresh_replay_canonical_runtime_history_and_exact_values(tmp_path):
    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    historical = copy.deepcopy(store.versions[0])
    bindings = copy.deepcopy(store.bindings)
    first = ingest(store, sources)
    assert first["source_rows"] == first["target_rows"] == 1
    assert transport.reads == 1 and transport.closes == 1
    source_id = profile().source_id
    head = store.versions[-1]
    entity = SemanticModel.from_dict(head["semantic_model"]).entities[0]
    assert entity.name == source_id and entity.fields[1].data_type == "datetime"
    for (_, name), binding in bindings.items():
        assert store.bindings[(head["id"], name)] == binding
    assert store.versions[0] == historical
    assert head["credential_scan"] == historical["credential_scan"]
    first_binding = store.bindings[(head["id"], source_id)]
    first_manifest = manifest_from_dict(store.snapshots[first_binding["manifest_sha256"]]["manifest"])
    first_data = store._snapshot_storage.load("tenant-a", first_manifest, dataset_name=source_id,
                                             manifest_sha256=first_binding["manifest_sha256"])
    assert first_data.rows == ({"amount": Decimal("12345678901234567890.1234"), "at": AT},)
    transport.rows = [(Decimal("2.5000"), AT + timedelta(seconds=1)), (Decimal("3.2500"), AT)]
    assert ingest(store, sources)["replayed"] and transport.reads == 1
    second = ingest(store, sources, mode="refresh", base_version=2, base_checksum=head["checksum"], idempotency_key="pg-2")
    assert second["version"].version_number == 3 and second["source_rows"] == second["target_rows"] == 2
    binding = store.bindings[(second["version"].id, source_id)]
    manifest = manifest_from_dict(store.snapshots[binding["manifest_sha256"]]["manifest"])
    actual = store._snapshot_storage.load("tenant-a", manifest, dataset_name=source_id,
                                         manifest_sha256=binding["manifest_sha256"])
    assert actual.rows[0] == {"amount": Decimal("2.5000"), "at": AT + timedelta(seconds=1)}
    query = QuerySpec(from_datasource=source_id, select=[SelectItem(Expression(kind="agg", name="sum",
        children=(Expression(kind="field_ref", name="amount", entity=source_id),)), alias="total")])
    metadata = {**store.versions[-1], "status": "ready", "snapshot_manifest": manifest,
                "dataset_name": source_id, "manifest_sha256": binding["manifest_sha256"]}
    with patch.object(store, "_snapshot_query_metadata", return_value=metadata):
        assert store.execute_query("tenant-a", second["version"].id, query).rows == ({"total": Decimal("5.7500")},)
    assert store.versions[1]["id"] == first["version"].id
    assert store.versions[1]["dataset_binding_sha256"] != store.versions[2]["dataset_binding_sha256"]
    discovered = _request(application(store, sources), "/api/projects/project-a/tabular-sources",
                          headers={"authorization": "Bearer write-token"})[2]
    assert next(s for s in discovered["sources"] if s["id"] == source_id)["refresh_modes"] == ["postgres_on_demand"]


def test_stale_duplicate_and_changed_identity_denied_before_read(tmp_path):
    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    with pytest.raises(IdempotencyConflictError):
        ingest(store, sources, base_version=9)
    assert transport.connections == 0
    first = ingest(store, sources)
    head = store.versions[-1]
    with pytest.raises(IdempotencyConflictError):
        ingest(store, sources, base_version=2, base_checksum=head["checksum"], idempotency_key="duplicate")
    assert transport.reads == 1
    changed = directory(transport, replace(profile(), table_name="different"))
    with pytest.raises(ValueError, match="existing managed"):
        ingest(store, changed, mode="refresh", base_version=2, base_checksum=head["checksum"], idempotency_key="different")
    assert transport.reads == 1
    with pytest.raises(ValueError, match="cannot be imported as CSV"):
        store.reimport_tabular_csv("tenant-a", "project-a", datasource=profile().source_id, body=b"x\n1",
            principal_id="user-a", base_version=2, base_checksum=head["checksum"], idempotency_key="csv", authorize=lambda: None)
    assert first["version"].id == store.versions[-1]["id"]


@pytest.mark.parametrize("failure", ["rows", "bytes", "drift", "cancel", "revoked", "decimal", "timezone", "time"])
def test_failure_never_advances_head(tmp_path, failure):
    store, transport = TabularRepository(tmp_path), Transport()
    configured = profile(max_rows=1) if failure == "rows" else profile(max_bytes=10) if failure == "bytes" else profile()
    sources = directory(transport, configured)
    arguments = {}
    error = ValueError
    if failure == "rows":
        transport.rows *= 2
        error = TabularBudgetExceeded
    elif failure == "bytes":
        error = TabularBudgetExceeded
    elif failure == "drift":
        transport.columns[0] = ("amount", "numeric", "numeric", "NO", 25, 4)
    elif failure == "cancel":
        arguments["cancel"] = lambda: True
        error = TabularBudgetExceeded
    elif failure == "revoked":
        def authorize():
            if transport.reads:
                raise AccessDeniedError("Revoked")
        arguments["authorize"] = authorize
        error = AccessDeniedError
    elif failure == "decimal":
        transport.rows = [(Decimal("1.00001"), AT)]
    elif failure == "timezone":
        transport.rows = [(Decimal("1.0000"), AT.replace(tzinfo=None))]
    elif failure == "time":
        transport.on_fetch = lambda: None
        with patch("apps.dataviz_service.tabular.postgres.monotonic", side_effect=[0, 11]), pytest.raises(TabularBudgetExceeded):
            ingest(store, sources)
        assert transport.connections == 0
        return
    with pytest.raises(error):
        ingest(store, sources, **arguments)
    assert len(store.versions) == 1 and not store.ledger
    if failure == "drift":
        assert transport.reads == 0


def test_http_closed_request_auth_unconfigured_success_replay_and_disconnect(tmp_path):
    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    app = application(store, sources)
    for extra in [{"host": "arbitrary"}, {"sql": "SELECT 1"}, {"credential_ref": "other"}, {"table": "other"}]:
        assert post(app, payload(store, **extra))[0] == 400
    assert post(app, payload(store, profile_id="other"))[0] == 403
    assert post(app, payload(store), token="valid-token")[0] == 403
    assert post(application(store, None), payload(store))[0] == 503
    assert transport.connections == 0
    assert post(app, payload(store), disconnect=True)[0] == 413
    assert len(store.versions) == 1
    assert post(app, payload(store))[0] == 201
    assert post(app, payload(store))[0] == 200
    assert transport.reads == 1 and len(store.versions) == 2
    transport.rows = [(Decimal("8.0000"), AT)]
    refresh = payload(store, mode="refresh", base_version=2, base_checksum=store.versions[-1]["checksum"])
    status, result = post(app, refresh, key="pg-refresh")
    assert status == 201 and result["version"]["version_number"] == 3
    assert result["source_rows"] == result["target_rows"] == 1
    assert post(app, refresh, key="pg-refresh")[0] == 200
    assert len(store.versions) == 3 and transport.reads == 2


def test_driver_failure_is_opaque_and_expiry_after_io_rolls_back(tmp_path, monkeypatch):
    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    transport.fail = True
    with pytest.raises(SourceReadError) as error:
        ingest(store, sources)
    assert "opaque-ref" not in str(error.value)
    assert post(application(store, sources), payload(store))[0] == 502
    transport.fail = False
    expiry = FakeVerifier().verify("write-token").expires_at
    clock = [datetime.now(UTC)]

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return clock[0].astimezone(tz) if tz else clock[0].replace(tzinfo=None)

    monkeypatch.setattr("apps.dataviz_service.server.datetime", Clock)
    transport.on_fetch = lambda: clock.__setitem__(0, expiry + timedelta(seconds=1))
    assert post(application(store, sources), payload(store))[0] == 403
    assert len(store.versions) == 1 and not store.ledger


def test_cancellation_during_stream_and_revocation_after_snapshot_io(tmp_path):
    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    cancelled = [False]
    transport.on_fetch = lambda: cancelled.__setitem__(0, True)
    with pytest.raises(TabularBudgetExceeded):
        ingest(store, sources, cancel=lambda: cancelled[0])
    assert transport.reads == 1 and len(store.versions) == 1 and not store.ledger
    transport.on_fetch = lambda: None
    revoked = [False]
    original_load = store._snapshot_storage.load

    def load(*args, **kwargs):
        result = original_load(*args, **kwargs)
        revoked[0] = True
        return result

    def authorize():
        if revoked[0]:
            raise AccessDeniedError("Revoked after object IO")

    with patch.object(store._snapshot_storage, "load", side_effect=load), pytest.raises(AccessDeniedError):
        ingest(store, sources, authorize=authorize)
    assert len(store.versions) == 1 and not store.ledger


def test_entity_collision_is_rejected_before_source_io(tmp_path):
    from apps.dataviz_service.governance.publication import publication_version_checksum
    from core.contracts.semantic_ir import Entity

    store, transport = TabularRepository(tmp_path), Transport()
    model = replace(SemanticModel.from_dict(store.versions[0]["semantic_model"]),
                    entities=[Entity(name=profile().source_id)])
    store.versions[0]["semantic_model"] = model.to_dict()
    store.versions[0]["checksum"] = publication_version_checksum(model.to_dict(),
        store.versions[0]["presentation_ir"], store.versions[0]["interaction_ir"])
    with pytest.raises(IdempotencyConflictError, match="Entity already"):
        ingest(store, directory(transport))
    assert transport.connections == 0 and len(store.versions) == 1


def test_import_and_refresh_preserve_existing_rls_intents_and_other_bindings(tmp_path):
    from apps.dataviz_service.governance.publication import publication_version_checksum
    from core.contracts.semantic_ir import DataType, Entity, Field, RLSIntent

    store, transport = TabularRepository(tmp_path), Transport()
    sources = directory(transport)
    model = replace(SemanticModel.from_dict(store.versions[0]["semantic_model"]),
        entities=[Entity(name="lookup", fields=[Field(name="label", data_type=DataType.STRING)])],
        rls_intents=[RLSIntent(name="existing-access", entity="lookup", roles=["editor"],
                              expression=Expression(kind="literal", value=True))])
    store.versions[0]["semantic_model"] = model.to_dict()
    store.versions[0]["checksum"] = publication_version_checksum(model.to_dict(),
        store.versions[0]["presentation_ir"], store.versions[0]["interaction_ir"])
    lookup = copy.deepcopy(store.bindings[("v1", "lookup")])
    imported = ingest(store, sources)
    assert store.versions[-1]["semantic_model"]["rls_intents"] == model.to_dict()["rls_intents"]
    refreshed = ingest(store, sources, mode="refresh", base_version=2,
                       base_checksum=imported["version"].checksum, idempotency_key="refresh-security")
    assert store.versions[-1]["semantic_model"]["rls_intents"] == model.to_dict()["rls_intents"]
    assert store.bindings[(refreshed["version"].id, "lookup")] == lookup
