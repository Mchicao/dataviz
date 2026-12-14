
from __future__ import annotations

import copy
import hashlib
import json
import os
import time
import uuid
from dataclasses import dataclass
from datetime import UTC, date, datetime
from pathlib import Path

import psycopg2
import pytest
from psycopg2.extras import Json

from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, canonical_json
from apps.dataviz_service.tests.test_analysis_service import sum_query
from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.authoring.presentation_operations import add_page, update_page
from core.contracts.dataset import Dataset
from core.contracts.presentation_ir import PagePresentation
from core.contracts.query_ast import Predicate, QuerySpec, SortKey
from core.contracts.semantic_ir import DataType, Expression

DSN = os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL")
EVIDENCE = Path(".cache/test_runs/restore_drill") / uuid.uuid4().hex
IR_KEYS = ("semantic_model", "presentation_ir", "interaction_ir")


class MeteredBackend(InMemoryObjectBackend):

    def __init__(self) -> None:
        super().__init__()
        self.read_bytes = 0
        self.written_bytes = 0

    def get(self, key: str) -> bytes:
        body = super().get(key)
        self.read_bytes += len(body)
        return body

    def put_if_absent(self, key: str, data: bytes) -> bool:
        created = super().put_if_absent(key, data)
        if created:
            self.written_bytes += len(data)
        return created


@dataclass
class Drill:
    store: pg.PostgresStore
    tenant: str
    backend: MeteredBackend
    cursor: object | None = None

    def rows(self) -> list[dict]:
        if self.cursor is not None:
            return copy.deepcopy(self.cursor.rows)
        with self.store.transaction(self.tenant) as cursor:
            cursor.execute("SELECT * FROM versions WHERE tenant_id=%s AND project_id='project' ORDER BY version_number", (self.tenant,))
            return [dict(row) for row in cursor.fetchall()]

    def bindings(self, identifier: str) -> list[list[str]]:
        if self.cursor is not None:
            return [[name, *binding] for (ver, name), binding in sorted(self.cursor.bindings.items()) if ver == identifier]
        with self.store.transaction(self.tenant) as cursor:
            cursor.execute("""SELECT datasource,manifest_sha256,dataset_name FROM version_dataset_bindings
                WHERE tenant_id=%s AND version_id=%s ORDER BY datasource COLLATE "C"
                """, (self.tenant, identifier))
            return [[row["datasource"], row["manifest_sha256"], row["dataset_name"]] for row in cursor.fetchall()]

    def seed(self, number: int, amount: int) -> dict:
        row = version(number, amount)
        row["parent_version_id"] = self.rows()[-1]["id"] if number > 1 else None
        row["datasets"] = pg._serialize_datasets(datasets(amount))
        row["dataset_binding_sha256"] = None
        if self.cursor is not None:
            self.cursor.rows.append({**copy.deepcopy(row), "runtime_revision": "seeded"})
        else:
            with self.store.transaction(self.tenant) as cursor:
                cursor.execute("""INSERT INTO versions(tenant_id,project_id,id,version_number,checksum,
                    semantic_model,presentation_ir,interaction_ir,datasets,credential_scan,parent_version_id)
                    VALUES (%s,'project',%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                    (self.tenant, row["id"], number, row["checksum"],
                     *(Json(row[key]) for key in IR_KEYS), Json(row["datasets"]),
                     Json(row["credential_scan"]), row["parent_version_id"]))
        return row


def datasets(amount: int) -> dict[str, Dataset]:
    return {
        "orders": Dataset.from_records("orders", [
            {"id": 2, "amount": amount, "day": date(2026, 10, 29), "label": "ñ"},
            {"id": 1, "amount": -3, "day": None, "label": None},
            {"id": 3, "amount": 7, "day": date(2026, 10, 30), "label": ""},
        ]),
        "regions": Dataset.from_records("regions", [{"region": "north", "amount": amount * 2}]),
    }


def normalized(data: Dataset) -> bytes:
    return canonical_json(pg._serialize_datasets({"result": Dataset.from_records(
        "result", data.rows, columns=data.columns)}))


def ir_hashes(row: dict) -> list[str]:
    return [hashlib.sha256(canonical_json(row[key])).hexdigest() for key in IR_KEYS]


@pytest.fixture(params=["memory", pytest.param("postgres", marks=pytest.mark.skipif(
    not DSN, reason="isolated priority134 PostgreSQL not enabled"))])
def drill(request, tmp_path):
    backend = MeteredBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    if request.param == "memory":
        store, cursor, _ = snapshot_store(tmp_path)
        cursor.rows.clear()
        cursor.workspace_grants[("tenant", "project", "drill-author")] = {"author", "revert"}
        store._snapshot_storage = storage
        yield Drill(store, "tenant", backend, cursor)
        return
    parsed = psycopg2.extensions.parse_dsn(DSN)
    assert parsed.get("host") == "127.0.0.1" and parsed.get("port") == "54439"
    assert parsed.get("dbname") == "dataviz_oi_test"
    tenant = f"restore_drill_{uuid.uuid4().hex}"
    store = pg.PostgresStore(DSN, snapshot_storage=storage)
    try:
        with store.transaction(tenant) as cursor:
            cursor.execute("SELECT current_database() AS name,version() AS server")
            identity = cursor.fetchone()
            assert identity["name"] == "dataviz_oi_test"
            assert identity["server"].startswith("PostgreSQL 17.")
            cursor.execute("SELECT max(version) AS migration FROM schema_migrations")
            assert cursor.fetchone()["migration"] >= 19
            cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Synthetic restore drill')", (tenant,))
            cursor.execute("INSERT INTO projects(tenant_id,id,name) VALUES (%s,'project','Synthetic restore drill')", (tenant,))
            cursor.execute(
                "INSERT INTO permission_assignments (tenant_id, principal_id, scope, resource_id, permission)"
                " VALUES (%s, 'drill-author', 'project', 'project', 'author'),"
                "        (%s, 'drill-author', 'project', 'project', 'revert')",
                (tenant, tenant),
            )
        yield Drill(store, tenant, backend)
    finally:
        store.close()


def inventory(drill: Drill) -> dict:
    objects = drill.backend._snapshot()
    reachable = set()
    anomalies = []
    bound_digests = set()
    for row in drill.rows():
        bindings = drill.bindings(row["id"])
        digest = row.get("dataset_binding_sha256")
        if digest is not None and hashlib.sha256(canonical_json(bindings)).hexdigest() != digest:
            anomalies.append(f"binding digest mismatch: {row['id']}")
        if bindings and digest is None:
            anomalies.append(f"bindings without digest: {row['id']}")
        for datasource, manifest_digest, _ in bindings:
            bound_digests.add(manifest_digest)
            metadata = drill.store._snapshot_query_metadata(drill.tenant, row["id"], datasource)
            manifest = metadata["snapshot_manifest"]
            manifest_body = next((body for key, body in objects.items() if key.endswith(f"/manifests/{manifest_digest}.json")), None)
            if manifest_body is None or hashlib.sha256(manifest_body).hexdigest() != manifest_digest:
                anomalies.append(f"missing/corrupt manifest: {manifest_digest}")
            for key, body in objects.items():
                if key.endswith(f"/manifests/{manifest_digest}.json"):
                    reachable.add(key)
                if "/logical/" in key and json.loads(body) == json.loads(manifest_body):
                    reachable.add(key)
            for file in manifest.files:
                reachable.add(file.reference)
                body = objects.get(file.reference, b"")
                if len(body) != file.bytes or hashlib.sha256(body).hexdigest() != file.sha256:
                    anomalies.append(f"missing/corrupt parquet: {file.reference}")
    orphaned = sorted(set(objects) - reachable)
    if orphaned:
        anomalies.append(f"orphaned objects: {orphaned}")
    if drill.cursor is None:
        with drill.store.transaction(drill.tenant) as cursor:
            cursor.execute("SELECT manifest_sha256 FROM dataset_snapshots WHERE tenant_id=%s", (drill.tenant,))
            catalog = {row["manifest_sha256"] for row in cursor.fetchall()}
    else:
        catalog = set(drill.cursor.catalog)
    if catalog != bound_digests:
        anomalies.append(f"catalog reachability mismatch: {sorted(catalog ^ bound_digests)}")
    return {"objects": len(objects), "physical_bytes": sum(map(len, objects.values())),
            "snapshots": len(catalog), "anomalies": anomalies}


def test_historical_restore_drill(drill: Drill, request) -> None:
    mode = request.node.callspec.params["drill"]
    report = {"mode": mode, "tenant": drill.tenant, "observed_at": datetime.now(UTC).isoformat(),
              "scope": "append-only logical head recovery; retained in-memory objects; not backup/PITR",
              "byte_scope": "actual object backend reads/writes; normalized payload sizes; excludes PG wire/WAL",
              "restores": [], "anomalies": []}
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    try:
        legacy = drill.seed(1, 12)
        backfilled = drill.seed(2, 120)
        before_backfill = drill.rows()
        drill.store.backfill_dataset_snapshots(drill.tenant, backfilled["id"])
        after_backfill = drill.rows()
        for before, after in zip(before_backfill, after_backfill, strict=True):
            assert before["id"] == after["id"] and ir_hashes(before) == ir_hashes(after)
            assert before["checksum"] == after["checksum"]
            assert before["datasets"] == after["datasets"]
        drafts = []
        for index, operation in enumerate((add_page, update_page), start=3):
            head = drill.rows()[-1]
            draft = drill.store.apply_authoring_operations_to_draft(
                drill.tenant, "project", principal_id="drill-author", idempotency_key=f"edit-{index}",
                base_version=head["version_number"], base_checksum=head["checksum"], semantic_ops=[],
                presentation_ops=[operation(PagePresentation(page_id="drill-page", name=f"Historical page {index}"))], interaction_ops=[])
            drafts.append(draft)
            row = drill.rows()[-1]
            assert row["datasets"] is None and row["dataset_binding_sha256"] is not None

        field = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
        query_corpus = [QuerySpec(from_datasource="orders"), sum_query(),
                        QuerySpec(from_datasource="orders", filters=[Predicate("gt", field, [0])], sort_by=[SortKey(field, "desc")], limit=2),
                        QuerySpec(from_datasource="regions")]
        samples = [legacy["id"], drafts[0].id, legacy["id"], backfilled["id"], drafts[1].id]
        originals = {row["id"]: row for row in drill.rows()}
        expected = {}
        for identifier, row in originals.items():
            amount = 12 if identifier == legacy["id"] else 120
            results = [drill.store.execute_query(drill.tenant, identifier, query) for query in query_corpus]
            assert normalized(results[0]) == normalized(datasets(amount)["orders"])
            assert normalized(results[3]) == normalized(datasets(amount)["regions"])
            assert results[1].rows == ({"total": amount + 4},)
            assert [item["amount"] for item in results[2].rows] == [amount, 7]
            expected[identifier] = [normalized(result) for result in results]

        drift = drill.seed(5, 9999)
        assert normalized(drill.store.execute_query(drill.tenant, drift["id"], query_corpus[0])) != expected[legacy["id"]][0]
        initial_objects = drill.backend._snapshot()
        for index, identifier in enumerate(samples):
            rows_before = drill.rows()
            head, target = rows_before[-1], originals[identifier]
            report["active_restore"] = {"target": target["version_number"], "base": head["version_number"]}
            key = f"restore-{index}"
            kwargs = dict(principal_id="drill-author", idempotency_key=key,
                          base_version=head["version_number"], base_checksum=head["checksum"],
                          target_version=target["version_number"])
            read_before, written_before = drill.backend.read_bytes, drill.backend.written_bytes
            started = time.perf_counter()
            restored = drill.store.rollback_authoring_to_draft(drill.tenant, "project", **kwargs)
            rollback_seconds = time.perf_counter() - started
            rollback_read_bytes = drill.backend.read_bytes - read_before
            rollback_written_bytes = drill.backend.written_bytes - written_before
            row = drill.rows()[-1]
            assert row["parent_version_id"] == head["id"]
            assert row["version_number"] == head["version_number"] + 1
            assert ir_hashes(row) == ir_hashes(target)
            assert row["checksum"] == target["checksum"] == restored.checksum
            assert pg._publication_ir_payload(*(row[key] for key in IR_KEYS))[1] == restored.checksum
            assert row["credential_scan"] == target["credential_scan"]
            assert row["dataset_binding_sha256"] == target.get("dataset_binding_sha256")
            assert drill.bindings(restored.id) == drill.bindings(identifier)
            if target.get("dataset_binding_sha256") is None:
                assert row["datasets"] == target["datasets"]
            else:
                assert row["datasets"] is None
            results = [normalized(drill.store.execute_query(drill.tenant, restored.id, query)) for query in query_corpus]
            assert results == expected[identifier]
            verified_seconds = time.perf_counter() - started
            verified_read_bytes = drill.backend.read_bytes - read_before
            assert drill.store.rollback_authoring_to_draft(drill.tenant, "project", **kwargs).id == restored.id
            rows_after = drill.rows()
            assert rows_after[:-1] == rows_before
            assert len(rows_after) == len(rows_before) + 1
            assert all(current["parent_version_id"] == parent["id"] for parent, current in zip(rows_after, rows_after[1:]))
            if drill.cursor is None:
                assert row["created_by"] == "drill-author" and row["message"] == f"Rollback to version {target['version_number']}"
                with drill.store.transaction(drill.tenant) as cursor:
                    cursor.execute("SELECT * FROM authoring_mutations WHERE tenant_id=%s AND project_id='project' AND idempotency_key=%s", (drill.tenant, key))
                    ledger = cursor.fetchone()
                    assert ledger["base_version"] == head["version_number"] and ledger["base_checksum"] == head["checksum"]
                    assert ledger["created_by"] == "drill-author"
            else:
                ledger = drill.cursor.ledger[key]
            assert ledger["result_version_id"] == restored.id and len(ledger["request_sha256"]) == 64
            audit = inventory(drill)
            report["anomalies"].extend(audit["anomalies"])
            measurement = {"target": target["version_number"], "restored": restored.version_number,
                           "era": "legacy" if target.get("dataset_binding_sha256") is None else "backfilled" if target["datasets"] is not None else "binding-only",
                           "rollback_seconds": rollback_seconds, "restore_and_query_seconds": verified_seconds,
                           "rollback_object_read_bytes": rollback_read_bytes,
                           "rollback_object_written_bytes": rollback_written_bytes,
                           "restore_and_query_object_read_bytes": verified_read_bytes,
                           "normalized_dataset_bytes": len(results[0]) + len(results[3]),
                           "normalized_query_result_bytes": sum(map(len, results)),
                           "ir_sha256": ir_hashes(row), "binding_sha256": row["dataset_binding_sha256"], **audit}
            report["restores"].append(measurement)
            print("RESTORE_DRILL " + json.dumps({"mode": mode, **measurement}, sort_keys=True))
            assert drill.backend._snapshot() == initial_objects
            assert not audit["anomalies"]
        report["status"] = "passed"
        report.pop("active_restore", None)
    except Exception as exc:
        report["status"] = "failed"
        report["failure"] = f"{type(exc).__name__}: {exc}"
        raise
    finally:
        path = EVIDENCE / f"{mode}.json"
        path.write_text(json.dumps(report, indent=2), encoding="utf-8")
        print(f"RESTORE_DRILL_REPORT {path.as_posix()}")
