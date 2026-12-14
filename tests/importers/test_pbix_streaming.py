from __future__ import annotations

import gc
import io
import json
import math
import struct
import time
import tracemalloc
from contextlib import closing, contextmanager
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from typing import Any

import pandas as pd
import pytest

from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression
from core.importers.powerbi import pbix_model
from core.importers.powerbi import pbix_model_worker as worker
from core.importers.powerbi.pbix_model import PbixModelError, decode_pbix_model
from core.materialize_powerbi import HydrationLimits, ParquetDataset
from core.security.credential_safety import CredentialScanReport

_PINS = {"pbixray": "0.15.5"}
_SCAN = CredentialScanReport(scanned_files=1).to_dict()


def _header() -> bytes:
    return json.dumps({"protocol": worker.PROTOCOL, "versions": _PINS}).encode() + b"\n"


def _mock_stream(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, raw: bytes
) -> Path:
    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))

    @contextmanager
    def fake_stream(
        command: list[str], *, input_bytes: bytes, timeout_seconds: float, max_output_bytes: int
    ) -> Any:
        bounded = pbix_model._BoundedStream(
            io.BytesIO(raw),
            max_output_bytes=max_output_bytes,
            deadline=time.monotonic() + timeout_seconds,
        )
        yield pbix_model._WorkerSession(bounded, lambda: None)

    monkeypatch.setattr(pbix_model, "_stream_worker", fake_stream)
    path = tmp_path / "model.pbix"
    path.touch()
    return path


def test_binary_columnar_roundtrip_all_types_and_snapshot_parity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    columns = [
        {"name": "i8", "dataType": "int64"},
        {"name": "i16", "dataType": "int64"},
        {"name": "i32", "dataType": "int64"},
        {"name": "i64", "dataType": "int64"},
        {"name": "dbl", "dataType": "double"},
        {"name": "dec", "dataType": "decimal"},
        {"name": "flag", "dataType": "boolean"},
        {"name": "cat", "dataType": "string"},
        {"name": "txt", "dataType": "string"},
        {"name": "all_null", "dataType": "string"},
        {"name": "day", "dataType": "dateTime"},
        {"name": "ts", "dataType": "dateTime"},
    ]
    model = {
        "tables": [{"name": "Facts", "columns": columns, "measures": [], "partitions": [{}]}],
        "relationships": [],
        "expressions": [],
    }
    frame = pd.DataFrame(
        {
            "i8": pd.Series([1, -2, None], dtype="Int64"),
            "i16": pd.Series([500, -1000, 12], dtype="int64"),
            "i32": pd.Series([100_000, -200_000, None], dtype="Int64"),
            "i64": pd.Series([5_000_000_000, -5_000_000_000, 0], dtype="int64"),
            "dbl": pd.Series([-0.0, 3.25, float("nan")], dtype="float64"),
            "dec": pd.Series([Decimal("12.3400"), Decimal("-0.0"), None], dtype="object"),
            "flag": pd.Series([True, False, None], dtype="boolean"),
            "cat": pd.Categorical(["East", "West", None]),
            "txt": pd.Series(["alpha", None, "gamma-ñ"], dtype="object"),
            "all_null": pd.Series([None, None, None], dtype="object"),
            "day": pd.Series(
                [datetime(2025, 1, 1), datetime(2025, 1, 2), datetime(2025, 1, 3)],
                dtype="datetime64[s]",
            ),
            "ts": pd.Series(
                [datetime(2025, 1, 1, 0, 0, 0), datetime(2025, 1, 2, 13, 45, 0, 125000), None],
                dtype="datetime64[us]",
            ),
        }
    )
    col_names = [c["name"] for c in columns]
    kinds = [c["dataType"] for c in columns]
    batch = worker._encode_batch(frame, col_names, kinds, {}, {})
    raw = _header() + json.dumps([model, [3], _SCAN]).encode() + b"\n" + batch
    path = _mock_stream(monkeypatch, tmp_path, raw)

    _, hydration = decode_pbix_model(path)
    ds = hydration.datasets["Facts"]
    assert isinstance(ds, ParquetDataset)
    assert isinstance(ds, Dataset)
    assert ds.row_count == 3
    assert len(ds.rows) == 3
    assert ds.whole_day_columns == frozenset({"day"})
    rows = list(ds.rows)
    assert rows[0] == {
        "i8": 1,
        "i16": 500,
        "i32": 100_000,
        "i64": 5_000_000_000,
        "dbl": 0.0,
        "dec": 12.34,
        "flag": True,
        "cat": "East",
        "txt": "alpha",
        "all_null": None,
        "day": "2025-01-01T00:00:00",
        "ts": "2025-01-01T00:00:00",
    }
    assert math.copysign(1.0, rows[0]["dbl"]) == 1.0
    assert math.copysign(1.0, rows[1]["dec"]) == 1.0
    assert rows[1]["ts"] == "2025-01-02T13:45:00.125000"
    assert rows[2]["i8"] is None and rows[2]["dbl"] is None and rows[2]["flag"] is None
    assert rows[2]["cat"] is None and rows[2]["txt"] == "gamma-ñ" and rows[2]["ts"] is None
    assert ds.rows[-1] == rows[2]
    assert ds.rows[1:3] == (rows[1], rows[2])

    backend_pq = InMemoryObjectBackend()
    storage_pq = DatasetSnapshotStorage(backend_pq, staging_directory=tmp_path / "snap_pq")
    prepared_pq = storage_pq.prepare("tenant-a", "Facts", ds)

    plain = Dataset("Facts", ds.columns, tuple(rows))
    backend_mem = InMemoryObjectBackend()
    storage_mem = DatasetSnapshotStorage(backend_mem, staging_directory=tmp_path / "snap_mem")
    prepared_mem = storage_mem.prepare("tenant-a", "Facts", plain, schema=prepared_pq.manifest.schema)

    assert prepared_pq.manifest.logical_content_sha256 == prepared_mem.manifest.logical_content_sha256
    assert prepared_pq.manifest.total_rows == 3
    loaded = storage_pq.load(
        "tenant-a",
        prepared_pq.manifest,
        dataset_name="Facts",
        manifest_sha256=prepared_pq.manifest_sha256,
    )
    assert loaded.rows == tuple(rows)
    hydration.close()


@pytest.mark.parametrize(
    ("kind", "payload"),
    [
        ("int64", bytes((worker.ENC_BOOL, 0, 1))),
        ("int64", bytes((worker.ENC_INT, 2, 1, 0))),
        ("int64", bytes((worker.ENC_INT, 0, 3, 0, 0, 0))),
        ("double", bytes((worker.ENC_FLOAT64, 0)) + struct.pack("<d", float("nan"))),
        ("double", bytes((worker.ENC_FLOAT64, 0)) + struct.pack("<d", float("inf"))),
        ("boolean", bytes((worker.ENC_BOOL, 0, 2))),
        (
            "string",
            bytes((worker.ENC_UTF8_FLAT, 0)) + struct.pack("<ii", 0, 2) + b"\xff\xfe",
        ),
        (
            "string",
            bytes((worker.ENC_UTF8_DICT,))
            + struct.pack("<I", 1)
            + struct.pack("<ii", 0, 1)
            + b"a"
            + struct.pack("<i", 1),
        ),
        (
            "string",
            bytes((worker.ENC_UTF8_DICT,))
            + struct.pack("<I", 1)
            + struct.pack("<ii", 0, 1)
            + b"a"
            + struct.pack("<i", -2),
        ),
        (
            "dateTime",
            bytes((worker.ENC_DATETIME, 0, 0)) + struct.pack("<q", 10**15),
        ),
        ("int64", bytes((worker.ENC_INT, 0, 1, 7, 99))),
        ("int64", bytes((99,))),
    ],
)
def test_malformed_binary_batches_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, kind: str, payload: bytes
) -> None:
    model = {
        "tables": [
            {
                "name": "T",
                "columns": [{"name": "A", "dataType": kind}],
                "measures": [],
                "partitions": [{}],
            }
        ],
        "relationships": [],
        "expressions": [],
    }
    frame = worker.BATCH_MAGIC + struct.pack("<II", 1, len(payload)) + payload
    raw = _header() + json.dumps([model, [1], _SCAN]).encode() + b"\n" + frame
    path = _mock_stream(monkeypatch, tmp_path, raw)
    with pytest.raises(PbixModelError, match="^pbix_model_invalid$"):
        decode_pbix_model(path)


def test_synthetic_large_model_streams_with_bounded_parent_memory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    total_rows = 2_000_000
    batch_rows = 65_536
    script = tmp_path / "synthetic_large_worker.py"
    script.write_text(
        "import json, struct, sys\n"
        "import numpy as np\n"
        f"sys.path.insert(0, {str(Path(__file__).resolve().parents[2])!r})\n"
        "from core.importers.powerbi import pbix_model_worker as w\n"
        "from core.security.credential_safety import CredentialScanReport\n"
        "limits = json.loads(sys.stdin.buffer.read())\n"
        "out = sys.stdout.buffer\n"
        f"total_rows = {total_rows}\n"
        f"batch_rows = {batch_rows}\n"
        "header = {'protocol': w.PROTOCOL, 'versions': {'pbixray': '0.15.5'}}\n"
        "out.write(json.dumps(header).encode() + b'\\n')\n"
        "model = {\n"
        "    'tables': [{\n"
        "        'name': 'BigFact',\n"
        "        'columns': [\n"
        "            {'name': 'id', 'dataType': 'int64'},\n"
        "            {'name': 'region', 'dataType': 'string'},\n"
        "            {'name': 'amount', 'dataType': 'double'},\n"
        "            {'name': 'active', 'dataType': 'boolean'},\n"
        "            {'name': 'day', 'dataType': 'dateTime'},\n"
        "        ],\n"
        "        'measures': [],\n"
        "        'partitions': [{'name': 'p', 'mode': 'import', 'source': {'type': 'm', 'expression': 'x'}}],\n"
        "    }],\n"
        "    'relationships': [],\n"
        "    'expressions': [],\n"
        "}\n"
        "scan = CredentialScanReport(scanned_files=1).to_dict()\n"
        "out.write(json.dumps([model, [total_rows], scan]).encode() + b'\\n')\n"
        "out.flush()\n"
        "dict_offsets = struct.pack('<5i', 0, 5, 10, 14, 18)\n"
        "dict_data = b'NorthSouthEastWest'\n"
        "dict_prefix = bytes((w.ENC_UTF8_DICT,)) + struct.pack('<I', 4) + dict_offsets + dict_data\n"
        "sent = 0\n"
        "base_day = 1735689600\n"
        "while sent < total_rows:\n"
        "    n = min(batch_rows, total_rows - sent)\n"
        "    ids = np.arange(sent, sent + n, dtype='<i4')\n"
        "    codes = (ids % 4).astype('<i4')\n"
        "    amounts = ((ids % 100) + 0.5).astype('<f8')\n"
        "    flags = (ids % 2).astype(np.uint8)\n"
        "    days = (base_day + (ids % 30).astype('<i8') * 86400).astype('<i8')\n"
        "    payload = (\n"
        "        bytes((w.ENC_INT, 0, 4)) + ids.tobytes()\n"
        "        + dict_prefix + codes.tobytes()\n"
        "        + bytes((w.ENC_FLOAT64, 0)) + amounts.tobytes()\n"
        "        + bytes((w.ENC_BOOL, 0)) + flags.tobytes()\n"
        "        + bytes((w.ENC_DATETIME, 0, 0)) + days.tobytes()\n"
        "    )\n"
        "    out.write(w.BATCH_MAGIC + struct.pack('<II', n, len(payload)) + payload)\n"
        "    out.flush()\n"
        "    sent += n\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(pbix_model, "_WORKER", script)
    monkeypatch.setattr(pbix_model, "_versions", lambda: dict(_PINS))
    fake_pbix = tmp_path / "synthetic_large.pbix"
    fake_pbix.touch()

    gc.collect()
    tracemalloc.start()
    try:
        _, hydration = decode_pbix_model(
            fake_pbix,
            HydrationLimits(
                max_rows=50_000_000,
                max_cells=2_000_000_000,
                max_output_bytes=4 * 1024**3,
                max_seconds=120.0,
            ),
        )
        current_bytes, peak_bytes = tracemalloc.get_traced_memory()
    finally:
        tracemalloc.stop()

    try:
        ds = hydration.datasets["BigFact"]
        assert isinstance(ds, ParquetDataset)
        assert ds.row_count == total_rows
        assert len(ds.rows) == total_rows
        assert ds.whole_day_columns == frozenset({"day"})
        assert current_bytes < 16 * 1024 * 1024
        assert peak_bytes < 64 * 1024 * 1024

        backend = InMemoryObjectBackend()
        storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "snap")
        import hashlib
        from dataclasses import asdict

        from apps.dataviz_service.storage.postgres import (
            DatasetFileReference,
            DatasetManifest,
            DatasetPhysicalField,
        )
        from apps.dataviz_service.storage.snapshots import canonical_json

        fields = tuple(
            DatasetPhysicalField(col, kind, True)
            for col, kind in zip(ds.columns, ds.column_types, strict=True)
        )
        file_ref = DatasetFileReference(
            f"tenants/tenant-a/datasets/blobs/sha256/{ds.file_sha256[:2]}/{ds.file_sha256}.parquet",
            ds.file_sha256,
            ds.file_bytes,
            ds.row_count,
        )
        manifest = DatasetManifest(
            "tenant-a", "BigFact", fields, ds.file_sha256, (file_ref,), ds.row_count, ()
        )
        digest = hashlib.sha256(canonical_json(asdict(manifest))).hexdigest()
        from apps.dataviz_service.migration_job import _LocalParquetStore

        local_store = _LocalParquetStore({"BigFact": ds.parquet_path}, 4 * 1024**3)
        query = QuerySpec(
            from_datasource="BigFact",
            group_by=[Expression(kind="field_ref", name="region")],
            select=[
                SelectItem(Expression(kind="field_ref", name="region"), alias="region"),
                SelectItem(
                    Expression(
                        kind="agg", name="sum", children=(Expression(kind="field_ref", name="amount"),)
                    ),
                    alias="total_amount",
                ),
                SelectItem(
                    Expression(
                        kind="agg", name="count", children=(Expression(kind="field_ref", name="id"),)
                    ),
                    alias="cnt",
                ),
            ],
        )
        with closing(DuckDBQueryExecutor(work_dir=tmp_path / "duck")) as executor:
            result = executor.execute_snapshot(
                tenant_id="tenant-a",
                version_id="v1",
                query=query,
                model=None,
                principal=None,
                rls_roles=frozenset(),
                storage=local_store,
                manifest=manifest,
                dataset_name="BigFact",
                manifest_sha256=digest,
            )
        by_region = {row["region"]: (row["cnt"], row["total_amount"]) for row in result.rows}
        assert set(by_region) == {"North", "South", "East", "West"}
        assert sum(cnt for cnt, _ in by_region.values()) == total_rows
        expected_total = sum((i % 100) + 0.5 for i in range(100)) * (total_rows // 100)
        assert math.isclose(sum(tot for _, tot in by_region.values()), expected_total, rel_tol=1e-12)
        assert storage.max_snapshot_bytes > 0
    finally:
        hydration.close()
