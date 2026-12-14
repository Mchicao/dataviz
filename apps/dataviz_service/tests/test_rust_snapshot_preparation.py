from __future__ import annotations

import hashlib
import inspect
import io
import json
import math
import os
import subprocess
import sys
import time
from collections.abc import Callable
from dataclasses import asdict, replace
from datetime import UTC, date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from typing import Any
from unittest.mock import patch

import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.storage import rust_snapshot as rust_snapshot_module
from apps.dataviz_service.storage import snapshots as snapshots_module
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.rust_snapshot import (
    RustSnapshotConfig,
    RustSnapshotError,
    RustSnapshotResourceError,
    _invoke,
    rust_prepare_snapshot,
)
from apps.dataviz_service.storage.snapshots import (
    DatasetSnapshotStorage,
    _arrow_schema,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]


class CountingBackend(InMemoryObjectBackend):
    def __init__(self) -> None:
        super().__init__()
        self.uploads = 0
        self.downloads = 0
        self.physical_bytes = 0

    def put_stream_if_absent(self, key: str, source: Any, size: int) -> bool:
        self.uploads += 1
        created = super().put_stream_if_absent(key, source, size)
        if created:
            self.physical_bytes += size
        return created

    def download_to(self, key: str, destination: Any, *, max_bytes: int) -> int:
        self.downloads += 1
        return super().download_to(key, destination, max_bytes=max_bytes)


@pytest.fixture(scope="module")
def snapshot_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_SNAPSHOT_PREP_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-dataset-snapshot")
    if not path.is_file():
        pytest.skip("Build dataviz-dataset-snapshot binary first.")
    return path.resolve()


def _rust_config(binary: Path, **overrides: Any) -> RustSnapshotConfig:
    return RustSnapshotConfig(mode="rust", binary=binary, **overrides)


def _fresh_dir(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def _all_types_dataset() -> Dataset:
    tz_plus2 = timezone(timedelta(hours=2))
    tz_minus530 = timezone(timedelta(hours=-5, minutes=-30))
    return Dataset.from_records(
        "all_types",
        [
            {
                "flag": True,
                "id": 2**63 - 1,
                "ratio": -0.0,
                "amount": Decimal("12345678901234567890.1234"),
                "label": "alpha-ñ😀",
                "day": date(2024, 2, 29),
                "ts_us": datetime(2026, 10, 29, 12, 34, 56, 123456, tzinfo=tz_plus2),
                "ts_ns": pd.Timestamp("2026-10-29T12:34:56.123456789+02:00"),
                "ts_naive": datetime(2026, 1, 2, 3, 4, 5, 654321),
            },
            {
                "flag": False,
                "id": -(2**63),
                "ratio": 5e-324,
                "amount": Decimal("-0.00"),
                "label": "",
                "day": date(1, 1, 1),
                "ts_us": datetime(1999, 12, 31, 23, 59, 59, 1, tzinfo=tz_minus530),
                "ts_ns": pd.Timestamp("1970-01-01T00:00:00.000000001+00:00"),
                "ts_naive": datetime(1, 1, 1, 0, 0, 0),
            },
            {
                "flag": None,
                "id": 0,
                "ratio": 1.7976931348623157e308,
                "amount": Decimal("1.23e-2"),
                "label": None,
                "day": date(9999, 12, 31),
                "ts_us": None,
                "ts_ns": pd.NaT,
                "ts_naive": pd.NA,
            },
        ],
    )


def _canonical_frame(payload: bytes) -> bytes:
    return len(payload).to_bytes(8, "big") + payload


def _assert_datasets_identical(left: Dataset, right: Dataset) -> None:
    assert left.columns == right.columns
    assert len(left.rows) == len(right.rows)
    for l_row, r_row in zip(left.rows, right.rows, strict=True):
        assert l_row.keys() == r_row.keys()
        for col in left.columns:
            lv, rv = l_row[col], r_row[col]
            assert type(lv) is type(rv)
            if isinstance(lv, Decimal):
                assert lv.as_tuple() == rv.as_tuple()
            elif isinstance(lv, float):
                assert lv == rv
                assert math.copysign(1.0, lv) == math.copysign(1.0, rv)
            else:
                assert lv == rv


def test_real_binary_env_integration_and_duckdb_execution(
    snapshot_binary: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DATAVIZ_SNAPSHOT_PREP_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_SNAPSHOT_PREP_BINARY", str(snapshot_binary))

    py_backend = CountingBackend()
    py_storage = DatasetSnapshotStorage(
        py_backend,
        staging_directory=tmp_path / "py_stage",
        batch_rows=2,
        rust_config=RustSnapshotConfig(mode="python"),
    )
    rs_backend = CountingBackend()
    rs_storage = DatasetSnapshotStorage(
        rs_backend,
        staging_directory=tmp_path / "rs_stage",
        batch_rows=2,
    )

    dataset = _all_types_dataset()
    expected = py_storage.prepare("tenant-a", "orders", dataset)

    orig_infer_schema = snapshots_module.infer_schema
    orig_scalar = snapshots_module._scalar
    orig_canonical_frames = snapshots_module.canonical_frames

    def _allow_verify_only(fn: Any, label: str) -> Callable[..., Any]:
        def _guarded(*args: Any, **kwargs: Any) -> Any:
            frame = inspect.currentframe()
            caller = frame.f_back if frame is not None else None
            allowed = False
            while caller is not None:
                if (
                    Path(caller.f_code.co_filename).name == "rust_snapshot.py"
                    and caller.f_code.co_name == "_verify_staged_preparation"
                ):
                    allowed = True
                    break
                caller = caller.f_back
            if not allowed:
                raise AssertionError(f"unexpected python {label} call")
            return fn(*args, **kwargs)

        return _guarded

    with (
        patch.object(snapshots_module, "infer_schema", side_effect=_allow_verify_only(orig_infer_schema, "infer_schema")),
        patch.object(snapshots_module, "_scalar", side_effect=_allow_verify_only(orig_scalar, "_scalar")),
        patch.object(snapshots_module, "canonical_frames", side_effect=_allow_verify_only(orig_canonical_frames, "canonical_frames")),
        patch.object(pq, "ParquetWriter", side_effect=AssertionError("python ParquetWriter called")),
        patch.object(
            DatasetSnapshotStorage,
            "_stage_python_parquet",
            side_effect=AssertionError("python staging called"),
        ),
        patch.object(
            DatasetSnapshotStorage,
            "_prepare_python",
            side_effect=AssertionError("python _prepare_python called"),
        ),
        patch.object(
            DatasetSnapshotStorage,
            "_prepare_python_logical",
            side_effect=AssertionError("python _prepare_python_logical called"),
        ),
        patch.object(rust_snapshot_module, "_invoke", wraps=rust_snapshot_module._invoke) as invoke_spy,
    ):
        prepared = rs_storage.prepare("tenant-a", "orders", dataset)

    assert invoke_spy.call_count == 1
    assert prepared.manifest.schema == expected.manifest.schema
    assert prepared.manifest.logical_content_sha256 == expected.manifest.logical_content_sha256
    assert prepared.manifest.total_rows == len(dataset.rows)

    blob_ref = prepared.manifest.files[0].reference
    with pq.ParquetFile(io.BytesIO(rs_backend.get(blob_ref))) as pf:
        assert pf.schema_arrow == _arrow_schema(prepared.manifest.schema)
        for col_idx in range(len(prepared.manifest.schema)):
            assert pf.metadata.row_group(0).column(col_idx).compression == "ZSTD"

    loaded_rs = rs_storage.load(
        "tenant-a",
        prepared.manifest,
        dataset_name="all_types",
        manifest_sha256=prepared.manifest_sha256,
    )
    loaded_py = py_storage.load(
        "tenant-a",
        expected.manifest,
        dataset_name="all_types",
        manifest_sha256=expected.manifest_sha256,
    )
    _assert_datasets_identical(loaded_rs, loaded_py)
    assert math.copysign(1.0, loaded_rs.rows[0]["ratio"]) == 1.0
    assert loaded_rs.rows[0]["ts_ns"].nanosecond == 789
    assert loaded_rs.rows[1]["amount"].as_tuple() == Decimal("0.0000").as_tuple()

    duck_ds = Dataset.from_records(
        "ledger",
        [
            {"amount": Decimal("10.25"), "day": date(2026, 1, 1), "instant": datetime(2026, 1, 1, tzinfo=UTC)},
            {"amount": Decimal("20.75"), "day": date(2026, 1, 2), "instant": datetime(2026, 1, 2, tzinfo=UTC)},
        ],
    )
    duck_py = py_storage.prepare("tenant-a", "ledger", duck_ds)
    duck_rs = rs_storage.prepare("tenant-a", "ledger", duck_ds)
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "duck")
    query = QuerySpec(
        from_datasource="ledger",
        select=[SelectItem(Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="amount"),)), alias="total")],
    )
    res_py = executor.execute_snapshot(
        tenant_id="tenant-a",
        version_id="v1",
        query=query,
        model=None,
        principal=None,
        rls_roles=frozenset(),
        storage=py_storage,
        manifest=duck_py.manifest,
        dataset_name="ledger",
    )
    res_rs = executor.execute_snapshot(
        tenant_id="tenant-a",
        version_id="v1",
        query=query,
        model=None,
        principal=None,
        rls_roles=frozenset(),
        storage=rs_storage,
        manifest=duck_rs.manifest,
        dataset_name="ledger",
    )
    assert res_rs.rows == res_py.rows == ({"total": Decimal("31.00")},)

    ns_query = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(Expression(kind="field_ref", name="ts_ns"), alias="t")],
    )
    ns_result = executor.execute_snapshot(
        tenant_id="tenant-a",
        version_id="v1",
        query=ns_query,
        model=None,
        principal=None,
        rls_roles=frozenset(),
        storage=rs_storage,
        manifest=prepared.manifest,
        dataset_name="all_types",
    )
    assert ns_result.rows == QueryExecutor().execute(ns_query, loaded_rs).rows
    assert [row["t"] for row in ns_result.rows[:2]] == [
        pd.Timestamp("2026-10-29T10:34:56.123456789+00:00"),
        pd.Timestamp("1970-01-01T00:00:00.000000001+00:00"),
    ]
    assert [row["t"].nanosecond for row in ns_result.rows[:2]] == [789, 1]
    assert ns_result.rows[2]["t"] is None


def test_differential_parity_corpus_and_independent_v1_vectors(
    snapshot_binary: Path,
    tmp_path: Path,
) -> None:
    py_store = DatasetSnapshotStorage(
        CountingBackend(),
        staging_directory=tmp_path / "py",
        rust_config=RustSnapshotConfig(mode="python"),
    )
    rs_store = DatasetSnapshotStorage(
        CountingBackend(),
        staging_directory=tmp_path / "rs",
        rust_config=_rust_config(snapshot_binary),
    )

    datasets: list[tuple[Dataset, tuple[DatasetPhysicalField, ...] | None]] = [
        (_all_types_dataset(), None),
        (Dataset.from_records("empty", [], columns=["b", "a"]), None),
        (Dataset.from_records("all_null", [{"x": None}, {"x": pd.NA}, {"x": pd.NaT}]), None),
        (
            Dataset.from_records(
                "high_precision",
                [
                    {"d": Decimal("1234567890123456789012345678901234.5678")},
                    {"d": Decimal("1e-4")},
                    {"d": Decimal("0.0000")},
                ],
            ),
            None,
        ),
        (
            Dataset.from_records(
                "explicit_ns_naive",
                [
                    {"id": 1, "ts": datetime(2026, 5, 1, 12, 0, 0, 123)},
                    {"id": 2, "ts": pd.Timestamp("2026-05-01T12:00:00.000000789")},
                ],
            ),
            (
                DatasetPhysicalField("id", "int64", False),
                DatasetPhysicalField("ts", "timestamp", False, time_unit="ns", timezone=None),
            ),
        ),
        (
            Dataset.from_records(
                "mixed_ts_origin",
                [
                    {"ts": datetime(2026, 5, 1, 12, 0, 0, tzinfo=UTC)},
                    {"ts": pd.Timestamp("2026-05-01T12:00:00.000000001Z")},
                ],
            ),
            None,
        ),
    ]

    for idx, (dataset, explicit) in enumerate(datasets):
        py_prep = py_store.prepare("tenant", f"ds-{idx}", dataset, schema=explicit)
        rs_prep = rs_store.prepare("tenant", f"ds-{idx}", dataset, schema=explicit)
        assert rs_prep.manifest.schema == py_prep.manifest.schema
        assert rs_prep.manifest.logical_content_sha256 == py_prep.manifest.logical_content_sha256
        py_loaded = py_store.load("tenant", py_prep.manifest, dataset_name=dataset.name, manifest_sha256=py_prep.manifest_sha256)
        rs_loaded = rs_store.load("tenant", rs_prep.manifest, dataset_name=dataset.name, manifest_sha256=rs_prep.manifest_sha256)
        _assert_datasets_identical(py_loaded, rs_loaded)

    vec_ds = Dataset.from_records(
        "vec",
        [
            {"id": 10, "neg_zero": -0.0, "amt": Decimal("-0.00"), "txt": "ñ😀"},
            {"id": -5, "neg_zero": None, "amt": Decimal("1.2e1"), "txt": None},
        ],
    )
    vec_schema = (
        DatasetPhysicalField("id", "int64", False),
        DatasetPhysicalField("neg_zero", "float64", True),
        DatasetPhysicalField("amt", "decimal", False, precision=4, scale=2),
        DatasetPhysicalField("txt", "string", True),
    )
    rs_vec = rs_store.prepare("tenant", "vec", vec_ds, schema=vec_schema)
    raw_header = json.dumps(
        [asdict(field) for field in vec_schema],
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")
    raw_row_0 = '["10","0000000000000000","0.00","ñ😀"]'.encode()
    raw_row_1 = b'["-5",null,"12.00",null]'
    hasher = hashlib.sha256()
    hasher.update(b"dataviz-dataset-v1\n")
    for frame in (raw_header, raw_row_0, raw_row_1):
        hasher.update(_canonical_frame(frame))
    assert rs_vec.manifest.logical_content_sha256 == hasher.hexdigest()

    reversed_vec = replace(vec_ds, rows=tuple(reversed(vec_ds.rows)))
    rs_rev = rs_store.prepare("tenant", "vec-rev", reversed_vec, schema=vec_schema)
    assert rs_rev.manifest.logical_content_sha256 != rs_vec.manifest.logical_content_sha256


def test_duplicate_preparation_logical_reuse_and_tenant_isolation(
    snapshot_binary: Path,
    tmp_path: Path,
) -> None:
    backend = CountingBackend()
    cfg = _rust_config(snapshot_binary)
    store = DatasetSnapshotStorage(backend, staging_directory=tmp_path, batch_rows=1, rust_config=cfg)
    dataset = _all_types_dataset()

    first = store.prepare("tenant-1", "orders", dataset)
    bytes_after_first = backend.physical_bytes
    store.batch_rows = 2
    second = store.prepare("tenant-1", "orders", dataset)
    assert second == first
    assert backend.physical_bytes == bytes_after_first

    renamed = store.prepare("tenant-1", "renamed", dataset)
    assert renamed.manifest.files == first.manifest.files
    assert renamed.manifest.datasource == "renamed"
    assert len(backend.list("tenants/tenant-1/datasets/blobs/")) == 1

    with pytest.raises(ValueError, match="tenant mismatch"):
        store.load("tenant-2", first.manifest, dataset_name="all_types", manifest_sha256=first.manifest_sha256)

    other = store.prepare("tenant-2", "orders", dataset)
    assert other.manifest.files[0].reference.startswith("tenants/tenant-2/")
    assert len(backend.list("tenants/tenant-2/datasets/blobs/")) == 1
    assert not list(tmp_path.iterdir())


def test_differential_validation_rejections_before_upload(
    snapshot_binary: Path,
    tmp_path: Path,
) -> None:
    py_backend = CountingBackend()
    rs_backend = CountingBackend()
    py_store = DatasetSnapshotStorage(py_backend, staging_directory=tmp_path / "py", rust_config=RustSnapshotConfig(mode="python"))
    rs_store = DatasetSnapshotStorage(rs_backend, staging_directory=tmp_path / "rs", rust_config=_rust_config(snapshot_binary))

    bad_values = [object(), b"binary", [1], {"v": 2}, float("nan"), float("inf"), float("-inf"), Decimal("NaN"), Decimal("Infinity"), 2**63, -(2**63) - 1]
    for value in bad_values:
        bad_ds = Dataset.from_records("bad", [{"v": value}])
        with pytest.raises((TypeError, ValueError)):
            py_store.prepare("tenant", "orders", bad_ds)
        with pytest.raises((TypeError, ValueError)):
            rs_store.prepare("tenant", "orders", bad_ds)
        assert rs_backend.uploads == 0

    mixed = Dataset.from_records("mixed", [{"v": 1}, {"v": "one"}])
    with pytest.raises(ValueError):
        py_store.prepare("tenant", "orders", mixed)
    with pytest.raises(ValueError):
        rs_store.prepare("tenant", "orders", mixed)
    assert rs_backend.uploads == 0

    mixed_tz = Dataset.from_records("tz", [{"v": datetime(2026, 1, 1)}, {"v": datetime(2026, 1, 1, tzinfo=UTC)}])
    with pytest.raises(ValueError):
        py_store.prepare("tenant", "orders", mixed_tz)
    with pytest.raises(ValueError):
        rs_store.prepare("tenant", "orders", mixed_tz)
    assert rs_backend.uploads == 0

    explicit_cases = [
        (DatasetPhysicalField("v", "decimal", False, precision=5, scale=2), Decimal("1.001")),
        (DatasetPhysicalField("v", "timestamp", False, time_unit="us"), pd.Timestamp("2026-10-29T00:00:00.000000001")),
        (DatasetPhysicalField("v", "timestamp", False, time_unit="us", timezone="UTC"), datetime(2026, 1, 1)),
        (DatasetPhysicalField("v", "string", False), None),
        (DatasetPhysicalField("v", "int64", False), True),
    ]
    for field, value in explicit_cases:
        ds = Dataset.from_records("explicit_bad", [{"v": value}])
        with pytest.raises(ValueError):
            py_store.prepare("tenant", "orders", ds, schema=(field,))
        with pytest.raises(ValueError):
            rs_store.prepare("tenant", "orders", ds, schema=(field,))
        assert rs_backend.uploads == 0

    for bad_instant in [
        datetime(1, 1, 1, tzinfo=timezone(timedelta(hours=5, minutes=30))),
        datetime(9999, 12, 31, 23, 59, 59, tzinfo=timezone(timedelta(hours=-5))),
    ]:
        out_of_range = Dataset.from_records(
            "orders", [{"instant": bad_instant}, {"instant": datetime(2026, 10, 29, tzinfo=UTC)}]
        )
        with pytest.raises(ValueError, match="representable calendar"):
            rs_store.prepare("tenant", "orders", out_of_range)
        assert rs_backend.uploads == 0

    with pytest.raises(ValueError, match="Invalid dataset tenant"):
        rs_store.prepare("../bad", "orders", Dataset.from_records("x", [{"a": 1}]))
    assert rs_backend.uploads == 0


def test_fail_closed_security_budgets_and_tamper_resistance(
    snapshot_binary: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError):
        RustSnapshotConfig(mode="invalid")
    with pytest.raises(ValueError):
        RustSnapshotConfig(mode="rust", binary=Path("relative/bin.exe"))
    with pytest.raises(ValueError):
        RustSnapshotConfig(mode="rust", timeout_seconds=0.0)
    with pytest.raises(ValueError):
        RustSnapshotConfig(mode="rust", max_input_bytes=0)

    dataset = Dataset.from_records("small", [{"id": 1, "name": "alice"}])
    schema = (
        DatasetPhysicalField("id", "int64", False),
        DatasetPhysicalField("name", "string", True),
    )

    backend = CountingBackend()
    with pytest.raises(RustSnapshotError):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "none_bin",
            rust_config=RustSnapshotConfig(mode="rust", binary=None),
        ).prepare("tenant", "orders", dataset)
    assert backend.uploads == 0

    missing_bin = tmp_path / ("missing.exe" if os.name == "nt" else "missing")
    with pytest.raises(RustSnapshotError):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "missing_bin",
            rust_config=_rust_config(missing_bin),
        ).prepare("tenant", "orders", dataset)
    assert backend.uploads == 0

    if os.name == "nt":
        non_exe = tmp_path / "bad.bat"
        non_exe.write_text("@echo off\n", encoding="utf-8")
        with pytest.raises(RustSnapshotError):
            rust_prepare_snapshot(
                dataset,
                schema=schema,
                staging_dir=_fresh_dir(tmp_path / "non_exe"),
                max_snapshot_bytes=1024 * 1024,
                batch_rows=10,
                config=_rust_config(non_exe),
            )

    monkeypatch.setattr(
        DatasetSnapshotStorage,
        "_prepare_python",
        lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("unexpected python fallback")),
    )

    with (
        patch("subprocess.Popen", side_effect=OSError("spawn blocked")),
        pytest.raises(RustSnapshotError),
    ):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "spawn_err",
            rust_config=_rust_config(snapshot_binary),
        ).prepare("tenant", "orders", dataset)
    assert backend.uploads == 0

    def _crashed_popen(*_a: Any, **_k: Any) -> Any:
        class _Dead:
            def __init__(self) -> None:
                self.stdin = io.BytesIO()
                self.stdout = io.BytesIO(b"")
                self.returncode = 2

            def poll(self) -> int:
                return 2

            def wait(self, timeout: float | None = None) -> int:
                return 2

            def kill(self) -> None:
                pass

        return _Dead()

    with (
        patch("subprocess.Popen", side_effect=_crashed_popen),
        pytest.raises(RustSnapshotError),
    ):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "crash_err",
            rust_config=_rust_config(snapshot_binary),
        ).prepare("tenant", "orders", dataset)
    assert backend.uploads == 0

    bad_responses = [
        b"{",
        b'{"protocol":2,"status":"ok"}',
        b'{"protocol":1,"status":"weird"}',
        json.dumps({"protocol": 1, "status": "ok", "extra": 1}).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": [asdict(f) for f in schema],
                "logical_content_sha256": "not-a-hash",
                "row_count": 1,
                "source_row_count": 1,
                "file_name": "data.parquet",
                "file_sha256": "a" * 64,
                "file_bytes": 100,
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": [
                    {
                        "name": "other",
                        "physical_type": "int64",
                        "nullable": False,
                        "precision": None,
                        "scale": None,
                        "time_unit": None,
                        "timezone": None,
                    },
                    asdict(schema[1]),
                ],
                "logical_content_sha256": "a" * 64,
                "row_count": 1,
                "source_row_count": 1,
                "file_name": "data.parquet",
                "file_sha256": "a" * 64,
                "file_bytes": 100,
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": [asdict(f) for f in schema],
                "logical_content_sha256": "a" * 64,
                "row_count": 99,
                "source_row_count": 1,
                "file_name": "data.parquet",
                "file_sha256": "a" * 64,
                "file_bytes": 100,
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": [asdict(f) for f in schema],
                "logical_content_sha256": "a" * 64,
                "row_count": 1,
                "source_row_count": 1,
                "file_name": "../escape.parquet",
                "file_sha256": "a" * 64,
                "file_bytes": 100,
            }
        ).encode("utf-8"),
    ]
    for raw in bad_responses:
        with (
            patch.object(rust_snapshot_module, "_invoke", return_value=raw),
            pytest.raises(RustSnapshotError),
        ):
            DatasetSnapshotStorage(
                backend,
                staging_directory=tmp_path / "tamper_resp",
                rust_config=_rust_config(snapshot_binary),
            ).prepare("tenant", "orders", dataset, schema=schema)
        assert backend.uploads == 0

    def _corrupt_staged_file(
        staging: Path,
        *,
        extra_file: bool = False,
        wrong_parquet_rows: bool = False,
    ) -> Callable[[bytes, RustSnapshotConfig], bytes]:
        def _fake_invoke(payload: bytes, config: RustSnapshotConfig) -> bytes:
            raw = _invoke(payload, config)
            parsed = json.loads(raw)
            pq_path = staging / "data.parquet"
            if extra_file:
                (staging / "rogue.txt").write_bytes(b"rogue")
            elif wrong_parquet_rows:
                pq.write_table(pa.table({"id": [1, 2], "name": ["a", "b"]}), pq_path)
            else:
                pq_path.write_bytes(b"corrupted-not-parquet")
            return json.dumps(parsed).encode("utf-8")

        return _fake_invoke

    for mode in ("corrupt", "extra", "wrong_rows"):
        stage_dir = _fresh_dir(tmp_path / f"tamper_{mode}")
        fake = _corrupt_staged_file(
            stage_dir,
            extra_file=(mode == "extra"),
            wrong_parquet_rows=(mode == "wrong_rows"),
        )
        with (
            patch.object(rust_snapshot_module, "_invoke", side_effect=fake),
            pytest.raises(RustSnapshotError),
        ):
            rust_prepare_snapshot(
                dataset,
                schema=schema,
                staging_dir=stage_dir,
                max_snapshot_bytes=1024 * 1024,
                batch_rows=10,
                config=_rust_config(snapshot_binary),
            )

    non_empty = _fresh_dir(tmp_path / "non_empty")
    (non_empty / "existing.txt").write_text("hi", encoding="utf-8")
    with pytest.raises(RustSnapshotError):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=non_empty,
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary),
        )

    assert (
        json.loads(
            _invoke(
                json.dumps(
                    {
                        "protocol": 1,
                        "op": "prepare",
                        "staging_dir": str(non_empty),
                        "columns": ["a"],
                        "schema": None,
                        "rows": [[["int64", "1"]]],
                    }
                ).encode("utf-8"),
                _rust_config(snapshot_binary),
            )
        )["status"]
        == "invalid"
    )

    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "b_input"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_input_bytes=64),
        )
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            Dataset.from_records("two", [{"a": 1}, {"a": 2}]),
            schema=None,
            staging_dir=_fresh_dir(tmp_path / "b_rows"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_rows=1),
        )
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "b_cols"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_columns=1),
        )
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            Dataset.from_records("cell", [{"s": "abcdef"}]),
            schema=None,
            staging_dir=_fresh_dir(tmp_path / "b_cell"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_cell_bytes=4),
        )
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "b_out"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_output_bytes=128),
        )
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "b_snap_footer"),
            max_snapshot_bytes=64,
            batch_rows=10,
            config=_rust_config(snapshot_binary),
        )
    with pytest.raises(ValueError, match="byte budget"):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "storage_byte_budget",
            max_snapshot_bytes=64,
            rust_config=_rust_config(snapshot_binary),
        ).prepare("tenant", "orders", dataset)
    assert backend.uploads == 0

    mem_dataset = Dataset.from_records("mem", [{"id": i, "name": "x" * 32} for i in range(40)])
    with pytest.raises(RustSnapshotResourceError):
        rust_prepare_snapshot(
            mem_dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "b_mem"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=40,
            config=_rust_config(snapshot_binary, max_memory_bytes=1024),
        )

    budget_nodes = json.loads(
        _invoke(
            json.dumps(
                {
                    "protocol": 1,
                    "op": "prepare",
                    "staging_dir": str(_fresh_dir(tmp_path / "raw_nodes")),
                    "columns": ["a", "b"],
                    "schema": None,
                    "rows": [[["int64", "1"], ["int64", "2"]]],
                    "limits": {"max_nodes": 16},
                }
            ).encode("utf-8"),
            _rust_config(snapshot_binary),
        )
    )
    assert budget_nodes["status"] == "budget"
    assert budget_nodes["code"] == "node_budget"

    budget_depth = json.loads(
        _invoke(
            json.dumps(
                {
                    "protocol": 1,
                    "op": "prepare",
                    "staging_dir": str(_fresh_dir(tmp_path / "raw_depth")),
                    "limits": {"max_depth": 5},
                    "nested": [[[[[1]]]]],
                }
            ).encode("utf-8"),
            _rust_config(snapshot_binary),
        )
    )
    assert budget_depth["status"] == "budget"
    assert budget_depth["code"] == "depth_budget"
    preparse_depth = json.loads(
        _invoke(
            b"[" * 20 + b"1" + b"]" * 20,
            _rust_config(snapshot_binary),
        )
    )
    assert preparse_depth["status"] == "budget"
    assert preparse_depth["code"] == "depth_budget"

    secret_path = str(tmp_path / "PRIVATE_SECRET_PATH")
    slow_script = tmp_path / "slow.py"
    slow_script.write_text(
        f"import sys, time\nsys.stderr.write({secret_path!r})\nsys.stderr.flush()\nsys.stdin.read()\ntime.sleep(2)\n",
        encoding="utf-8",
    )
    real_popen = subprocess.Popen

    def _slow_popen(_cmd: Any, **kwargs: Any) -> subprocess.Popen[Any]:
        return real_popen([sys.executable, str(slow_script)], **kwargs)

    with (
        patch("subprocess.Popen", side_effect=_slow_popen),
        pytest.raises(ValueError, match="deadline") as exc_info,
    ):
        DatasetSnapshotStorage(
            backend,
            staging_directory=tmp_path / "timeout_err",
            rust_config=_rust_config(snapshot_binary, timeout_seconds=0.1),
        ).prepare("tenant", "orders", dataset)
    assert secret_path not in str(exc_info.value)
    assert backend.uploads == 0

    raw_protocol_err = json.loads(
        _invoke(
            b'{"protocol":1,"op":"future_snapshot_op"}',
            _rust_config(snapshot_binary),
        )
    )
    assert raw_protocol_err["status"] == "unsupported"
    with (
        patch.object(
            rust_snapshot_module,
            "_invoke",
            return_value=b'{"protocol":1,"status":"invalid","code":"protocol_invalid","message":"bad"}',
        ),
        pytest.raises(RustSnapshotError),
    ):
        rust_prepare_snapshot(
            dataset,
            schema=schema,
            staging_dir=_fresh_dir(tmp_path / "proto_err"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary),
        )


def test_prepublication_logical_integrity_and_budget_preflights(
    snapshot_binary: Path,
    tmp_path: Path,
) -> None:
    cfg = _rust_config(snapshot_binary)

    forged_backend = CountingBackend()
    forged_store = DatasetSnapshotStorage(
        forged_backend, staging_directory=tmp_path / "forged", rust_config=cfg
    )
    facts = Dataset.from_records("facts", [{"x": 1}])

    def _forge_zero_logical(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        parsed = json.loads(_invoke(payload, invoke_cfg))
        parsed["logical_content_sha256"] = "0" * 64
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_forge_zero_logical),
        pytest.raises(RustSnapshotError, match="logical"),
    ):
        forged_store.prepare("synthetic", "facts", facts)
    assert forged_backend.uploads == 0

    stale_backend = CountingBackend()
    stale_store = DatasetSnapshotStorage(
        stale_backend, staging_directory=tmp_path / "stale", rust_config=cfg
    )

    def _swap_stale_parquet(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        req = json.loads(payload)
        raw = _invoke(payload, invoke_cfg)
        parsed = json.loads(raw)
        pq_path = Path(req["staging_dir"]) / "data.parquet"
        arrow_schema = pa.schema([pa.field("x", pa.int64(), nullable=False)])
        pq.write_table(pa.Table.from_pylist([{"x": 999}], schema=arrow_schema), pq_path, compression="zstd")
        blob = pq_path.read_bytes()
        parsed["file_sha256"] = hashlib.sha256(blob).hexdigest()
        parsed["file_bytes"] = len(blob)
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_swap_stale_parquet),
        pytest.raises(RustSnapshotError, match="logical"),
    ):
        stale_store.prepare("synthetic", "facts", facts)
    assert stale_backend.uploads == 0

    reorder_backend = CountingBackend()
    reorder_store = DatasetSnapshotStorage(
        reorder_backend, staging_directory=tmp_path / "reorder", rust_config=cfg
    )
    ordered = Dataset.from_records("ordered", [{"x": 1}, {"x": 2}])

    def _reorder_parquet(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        req = json.loads(payload)
        raw = _invoke(payload, invoke_cfg)
        parsed = json.loads(raw)
        pq_path = Path(req["staging_dir"]) / "data.parquet"
        arrow_schema = pa.schema([pa.field("x", pa.int64(), nullable=False)])
        pq.write_table(
            pa.Table.from_pylist([{"x": 2}, {"x": 1}], schema=arrow_schema),
            pq_path,
            compression="zstd",
        )
        blob = pq_path.read_bytes()
        parsed["file_sha256"] = hashlib.sha256(blob).hexdigest()
        parsed["file_bytes"] = len(blob)
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_reorder_parquet),
        pytest.raises(RustSnapshotError, match="logical"),
    ):
        reorder_store.prepare("synthetic", "ordered", ordered)
    assert reorder_backend.uploads == 0

    wrong_both_backend = CountingBackend()
    wrong_both_store = DatasetSnapshotStorage(
        wrong_both_backend, staging_directory=tmp_path / "wrong_both", rust_config=cfg
    )

    def _wrong_payload_and_digest(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        req = json.loads(payload)
        wrong_req = dict(req)
        wrong_req["rows"] = [[["int64", "999"]]]
        return _invoke(json.dumps(wrong_req).encode("utf-8"), invoke_cfg)

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_wrong_payload_and_digest),
        pytest.raises(RustSnapshotError, match="logical"),
    ):
        wrong_both_store.prepare("synthetic", "facts", facts)
    assert wrong_both_backend.uploads == 0

    collide_backend = CountingBackend()
    collide_store = DatasetSnapshotStorage(
        collide_backend, staging_directory=tmp_path / "collide", rust_config=cfg
    )
    existing = collide_store.prepare(
        "synthetic", "existing", Dataset.from_records("existing", [{"x": 999}])
    )
    uploads_before_attack = collide_backend.uploads

    def _forge_existing_logical(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        parsed = json.loads(_invoke(payload, invoke_cfg))
        parsed["logical_content_sha256"] = existing.manifest.logical_content_sha256
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_forge_existing_logical),
        patch.object(
            DatasetSnapshotStorage,
            "_resolve_logical",
            side_effect=AssertionError("must reject forged logical digest before _resolve_logical"),
        ),
        pytest.raises(RustSnapshotError, match="logical"),
    ):
        collide_store.prepare("synthetic", "facts", facts)
    assert collide_backend.uploads == uploads_before_attack

    schema_tamper_backend = CountingBackend()
    schema_tamper_store = DatasetSnapshotStorage(
        schema_tamper_backend, staging_directory=tmp_path / "schema_tamper", rust_config=cfg
    )

    def _flip_inferred_nullable(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        parsed = json.loads(_invoke(payload, invoke_cfg))
        parsed["schema"][0]["nullable"] = True
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_flip_inferred_nullable),
        pytest.raises(RustSnapshotError, match="inferred physical schema"),
    ):
        schema_tamper_store.prepare("synthetic", "facts", facts)
    assert schema_tamper_backend.uploads == 0

    neg_zero_backend = CountingBackend()
    neg_zero_store = DatasetSnapshotStorage(
        neg_zero_backend, staging_directory=tmp_path / "neg_zero", rust_config=cfg
    )
    zero_ds = Dataset.from_records("zero_ds", [{"v": -0.0}])

    def _write_neg_zero_parquet(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        req = json.loads(payload)
        raw = _invoke(payload, invoke_cfg)
        parsed = json.loads(raw)
        pq_path = Path(req["staging_dir"]) / "data.parquet"
        arrow_schema = pa.schema([pa.field("v", pa.float64(), nullable=False)])
        pq.write_table(
            pa.Table.from_pylist([{"v": -0.0}], schema=arrow_schema),
            pq_path,
            compression="zstd",
        )
        blob = pq_path.read_bytes()
        parsed["file_sha256"] = hashlib.sha256(blob).hexdigest()
        parsed["file_bytes"] = len(blob)
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_write_neg_zero_parquet),
        pytest.raises(RustSnapshotError, match="negative zero"),
    ):
        neg_zero_store.prepare("synthetic", "zero_ds", zero_ds)
    assert neg_zero_backend.uploads == 0

    bomb_ds = Dataset.from_records("bomb", [{"s": "a"}])

    def _write_parquet_bomb(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        req = json.loads(payload)
        raw = _invoke(payload, invoke_cfg)
        parsed = json.loads(raw)
        pq_path = Path(req["staging_dir"]) / "data.parquet"
        arrow_schema = pa.schema([pa.field("s", pa.string(), nullable=False)])
        pq.write_table(
            pa.Table.from_pylist([{"s": "z" * 8192}], schema=arrow_schema),
            pq_path,
            compression="zstd",
        )
        blob = pq_path.read_bytes()
        parsed["file_sha256"] = hashlib.sha256(blob).hexdigest()
        parsed["file_bytes"] = len(blob)
        return json.dumps(parsed).encode("utf-8")

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_write_parquet_bomb),
        patch.object(pq.ParquetFile, "iter_batches", side_effect=AssertionError("must reject before iter_batches")),
        pytest.raises(RustSnapshotResourceError, match="memory budget"),
    ):
        rust_prepare_snapshot(
            bomb_ds,
            schema=None,
            staging_dir=_fresh_dir(tmp_path / "bomb_stage"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_memory_bytes=2048),
        )

    huge_rows = Dataset.from_records("huge", [{"a": i} for i in range(500)])
    with (
        patch.object(rust_snapshot_module, "_encode_cell_json", side_effect=AssertionError("must preflight before encoding cells")),
        patch.object(rust_snapshot_module, "_invoke", side_effect=AssertionError("must preflight before invoking worker")),
        pytest.raises(RustSnapshotResourceError, match="memory budget"),
    ):
        rust_prepare_snapshot(
            huge_rows,
            schema=None,
            staging_dir=_fresh_dir(tmp_path / "preflight_stage"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, max_memory_bytes=1024),
        )

    def _slow_then_return(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        time.sleep(0.18)
        return _invoke(payload, invoke_cfg)

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_slow_then_return),
        pytest.raises(RustSnapshotResourceError, match="deadline"),
    ):
        rust_prepare_snapshot(
            facts,
            schema=None,
            staging_dir=_fresh_dir(tmp_path / "deadline_after_invoke"),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            config=_rust_config(snapshot_binary, timeout_seconds=0.15),
        )
