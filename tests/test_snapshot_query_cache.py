from __future__ import annotations

import hashlib
import io
import multiprocessing
import os
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from dataclasses import asdict, replace
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal
from threading import Barrier
from unittest.mock import Mock

import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from apps.dataviz_service.contracts import ResourceNotFoundError
from apps.dataviz_service.runtime.duckdb_executor import DuckDBLimits, DuckDBQueryExecutor
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import (
    DatasetSnapshotStorage,
    PreparedSnapshot,
    canonical_frames,
    canonical_json,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression


def load(storage: DatasetSnapshotStorage, item: PreparedSnapshot, name: str = "facts") -> Dataset:
    return storage.load(
        item.manifest.tenant_id, item.manifest, dataset_name=name,
        manifest_sha256=item.manifest_sha256, cache_files=True,
    )


def prepare(storage: DatasetSnapshotStorage, value: int, tenant: str = "alpha") -> PreparedSnapshot:
    return storage.prepare(tenant, "facts", Dataset.from_records("facts", [{"x": value}]))


def count_reads(backend, monkeypatch):
    reads = Mock(wraps=backend.download_to)
    monkeypatch.setattr(backend, "download_to", reads)
    return reads


def query_snapshot(executor, storage, item):
    result = executor.execute_snapshot(
        tenant_id=item.manifest.tenant_id, version_id="v", model=None, principal=None,
        rls_roles=frozenset(), query=QuerySpec("facts", select=[SelectItem(Expression(
            kind="field_ref", name="x"))]), storage=storage, manifest=item.manifest,
        dataset_name="facts", manifest_sha256=item.manifest_sha256,
    )
    return result.rows[0]["x"]


def test_verified_disk_survives_session_and_storage_recreation(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    item = prepare(DatasetSnapshotStorage(backend, staging_directory=tmp_path), 42)
    reads = count_reads(backend, monkeypatch)
    for _ in range(2):
        storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_cache_bytes=0)
        with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
            assert query_snapshot(executor, storage, item) == 42
    assert reads.call_count == 1


def test_reopened_disk_cache_verifies_content_once_even_with_matching_marker(tmp_path, monkeypatch):
    from apps.dataviz_service.storage import snapshots

    backend = InMemoryObjectBackend()
    writer = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item, other = prepare(writer, 42), prepare(writer, 43)
    stage = writer.stage_query_files

    def stage_wrong_bytes(*args, **kwargs):
        paths = stage(*args, **kwargs)
        wrong = backend.get(other.manifest.files[0].reference)
        assert len(wrong) == paths[0].stat().st_size
        paths[0].write_bytes(wrong)
        return paths

    monkeypatch.setattr(writer, "stage_query_files", stage_wrong_bytes)
    with writer.query_files(item.manifest, tmp_path, manifest_sha256=item.manifest_sha256,
                            deadline=time.monotonic() + 15) as staged:
        assert pq.read_table(staged.paths[0]).to_pylist() == [{"x": 43}]
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        reader = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
        assert query_snapshot(executor, reader, item) == 42
        monkeypatch.setattr(snapshots, "_hash_file", lambda *a: pytest.fail("warm rehash"))
        assert query_snapshot(executor, reader, item) == 42


def test_linked_generation_is_never_overwritten(tmp_path):
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path)
    storage.evict_tenant("alpha")
    generation, = tmp_path.rglob("*.generation")
    linked = tmp_path / "other"
    linked.hardlink_to(generation)
    original = linked.read_bytes()
    with pytest.raises(ValueError):
        storage.evict_tenant("alpha")
    assert linked.read_bytes() == original


def test_staging_link_cannot_redirect_the_private_cache(tmp_path):
    outside = tmp_path / "outside"
    outside.mkdir()
    staging = tmp_path / "staging"
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(str(outside), str(staging))
    else:
        staging.symlink_to(outside, target_is_directory=True)
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=staging)
    with pytest.raises(ValueError, match="directory"):
        storage.evict_tenant("alpha")
    assert not list(outside.iterdir())


@pytest.mark.parametrize("damage", ["same_size", "restored_time", "marker", "truncate"])
def test_disk_damage_never_reaches_a_warm_query(tmp_path, monkeypatch, damage):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = prepare(storage, 42)
    reads = count_reads(backend, monkeypatch)
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        assert query_snapshot(executor, storage, item) == 42
        path, = tmp_path.rglob("*.parquet")
        if damage == "marker":
            (path.parent / "verified").write_bytes(b"forged")
        else:
            info = path.stat()
            path.write_bytes(bytes(1 if damage == "truncate" else info.st_size))
            if damage == "restored_time":
                os.utime(path, ns=(info.st_atime_ns, info.st_mtime_ns))
        assert query_snapshot(executor, storage, item) == 42
        assert reads.call_count == 2
        path.write_bytes(b"bad")
        reference = item.manifest.files[0].reference
        backend.delete(reference)
        backend.put_if_absent(reference, b"bad")
        with pytest.raises(RuntimeMaterializationError, match="integrity"):
            query_snapshot(executor, storage, item)
        assert not list(tmp_path.rglob("*.parquet"))


def test_disk_lru_is_independent_of_session_retention(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    writer = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    items = [prepare(writer, i) for i in range(3)]
    limit = 2 * max(item.manifest.files[0].bytes for item in items)
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path,
                                     max_cache_bytes=0, max_disk_cache_bytes=limit)
    reads = count_reads(backend, monkeypatch)
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        for i in (0, 1, 0, 2, 0, 1):
            assert query_snapshot(executor, storage, items[i]) == i
            assert sum(p.stat().st_size for p in tmp_path.rglob("*.parquet")) <= limit
    assert [call.args[0] for call in reads.call_args_list] == [
        items[i].manifest.files[0].reference for i in (0, 1, 2, 1)]


def test_in_use_files_survive_budget_pressure_and_are_removed_after_revocation(tmp_path):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_disk_cache_entries=1)
    other = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_disk_cache_entries=1)
    first, second = prepare(storage, 1), prepare(storage, 2, "beta")
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        assert query_snapshot(executor, storage, first) == 1
        with storage.query_files(first.manifest, tmp_path, manifest_sha256=first.manifest_sha256,
                                 deadline=time.monotonic() + 15) as snapshot:
            assert query_snapshot(executor, other, second) == 2
            other.evict_tenant("alpha")
            assert snapshot.paths[0].read_bytes() == backend.get(first.manifest.files[0].reference)
        assert not list(tmp_path.rglob("*.parquet"))


def test_idle_connections_follow_memory_budget_not_dashboard_count(tmp_path, monkeypatch):
    import duckdb

    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_cache_bytes=0)
    items = [prepare(storage, i) for i in range(3)]
    opens = Mock(wraps=duckdb.connect)
    monkeypatch.setattr(duckdb, "connect", opens)
    reads = count_reads(backend, monkeypatch)
    for budget, expected in ((512 * 1024**2, 3), (1, 6)):
        opens.reset_mock()
        limits = DuckDBLimits(session_cache_bytes=budget, threads=1)
        with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck", limits=limits)) as executor:
            for _ in range(2):
                assert [query_snapshot(executor, storage, item) for item in items] == list(range(3))
        assert opens.call_count == expected
    assert reads.call_count == len(items)


def test_disk_gc_is_tenant_scoped_even_on_case_insensitive_filesystems(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    collector = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    first, other = (prepare(storage, 5, tenant) for tenant in ("alpha", "Alpha"))
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        for item in (first, other):
            assert query_snapshot(executor, storage, item) == 5
        assert len(list(tmp_path.rglob("*.parquet"))) == 2
        fence = collector.begin_collection("alpha")
        try:
            collector.collect_unreachable("alpha", set(), as_of=datetime.now(UTC),
                                          grace=timedelta(), fence=fence)
        finally:
            collector.finish_collection("alpha", fence)
        assert len(list(tmp_path.rglob("*.parquet"))) == 1
        reads = count_reads(backend, monkeypatch)
        assert query_snapshot(executor, storage, other) == 5
        assert reads.call_count == 0
        with pytest.raises(ResourceNotFoundError):
            query_snapshot(executor, storage, first)


def test_gc_invalidates_refills_between_eviction_and_deletion(tmp_path):
    backend = InMemoryObjectBackend()
    collector = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    reader = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = prepare(collector, 5)
    with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
        def refill():
            assert query_snapshot(executor, reader, item) == 5
            assert load(reader, item).rows == ({"x": 5},)

        fence = collector.begin_collection("alpha")
        try:
            collector.collect_unreachable("alpha", set(), as_of=datetime.now(UTC),
                                          grace=timedelta(), fence=fence, before_delete=refill)
        finally:
            collector.finish_collection("alpha", fence)
        with pytest.raises(ResourceNotFoundError):
            query_snapshot(executor, reader, item)
        with pytest.raises(ResourceNotFoundError):
            load(reader, item)


def test_writer_coalesces_small_batches_within_row_and_byte_targets(tmp_path):
    data = Dataset.from_records("facts", [{"x": i} for i in range(13)])
    for row_limit, byte_limit, expected in ((6, 1024, [6, 6, 1]), (12, 32, [4, 4, 4, 1])):
        backend = InMemoryObjectBackend()
        storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, batch_rows=2,
                                         row_group_rows=row_limit, row_group_bytes=byte_limit)
        item = storage.prepare("alpha", "facts", data)
        metadata = pq.read_metadata(io.BytesIO(backend.get(item.manifest.files[0].reference)))
        assert [metadata.row_group(i).num_rows for i in range(metadata.num_row_groups)] == expected
        assert load(storage, item) == data


def test_concurrent_duckdb_opens_stage_once_across_storage_instances(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    item = prepare(DatasetSnapshotStorage(backend, staging_directory=tmp_path), 7)
    reads = count_reads(backend, monkeypatch)
    barrier = Barrier(4, timeout=15)

    def request(_):
        storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_cache_bytes=0)
        with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
            barrier.wait()
            return query_snapshot(executor, storage, item)

    with ThreadPoolExecutor(max_workers=4) as pool:
        assert list(pool.map(request, range(4))) == [7] * 4
    assert reads.call_count == 1


def _process_lease(directory, item, body, barrier, counts):
    backend = InMemoryObjectBackend()
    backend.put_if_absent(item.manifest.files[0].reference, body)
    storage = DatasetSnapshotStorage(backend, staging_directory=directory, max_cache_bytes=0)
    reads = Mock(wraps=backend.download_to)
    backend.download_to = reads
    barrier.wait(timeout=30)
    with storage.query_files(item.manifest, directory, manifest_sha256=item.manifest_sha256,
                             deadline=time.monotonic() + 15) as snapshot:
        assert snapshot.paths[0].read_bytes() == body
    counts.put(reads.call_count)


def test_cold_workers_publish_only_one_complete_snapshot(tmp_path):
    backend = InMemoryObjectBackend()
    item = prepare(DatasetSnapshotStorage(backend, staging_directory=tmp_path), 7)
    body = backend.get(item.manifest.files[0].reference)
    ctx = multiprocessing.get_context("spawn")
    barrier, counts = ctx.Barrier(2), ctx.Queue()
    workers = [ctx.Process(target=_process_lease, args=(tmp_path, item, body, barrier, counts))
               for _ in range(2)]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join(timeout=45)
        assert worker.exitcode == 0
    assert sorted(counts.get(timeout=1) for _ in workers) == [0, 1]


@pytest.mark.parametrize("duck_first", [True, False])
def test_query_consumers_share_verified_bytes_and_private_decoded_rows(tmp_path, monkeypatch, duck_first):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = prepare(storage, 42)
    reads = count_reads(backend, monkeypatch)

    def query():
        with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
            result = executor.execute_snapshot(
                tenant_id="alpha", version_id="v", model=None, principal=None, rls_roles=frozenset(),
                query=QuerySpec(from_datasource="facts", select=[
                    SelectItem(Expression(kind="field_ref", name="x"), alias="x")
                ]),
                storage=storage, manifest=item.manifest, dataset_name="facts",
                manifest_sha256=item.manifest_sha256,
            )
        assert result.rows == ({"x": 42},)

    if duck_first:
        query()
    load(storage, item).rows[0]["x"] = -1
    query()
    monkeypatch.setattr(pq, "ParquetFile", Mock(side_effect=AssertionError("re-decoded Parquet")))
    again = load(storage, item, "renamed")
    assert again.name == "renamed" and again.rows == ({"x": 42},)
    assert reads.call_count == 1


def test_concurrent_query_loads_decode_once(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = prepare(storage, 7)
    reads = count_reads(backend, monkeypatch)
    opens = Mock(wraps=pq.ParquetFile)
    monkeypatch.setattr(pq, "ParquetFile", opens)
    barrier = Barrier(6, timeout=10)

    def request(index):
        barrier.wait()
        data = load(storage, item)
        assert data.rows == ({"x": 7},)
        data.rows[0]["x"] = index
        return data

    with ThreadPoolExecutor(max_workers=6) as pool:
        results = list(pool.map(request, range(6)))
    assert [data.rows[0]["x"] for data in results] == list(range(6))
    assert reads.call_count == opens.call_count == 1


def test_collection_removes_both_cached_representations_for_its_tenant(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    first = prepare(storage, 5)
    other = prepare(storage, 5, "beta")
    load(storage, first)
    load(storage, other)
    fence = storage.begin_collection("alpha")
    try:
        storage.collect_unreachable(
            "alpha", set(), as_of=datetime.now(UTC), grace=timedelta(), fence=fence,
        )
    finally:
        storage.finish_collection("alpha", fence)
    reads = count_reads(backend, monkeypatch)
    assert load(storage, other).rows == ({"x": 5},)
    assert reads.call_count == 0
    with pytest.raises(ResourceNotFoundError):
        load(storage, first)
    with pytest.raises(ResourceNotFoundError):
        storage.stage_query_files("alpha", first.manifest, tmp_path, manifest_sha256=first.manifest_sha256)


def test_warm_cache_still_checks_tenant_manifest_and_admission(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    first = prepare(storage, 5)
    other = prepare(storage, 5, "beta")
    reads = count_reads(backend, monkeypatch)
    assert load(storage, first).rows == ({"x": 5},)
    with pytest.raises(ValueError, match="tenant mismatch"):
        storage.load("beta", first.manifest, dataset_name="facts",
                     manifest_sha256=first.manifest_sha256, cache_files=True)
    with pytest.raises(ValueError, match="manifest digest"):
        load(storage, replace(other, manifest_sha256=first.manifest_sha256))
    with pytest.raises(ValueError, match="manifest digest"):
        load(storage, replace(first, manifest=replace(first.manifest, datasource="other")))
    assert load(storage, other).rows == ({"x": 5},)
    storage.max_snapshot_bytes = 1
    with pytest.raises(ValueError, match="byte budget"):
        load(storage, first)
    assert [call.args[0] for call in reads.call_args_list] == [
        first.manifest.files[0].reference, other.manifest.files[0].reference
    ]


def test_failed_integrity_is_never_admitted(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = prepare(storage, 42)
    file = item.manifest.files[0]
    body = backend.get(file.reference)
    backend.delete(file.reference)
    backend.put_if_absent(file.reference, bytes(file.bytes))
    reads = count_reads(backend, monkeypatch)
    with pytest.raises(ValueError, match="integrity"):
        load(storage, item)
    backend.delete(file.reference)
    backend.put_if_absent(file.reference, body)
    forged = replace(item.manifest, logical_content_sha256="f" * 64)
    digest = hashlib.sha256(canonical_json(asdict(forged))).hexdigest()
    for _ in range(2):
        with pytest.raises(ValueError, match="logical content"):
            load(storage, replace(item, manifest=forged, manifest_sha256=digest))
    assert load(storage, item).rows == ({"x": 42},)
    assert reads.call_count == 4


def test_byte_lru_promotes_hits_and_does_not_keep_oversized_decodes(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    writer = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    a, b, c = (prepare(writer, i) for i in range(3))
    large = writer.prepare("alpha", "facts", Dataset.from_records("facts", [{"x": 9}] * 200))
    limit = max(item.manifest.files[0].bytes for item in (a, b, c)) * 2
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_cache_bytes=limit)
    reads = count_reads(backend, monkeypatch)
    for item in (a, b, a, c, a, b):
        storage.stage_query_files("alpha", item.manifest, tmp_path, manifest_sha256=item.manifest_sha256)
    assert [call.args[0] for call in reads.call_args_list] == [
        item.manifest.files[0].reference for item in (a, b, c, b)
    ]
    assert large.manifest.files[0].bytes < limit
    opens = Mock(wraps=pq.ParquetFile)
    monkeypatch.setattr(pq, "ParquetFile", opens)
    for _ in range(2):
        assert len(load(storage, large).rows) == 200
    assert opens.call_count == 2


def test_zero_cache_budget_streams_fresh_verified_files(tmp_path, monkeypatch):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, max_cache_bytes=0)
    item = prepare(storage, 8)
    reads = count_reads(backend, monkeypatch)
    for _ in range(2):
        assert load(storage, item).rows == ({"x": 8},)
    assert reads.call_count == 2
    assert not list(tmp_path.iterdir())


def test_decoded_values_and_digest_match_scalar_encoding(tmp_path):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path, batch_rows=2)
    data = Dataset.from_records("facts", [
        {"x": 2**63 - 1, "flag": True, "text": 'ñ\n"\\🚲', "f": -0.0, "d": date.min,
         "amount": Decimal("0.000000001"), "ns": pd.Timestamp("2001-02-03T01:00:00.123456789+02:00"),
         "us": datetime(1, 1, 1, tzinfo=UTC), "local": pd.Timestamp("1960-01-02 00:00:00.000000001")},
        {},
        {"x": -(2**63), "flag": False, "text": "", "f": -1.2345, "d": date.max,
         "amount": Decimal("12345678901234567890123456789.120000000"),
         "ns": pd.Timestamp("1965-02-03T01:00:00.000000001Z"), "us": datetime.max.replace(tzinfo=UTC),
         "local": pd.Timestamp("2020-01-01")},
    ])
    item = storage.prepare("alpha", "facts", data)
    schema = item.manifest.schema
    expected = pq.ParquetFile(io.BytesIO(backend.get(item.manifest.files[0].reference))).read().to_pylist()
    frames = b"".join(canonical_frames(schema, iter(expected)))
    assert hashlib.sha256(frames).hexdigest() == item.manifest.logical_content_sha256
    for _ in range(2):
        actual = load(storage, item)
        assert actual.rows == tuple(expected)
        assert not hasattr(actual.rows[0]["ns"], "request_data")
        actual.rows[0]["ns"].request_data = "private"
        assert b"".join(canonical_frames(schema, iter(actual.rows))) == frames
        for row, reference in zip(actual.rows, expected, strict=True):
            for key, value in row.items():
                assert type(value) is type(reference[key])
                if isinstance(value, Decimal):
                    assert value.as_tuple() == reference[key].as_tuple()
                if isinstance(value, float):
                    assert value.hex() == reference[key].hex()


def replace_parquet(backend, item, values):
    sink = io.BytesIO()
    pq.write_table(pa.table({"x": values}), sink)
    body = sink.getvalue()
    sha = hashlib.sha256(body).hexdigest()
    key = f"tenants/alpha/datasets/blobs/sha256/{sha[:2]}/{sha}.parquet"
    backend.put_if_absent(key, body)
    file = replace(item.manifest.files[0], reference=key, sha256=sha, bytes=len(body))
    manifest = replace(item.manifest, files=(file,))
    digest = hashlib.sha256(canonical_json(asdict(manifest))).hexdigest()
    return replace(item, manifest=manifest, manifest_sha256=digest)


def test_nanosecond_nat_sentinel_and_physical_null_remain_distinct(tmp_path):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    data = Dataset.from_records("facts", [{"x": pd.Timestamp(7)}, {"x": None}, {"x": None}])
    item = storage.prepare("alpha", "facts", data)
    values = pa.array([7, -(2**63), None], type=pa.timestamp("ns"))
    item = replace_parquet(backend, item, values)
    for _ in range(2):
        rows = load(storage, item).rows
        assert rows[0]["x"] == pd.Timestamp(7)
        assert rows[1]["x"] is pd.NaT and rows[2]["x"] is None


@pytest.mark.parametrize("value", [float("nan"), float("inf"), -float("inf")])
def test_nonfinite_parquet_is_rejected_like_scalar_encoding(tmp_path, value):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path)
    item = storage.prepare("alpha", "facts", Dataset.from_records("facts", [{"x": 1.0}, {"x": None}]))
    with pytest.raises(ValueError, match="Non-finite float"):
        list(canonical_frames(item.manifest.schema, iter([{"x": value}])))
    with pytest.raises(ValueError, match="Non-finite float"):
        load(storage, replace_parquet(backend, item, [value, None]))
