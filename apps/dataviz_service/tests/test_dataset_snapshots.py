from __future__ import annotations

import copy
import hashlib
import io
import json
from contextlib import contextmanager
from dataclasses import asdict, replace
from datetime import UTC, date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from unittest.mock import Mock, patch

import pandas as pd
import pytest
from psycopg2.extras import Json

from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.job_worker import ProductionWorker, VersionJobCompletion
from apps.dataviz_service.runtime.errors import QueryInputTooLargeError, RuntimeMaterializationError
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import (
    DatasetSnapshotStorage,
    canonical_frames,
    canonical_json,
    infer_schema,
)
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.authoring.presentation_operations import add_page, update_page
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_VERSION
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.dataset import Dataset
from core.contracts.presentation_ir import PagePresentation
from core.contracts.query_ast import QuerySpec


class CountingBackend(InMemoryObjectBackend):
    def __init__(self):
        super().__init__()
        self.uploads = self.downloads = self.physical_bytes = 0
        self.fail_upload = False

    def put_stream_if_absent(self, key, source, size):
        if self.fail_upload:
            raise OSError("synthetic upload failure")
        self.uploads += 1
        created = super().put_stream_if_absent(key, source, size)
        if created:
            self.physical_bytes += size
        return created

    def download_to(self, key, destination, *, max_bytes):
        self.downloads += 1
        return super().download_to(key, destination, max_bytes=max_bytes)


def storage_at(tmp_path):
    backend = CountingBackend()
    return DatasetSnapshotStorage(backend, staging_directory=tmp_path, batch_rows=2), backend


def native_dataset():
    return Dataset.from_records("native", [
        {"id": 2, "amount": Decimal("123456789.1200"), "day": date(2026, 10, 29),
         "instant": pd.Timestamp("2026-10-29T12:34:56.123456789+02:00"),
         "boolean": True, "text": "ñ", "float": -0.0},
        {"id": 1, "amount": Decimal("0.0001"), "day": None,
         "instant": pd.Timestamp("2026-10-29T12:34:57.000000001+02:00"),
         "boolean": False, "text": None, "float": 1.25},
        {"id": 3, "amount": None, "day": None, "instant": None,
         "boolean": None, "text": "", "float": None}])


def test_parquet_zstd_native_roundtrip_order_schema_dedup_and_corruption(tmp_path):
    import pyarrow.parquet as pq

    storage, backend = storage_at(tmp_path)
    data = native_dataset()
    prepared = storage.prepare("tenant", "orders", data)
    before = backend.physical_bytes
    replay = storage.prepare("tenant", "orders", data)
    assert replay == prepared and backend.physical_bytes == before
    manifest = prepared.manifest
    assert manifest.schema == infer_schema(data)
    assert manifest.schema[1].precision == 13 and manifest.schema[1].scale == 4
    assert manifest.total_rows == 3
    assert manifest.schema[3].time_unit == "ns" and manifest.schema[3].timezone == "UTC"
    file = manifest.files[0]
    assert file.reference == f"tenants/tenant/datasets/blobs/sha256/{file.sha256[:2]}/{file.sha256}.parquet"
    assert prepared.manifest_key == f"tenants/tenant/datasets/manifests/{prepared.manifest_sha256}.json"
    parquet = pq.ParquetFile(io.BytesIO(backend.get(file.reference)))
    assert parquet.metadata.row_group(0).column(0).compression == "ZSTD"
    actual = storage.load("tenant", manifest, dataset_name="native", manifest_sha256=prepared.manifest_sha256)
    assert actual.rows == data.rows and actual.columns == data.columns
    assert actual.rows[0]["amount"].as_tuple() == data.rows[0]["amount"].as_tuple()
    assert actual.rows[0]["instant"].nanosecond == 789
    assert [row["id"] for row in actual.rows] == [2, 1, 3]
    with pytest.raises(ValueError, match="tenant mismatch"):
        storage.load("other", manifest, dataset_name="native", manifest_sha256=prepared.manifest_sha256)
    backend.delete(file.reference)
    backend.put_if_absent(file.reference, b"x" * file.bytes)
    with pytest.raises(ValueError, match="integrity"):
        storage.load("tenant", manifest, dataset_name="native", manifest_sha256=prepared.manifest_sha256)
    assert not list(tmp_path.iterdir())


def test_canonical_digest_independent_of_writer_batches_and_tenant_dedup(tmp_path):
    storage, backend = storage_at(tmp_path)
    data = native_dataset()
    first = storage.prepare("tenant", "orders", data)
    before = backend.physical_bytes
    storage.batch_rows = 1
    second = storage.prepare("tenant", "orders", data)
    assert first.manifest.logical_content_sha256 == second.manifest.logical_content_sha256
    assert first == second
    assert backend.physical_bytes == before
    assert len(backend.list("tenants/tenant/datasets/blobs/")) == 1
    different = storage.prepare("tenant", "orders", replace(data, rows=tuple(reversed(data.rows))))
    assert different.manifest.logical_content_sha256 != first.manifest.logical_content_sha256
    other = storage.prepare("other", "orders", data)
    assert other.manifest.files[0].reference.startswith("tenants/other/")
    assert len(backend.list("tenants/other/datasets/blobs/")) == 1


def test_canonical_frames_match_independent_v1_vector():
    schema = (pg.DatasetPhysicalField("id", "int64", False),
              pg.DatasetPhysicalField("v", "float64", True))
    header = canonical_json([asdict(field) for field in schema])
    rows = [b'["1","0000000000000000"]', b'["-2",null]']
    expected = b"dataviz-dataset-v1\n" + b"".join(
        len(frame).to_bytes(8, "big") + frame for frame in [header, *rows])
    actual = b"".join(canonical_frames(schema, iter([{"id": 1, "v": -0.0}, {"id": -2, "v": None}])))
    assert actual == expected


@pytest.mark.parametrize("value", [object(), b"binary", [1], {"v": 2}, float("nan"),
                                   float("inf"), Decimal("NaN"), 2**63])
def test_snapshot_rejects_unsupported_values_before_upload(tmp_path, value):
    storage, backend = storage_at(tmp_path)
    with pytest.raises((TypeError, ValueError)):
        storage.prepare("tenant", "orders", Dataset.from_records("bad", [{"v": value}]))
    assert backend.uploads == 0


def test_explicit_schema_rejects_rounding_timezone_and_nullability(tmp_path):
    storage, _ = storage_at(tmp_path)
    cases = [
        (pg.DatasetPhysicalField("v", "decimal", False, precision=5, scale=2), Decimal("1.001")),
        (pg.DatasetPhysicalField("v", "timestamp", False, time_unit="us"),
         pd.Timestamp("2026-10-29T00:00:00.000000001")),
        (pg.DatasetPhysicalField("v", "timestamp", False, time_unit="us", timezone="UTC"), datetime(2026, 1, 1)),
        (pg.DatasetPhysicalField("v", "string", False), None),
        (pg.DatasetPhysicalField("v", "int64", False), True),
    ]
    for field, value in cases:
        with pytest.raises(ValueError):
            storage.prepare("tenant", "orders", Dataset.from_records("bad", [{"v": value}]), schema=(field,))


@pytest.mark.parametrize(
    "instant",
    [
        datetime(1, 1, 1, tzinfo=timezone(timedelta(hours=5, minutes=30))),
        datetime(9999, 12, 31, 23, 59, 59, tzinfo=timezone(timedelta(hours=-5))),
    ],
)
def test_snapshot_rejects_timestamps_whose_utc_normalization_leaves_calendar(tmp_path, instant):
    storage, backend = storage_at(tmp_path)
    data = Dataset.from_records(
        "orders", [{"instant": instant}, {"instant": datetime(2026, 10, 29, tzinfo=UTC)}]
    )
    with pytest.raises(ValueError, match="representable calendar"):
        storage.prepare("tenant", "orders", data)
    assert backend.uploads == 0
    boundary = Dataset.from_records(
        "orders",
        [{"instant": instant.replace(tzinfo=UTC)}, {"instant": datetime(2026, 10, 29, tzinfo=UTC)}],
    )
    prepared = storage.prepare("tenant", "orders", boundary)
    loaded = storage.load(
        "tenant", prepared.manifest, dataset_name="orders", manifest_sha256=prepared.manifest_sha256
    )
    assert loaded.rows == boundary.rows


@pytest.mark.parametrize("rows", [[], [{"v": None}], [{"v": pd.NA}, {"v": pd.NaT}]])
def test_empty_and_all_null_snapshots(tmp_path, rows):
    storage, _ = storage_at(tmp_path)
    data = Dataset.from_records("empty", rows, columns=["v"])
    prepared = storage.prepare("tenant", "empty", data)
    actual = storage.load("tenant", prepared.manifest, dataset_name=data.name,
                          manifest_sha256=prepared.manifest_sha256)
    assert actual.rows == tuple({"v": None} for _ in rows)
    assert prepared.manifest.schema == (pg.DatasetPhysicalField("v", "string", True),)


class SnapshotCursor:

    def __init__(self, rows):
        self.rows = copy.deepcopy(rows)
        for row in self.rows:
            row.setdefault("dataset_binding_sha256", None)
            row.setdefault("runtime_revision", "original")
        self.bindings = {}
        self.catalog = {}
        self.ledger = {}
        self.result = None
        self.rowcount = 1
        self.statements = []
        self.fail_after_bind = False
        self.fail_binding = False
        self.proposal = None
        self.live_lease = True
        self.job_completed = False
        self.workspace_grants = {
            ("tenant", "project", "author"): {"author", "revert"},
            ("tenant", "project", "human"): {"author"},
        }

    def execute(self, sql, params):
        self.statements.append(sql)
        normalized = " ".join(sql.split())
        for value in params:
            if isinstance(value, Json):
                value.dumps(value.adapted)
        if normalized == "SELECT pg_advisory_xact_lock(%s)":
            self.result = None
        elif "FROM role_assignments" in normalized and normalized.endswith("AS allowed"):
            grants = self.workspace_grants.get((params["t"], params["r"], params["a"]), set())
            self.result = {"allowed": params["s"] == "project"
                           and bool(grants.intersection(params["permissions"]))}
        elif "FROM jobs" in normalized or normalized.startswith("UPDATE jobs"):
            self.result = {"id": "job"} if self.live_lease else None
            if normalized.startswith("UPDATE jobs") and self.live_lease:
                self.job_completed = True
        elif "SELECT id FROM projects" in normalized:
            self.result = {"id": "project"}
        elif "SELECT request_sha256" in normalized:
            self.result = self.ledger.get(params[-1])
        elif "INSERT INTO authoring_mutations" in normalized:
            if self.fail_after_bind:
                raise RuntimeError("synthetic CAS transaction failure")
            self.ledger[params[2]] = {"request_sha256": params[3], "result_version_id": params[6]}
        elif "INSERT INTO versions" in normalized:
            self.result = {"id": params[2], "project_id": params[1], "version_number": params[3],
                           "checksum": params[4], "is_active": True, "created_at": datetime(2026, 10, 29, tzinfo=UTC)}
            self.rows.append({**self.result, "semantic_model": params[5].adapted,
                "presentation_ir": params[6].adapted, "interaction_ir": params[7].adapted,
                "parent_version_id": params[8], "datasets": params[13].adapted if params[13] else None,
                "runtime_results": params[12].adapted if params[12] else None,
                "render_plan": params[11].adapted, "dataset_binding_sha256": None,
                "credential_scan": params[14].adapted if params[14] else None, "runtime_revision": "inserted"})
        elif "INSERT INTO dataset_snapshots" in normalized:
            self.catalog.setdefault(params[1], params[3].adapted)
        elif "INSERT INTO version_dataset_bindings" in normalized:
            if self.fail_binding:
                raise RuntimeError("synthetic binding commit failure")
            if "SELECT tenant_id" in normalized:
                destination, _, source = params
                for (ver, name), binding in list(self.bindings.items()):
                    if ver == source:
                        self.bindings[destination, name] = binding
            else:
                _, ver, name, digest, dataset_name = params
                self.bindings[ver, name] = (digest, dataset_name)
        elif normalized.startswith("UPDATE versions SET dataset_binding_sha256"):
            self.by_id(params[2])["dataset_binding_sha256"] = params[0]
        elif normalized.startswith("UPDATE versions SET render_plan"):
            target = self.by_id(params[-1])
            target["render_plan"] = params[0].adapted
            target["runtime_results"] = params[1].adapted if params[1] else None
            target["runtime_revision"] += ":updated"
            if params[2] is not None:
                target["datasets"] = params[2].adapted
            if "semantic_model=%s" in normalized:
                target.update(semantic_model=params[3].adapted if params[3] else None,
                    presentation_ir=params[4].adapted if params[4] else None,
                    interaction_ir=params[5].adapted if params[5] else None)
                if params[7] is not None:
                    target["checksum"] = params[7]
        elif "SELECT * FROM agent_proposals" in normalized:
            self.result = copy.deepcopy(self.proposal)
        elif "UPDATE agent_proposals" in normalized:
            self.proposal.update(status="approved", decided_by=params[0], draft_version_id=params[1])
        elif "AS binding_identity" in normalized:
            datasource, _, ver = params
            row = copy.deepcopy(self.by_id(ver))
            binding = self.bindings.get((ver, datasource))
            digest, name = binding if binding else (None, None)
            self.result = {**row, "manifest": self.catalog.get(digest), "manifest_sha256": digest,
                "dataset_name": name, "binding_identity": [[ds, *b] for (v, ds), b in sorted(self.bindings.items()) if v == ver]}
        elif "ORDER BY version_number DESC" in normalized:
            assert "CASE WHEN dataset_binding_sha256 IS NULL" in normalized and "SELECT *" not in normalized
            source = self.rows[-1]
            self.result = {**source, "datasets": source["datasets"] if source["dataset_binding_sha256"] is None else None}
        elif "AND version_number=%s" in normalized:
            source = self.rows[params[-1] - 1]
            self.result = {**source, "datasets": source["datasets"] if source["dataset_binding_sha256"] is None else None}
        elif "AS has_legacy_data" in normalized:
            source = self.by_id(params[-1])
            self.result = {"dataset_binding_sha256": source["dataset_binding_sha256"],
                           "has_legacy_data": bool(source["datasets"])}
        elif "AS selected_page" in normalized:
            page, _, ver = params
            row = self.by_id(ver)
            visuals = (row["render_plan"] or {}).get("visuals", [])
            if page is None and visuals:
                page = visuals[0].get("page") or "Overview"
            names = {spec["name"] for spec in visuals if (spec.get("page") or "Overview") == page}
            results = row["runtime_results"]
            if results is not None:
                results = {} if (row["semantic_model"] or {}).get("rls_intents") else {
                    key: {name: entry for name, entry in value.items() if name in names}
                    if key in {"visuals", "forecast_models"} else value
                    for key, value in results.items()
                }
            self.result = {**row, "runtime_results": results}
        elif "CROSS JOIN LATERAL" in normalized:
            row = copy.deepcopy(self.by_id(params[-1]))
            self.result = {**row, "status": "ready", "dataset": row["datasets"][params[0]]}
        elif "SELECT" in normalized and "FROM versions" in normalized:
            self.result = copy.deepcopy(self.by_id(params[-1]))
        else:
            raise AssertionError(f"Unhandled SQL: {normalized}")

    def by_id(self, identifier):
        return next(row for row in self.rows if row["id"] == identifier)

    def fetchone(self):
        return self.result


def snapshot_store(tmp_path, rows=None):
    storage, backend = storage_at(tmp_path)
    store = object.__new__(pg.PostgresStore)
    store._snapshot_storage = storage
    store._max_query_rows = 10_000
    cursor = SnapshotCursor(rows or [version(1, 12)])
    in_transaction = [False]

    @contextmanager
    def transaction(_):
        assert not in_transaction[0]
        before = copy.deepcopy((cursor.rows, cursor.bindings, cursor.catalog, cursor.ledger,
                                cursor.job_completed))
        in_transaction[0] = True
        try:
            yield cursor
        except Exception:
            cursor.rows, cursor.bindings, cursor.catalog, cursor.ledger, cursor.job_completed = before
            raise
        finally:
            in_transaction[0] = False

    store.transaction = transaction
    original_download = backend.download_to

    def download(*args, **kwargs):
        assert not in_transaction[0], "Object download inside SQL transaction"
        return original_download(*args, **kwargs)

    backend.download_to = download
    return store, cursor, backend


def edit(store, cursor, key="edit", number=None, checksum=None, ops=None):
    head = cursor.rows[-1]
    return store.apply_authoring_operations_to_draft("tenant", "project", principal_id="author",
        idempotency_key=key, base_version=number or head["version_number"],
        base_checksum=checksum or head["checksum"], semantic_ops=[], presentation_ops=ops or [], interaction_ops=[])


def test_twenty_ir_only_versions_zero_dataset_bytes_and_no_hydration(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    store._snapshot_storage.batch_rows = 8192
    cursor.rows[0]["datasets"] = pg._serialize_datasets({"orders": Dataset.from_records("orders", [
        {"id": index, "amount": Decimal(index).scaleb(-2), "day": date(2026, 10, 29)}
        for index in range(10_000)])})
    store.backfill_dataset_snapshots("tenant", "v1")
    before = backend.physical_bytes
    parquet_before = sum(len(v) for k, v in backend._snapshot().items() if k.endswith(".parquet"))
    calls_before = (backend.uploads, backend.downloads)
    with patch.object(pg, "_serialize_datasets", side_effect=AssertionError("Full-row serialization")), \
         patch.object(pg, "_deserialize_datasets", side_effect=AssertionError("Dataset hydration")):
        for index in range(20):
            page = PagePresentation(page_id="page", name=f"Edit {index}")
            op = add_page(page) if index == 0 else update_page(page)
            edit(store, cursor, key=f"edit-{index}", ops=[op])
    parquet_after = sum(len(v) for k, v in backend._snapshot().items() if k.endswith(".parquet"))
    assert len(cursor.rows) == 21 and len(cursor.catalog) == 1
    assert len(cursor.bindings) == 21
    assert len({binding[0] for binding in cursor.bindings.values()}) == 1
    assert backend.physical_bytes == before and parquet_before == parquet_after
    assert (backend.uploads, backend.downloads) == calls_before
    assert all(row["datasets"] is None and row["runtime_results"] is None for row in cursor.rows[1:])
    print(f"MEASUREMENT rows=10000 versions=20 parquet_before={parquet_before} parquet_after={parquet_after} "
          f"all_object_bytes_before={before} all_object_bytes_after={backend.physical_bytes} delta=0")


def test_backfill_preserves_legacy_ids_irs_checksums_evidence_and_query_values(tmp_path):
    rows = [version(1, 12), version(2, 12)]
    data = native_dataset()
    data = replace(data, rows=tuple({**row, "float": 0.0 if row["float"] == 0 else row["float"],
                                    "instant": row["instant"].tz_convert("UTC")
                                    if row["instant"] is not None else None} for row in data.rows))
    for row in rows:
        row["datasets"] = pg._serialize_datasets({"orders": data})
    original = copy.deepcopy(rows)
    store, cursor, _ = snapshot_store(tmp_path, rows)
    first = store.backfill_dataset_snapshots("tenant", "v1")
    second = store.backfill_dataset_snapshots("tenant", "v2")
    assert first == second and len(cursor.catalog) == 1
    for old, new in zip(original, cursor.rows, strict=True):
        assert {key: new[key] for key in old} == old
    actual = store.execute_query("tenant", "v1", QuerySpec(from_datasource="orders"))
    assert actual.rows == data.rows
    from apps.dataviz_service.analysis.service import _scalar as wire_scalar

    assert canonical_json([[wire_scalar(value) for value in row.values()] for row in actual.rows]) == canonical_json(
        [[wire_scalar(value) for value in row.values()] for row in data.rows])
    assert sum(row["amount"] or Decimal(0) for row in actual.rows) == Decimal("123456789.1201")
    assert [row["id"] for row in actual.rows] == [2, 1, 3]


def test_rollback_inherits_target_snapshot_not_head(tmp_path):
    store, cursor, _ = snapshot_store(tmp_path, [version(1, 12), version(2, 999)])
    store.backfill_dataset_snapshots("tenant", "v1")
    store.backfill_dataset_snapshots("tenant", "v2")
    result = store.rollback_authoring_to_draft("tenant", "project", principal_id="author",
        idempotency_key="restore", base_version=2, base_checksum=cursor.rows[-1]["checksum"], target_version=1)
    assert cursor.bindings[result.id, "orders"] == cursor.bindings["v1", "orders"]
    assert cursor.bindings[result.id, "orders"] != cursor.bindings["v2", "orders"]
    assert store.execute_query("tenant", result.id, QuerySpec(from_datasource="orders")).rows == ({"amount": 12},)


def test_upload_failure_cas_failure_retries_leave_no_visible_dangling_binding(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    backend.fail_upload = True
    with pytest.raises(OSError, match="upload failure"):
        store.backfill_dataset_snapshots("tenant", "v1")
    assert not cursor.catalog and not cursor.bindings
    backend.fail_upload = False
    store.backfill_dataset_snapshots("tenant", "v1")
    before = backend.physical_bytes
    checksum = cursor.rows[-1]["checksum"]
    with pytest.raises(IdempotencyConflictError, match="stale"):
        edit(store, cursor, checksum="f" * 64)
    cursor.fail_after_bind = True
    with pytest.raises(RuntimeError, match="CAS transaction failure"):
        edit(store, cursor)
    assert len(cursor.rows) == len(cursor.bindings) == 1
    cursor.fail_after_bind = False
    draft = edit(store, cursor)
    replay = edit(store, cursor, number=1, checksum=checksum)
    assert draft == replay and len(cursor.rows) == len(cursor.bindings) == 2
    assert backend.physical_bytes == before
    assert store.backfill_dataset_snapshots("tenant", "v1") == cursor.rows[0]["dataset_binding_sha256"]


def test_snapshot_admission_before_download_and_binding_tamper_fails_closed(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    cursor.rows[0]["datasets"] = pg._serialize_datasets({"orders": Dataset.from_records("orders", [{"v": 1}, {"v": 2}])})
    store.backfill_dataset_snapshots("tenant", "v1")
    downloads = backend.downloads
    store._max_query_rows = 1
    with pytest.raises(QueryInputTooLargeError):
        store.execute_query("tenant", "v1", QuerySpec(from_datasource="orders"))
    assert backend.downloads == downloads
    cursor.bindings["v1", "orders"] = ("f" * 64, "forged")
    with pytest.raises(RuntimeMaterializationError, match="binding digest"):
        store.execute_query("tenant", "v1", QuerySpec(from_datasource="orders"))
    assert backend.downloads == downloads


def test_unbackfilled_authoring_preserves_legacy_until_backfill(tmp_path):
    store, cursor, _ = snapshot_store(tmp_path)
    original = copy.deepcopy(cursor.rows[0]["datasets"])
    draft = edit(store, cursor)
    assert len(cursor.rows) == 2 and not cursor.bindings
    assert cursor.rows[-1]["datasets"] == original
    store.backfill_dataset_snapshots("tenant", draft.id)
    assert store.execute_query("tenant", draft.id, QuerySpec(from_datasource="orders")).rows == ({"amount": 12},)


def test_backfill_rejects_malformed_legacy_without_publishing_empty_binding(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    cursor.rows[0]["datasets"] = {"orders": "not a dataset"}
    with pytest.raises(RuntimeMaterializationError, match="invalid for snapshot backfill"):
        store.backfill_dataset_snapshots("tenant", "v1")
    assert not backend._snapshot() and not cursor.bindings


def test_backfill_cas_rejects_source_change_during_object_upload(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    prepare = store._snapshot_storage.prepare

    def change_source(*args, **kwargs):
        result = prepare(*args, **kwargs)
        cursor.rows[0]["datasets"] = version(1, 999)["datasets"]
        return result

    with patch.object(store._snapshot_storage, "prepare", side_effect=change_source):
        with pytest.raises(IdempotencyConflictError, match="changed during snapshot backfill"):
            store.backfill_dataset_snapshots("tenant", "v1")
    assert backend.physical_bytes > 0 and not cursor.bindings and not cursor.catalog
    assert cursor.rows[0]["dataset_binding_sha256"] is None
    store.backfill_dataset_snapshots("tenant", "v1")
    assert store.execute_query("tenant", "v1", sum_query()).rows == ({"total": 999},)


def test_manifest_upload_failure_keeps_only_unreachable_blob_then_retry_deduplicates(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    upload = backend.put_stream_if_absent

    def fail_manifest(key, source, size):
        if "/manifests/" in key:
            raise OSError("synthetic manifest upload failure")
        return upload(key, source, size)

    with patch.object(backend, "put_stream_if_absent", side_effect=fail_manifest):
        with pytest.raises(OSError, match="manifest upload failure"):
            store.backfill_dataset_snapshots("tenant", "v1")
    assert len(backend._snapshot()) == 1 and not cursor.catalog and not cursor.bindings
    blob_bytes = backend.physical_bytes
    store.backfill_dataset_snapshots("tenant", "v1")
    assert len(backend._snapshot()) == 3 and len(cursor.bindings) == 1
    assert sum(len(value) for key, value in backend._snapshot().items() if key.endswith(".parquet")) == blob_bytes


def test_snapshot_queries_preserve_rls_and_reject_cross_tenant_principal(tmp_path):
    fixture, _, principal, _ = analysis_fixture()
    row = version(1, 0)
    row["semantic_model"] = fixture.model.to_dict()
    row["checksum"] = pg._publication_ir_payload(row["semantic_model"], row["presentation_ir"], row["interaction_ir"])[1]
    row["datasets"] = pg._serialize_datasets({"orders": fixture.dataset})
    store, _, _ = snapshot_store(tmp_path, [row])
    store.backfill_dataset_snapshots("tenant", "v1")
    assert store.execute_query("tenant", "v1", sum_query(), principal=principal).rows == ({"total": 20},)
    with pytest.raises(pg.SemanticRLSUnavailableError):
        store.execute_query("tenant", "v1", sum_query())
    with pytest.raises(pg.SemanticRLSUnavailableError, match="does not belong"):
        store.execute_query("other", "v1", sum_query(), principal=principal)


@pytest.mark.parametrize("snapshot", [True, False])
def test_query_batch_loads_only_query_inputs_once_per_request(tmp_path: Path, snapshot: bool) -> None:
    store, cursor, _ = snapshot_store(tmp_path)
    if snapshot:
        store.backfill_dataset_snapshots("tenant", "v1")
    queries = [sum_query(), QuerySpec(from_datasource="orders")]
    cursor.statements.clear()
    with (patch.object(pg, "_load_semantic_model_for_analytics", wraps=pg._load_semantic_model_for_analytics) as models,
          patch.object(pg, "_decode_dataset", wraps=pg._decode_dataset) as decode,
          patch.object(store._snapshot_storage, "load", wraps=store._snapshot_storage.load) as load):
        for _ in range(2):
            total, detail = store.execute_query_batch("tenant", "v1", queries)
            assert total.rows == ({"total": 12},)
            assert detail.rows == ({"amount": 12},)
    assert models.call_count == 2
    assert (load.call_count, decode.call_count) == ((2, 0) if snapshot else (0, 2))
    assert not any(key in statement for statement in cursor.statements
                   for key in ("runtime_results", "render_plan", "credential_scan"))
    assert len(cursor.statements) == 6
    assert sum("SELECT v.xmin" in statement for statement in cursor.statements) == 2


def test_snapshot_runtime_recomputes_outside_cas_in_existing_result_format(tmp_path):
    store, cursor, _ = snapshot_store(tmp_path)
    store.backfill_dataset_snapshots("tenant", "v1")
    draft = edit(store, cursor)
    cursor.by_id(draft.id)["render_plan"] = RenderPlan(schema_version=RENDER_VERSION, visuals=[VisualSpec(
        name="sales", kind="card", data_roles={"value": "measure:total"}, query=sum_query())]).to_dict()
    payload = store.get_runtime_payload("tenant", draft.id)
    assert payload["runtime_state"] == "recomputed"
    assert payload["results"] == {"schema_version": "2.0.0", "visuals": {"sales": {"measure:total": 12}}, "forecast_models": {}}
    assert cursor.by_id(draft.id)["runtime_results"] is None


@pytest.mark.parametrize(("snapshot", "rls"), [(True, True), (True, False), (False, True)])
def test_dashboard_get_reuses_queries_and_loads_current_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, snapshot: bool, rls: bool,
) -> None:
    fixture, _, reader, _ = analysis_fixture()
    policies = [replace(policy, roles=["viewer"]) for policy in fixture.model.rls_intents] if rls else []
    model = replace(fixture.model, rls_intents=policies)
    plan = RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name="card", kind="card", data_roles={"value": "measure:total"}, query=sum_query()),
        VisualSpec(name="rows", kind="table", page="Order details", data_roles={"value": "field:amount"},
                   query=QuerySpec(from_datasource="orders")),
        VisualSpec(name="summary", kind="table", data_roles={"value": "measure:total"}, query=sum_query()),
    ])
    row = version(1, 0)
    row.update(semantic_model=model.to_dict(), render_plan=plan.to_dict(), runtime_results=None,
               datasets=pg._serialize_datasets({"orders": fixture.dataset}))
    _, row["checksum"] = pg._publication_ir_payload(row["semantic_model"], row["presentation_ir"], row["interaction_ir"])
    store, _, _ = snapshot_store(tmp_path, [row])
    if snapshot:
        store.backfill_dataset_snapshots("tenant", "v1")
    else:
        store._snapshot_storage = None

    grants = Mock(return_value=({"viewer"}, set()))
    monkeypatch.setattr(store, "authorization_grants", grants)
    execute = Mock(wraps=store.execute_query)
    semantic = Mock(wraps=pg.SemanticModel.from_dict)
    presentation = Mock(wraps=pg.PresentationIR.from_dict)
    interaction = Mock(wraps=pg.InteractionIR.from_dict)
    load = Mock(wraps=pg._load_semantic_model_for_analytics)
    monkeypatch.setattr(store, "execute_query", execute)
    monkeypatch.setattr(pg.SemanticModel, "from_dict", semantic)
    monkeypatch.setattr(pg.PresentationIR, "from_dict", presentation)
    monkeypatch.setattr(pg.InteractionIR, "from_dict", interaction)
    monkeypatch.setattr(pg, "_load_semantic_model_for_analytics", load)

    other = reader.model_copy(update={"id": "other"})
    for principal, amounts, roles in [(reader, [12, 8], {"viewer"}), (other, [900], {"viewer"}), (reader, [], set())]:
        if not rls:
            amounts = [row["amount"] for row in fixture.dataset.rows]
        total = sum(amounts) if amounts else None
        grants.return_value = (roles, set())
        counts = (semantic, presentation, interaction, load, execute, grants)
        for call in counts:
            call.reset_mock()
        payload = store.get_runtime_payload("tenant", "v1", principal=principal)
        expected = {
            "plan": plan.to_dict(),
            "results": {
                "schema_version": "2.0.0",
                "visuals": {"card": {"measure:total": total}, "rows": {"field:amount": amounts},
                            "summary": {"measure:total": [total]}},
                "forecast_models": {},
            },
            "credential_scan": row["credential_scan"],
        }
        if snapshot:
            expected["runtime_state"] = "recomputed"
        assert json.dumps(payload, separators=(",", ":")) == json.dumps(expected, separators=(",", ":"))
        assert tuple(call.call_count for call in counts) == (1, 1, 1, 1, 2, 2 * int(rls))
        if rls:
            grants.assert_called_with("tenant", principal.id, organization_id="tenant",
                                      project_id="project", version_id="v1")
        uncached = pg.materialize_runtime_results(
            plan, model, {}, query_runner=lambda query: store.execute_query("tenant", "v1", query, principal=principal),
        )
        assert json.dumps(payload["results"], separators=(",", ":")) == json.dumps(uncached, separators=(",", ":"))
        tokens = set()
        for selection, page, names in [
            ({"first_page": True}, "Overview", {"card", "summary"}),
            ({"page_id": "Order details"}, "Order details", {"rows"}),
        ]:
            for call in counts:
                call.reset_mock()
            selected = store.get_runtime_payload("tenant", "v1", principal=principal, **selection)
            tokens.add(selected.pop("materialization_token"))
            assert selected == {
                **payload,
                "page_id": page,
                "results": {
                    **payload["results"],
                    "visuals": {name: payload["results"]["visuals"][name] for name in names},
                },
            }
            assert tuple(call.call_count for call in counts) == (1, 1, 1, 1, 1, 2 * int(rls))
        assert len(tokens) == 1

    execute.reset_mock()
    with pytest.raises(pg.ResourceNotFoundError):
        store.get_runtime_payload("tenant", "v1", principal=reader, page_id="unlisted")
    execute.assert_not_called()


@pytest.mark.parametrize(("row_budget", "executions"), [(10_000, 1), (0, 3)])
def test_dashboard_reuse_reexecutes_results_over_the_row_budget(
    monkeypatch: pytest.MonkeyPatch, row_budget: int, executions: int,
) -> None:
    from apps.dataviz_service.runtime import materializer

    fixture, _, _, _ = analysis_fixture()
    model = replace(fixture.model, rls_intents=[])
    plan = RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name=name, kind="table", data_roles={"value": "field:amount"},
                   query=QuerySpec(from_datasource="orders"))
        for name in ("first", "second", "third")
    ])
    datasets = {"orders": fixture.dataset}
    baseline = materializer.materialize_runtime_results(plan, model, datasets)
    execute = Mock(wraps=materializer._execute_visual_query)
    monkeypatch.setattr(materializer, "_execute_visual_query", execute)
    monkeypatch.setattr(materializer, "_REUSED_ROWS_MAX", row_budget)

    reused = materializer.materialize_runtime_results(plan, model, datasets, reuse_query_results=True)

    assert reused == baseline
    assert execute.call_count == executions


def test_dashboard_get_validates_stored_results_once(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    row = version(1, 12)
    row.update(render_plan={"visuals": []}, runtime_results={"visuals": {"sales": {"measure:total": 12}}})
    store, _, _ = snapshot_store(tmp_path, [row])
    calls = [Mock(wraps=model.from_dict) for model in (pg.SemanticModel, pg.PresentationIR, pg.InteractionIR)]
    for model, call in zip((pg.SemanticModel, pg.PresentationIR, pg.InteractionIR), calls, strict=True):
        monkeypatch.setattr(model, "from_dict", call)
    execute = Mock(wraps=store.execute_query)
    monkeypatch.setattr(store, "execute_query", execute)

    assert store.get_runtime_payload("tenant", "v1") == {
        "plan": row["render_plan"], "results": row["runtime_results"], "credential_scan": row["credential_scan"],
    }
    assert [call.call_count for call in calls] == [1, 1, 1]
    execute.assert_not_called()


def test_dashboard_page_slices_stored_visuals_and_forecasts_without_queries(tmp_path: Path) -> None:
    row = version(1, 12)
    plan = RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name="a", kind="line", page="Forecast"),
        VisualSpec(name="b", kind="line", page="Overview"),
    ]).to_dict()
    results = {
        "schema_version": "2.0.0", "visuals": {"a": {}, "b": {}},
        "forecast_models": {"a": {"horizon": 1}, "b": {"horizon": 2}},
    }
    row.update(render_plan=plan, runtime_results=results)
    store, cursor, _ = snapshot_store(tmp_path, [row])
    with patch.object(store, "execute_query") as execute, patch.object(cursor, "fetchone", wraps=cursor.fetchone) as fetch:
        selected = store.get_runtime_payload("tenant", "v1", first_page=True)
        assert selected.pop("materialization_token")
        assert selected == {
            "plan": plan, "page_id": "Forecast", "credential_scan": row["credential_scan"],
            "results": {"schema_version": "2.0.0", "visuals": {"a": {}}, "forecast_models": {"a": {"horizon": 1}}},
        }
        execute.assert_not_called()
        assert fetch.call_count == 1
        assert cursor.result["runtime_results"] == selected["results"]
    assert row["runtime_results"] == results


def test_runtime_pages_share_a_token_that_changes_on_same_version_materialization(tmp_path: Path) -> None:
    row = version(1, 12)
    plan = RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name="a", kind="card", page="Overview"),
        VisualSpec(name="b", kind="card", page="Details"),
    ]).to_dict()
    results = {"schema_version": "2.0.0", "visuals": {"a": {"measure:total": 12}, "b": {"measure:total": 42}}}
    row.update(render_plan=plan, runtime_results=results, parent_version_id=None, created_by=None, published_version=None)
    store, cursor, _ = snapshot_store(tmp_path, [row])
    first = store.get_runtime_payload("tenant", "v1", first_page=True)
    detail = store.get_runtime_payload("tenant", "v1", page_id="Details")
    assert first["materialization_token"] == detail["materialization_token"]
    store.materialize_version("tenant", "v1", render_plan=plan, runtime_results={
        **results, "visuals": {**results["visuals"], "b": {"measure:total": 99}},
    })
    updated = store.get_runtime_payload("tenant", "v1", page_id="Details")
    assert updated["results"]["visuals"] == {"b": {"measure:total": 99}}
    assert updated["materialization_token"] != first["materialization_token"]
    assert "materialization_token" not in store.get_runtime_payload("tenant", "v1")
    cursor.by_id("v1")["render_plan"] = None
    with pytest.raises(pg.ResourceNotFoundError):
        store.get_runtime_payload("tenant", "v1", page_id="Details")


def test_dashboard_get_rejects_changed_ir_with_same_checksum(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    row = version(1, 12)
    row.update(runtime_results=None, render_plan=RenderPlan(schema_version=RENDER_VERSION, visuals=[
        VisualSpec(name="sales", kind="card", data_roles={"value": "measure:total"}, query=sum_query()),
    ]).to_dict())
    store, _, _ = snapshot_store(tmp_path, [row])
    store.backfill_dataset_snapshots("tenant", "v1")
    read = store._snapshot_query_metadata

    def changed_metadata(tenant_id: str, version_id: str, datasource: str) -> dict[str, object]:
        metadata = read(tenant_id, version_id, datasource)
        assert metadata is not None
        return {**metadata, "semantic_model": {**metadata["semantic_model"], "name": "changed"}}

    monkeypatch.setattr(store, "_snapshot_query_metadata", changed_metadata)
    load = Mock(wraps=store._snapshot_storage.load)
    monkeypatch.setattr(store._snapshot_storage, "load", load)
    with pytest.raises(RuntimeMaterializationError, match="version content or dataset binding changed"):
        store.get_runtime_payload("tenant", "v1")
    load.assert_not_called()


def test_agent_approval_inherits_references_without_download_and_replays(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    store.backfill_dataset_snapshots("tenant", "v1")
    head = cursor.rows[0]
    identity = {"candidate_checksum": head["checksum"], "message": "approved IR draft"}
    cursor.proposal = {"project_id": "project", "proposal_type": "authoring", "author": "agent",
        "status": "pending", "base_version": 1, "base_checksum": head["checksum"],
        "head_checksum": head["checksum"], "proposal_sha256": hashlib.sha256(canonical_json(identity)).hexdigest(),
        "proposal_payload": {"identity": identity, "candidate_checksum": head["checksum"],
            "candidate": {"semantic": head["semantic_model"], "presentation": head["presentation_ir"],
                          "interaction": head["interaction_ir"]}}}
    calls = (backend.uploads, backend.downloads, backend.physical_bytes)
    with patch.object(pg, "_deserialize_datasets", side_effect=AssertionError("Dataset hydration")):
        draft = store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="human")
        replay = store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="human")
    assert draft == replay and len(cursor.rows) == 2
    assert cursor.bindings[draft.id, "orders"] == cursor.bindings["v1", "orders"]
    assert (backend.uploads, backend.downloads, backend.physical_bytes) == calls
    assert cursor.by_id(draft.id)["datasets"] is None


def test_new_materialization_snapshot_only_and_failed_binding_transaction_retry(tmp_path):
    staging = version(1, 0)
    semantic, presentation, interaction = (staging[key] for key in (
        "semantic_model", "presentation_ir", "interaction_ir"))
    staging.update(semantic_model=None, presentation_ir=None, interaction_ir=None, datasets={},
        parent_version_id=None, created_by=None, published_version=None)
    store, cursor, backend = snapshot_store(tmp_path, [staging])
    data = Dataset.from_records("orders", [{"amount": 12}, {"amount": 8}])

    def produce():
        store.materialize_version("tenant", "v1", render_plan={"visuals": []}, datasets={"orders": data},
            semantic_model=pg.SemanticModel.from_dict(semantic),
            presentation_ir=pg.PresentationIR.from_dict(presentation),
            interaction_ir=pg.InteractionIR.from_dict(interaction))

    cursor.fail_binding = True
    with pytest.raises(RuntimeError, match="binding commit failure"):
        produce()
    assert not cursor.bindings and not cursor.catalog
    assert cursor.rows[0]["semantic_model"] is None
    orphan_bytes = backend.physical_bytes
    cursor.fail_binding = False
    produce()
    assert backend.physical_bytes == orphan_bytes
    assert cursor.rows[0]["datasets"] == {} and len(cursor.bindings) == 1
    result = store.execute_query("tenant", "v1", sum_query())
    assert result.rows == ({"total": 20},)
    with pytest.raises(IdempotencyConflictError, match="write-once"):
        store.materialize_version("tenant", "v1", render_plan={}, datasets={"orders": Dataset.from_records("orders", [{"amount": 999}])})
    assert store.execute_query("tenant", "v1", sum_query()).rows == ({"total": 20},)


def test_snapshot_byte_budget_fails_before_publication(tmp_path):
    storage, backend = storage_at(tmp_path)
    storage.max_snapshot_bytes = 1
    with pytest.raises(ValueError, match="byte budget"):
        storage.prepare("tenant", "orders", native_dataset())
    assert not backend._snapshot()


def test_manifest_content_tamper_rejected_even_with_valid_parquet(tmp_path):
    storage, _ = storage_at(tmp_path)
    prepared = storage.prepare("tenant", "orders", native_dataset())
    forged = replace(prepared.manifest, logical_content_sha256="f" * 64)
    digest = hashlib.sha256(canonical_json(asdict(forged))).hexdigest()
    with pytest.raises(ValueError, match="logical content"):
        storage.load("tenant", forged, dataset_name="native", manifest_sha256=digest)


def test_manifest_json_is_portable(tmp_path):
    storage, backend = storage_at(tmp_path)
    prepared = storage.prepare("tenant", "orders", native_dataset())
    assert json.loads(backend.get(prepared.manifest_key))["schema"][3]["timezone"] == "UTC"


def worker_materialization():
    source = version(1, 12)
    return {"render_plan": {"visuals": []},
            "datasets": {"orders": Dataset.from_records("orders", [{"amount": 12}])},
            "semantic_model": pg.SemanticModel.from_dict(source["semantic_model"]),
            "presentation_ir": pg.PresentationIR.from_dict(source["presentation_ir"]),
            "interaction_ir": pg.InteractionIR.from_dict(source["interaction_ir"])}


def complete_worker(store, materialization):
    return store.complete_version_job("tenant", "job", "lease", project_id="project",
                                      version_id="v1", result={"ok": True}, materialization=materialization)


@pytest.mark.parametrize("snapshots", [True, False])
def test_worker_completion_directly_authorable_and_legacy_bytes_unchanged(tmp_path, snapshots):
    staging = version(1, 0)
    staging.update(semantic_model=None, presentation_ir=None, interaction_ir=None, datasets={},
                   parent_version_id=None, created_by=None, published_version=None)
    store, cursor, backend = snapshot_store(tmp_path, [staging])
    if not snapshots:
        store._snapshot_storage = None
    payload = worker_materialization()
    job = Mock(id="job", tenant_id="tenant", project_id="project", version_id="v1")
    worker_store = Mock()
    worker_store.claim_job.return_value = (job, "lease")
    worker_store.get_job_input.return_value = {}
    worker_store.get_job_checkpoint.return_value = None
    worker_store.complete_version_job.side_effect = store.complete_version_job
    worker = ProductionWorker(worker_store, lambda job, inputs, checkpoint: VersionJobCompletion({"ok": True}, payload))
    if snapshots:
        with patch.object(pg, "_serialize_datasets", side_effect=AssertionError("Full-row serialization")):
            assert worker.run_once("tenant") is job
    else:
        assert worker.run_once("tenant") is job
    worker_store.fail_job.assert_not_called()
    worker_store.complete_version_job.assert_called_once()
    assert cursor.job_completed
    if snapshots:
        assert cursor.rows[0]["datasets"] == {}
        assert cursor.rows[0]["dataset_binding_sha256"] is not None
        assert store.execute_query("tenant", "v1", sum_query()).rows == ({"total": 12},)
        draft = edit(store, cursor)
        assert cursor.bindings[draft.id, "orders"] == cursor.bindings["v1", "orders"]
        assert backend.physical_bytes > 0
    else:
        expected = {"orders": {"name": "orders", "columns": ["amount"], "rows": [{"amount": 12}]}}
        assert Json(cursor.rows[0]["datasets"]).dumps(cursor.rows[0]["datasets"]) == Json(expected).dumps(expected)
        assert not cursor.bindings and not backend._snapshot()


@pytest.mark.parametrize("field", ["decimal", "timestamp", "both"])
def test_backfill_gates_non_wire_equal_scalars_without_binding(tmp_path, field):
    from apps.dataviz_service.analysis.service import _scalar as wire_scalar

    records = [{"amount": Decimal("1.0"), "instant": datetime(2026, 1, 1, tzinfo=timezone(timedelta(hours=2)))},
               {"amount": Decimal("2.00"), "instant": datetime(2026, 1, 2, tzinfo=timezone(timedelta(hours=2)))}]
    columns = {"decimal": ["amount"], "timestamp": ["instant"], "both": ["amount", "instant"]}[field]
    data = Dataset.from_records("orders", [{key: row[key] for key in columns} for row in records])
    store, cursor, _ = snapshot_store(tmp_path)
    cursor.rows[0]["datasets"] = pg._serialize_datasets({"orders": data})
    original = copy.deepcopy(cursor.rows[0])
    before = canonical_json([[wire_scalar(value) for value in row.values()] for row in data.rows])
    with pytest.raises(RuntimeMaterializationError, match="wire.*equality"):
        store.backfill_dataset_snapshots("tenant", "v1")
    assert cursor.rows[0] == original and not cursor.bindings and not cursor.catalog
    assert store._snapshot_query_metadata("tenant", "v1", "orders") is None
    legacy = pg._deserialize_datasets(cursor.rows[0]["datasets"])["orders"]
    assert canonical_json([[wire_scalar(value) for value in row.values()] for row in legacy.rows]) == before
    result = store.execute_query("tenant", "v1", QuerySpec(from_datasource="orders"))
    assert canonical_json([[wire_scalar(value) for value in row.values()] for row in result.rows]) == before


def test_worker_snapshot_completion_rechecks_lease_after_upload_and_retries(tmp_path):
    store, cursor, backend = snapshot_store(tmp_path)
    cursor.rows[0].update(parent_version_id=None, created_by=None, published_version=None)
    cursor.live_lease = False
    assert not complete_worker(store, {})
    assert not backend._snapshot()
    cursor.live_lease = True
    prepare = store._snapshot_storage.prepare

    def lose_lease(*args, **kwargs):
        result = prepare(*args, **kwargs)
        cursor.live_lease = False
        return result

    payload = {"render_plan": {}, "datasets": worker_materialization()["datasets"]}
    with patch.object(store._snapshot_storage, "prepare", side_effect=lose_lease):
        assert not complete_worker(store, payload)
    assert not cursor.job_completed and not cursor.bindings and not cursor.catalog
    cursor.live_lease = True
    cursor.fail_binding = True
    with pytest.raises(RuntimeError, match="binding commit failure"):
        complete_worker(store, payload)
    assert not cursor.job_completed and not cursor.bindings and not cursor.catalog
    cursor.fail_binding = False
    before = backend.physical_bytes
    assert complete_worker(store, payload)
    assert cursor.job_completed and len(cursor.bindings) == 1
    assert backend.physical_bytes == before


def test_logical_reuse_across_storage_instances_and_datasource_names(tmp_path):
    storage, backend = storage_at(tmp_path)
    data = Dataset.from_records("orders", [{"amount": 12}, {"amount": 8}])
    first = storage.prepare("tenant", "orders", data)
    another = DatasetSnapshotStorage(backend, staging_directory=tmp_path, batch_rows=1)
    second = another.prepare("tenant", "renamed", data)
    assert first.manifest.files == second.manifest.files
    assert second.manifest.datasource == "renamed"
    assert len(backend.list("tenants/tenant/datasets/blobs/")) == 1
    assert another.load("tenant", second.manifest, dataset_name=data.name,
                        manifest_sha256=second.manifest_sha256).rows == data.rows
