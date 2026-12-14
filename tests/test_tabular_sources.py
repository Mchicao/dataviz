
from __future__ import annotations

import copy
import hashlib
import json
from contextlib import contextmanager
from dataclasses import asdict
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from unittest.mock import patch
from urllib.parse import urlencode

import anyio
import pytest

from apps.dataviz_service.contracts import AccessDeniedError, IdempotencyConflictError, Version
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import (
    DEFAULT_MAX_QUERY_ROWS,
    DatasetPhysicalField,
    PostgresStore,
)
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, canonical_json
from apps.dataviz_service.tabular.csv import MAX_IMPORT_BYTES, preview_csv, read_csv
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.contracts.dataset import Dataset
from tests.platform.test_production_server import FakeStore, FakeVerifier, _request


class TabularRepository(PostgresStore, FakeStore):

    def __init__(self, tmp_path):
        FakeStore.__init__(self)
        self._snapshot_storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path)
        self.versions = [version(1, Decimal("1.00"))]
        self.bindings = {}
        self.snapshots = {}
        self.ledger = {}
        self.fail_commit = False
        self._lifecycle_enabled = False
        self._max_query_rows = DEFAULT_MAX_QUERY_ROWS
        self._bind_initial("orders", Dataset.from_records("Orders", [{"amount": Decimal("1.00")}]))
        self._bind_initial("lookup", Dataset.from_records("Lookup", [{"label": "unchanged"}]))
        self.versions[0]["dataset_binding_sha256"] = self.digest("v1")

    def _bind_initial(self, source, data):
        prepared = self._snapshot_storage.prepare("tenant-a", source, data)
        self.snapshots[prepared.manifest_sha256] = {
            "manifest": asdict(prepared.manifest), "manifest_key": prepared.manifest_key}
        self.bindings[("v1", source)] = {"datasource": source,
            "manifest_sha256": prepared.manifest_sha256, "dataset_name": data.name}

    def digest(self, version_id):
        identity = [[b["datasource"], b["manifest_sha256"], b["dataset_name"]]
                    for (v, _), b in sorted(self.bindings.items()) if v == version_id]
        return hashlib.sha256(canonical_json(identity)).hexdigest()

    def get_version(self, tenant_id, version_id):
        assert tenant_id == "tenant-a"
        return Version.model_validate(next(v for v in self.versions if v["id"] == version_id))

    @contextmanager
    def transaction(self, tenant_id):
        assert tenant_id == "tenant-a"
        before = copy.deepcopy((self.versions, self.bindings, self.snapshots, self.ledger))
        try:
            yield Cursor(self)
            if self.fail_commit:
                raise OSError("synthetic commit failure")
        except Exception:
            self.versions, self.bindings, self.snapshots, self.ledger = before
            raise

    authorization_grants = FakeStore.authorization_grants
    consume_api_request = FakeStore.consume_api_request


class Cursor:
    def __init__(self, store):
        self.store = store
        self.result = None

    def execute(self, sql, params):
        s = self.store
        sql = " ".join(sql.split())
        if "AS runtime_revision FROM versions v WHERE" in sql:
            version = next(v for v in s.versions if v["id"] == params[-1])
            self.result = {"runtime_revision": version.get("runtime_revision")}
        elif "FROM authoring_mutations" in sql:
            self.result = s.ledger.get(params[-1])
        elif "SELECT id FROM projects" in sql:
            self.result = {"id": "project-a"}
        elif "ORDER BY version_number DESC" in sql:
            self.result = copy.deepcopy(s.versions[-1])
        elif "FROM version_dataset_bindings b JOIN dataset_snapshots" in sql:
            if "ORDER BY" in sql:
                assert 'COLLATE "C"' in sql
            version_id = params[1]
            self.result = [{**b, **s.snapshots[b["manifest_sha256"]]}
                           for (v, source), b in sorted(s.bindings.items())
                           if v == version_id and (len(params) < 3 or source != params[2])]
        elif "INSERT INTO versions" in sql:
            old = next(v for v in s.versions if v["id"] == params[-1])
            self.result = {**copy.deepcopy(old), "id": params[0],
                           "version_number": old["version_number"] + 1,
                           "parent_version_id": old["id"], "created_by": params[1],
                           "dataset_binding_sha256": None, "datasets": {}, "runtime_results": None}
            s.versions.append(self.result)
            if "Managed source creation" in sql:
                self.result.update(checksum=params[1], semantic_model=params[2].adapted,
                    presentation_ir=params[3].adapted, interaction_ir=params[4].adapted,
                    created_by=params[5], render_plan=params[6].adapted)
        elif "SELECT dataset_binding_sha256 FROM versions" in sql:
            self.result = next(v for v in s.versions if v["id"] == params[-1])
        elif "INSERT INTO dataset_snapshots" in sql:
            s.snapshots.setdefault(params[1], {"manifest_key": params[2], "manifest": params[3].adapted})
        elif "INSERT INTO version_dataset_bindings" in sql:
            assert next(v for v in s.versions if v["id"] == params[1])["dataset_binding_sha256"] is None
            assert (params[1], params[2]) not in s.bindings
            s.bindings[(params[1], params[2])] = {"datasource": params[2],
                "manifest_sha256": params[3], "dataset_name": params[4]}
        elif "UPDATE versions SET dataset_binding_sha256" in sql:
            target = next(v for v in s.versions if v["id"] == params[-1])
            assert target["dataset_binding_sha256"] is None
            assert params[0] == s.digest(target["id"])
            target["dataset_binding_sha256"] = params[0]
        elif "INSERT INTO authoring_mutations" in sql:
            assert params[2] not in s.ledger
            s.ledger[params[2]] = {"request_sha256": params[3], "result_version_id": params[6]}
        else:
            raise AssertionError(f"Unexpected SQL: {sql}")

    def fetchone(self):
        return self.result

    def fetchall(self):
        return self.result


def reimport(store, **overrides):
    return store.reimport_tabular_csv("tenant-a", "project-a", **{
        "datasource": "orders", "body": b"amount\n2.50\n3.25\n", "principal_id": "user-a",
        "base_version": 1, "base_checksum": store.versions[0]["checksum"],
        "idempotency_key": "import-1", "authorize": lambda: None, **overrides})


def test_refresh_counts_values_history_inheritance_and_snapshot_reuse(tmp_path):
    store = TabularRepository(tmp_path)
    historical = copy.deepcopy(store.versions[0])
    lookup = copy.deepcopy(store.bindings[("v1", "lookup")])
    result = reimport(store)
    assert result["source_rows"] == result["target_rows"] == 2
    assert result["version"].version_number == 2
    assert store.versions[0] == historical
    new_id = result["version"].id
    assert store.versions[-1]["semantic_model"] == historical["semantic_model"]
    assert store.versions[-1]["runtime_results"] is None
    assert store.versions[-1]["datasets"] == {}
    assert store.versions[-1]["checksum"] == historical["checksum"]
    assert store.bindings[(new_id, "lookup")] == lookup
    manifest_sha = store.bindings[(new_id, "orders")]["manifest_sha256"]
    from apps.dataviz_service.storage.snapshots import manifest_from_dict

    actual = store._snapshot_storage.load("tenant-a", manifest_from_dict(store.snapshots[manifest_sha]["manifest"]),
        dataset_name="Orders", manifest_sha256=manifest_sha)
    assert result["logical_content_sha256"] == store.snapshots[manifest_sha]["manifest"]["logical_content_sha256"]
    assert actual.rows == ({"amount": Decimal("2.50")}, {"amount": Decimal("3.25")})
    assert sum(row["amount"] for row in actual.rows) == Decimal("5.75")
    assert reimport(store)["version"].id == new_id
    assert len(store.versions) == 2
    before = store._snapshot_storage.backend.list("tenants/tenant-a/datasets/blobs/")
    refreshed = reimport(store, base_version=2, idempotency_key="import-2")
    assert refreshed["version"].version_number == 3
    assert store.bindings[(refreshed["version"].id, "orders")]["manifest_sha256"] == manifest_sha
    assert store._snapshot_storage.backend.list("tenants/tenant-a/datasets/blobs/") == before


def test_stale_conflicting_key_invalid_input_and_commit_failure_leave_history_intact(tmp_path):
    store = TabularRepository(tmp_path)
    before = copy.deepcopy(store.versions)
    for kwargs, error in [({"base_version": 8}, IdempotencyConflictError),
                           ({"body": b"wrong\n2\n"}, ValueError),
                           ({"body": b"amount\n2.555\n"}, ValueError)]:
        with pytest.raises(error):
            reimport(store, **kwargs)
        assert store.versions == before
    original_bind = store._bind_prepared_snapshots

    def fail_after_binding(*args):
        original_bind(*args)
        raise OSError("synthetic commit failure")

    with patch.object(store, "_bind_prepared_snapshots", side_effect=fail_after_binding), pytest.raises(OSError):
        reimport(store)
    assert store.versions == before
    reimport(store)
    with pytest.raises(IdempotencyConflictError):
        reimport(store, body=b"amount\n8.00\n")


def test_csv_precision_null_empty_budgets_and_malformed_values():
    schema = (DatasetPhysicalField("id", "int64", False),
              DatasetPhysicalField("text", "string", True),
              DatasetPhysicalField("amount", "decimal", True, precision=20, scale=4))
    data = read_csv(b'id,text,amount\n9007199254740993,"",1234567890123456.1234\n2,,\n', "test", schema)
    assert data.rows[0] == {"id": 9007199254740993, "text": "", "amount": Decimal("1234567890123456.1234")}
    assert data.rows[1] == {"id": 2, "text": None, "amount": None}
    for body in [b"", b"a" * (MAX_IMPORT_BYTES + 1), b'id,text,amount\n"unterminated',
                 b"id,text,amount\n1,a,NaN\n", b"id,text,amount\n1,a,1\n2,b,2\n"]:
        with pytest.raises(ValueError):
            read_csv(body, "test", schema, max_rows=1)


def app(store):
    class Verifier(FakeVerifier):
        def verify(self, token):
            if token == "foreign-token":
                return super().verify("write-token").model_copy(update={"tenant_id": "tenant-b"})
            return super().verify(token)

    return create_app(store=store, verifier=Verifier(), allowed_origins=["https://studio.example.test"],
                      allowed_hosts=["testserver"], tabular_store=store)


def test_authenticated_schema_discovery_denies_cross_tenant_and_permission(tmp_path):
    store = TabularRepository(tmp_path)
    status, _, body = _request(app(store), "/api/projects/project-a/tabular-sources",
                            headers={"authorization": "Bearer write-token"})
    assert status == 200
    assert {source["id"] for source in body["sources"]} == {"lookup", "orders"}
    assert body["connectors"]["sources"]["sqlserver"]["implementation"] == "unsupported"
    assert "rows" not in body["sources"][0]
    store.allowed = False
    assert _request(app(store), "/api/projects/project-a/tabular-sources",
                    headers={"authorization": "Bearer write-token"})[0] == 403
    assert _request(app(store), "/api/projects/project-a/tabular-sources")[0] == 401


def post_csv(store, body=b"amount\n2.50\n3.25\n", *, token="write-token", base="1", content_type="text/csv", key="http-1", operation="orders/reimport", schema=None, source_id="new_orders", raw_schema=None):
    async def invoke():
        sent = []
        pending = True

        async def receive():
            nonlocal pending
            if pending:
                pending = False
                return {"type": "http.request", "body": body, "more_body": False}
            return {"type": "http.disconnect"}

        async def send(message):
            sent.append(message)

        path = f"/api/projects/project-a/tabular-sources/{operation}"
        query = {"base_version": base, "base_checksum": store.versions[0]["checksum"]}
        if schema is not None:
            query.update(schema=json.dumps(schema), source_id=source_id)
        if raw_schema is not None:
            query.update(schema=raw_schema, source_id=source_id)
        scope = {"type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1",
            "method": "POST", "scheme": "http", "path": path, "raw_path": path.encode(),
            "query_string": urlencode(query).encode(),
            "root_path": "", "headers": [(b"host", b"testserver"),
                (b"authorization", f"Bearer {token}".encode()), (b"content-type", content_type.encode()),
                (b"idempotency-key", key.encode())], "client": ("127.0.0.1", 1), "server": ("testserver", 80)}
        await app(store)(scope, receive, send)
        status = next(m["status"] for m in sent if m["type"] == "http.response.start")
        return status, json.loads(b"".join(m.get("body", b"") for m in sent if m["type"] == "http.response.body"))

    return anyio.run(invoke)


def test_http_import_replay_stale_cas_denial_and_input_budgets(tmp_path):
    store = TabularRepository(tmp_path)
    assert post_csv(store, token="valid-token")[0] == 403
    assert post_csv(store, token="foreign-token")[0] == 403
    assert post_csv(store, content_type="application/json")[0] == 415
    assert post_csv(store, base="0")[0] == 400
    assert post_csv(store, body=b"a" * (MAX_IMPORT_BYTES + 1))[0] == 413
    assert post_csv(store, body=b"wrong\n1\n")[0] == 400
    store._max_query_rows = 1
    assert post_csv(store)[0] == 413
    store._max_query_rows = 10_000
    assert len(store.versions) == 1
    status, result = post_csv(store)
    assert status == 201 and result["source_rows"] == result["target_rows"] == 2
    assert post_csv(store)[0] == 200
    assert post_csv(store, key="different-key")[0] == 409
    store.allowed = False
    assert post_csv(store)[0] == 403
    assert len(store.versions) == 2


def test_refresh_rechecks_authorization_before_commit_and_rejects_corruption(tmp_path):
    store = TabularRepository(tmp_path)

    def revoked():
        raise AccessDeniedError()

    with pytest.raises(AccessDeniedError, match="Access denied"):
        reimport(store, authorize=revoked)
    assert len(store.versions) == 1
    with patch.object(store._snapshot_storage, "load", return_value=Dataset.from_records("Orders", [{"amount": Decimal("0.00")}])), \
            pytest.raises(RuntimeMaterializationError, match="integrity verification"):
        reimport(store)
    assert len(store.versions) == 1


@pytest.mark.parametrize("operation", ["orders/reimport", "create"])
def test_http_import_rechecks_token_expiry_after_snapshot_io(tmp_path, monkeypatch, operation):
    store = TabularRepository(tmp_path)
    expiry = FakeVerifier().verify("write-token").expires_at
    clock = [datetime.now(UTC)]

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return clock[0].astimezone(tz) if tz else clock[0].replace(tzinfo=None)

    monkeypatch.setattr("apps.dataviz_service.server.datetime", Clock)
    load = store._snapshot_storage.load

    def expire_during_io(*args, **kwargs):
        data = load(*args, **kwargs)
        clock[0] = expiry + timedelta(seconds=1)
        return data

    with patch.object(store._snapshot_storage, "load", side_effect=expire_during_io):
        assert post_csv(store, operation=operation, schema=NEW_SCHEMA if operation == "create" else None)[0] == 403
    assert len(store.versions) == 1
    assert store.ledger == {}


def test_reimport_does_not_admit_data_larger_than_configured_reference_executor(tmp_path):
    store = TabularRepository(tmp_path)
    store._max_query_rows = 1
    with pytest.raises(ValueError, match="row or time budget"):
        reimport(store)
    assert len(store.versions) == 1


def test_cas_rechecks_head_after_object_io_and_keeps_failed_refresh_unreachable(tmp_path):
    store = TabularRepository(tmp_path)
    load = store._snapshot_storage.load
    original_bindings = copy.deepcopy(store.bindings)

    def competing_author(*args, **kwargs):
        data = load(*args, **kwargs)
        store.versions[-1]["version_number"] = 2
        return data

    with patch.object(store._snapshot_storage, "load", side_effect=competing_author), \
            pytest.raises(IdempotencyConflictError, match="stale"):
        reimport(store)
    assert len(store.versions) == 1
    assert store.bindings == original_bindings
    assert store.ledger == {}


def test_real_store_type_enables_routes_without_optional_test_injection(tmp_path):
    store = TabularRepository(tmp_path)
    application = create_app(store=store, verifier=FakeVerifier(),
        allowed_origins=["https://studio.example.test"], allowed_hosts=["testserver"])
    status, _, state = _request(application, "/api/projects/project-a/tabular-sources",
                                headers={"authorization": "Bearer write-token"})
    assert status == 200 and state["remote_import_modes"] == ["csv_reimport", "csv_create"]

NEW_SCHEMA = [{"name": "amount", "physical_type": "decimal", "nullable": False,
               "precision": 20, "scale": 4}]


def create_source(store, **changes):
    return store.create_tabular_csv("tenant-a", "project-a", **{
        "datasource": "new_orders", "body": b"amount\n2.5000\n3.2500\n", "schema": NEW_SCHEMA,
        "principal_id": "user-a", "base_version": 1, "base_checksum": store.versions[0]["checksum"],
        "idempotency_key": "create-1", "authorize": lambda: None, **changes})


def test_create_source_canonical_entity_snapshot_and_runtime_aggregate(tmp_path):
    from apps.dataviz_service.governance.publication import publication_version_checksum
    from apps.dataviz_service.storage.snapshots import manifest_from_dict
    from core.contracts.query_ast import QuerySpec, SelectItem
    from core.contracts.semantic_ir import Expression, SemanticModel

    store = TabularRepository(tmp_path)
    store._max_query_rows = 10000
    historical = copy.deepcopy(store.versions[0])
    bindings = copy.deepcopy(store.bindings)
    result = create_source(store)
    head = store.versions[-1]
    assert result["source_rows"] == result["target_rows"] == 2
    assert store.versions[0] == historical
    assert head["checksum"] != historical["checksum"]
    assert publication_version_checksum(head["semantic_model"], head["presentation_ir"], head["interaction_ir"]) == head["checksum"]
    entity = SemanticModel.from_dict(head["semantic_model"]).entities[0]
    assert entity.name == "new_orders"
    assert entity.fields[0].source_column == "amount"
    assert entity.fields[0].data_type == "decimal"
    assert head["presentation_ir"] == historical["presentation_ir"]
    assert head["interaction_ir"] == historical["interaction_ir"]
    assert head["credential_scan"] == historical["credential_scan"]
    for (_, source), binding in bindings.items():
        assert store.bindings[(head["id"], source)] == binding
    binding = store.bindings[(head["id"], "new_orders")]
    manifest = manifest_from_dict(store.snapshots[binding["manifest_sha256"]]["manifest"])
    metadata = {**head, "status": "ready", "snapshot_manifest": manifest,
                "dataset_name": "new_orders", "manifest_sha256": binding["manifest_sha256"]}
    query = QuerySpec(from_datasource="new_orders", select=[SelectItem(
        Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="amount", entity="new_orders"),)), alias="total")])
    with patch.object(store, "_snapshot_query_metadata", return_value=metadata):
        actual = store.execute_query("tenant-a", head["id"], query)
    assert actual.rows == ({"total": Decimal("5.7500")},)
    assert create_source(store)["version"].id == head["id"]
    assert len(store.versions) == 2
    with pytest.raises(IdempotencyConflictError):
        create_source(store, body=b"amount\n9.0000\n")


def test_create_rejects_duplicates_bad_schema_stale_base_and_rolls_back(tmp_path):
    store = TabularRepository(tmp_path)
    for changes, error in [({"datasource": "orders"}, IdempotencyConflictError),
                           ({"schema": [{"name": "x", "physical_type": "float64", "nullable": True}]}, ValueError),
                           ({"body": b"wrong\n1\n"}, ValueError),
                           ({"base_version": 9}, IdempotencyConflictError),
                           ({"body": b"amount\n2.55555\n"}, ValueError)]:
        with pytest.raises(error):
            create_source(store, **changes)
    before = copy.deepcopy((store.versions, store.bindings, store.ledger))
    bind = store._bind_prepared_snapshots

    def fail_commit(*args):
        bind(*args)
        raise OSError("synthetic commit failure")

    with patch.object(store, "_bind_prepared_snapshots", side_effect=fail_commit), pytest.raises(OSError):
        create_source(store)
    assert (store.versions, store.bindings, store.ledger) == before
    create_source(store)
    with pytest.raises(IdempotencyConflictError, match="Source already"):
        create_source(store, base_version=2, base_checksum=store.versions[-1]["checksum"], idempotency_key="create-2")


def test_csv_schema_preview_preserves_values_and_rejects_bad_headers():
    from apps.dataviz_service.tabular.csv import validate_schema

    body = b'id,amount,label\n9007199254740993,1234567890123456.1234,""\n'
    preview = preview_csv(body)
    assert preview["row_count"] == 1
    data = read_csv(body, "new", validate_schema(preview["schema"]))
    assert data.rows == ({"id": "9007199254740993", "amount": "1234567890123456.1234", "label": ""},)
    for body in [b"a,a\n1,2\n", b"A,a\n1,2\n", b",b\n1,2\n", b"a\n1,2\n", b"\xff\n1\n"]:
        with pytest.raises(ValueError):
            preview_csv(body)


def test_http_create_preview_authorization_schema_replay_and_expiry(tmp_path):
    store = TabularRepository(tmp_path)
    assert post_csv(store, operation="preview")[0] == 200
    assert post_csv(store, operation="preview", token="valid-token")[0] == 403
    assert post_csv(store, operation="create", schema=NEW_SCHEMA, token="foreign-token")[0] == 403
    assert post_csv(store, operation="create", schema=[])[0] == 400
    assert post_csv(store, operation="create", schema=NEW_SCHEMA)[0] == 201
    assert post_csv(store, operation="create", schema=NEW_SCHEMA)[0] == 200
    assert len(store.versions) == 2
    store.allowed = False
    assert post_csv(store, operation="create", schema=NEW_SCHEMA)[0] == 403


def test_create_on_empty_project_and_existing_entity_conflict(tmp_path):
    from apps.dataviz_service.governance.publication import publication_version_checksum
    from core.contracts.semantic_ir import Entity, SemanticModel

    store = TabularRepository(tmp_path)
    store.bindings.clear()
    store.versions[0].update(dataset_binding_sha256=None, datasets={}, has_legacy_data=False)
    assert store.tabular_source_state("tenant-a", "project-a")["status"] == "ready"
    assert create_source(store)["source_rows"] == 2
    other = TabularRepository(tmp_path / "other")
    model = SemanticModel.from_dict(other.versions[0]["semantic_model"])
    from dataclasses import replace

    other.versions[0]["semantic_model"] = replace(model, entities=[Entity(name="NEW_ORDERS")]).to_dict()
    other.versions[0]["checksum"] = publication_version_checksum(other.versions[0]["semantic_model"],
        other.versions[0]["presentation_ir"], other.versions[0]["interaction_ir"])
    with pytest.raises(IdempotencyConflictError, match="Entity already exists"):
        create_source(other)
    assert len(other.versions) == 1


def test_create_budget_revocation_and_concurrent_head_are_fail_closed(tmp_path):
    store = TabularRepository(tmp_path)
    store._max_query_rows = 1
    with pytest.raises(ValueError, match="row or time budget"):
        create_source(store)
    store._max_query_rows = 10000

    def revoked():
        raise AccessDeniedError()

    with pytest.raises(AccessDeniedError):
        create_source(store, authorize=revoked)
    original = copy.deepcopy(store.bindings)
    load = store._snapshot_storage.load

    def concurrent(*args, **kwargs):
        result = load(*args, **kwargs)
        store.versions[-1]["version_number"] = 2
        return result

    with patch.object(store._snapshot_storage, "load", side_effect=concurrent), pytest.raises(IdempotencyConflictError):
        create_source(store)
    assert store.bindings == original
    assert store.ledger == {}


def test_explicit_csv_schema_rejects_nulls_overflow_and_elapsed_budget(tmp_path):
    store = TabularRepository(tmp_path)
    for body in [b'amount\n""\n', b"amount\n999999999999999999999999999999999999999\n"]:
        with pytest.raises(ValueError):
            create_source(store, body=body)
    with pytest.raises(ValueError):
        create_source(store, body=b"amount,id\n,1\n", schema=[*NEW_SCHEMA,
            {"name": "id", "physical_type": "int64", "nullable": False}])
    with patch("apps.dataviz_service.tabular.csv.monotonic", side_effect=[0, 11]), pytest.raises(ValueError, match="time budget"):
        create_source(store)
    assert len(store.versions) == 1
    assert store.ledger == {}


def test_creation_revalidates_authorization_after_binding_before_commit(tmp_path):
    store = TabularRepository(tmp_path)
    original = copy.deepcopy((store.versions, store.bindings, store.ledger))

    def authorize():
        if store.ledger:
            raise AccessDeniedError("Revoked during binding")

    with pytest.raises(AccessDeniedError, match="Revoked"):
        create_source(store, authorize=authorize)
    assert (store.versions, store.bindings, store.ledger) == original


def test_blank_csv_records_are_preserved_and_validated(tmp_path):
    body = b'label\r\nx\r\n\r\ny\r\n'
    schema = (DatasetPhysicalField("label", "string", True),)
    data = read_csv(body, "labels", schema)
    assert data.rows == ({"label": "x"}, {"label": None}, {"label": "y"})
    assert preview_csv(body)["row_count"] == 3
    store = TabularRepository(tmp_path)
    with pytest.raises(ValueError):
        create_source(store, body=b"amount\n1\n\n3\n")
    assert len(store.versions) == 1
    assert not store.ledger
    pair_schema = (DatasetPhysicalField("a", "string", True), DatasetPhysicalField("b", "string", True))
    pairs = read_csv(b"a,b\n1,2\n\n3,4\n", "pairs", pair_schema)
    assert pairs.rows == ({"a": "1", "b": "2"}, {"a": None, "b": None}, {"a": "3", "b": "4"})
    with pytest.raises(ValueError):
        read_csv(b"a,b\n1,2\n3\n", "ragged", pair_schema)


def test_deeply_nested_schema_returns_client_error_without_mutation(tmp_path):
    store = TabularRepository(tmp_path)
    response = post_csv(store, operation="create", raw_schema="[" * 16000 + "]" * 16000)
    assert response[0] == 400
    assert len(store.versions) == 1
    assert not store.ledger
