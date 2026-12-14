from __future__ import annotations

import hashlib
import io
import json
import logging
import math
import os
import subprocess
import sys
import time
from dataclasses import asdict, replace
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from typing import Any
from unittest.mock import patch

import pandas as pd
import pyarrow as pa
import pyarrow.ipc as pa_ipc
import pyarrow.parquet as pq
import pytest

from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
from apps.dataviz_service.storage import rust_snapshot as rust_snapshot_module
from apps.dataviz_service.storage import snapshots as snapshots_module
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import DatasetFileReference, DatasetPhysicalField
from apps.dataviz_service.storage.rust_snapshot import (
    RustSnapshotConfig,
    RustSnapshotError,
    RustSnapshotResourceError,
    RustSnapshotUnsupported,
    RustSnapshotValidationError,
    _invoke,
    rust_load_snapshot,
)
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, canonical_json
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


def _assert_datasets_identical(left: Dataset, right: Dataset) -> None:
    assert left.name == right.name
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


def test_cross_writer_reader_parity_and_duckdb_execution(
    snapshot_binary: Path,
    tmp_path: Path,
) -> None:
    backend = CountingBackend()
    py_store = DatasetSnapshotStorage(
        backend,
        staging_directory=tmp_path / "py",
        batch_rows=1,
        rust_config=RustSnapshotConfig(mode="python", read_mode="python"),
    )
    rs_store = DatasetSnapshotStorage(
        backend,
        staging_directory=tmp_path / "rs",
        batch_rows=1,
        rust_config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary),
    )

    datasets: list[tuple[Dataset, tuple[DatasetPhysicalField, ...] | None]] = [
        (_all_types_dataset(), None),
        (Dataset.from_records("empty", [], columns=["b", "a"]), None),
        (Dataset.from_records("all_null", [{"x": None}, {"x": pd.NA}, {"x": pd.NaT}]), None),
        (
            Dataset.from_records(
                "multi_batch_decimals",
                [
                    {"d": Decimal("12345678901234567890.1234")},
                    {"d": Decimal("-0.0001")},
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
    ]

    for idx, (dataset, explicit) in enumerate(datasets):
        py_prep = py_store.prepare("tenant", f"py-{idx}", dataset, schema=explicit)
        rs_prep = rs_store.prepare("tenant", f"rs-{idx}", dataset, schema=explicit)

        from_py_via_py = py_store.load(
            "tenant", py_prep.manifest, dataset_name=dataset.name, manifest_sha256=py_prep.manifest_sha256
        )
        from_py_via_rs = rs_store.load(
            "tenant", py_prep.manifest, dataset_name=dataset.name, manifest_sha256=py_prep.manifest_sha256
        )
        from_rs_via_py = py_store.load(
            "tenant", rs_prep.manifest, dataset_name=dataset.name, manifest_sha256=rs_prep.manifest_sha256
        )
        from_rs_via_rs = rs_store.load(
            "tenant", rs_prep.manifest, dataset_name=dataset.name, manifest_sha256=rs_prep.manifest_sha256
        )

        _assert_datasets_identical(from_py_via_rs, from_py_via_py)
        _assert_datasets_identical(from_rs_via_py, from_py_via_py)
        _assert_datasets_identical(from_rs_via_rs, from_py_via_py)

    ledger = Dataset.from_records(
        "ledger",
        [
            {"amount": Decimal("10.25"), "day": date(2026, 1, 1)},
            {"amount": Decimal("20.75"), "day": date(2026, 1, 2)},
        ],
    )
    ledger_rs = rs_store.prepare("tenant", "ledger", ledger)
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "duck")
    query = QuerySpec(
        from_datasource="ledger",
        select=[
            SelectItem(
                Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="amount"),)),
                alias="total",
            )
        ],
    )
    res_rs = executor.execute_snapshot(
        tenant_id="tenant",
        version_id="v1",
        query=query,
        model=None,
        principal=None,
        rls_roles=frozenset(),
        storage=rs_store,
        manifest=ledger_rs.manifest,
        dataset_name="ledger",
    )
    res_py = executor.execute_snapshot(
        tenant_id="tenant",
        version_id="v1",
        query=query,
        model=None,
        principal=None,
        rls_roles=frozenset(),
        storage=py_store,
        manifest=ledger_rs.manifest,
        dataset_name="ledger",
    )
    assert res_rs.rows == res_py.rows == ({"total": Decimal("31.00")},)


def test_shadow_read_mode_parity_and_logging(
    snapshot_binary: Path,
    tmp_path: Path,
    caplog: pytest.LogCaptureFixture,
) -> None:
    backend = CountingBackend()
    cfg = RustSnapshotConfig(mode="rust", read_mode="shadow", binary=snapshot_binary)
    store = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "shadow", batch_rows=2, rust_config=cfg)
    dataset = _all_types_dataset()
    prepared = store.prepare("tenant", "orders", dataset)

    with caplog.at_level(logging.INFO, logger=snapshots_module.__name__):
        caplog.clear()
        loaded = store.load(
            "tenant",
            prepared.manifest,
            dataset_name="all_types",
            manifest_sha256=prepared.manifest_sha256,
        )
    assert len(loaded.rows) == 3
    assert not any("snapshot_load.shadow_" in rec.message for rec in caplog.records)

    with (
        caplog.at_level(logging.INFO, logger=snapshots_module.__name__),
        patch.object(snapshots_module, "rust_load_snapshot", side_effect=RustSnapshotUnsupported("unsupported")),
    ):
        caplog.clear()
        loaded_unsup = store.load(
            "tenant",
            prepared.manifest,
            dataset_name="all_types",
            manifest_sha256=prepared.manifest_sha256,
        )
    _assert_datasets_identical(loaded_unsup, loaded)
    assert any("snapshot_load.shadow_unsupported" in rec.message for rec in caplog.records)

    with (
        caplog.at_level(logging.WARNING, logger=snapshots_module.__name__),
        patch.object(snapshots_module, "rust_load_snapshot", side_effect=RustSnapshotError("crash")),
    ):
        caplog.clear()
        loaded_fail = store.load(
            "tenant",
            prepared.manifest,
            dataset_name="all_types",
            manifest_sha256=prepared.manifest_sha256,
        )
    _assert_datasets_identical(loaded_fail, loaded)
    assert any("snapshot_load.shadow_failed" in rec.message for rec in caplog.records)

    mismatched_rows = tuple(reversed(loaded.rows))
    with (
        caplog.at_level(logging.WARNING, logger=snapshots_module.__name__),
        patch.object(snapshots_module, "rust_load_snapshot", return_value=mismatched_rows),
    ):
        caplog.clear()
        loaded_mis = store.load(
            "tenant",
            prepared.manifest,
            dataset_name="all_types",
            manifest_sha256=prepared.manifest_sha256,
        )
    _assert_datasets_identical(loaded_mis, loaded)
    assert any("snapshot_load.shadow_mismatch" in rec.message for rec in caplog.records)


def test_native_load_fail_closed_security_integrity_and_budgets(
    snapshot_binary: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    backend = CountingBackend()
    cfg = RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary)
    store = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "store", batch_rows=2, rust_config=cfg)
    dataset = Dataset.from_records("facts", [{"x": 1, "s": "alpha"}, {"x": 2, "s": "beta"}])
    prepared = store.prepare("tenant-a", "facts", dataset)

    monkeypatch.setattr(
        DatasetSnapshotStorage,
        "_load_python",
        lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("unexpected python _load_python fallback")),
    )

    with pytest.raises(ValueError, match="tenant mismatch"):
        store.load(
            "tenant-b",
            prepared.manifest,
            dataset_name="facts",
            manifest_sha256=prepared.manifest_sha256,
        )

    with pytest.raises(ValueError, match="manifest digest mismatch"):
        store.load(
            "tenant-a",
            prepared.manifest,
            dataset_name="facts",
            manifest_sha256="0" * 64,
        )

    bad_ref_manifest = replace(
        prepared.manifest,
        files=(replace(prepared.manifest.files[0], reference="tenants/tenant-b/datasets/blobs/sha256/00/" + "0" * 64 + ".parquet"),),
    )
    bad_ref_sha = hashlib.sha256(canonical_json(asdict(bad_ref_manifest))).hexdigest()
    with pytest.raises(ValueError, match="object reference"):
        store.load("tenant-a", bad_ref_manifest, dataset_name="facts", manifest_sha256=bad_ref_sha)

    wrong_logical_manifest = replace(prepared.manifest, logical_content_sha256="f" * 64)
    wrong_logical_sha = hashlib.sha256(canonical_json(asdict(wrong_logical_manifest))).hexdigest()
    with pytest.raises(ValueError, match="logical"):
        store.load("tenant-a", wrong_logical_manifest, dataset_name="facts", manifest_sha256=wrong_logical_sha)

    blob_backend = CountingBackend()
    blob_store = DatasetSnapshotStorage(blob_backend, staging_directory=tmp_path / "blob_tamper", rust_config=cfg)
    blob_prep = blob_store.prepare("tenant-a", "facts", dataset)
    ref = blob_prep.manifest.files[0]
    blob_backend.delete(ref.reference)
    blob_backend.put_if_absent(ref.reference, b"x" * ref.bytes)
    with pytest.raises(ValueError, match="integrity"):
        blob_store.load("tenant-a", blob_prep.manifest, dataset_name="facts", manifest_sha256=blob_prep.manifest_sha256)

    for bad_cfg in [
        RustSnapshotConfig(mode="rust", read_mode="rust", binary=None),
        RustSnapshotConfig(mode="rust", read_mode="rust", binary=tmp_path / "missing.exe"),
    ]:
        with pytest.raises(RustSnapshotError):
            DatasetSnapshotStorage(backend, staging_directory=tmp_path / "bad_bin", rust_config=bad_cfg).load(
                "tenant-a",
                prepared.manifest,
                dataset_name="facts",
                manifest_sha256=prepared.manifest_sha256,
            )

    with (
        patch("subprocess.Popen", side_effect=OSError("spawn blocked")),
        pytest.raises(RustSnapshotError),
    ):
        store.load("tenant-a", prepared.manifest, dataset_name="facts", manifest_sha256=prepared.manifest_sha256)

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
        store.load("tenant-a", prepared.manifest, dataset_name="facts", manifest_sha256=prepared.manifest_sha256)

    schema_dicts = [asdict(f) for f in prepared.manifest.schema]
    bad_responses = [
        b"{",
        b'{"protocol":2,"status":"ok"}',
        b'{"protocol":1,"status":"weird"}',
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": schema_dicts,
                "logical_content_sha256": "0" * 64,
                "row_count": 2,
                "ipc_name": "verified.ipc",
                "ipc_sha256": "a" * 64,
                "ipc_bytes": 10,
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": schema_dicts,
                "logical_content_sha256": prepared.manifest.logical_content_sha256,
                "row_count": 99,
                "ipc_name": "verified.ipc",
                "ipc_sha256": "a" * 64,
                "ipc_bytes": 10,
            }
        ).encode("utf-8"),
        json.dumps(
            {
                "protocol": 1,
                "status": "ok",
                "schema": schema_dicts,
                "logical_content_sha256": prepared.manifest.logical_content_sha256,
                "row_count": 2,
                "ipc_name": "../escape.ipc",
                "ipc_sha256": "a" * 64,
                "ipc_bytes": 10,
            }
        ).encode("utf-8"),
    ]
    for raw in bad_responses:
        with (
            patch.object(rust_snapshot_module, "_invoke", return_value=raw),
            pytest.raises(RustSnapshotError),
        ):
            store.load("tenant-a", prepared.manifest, dataset_name="facts", manifest_sha256=prepared.manifest_sha256)

    staged_pq = tmp_path / "direct_part.parquet"
    arrow_schema = pa.schema(
        [
            pa.field("x", pa.int64(), nullable=False),
            pa.field("s", pa.string(), nullable=False),
        ]
    )
    pq.write_table(
        pa.Table.from_pylist([{"x": 1, "s": "alpha"}, {"x": 2, "s": "beta"}], schema=arrow_schema),
        staged_pq,
        compression="zstd",
    )
    pq_bytes = staged_pq.read_bytes()
    pq_sha = hashlib.sha256(pq_bytes).hexdigest()

    def _tamper_ipc(mode: str) -> Any:
        def _wrapped(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
            req = json.loads(payload)
            parsed = json.loads(_invoke(payload, invoke_cfg))
            out_dir = Path(req["output_dir"])
            ipc_path = out_dir / "verified.ipc"
            if mode == "extra_file":
                (out_dir / "rogue.txt").write_bytes(b"rogue")
            elif mode == "corrupt_ipc":
                ipc_path.write_bytes(b"not-an-ipc-stream")
            elif mode == "forged_rows":
                table = pa.Table.from_pylist(
                    [{"x": 999, "s": "forged"}, {"x": 2, "s": "beta"}],
                    schema=arrow_schema,
                )
                with pa.OSFile(str(ipc_path), "wb") as sink, pa_ipc.new_stream(sink, arrow_schema) as writer:
                    writer.write_table(table)
                raw_ipc = ipc_path.read_bytes()
                parsed["ipc_sha256"] = hashlib.sha256(raw_ipc).hexdigest()
                parsed["ipc_bytes"] = len(raw_ipc)
            return json.dumps(parsed).encode("utf-8")

        return _wrapped

    for mode in ("extra_file", "corrupt_ipc", "forged_rows"):
        out_dir = _fresh_dir(tmp_path / f"ipc_tamper_{mode}")
        with (
            patch.object(rust_snapshot_module, "_invoke", side_effect=_tamper_ipc(mode)),
            pytest.raises(RustSnapshotError),
        ):
            rust_load_snapshot(
                schema=prepared.manifest.schema,
                logical_content_sha256=prepared.manifest.logical_content_sha256,
                total_rows=2,
                files=((staged_pq, pq_sha, len(pq_bytes), 2),),
                max_snapshot_bytes=1024 * 1024,
                batch_rows=10,
                output_dir=out_dir,
                config=cfg,
            )

    bomb_pq = tmp_path / "bomb.parquet"
    bomb_schema = pa.schema([pa.field("s", pa.string(), nullable=False)])
    pq.write_table(
        pa.Table.from_pylist([{"s": "z" * 16_384}], schema=bomb_schema),
        bomb_pq,
        compression="zstd",
    )
    bomb_bytes = bomb_pq.read_bytes()
    bomb_sha = hashlib.sha256(bomb_bytes).hexdigest()
    bomb_meta = DatasetPhysicalField("s", "string", False)
    bomb_ds = Dataset.from_records("bomb", [{"s": "z" * 16_384}])
    bomb_digest = hashlib.sha256(b"".join(snapshots_module.canonical_frames((bomb_meta,), iter(bomb_ds.rows)))).hexdigest()
    with pytest.raises(RustSnapshotResourceError, match="memory budget"):
        rust_load_snapshot(
            schema=(bomb_meta,),
            logical_content_sha256=bomb_digest,
            total_rows=1,
            files=((bomb_pq, bomb_sha, len(bomb_bytes), 1),),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            output_dir=_fresh_dir(tmp_path / "load_bomb_out"),
            config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary, max_memory_bytes=2048),
        )

    with pytest.raises(RustSnapshotResourceError, match="(?i)cell"):
        rust_load_snapshot(
            schema=(bomb_meta,),
            logical_content_sha256=bomb_digest,
            total_rows=1,
            files=((bomb_pq, bomb_sha, len(bomb_bytes), 1),),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            output_dir=_fresh_dir(tmp_path / "load_cell_out"),
            config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary, max_cell_bytes=100),
        )

    with pytest.raises(RustSnapshotResourceError, match="row budget"):
        rust_load_snapshot(
            schema=prepared.manifest.schema,
            logical_content_sha256=prepared.manifest.logical_content_sha256,
            total_rows=2,
            files=((staged_pq, pq_sha, len(pq_bytes), 2),),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            output_dir=_fresh_dir(tmp_path / "load_row_out"),
            config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary, max_rows=1),
        )

    secret_path = str(tmp_path / "PRIVATE_LOAD_SECRET")
    slow_script = tmp_path / "slow_load.py"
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
            staging_directory=tmp_path / "load_timeout",
            rust_config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary, timeout_seconds=0.1),
        ).load("tenant-a", prepared.manifest, dataset_name="facts", manifest_sha256=prepared.manifest_sha256)
    assert secret_path not in str(exc_info.value)

    def _slow_ipc_return(payload: bytes, invoke_cfg: RustSnapshotConfig) -> bytes:
        time.sleep(0.18)
        return _invoke(payload, invoke_cfg)

    with (
        patch.object(rust_snapshot_module, "_invoke", side_effect=_slow_ipc_return),
        pytest.raises(RustSnapshotResourceError, match="deadline"),
    ):
        rust_load_snapshot(
            schema=prepared.manifest.schema,
            logical_content_sha256=prepared.manifest.logical_content_sha256,
            total_rows=2,
            files=((staged_pq, pq_sha, len(pq_bytes), 2),),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            output_dir=_fresh_dir(tmp_path / "load_post_deadline"),
            config=RustSnapshotConfig(mode="rust", read_mode="rust", binary=snapshot_binary, timeout_seconds=0.15),
        )

    assert not list((tmp_path / "store").iterdir())
    assert not list((tmp_path / "load_timeout").iterdir())

    tampered_file_ref = DatasetFileReference(
        reference=prepared.manifest.files[0].reference,
        sha256=prepared.manifest.files[0].sha256,
        bytes=prepared.manifest.files[0].bytes,
        rows=99,
    )
    bad_file_rows_manifest = replace(prepared.manifest, files=(tampered_file_ref,), total_rows=99)
    bad_file_rows_sha = hashlib.sha256(canonical_json(asdict(bad_file_rows_manifest))).hexdigest()
    with pytest.raises((RustSnapshotValidationError, ValueError), match="count mismatch"):
        store.load("tenant-a", bad_file_rows_manifest, dataset_name="facts", manifest_sha256=bad_file_rows_sha)

    with pytest.raises(RustSnapshotValidationError, match="row count mismatch"):
        rust_load_snapshot(
            schema=prepared.manifest.schema,
            logical_content_sha256=prepared.manifest.logical_content_sha256,
            total_rows=99,
            files=((staged_pq, pq_sha, len(pq_bytes), 2),),
            max_snapshot_bytes=1024 * 1024,
            batch_rows=10,
            output_dir=_fresh_dir(tmp_path / "load_row_mismatch_out"),
            config=cfg,
        )
