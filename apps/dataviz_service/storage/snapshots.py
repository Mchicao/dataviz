
from __future__ import annotations

import hashlib
import io
import json
import logging
import math
import os
import re
import secrets
import shutil
import stat
import struct
import time
from _thread import LockType
from collections import OrderedDict
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import asdict, dataclass, replace
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal, localcontext
from pathlib import Path
from sys import getsizeof
from tempfile import NamedTemporaryFile, TemporaryDirectory
from threading import Lock
from types import ModuleType
from typing import TYPE_CHECKING, Any, BinaryIO, Literal, cast
from weakref import WeakValueDictionary

from apps.dataviz_service.contracts import ResourceNotFoundError
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.backend import StreamingObjectBackend
from apps.dataviz_service.storage.postgres import (
    DatasetFileReference,
    DatasetManifest,
    DatasetPhysicalField,
)
from apps.dataviz_service.storage.rust_snapshot import (
    RustSnapshotConfig,
    RustSnapshotError,
    RustSnapshotResourceError,
    RustSnapshotUnsupported,
    RustSnapshotValidationError,
    rust_load_snapshot,
    rust_prepare_snapshot,
)
from core.contracts.dataset import Dataset

if TYPE_CHECKING:
    import numpy as np
    import pandas as pd

PhysicalType = Literal["boolean", "int64", "float64", "decimal", "string", "date", "timestamp"]
_LOGGER = logging.getLogger(__name__)
_QUERY_CACHE_MAX_ENTRIES = 32
_QUERY_CACHE_MAX_BYTES = 64 * 1024 * 1024
_DISK_ENTRY = re.compile(r"([0-9a-f]{32})-([0-9a-f]{64})-([0-9]+)")


def canonical_json(value: Any) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"),
                      ensure_ascii=False, allow_nan=False).encode("utf-8")


def manifest_from_dict(raw: Mapping[str, Any]) -> DatasetManifest:
    return DatasetManifest(**{**raw,
        "schema": tuple(DatasetPhysicalField(**field) for field in raw["schema"]),
        "files": tuple(DatasetFileReference(**file) for file in raw["files"])})


def _null(value: Any, pd: ModuleType) -> bool:
    return value is None or value is pd.NA or value is pd.NaT


def infer_schema(dataset: Dataset) -> tuple[DatasetPhysicalField, ...]:
    import pandas as pd

    fields = []
    for name in dataset.columns:
        values = [row[name] for row in dataset.rows if not _null(row[name], pd)]
        nullable = len(values) < len(dataset.rows) or not values
        kinds: set[PhysicalType] = set()
        for value in values:
            if isinstance(value, (datetime, pd.Timestamp)):
                kinds.add("timestamp")
            elif isinstance(value, Decimal):
                kinds.add("decimal")
            else:
                scalar_types: dict[type, PhysicalType] = {
                    bool: "boolean", int: "int64", float: "float64", str: "string", date: "date"}
                kind = scalar_types.get(type(value))
                if kind is None:
                    raise TypeError(f"Unsupported dataset scalar type: {type(value).__name__}")
                kinds.add(kind)
        if len(kinds) > 1:
            raise ValueError(f"Mixed physical types in {name!r}; explicit schema required")
        physical_kind: PhysicalType = next(iter(kinds)) if kinds else "string"
        options: dict[str, Any] = {}
        if physical_kind == "decimal":
            if any(not v.is_finite() for v in values):
                raise ValueError("Non-finite decimal")
            scale = max((max(0, -v.as_tuple().exponent) for v in values), default=0)
            integral = max((max(0, v.adjusted() + 1) for v in values), default=0)
            options = {"precision": max(1, integral + scale), "scale": scale}
        elif physical_kind == "timestamp":
            zones = {v.tzinfo is not None for v in values}
            if len(zones) > 1:
                raise ValueError("Mixed naive and aware timestamps")
            options = {"time_unit": "ns" if any(isinstance(v, pd.Timestamp) for v in values) else "us",
                       "timezone": "UTC" if True in zones else None}
        fields.append(DatasetPhysicalField(name, physical_kind, nullable, **options))
    return tuple(fields)


def _scalar(field: DatasetPhysicalField, value: Any, pd: ModuleType) -> tuple[Any, Any]:
    if _null(value, pd):
        if not field.nullable:
            raise ValueError(f"Non-nullable field {field.name!r}")
        return None, None
    kind = field.physical_type
    if kind == "boolean" and type(value) is bool:
        return value, value
    if kind == "string" and type(value) is str:
        return value, value
    if kind == "int64" and type(value) is int and -(2**63) <= value < 2**63:
        return value, str(value)
    if kind == "float64" and type(value) is float:
        if not math.isfinite(value):
            raise ValueError("Non-finite float")
        normalized = value if value else 0.0
        return normalized, struct.pack(">d", normalized).hex()
    if kind == "decimal" and isinstance(value, Decimal):
        if not value.is_finite():
            raise ValueError("Non-finite decimal")
        assert field.scale is not None and field.precision is not None
        with localcontext() as context:
            context.prec = max(80, len(value.as_tuple().digits) + field.scale + 1)
            normalized = value.quantize(Decimal(1).scaleb(-field.scale))
        if normalized != value or len(normalized.as_tuple().digits) > field.precision:
            raise ValueError("Decimal precision/scale overflow")
        if not normalized:
            normalized = normalized.copy_abs()
        return normalized, format(normalized, f".{field.scale}f")
    if kind == "date" and type(value) is date:
        return value, value.isoformat()
    if kind == "timestamp" and isinstance(value, (datetime, pd.Timestamp)):
        timestamp = pd.Timestamp(value)
        if (timestamp.tzinfo is not None) != (field.timezone == "UTC"):
            raise ValueError("Timestamp timezone mismatch")
        if field.timezone:
            timestamp = timestamp.tz_convert("UTC")
        if not 1 <= timestamp.year <= 9999:
            raise ValueError(f"Timestamp {field.name!r} outside the representable calendar range")
        digits = 9 if field.time_unit == "ns" else 6
        if digits == 6 and timestamp.nanosecond:
            raise ValueError("Timestamp precision loss")
        fraction = timestamp.microsecond * 1000 + timestamp.nanosecond
        text = timestamp.strftime("%Y-%m-%dT%H:%M:%S") + "." + f"{fraction:09d}"[:digits]
        return timestamp, text + ("Z" if field.timezone else "")
    raise ValueError(f"Value incompatible with physical field {field.name!r}: {kind}")


def canonical_frames(schema: tuple[DatasetPhysicalField, ...],
                     rows: Iterator[Mapping[str, Any]]) -> Iterator[bytes]:
    import pandas as pd

    yield b"dataviz-dataset-v1\n"
    schema_bytes = canonical_json([asdict(field) for field in schema])
    yield len(schema_bytes).to_bytes(8, "big") + schema_bytes
    expected = {field.name for field in schema}
    for row in rows:
        if set(row) != expected:
            raise ValueError("Dataset row/schema mismatch")
        encoded = canonical_json([_scalar(field, row[field.name], pd)[1] for field in schema])
        yield len(encoded).to_bytes(8, "big") + encoded


@dataclass(frozen=True)
class _Nanoseconds:
    series: pd.Series
    null_indices: np.ndarray

    def to_list(self) -> list[Any]:
        result = self.series.tolist()
        for index in self.null_indices:
            result[index] = None
        return result


_DecodedColumn = list[Any] | _Nanoseconds
_DecodedBatch = tuple[_DecodedColumn, ...]


def _decoded_size(batch: _DecodedBatch) -> int:
    size = getsizeof(batch)
    for column in batch:
        if isinstance(column, _Nanoseconds):
            size += getsizeof(column.series) + column.null_indices.nbytes
        else:
            size += getsizeof(column) + sum(map(getsizeof, column))
    return size


def _decode_column(field: DatasetPhysicalField, column: Any) -> tuple[_DecodedColumn, list[Any]]:
    import pandas as pd
    import pyarrow.compute as pc

    if column.null_count and not field.nullable:
        raise ValueError(f"Non-nullable field {field.name!r}")
    kind = field.physical_type
    if kind in {"string", "boolean"}:
        values = column.to_numpy(zero_copy_only=False).tolist()
        return values, values
    if kind == "int64":
        values = column.to_pandas(integer_object_nulls=True).tolist()
        return values, column.cast("string").to_numpy(zero_copy_only=False).tolist()
    if kind == "float64":
        finite = pc.call_function("is_finite", [column])
        if pc.call_function("all", [finite]).as_py() is False:
            raise ValueError("Non-finite float")
        values = column.to_pylist() if column.null_count else column.to_numpy().tolist()
        return values, [None if v is None else struct.pack(">d", v or 0.0).hex() for v in values]
    if kind == "date":
        return column.to_pylist(), column.cast("string").to_numpy(zero_copy_only=False).tolist()
    if kind == "decimal":
        column.validate(full=True)
        values = column.to_pylist()
        return values, [None if v is None else format(v, "f") for v in values]
    if field.time_unit == "ns":
        nulls = column.is_null().to_numpy(zero_copy_only=False).nonzero()[0]
        values = _Nanoseconds(column.to_pandas(), nulls)
        if values.series.isna().sum() != column.null_count:
            return values, [_scalar(field, value, pd)[1] for value in values.to_list()]
    else:
        values = column.to_pylist()
        if any(value is not None and value.year < 1000 for value in values):
            return values, [_scalar(field, value, pd)[1] for value in values]
    text = column.cast(f"timestamp[{field.time_unit}]").cast("string")
    encoded = pc.call_function("replace_substring", [text], pc.ReplaceSubstringOptions(" ", "T"))
    if field.timezone:
        encoded = pc.call_function("binary_join_element_wise", [encoded, "Z", ""])
    return values, encoded.to_numpy(zero_copy_only=False).tolist()


def _arrow_schema(schema: tuple[DatasetPhysicalField, ...]) -> Any:
    import pyarrow as pa

    types = {"boolean": pa.bool_(), "int64": pa.int64(), "float64": pa.float64(),
             "string": pa.string(), "date": pa.date32()}
    fields = []
    for field in schema:
        if field.physical_type == "decimal":
            dtype = pa.decimal128(field.precision, field.scale)
        elif field.physical_type == "timestamp":
            dtype = pa.timestamp(field.time_unit, tz=field.timezone)
        else:
            dtype = types[field.physical_type]
        fields.append(pa.field(field.name, dtype, nullable=field.nullable))
    return pa.schema(fields)


def _check_deadline(deadline: float | None) -> None:
    if deadline is not None and time.monotonic() > deadline:
        raise TimeoutError("Snapshot staging deadline exceeded")


class _DeadlineWriter:

    def __init__(self, target: BinaryIO, deadline: float | None) -> None:
        self._target = target
        self._deadline = deadline

    def write(self, data: bytes) -> int:
        _check_deadline(self._deadline)
        return self._target.write(data)


@contextmanager
def _acquired(lock: LockType, deadline: float | None) -> Iterator[None]:
    timeout = -1 if deadline is None else max(0.0, deadline - time.monotonic())
    if not lock.acquire(timeout=timeout):
        raise TimeoutError("Snapshot staging deadline exceeded")
    try:
        _check_deadline(deadline)
        yield
    finally:
        lock.release()


def _download(backend: StreamingObjectBackend, key: str, target: BinaryIO, size: int,
              deadline: float | None) -> int:
    _check_deadline(deadline)
    destination = target if deadline is None else cast(BinaryIO, _DeadlineWriter(target, deadline))
    count = backend.download_to(key, destination, max_bytes=size)
    _check_deadline(deadline)
    return count


def _hash_file(source: BinaryIO, deadline: float | None = None) -> tuple[str, int]:
    source.seek(0)
    digest = hashlib.sha256()
    size = 0
    while chunk := source.read(1024 * 1024):
        _check_deadline(deadline)
        digest.update(chunk)
        size += len(chunk)
    source.seek(0)
    return digest.hexdigest(), size


def _values_equal(left: Any, right: Any) -> bool:
    if type(left) is not type(right):
        return False
    if isinstance(left, Decimal) and isinstance(right, Decimal):
        return left.as_tuple() == right.as_tuple()
    return bool(left == right)


def _datasets_match(left: Dataset, right: Dataset) -> bool:
    if left.name != right.name or left.columns != right.columns or len(left.rows) != len(right.rows):
        return False
    for l_row, r_row in zip(left.rows, right.rows, strict=True):
        if l_row.keys() != r_row.keys():
            return False
        for key in l_row:
            lv, rv = l_row[key], r_row[key]
            if not _values_equal(lv, rv):
                return False
            if isinstance(lv, float) and math.copysign(1.0, lv) != math.copysign(1.0, rv):
                return False
    return True


def _parquet_outputs_match(expected_path: Path, candidate_path: Path) -> bool:
    import pyarrow.parquet as pq

    with pq.ParquetFile(expected_path) as expected_pf, pq.ParquetFile(candidate_path) as candidate_pf:
        if (
            expected_pf.metadata.num_rows != candidate_pf.metadata.num_rows
            or expected_pf.schema_arrow != candidate_pf.schema_arrow
        ):
            return False
        expected_rows = expected_pf.read().to_pylist()
        candidate_rows = candidate_pf.read().to_pylist()
    if len(expected_rows) != len(candidate_rows):
        return False
    for left, right in zip(expected_rows, candidate_rows, strict=True):
        if left.keys() != right.keys():
            return False
        if not all(_values_equal(left[key], right[key]) for key in left):
            return False
    return True


def _preparation_errors_compatible(expected: BaseException, candidate: BaseException) -> bool:
    if isinstance(expected, (TypeError, ValueError, OverflowError)):
        return isinstance(candidate, (RustSnapshotValidationError, RustSnapshotResourceError, TypeError, ValueError))
    return False


@dataclass(frozen=True)
class PreparedSnapshot:
    manifest: DatasetManifest
    manifest_sha256: str
    manifest_key: str
    dataset_name: str


@dataclass(frozen=True)
class _QuerySnapshot:
    files: tuple[bytes, ...]
    size: int
    generation: bytes
    batches: tuple[_DecodedBatch, ...] | None = None


@dataclass(frozen=True)
class StagedSnapshot:
    paths: tuple[Path, ...]
    identity: bytes | None
    revoked: Path | None = None

    def reusable(self) -> bool:
        return self.identity is not None and self.revoked is not None and not self.revoked.exists()


def _cache_directory(path: Path, *, forbidden_mode: int = 0, create: bool = False) -> None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        if not create:
            raise
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
        info = path.lstat()
    if (not stat.S_ISDIR(info.st_mode)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("Invalid snapshot cache directory")
    if forbidden_mode and os.name != "nt" and (
        info.st_uid != os.geteuid() or info.st_mode & forbidden_mode
    ):
        raise ValueError("Snapshot cache must be private to its owner")


def _cache_file(path: Path) -> os.stat_result:
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("Invalid snapshot cache file")
    return info


def _check_existing_file(path: Path) -> None:
    try:
        _cache_file(path)
    except FileNotFoundError:
        pass


def _lock_file(path: Path) -> BinaryIO:
    _check_existing_file(path)
    return path.open("a+b")


def _try_lock(handle: BinaryIO, shared: bool) -> bool:
    if os.name == "nt":
        import msvcrt

        slots = 1 << 30
        handle.seek(secrets.randbelow(slots) if shared else 0)
        try:
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1 if shared else slots)
        except PermissionError:
            return False
    else:
        import fcntl

        try:
            fcntl.flock(handle, (fcntl.LOCK_SH if shared else fcntl.LOCK_EX) | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
    return True


@contextmanager
def _disk_lock(path: Path, deadline: float | None, *, shared: bool = False) -> Iterator[None]:
    _check_deadline(deadline)
    with _lock_file(path) as handle:
        while not _try_lock(handle, shared):
            _check_deadline(deadline)
            time.sleep(0.005)
        _check_deadline(deadline)
        yield


if os.name == "nt":
    import ctypes
    import msvcrt

    class _FileBasicInfo(ctypes.Structure):
        _fields_ = [("creation", ctypes.c_int64), ("access", ctypes.c_int64),
                    ("write", ctypes.c_int64), ("change", ctypes.c_int64),
                    ("attributes", ctypes.c_uint32)]

    def _windows_change_time(path: Path) -> int:
        info = _FileBasicInfo()
        with path.open("rb") as source:
            handle = ctypes.c_void_p(msvcrt.get_osfhandle(source.fileno()))
            if not ctypes.windll.kernel32.GetFileInformationByHandleEx(
                handle, 0, ctypes.byref(info), ctypes.sizeof(info),
            ):
                raise ctypes.WinError()
        return info.change


def _file_stamp(path: Path, expected: DatasetFileReference) -> tuple[int, ...]:
    info = _cache_file(path)
    if info.st_size != expected.bytes:
        raise ValueError("Invalid staged snapshot file")
    changed = _windows_change_time(path) if os.name == "nt" else info.st_ctime_ns
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, changed


def _staged_identity(paths: tuple[Path, ...], manifest: DatasetManifest, digest: str) -> bytes:
    return canonical_json([digest, *(_file_stamp(path, file)
                                     for path, file in zip(paths, manifest.files, strict=True))])


def _tenant_key(tenant_id: str) -> str:
    return hashlib.sha256(tenant_id.encode("utf-8")).hexdigest()[:32]


class _SnapshotDiskCache:
    def __init__(self, root: Path, max_bytes: int, max_entries: int) -> None:
        self.root = root
        self.max_bytes = max_bytes
        self.max_entries = max_entries
        self._verified: OrderedDict[str, bytes] = OrderedDict()
        self._lock = Lock()

    def _check_root(self, *, create: bool = False) -> None:
        _cache_directory(self.root.parent, forbidden_mode=0o022, create=create)
        _cache_directory(self.root, forbidden_mode=0o077, create=create)

    def _remember(self, digest: str, identity: bytes) -> None:
        with self._lock:
            self._verified[digest] = hashlib.sha256(identity).digest()
            self._verified.move_to_end(digest)
            while len(self._verified) > self.max_entries:
                self._verified.popitem(last=False)

    def _lock_path(self, digest: str) -> Path:
        return self.root / f"{digest[:3]}.lock"

    def _entries(self) -> Iterator[tuple[Path, str, int]]:
        with os.scandir(self.root) as entries:
            for entry in entries:
                if (match := _DISK_ENTRY.fullmatch(entry.name)) and entry.is_dir(follow_symlinks=False):
                    _cache_directory(Path(entry.path))
                    yield Path(entry.path), match[2], int(match[3])

    def _remove_idle(self, path: Path, digest: str) -> bool:
        with _lock_file(self._lock_path(digest)) as handle:
            if not _try_lock(handle, False):
                return False
            shutil.rmtree(path)
            return True

    def generation(self, tenant_id: str, deadline: float | None) -> bytes:
        path = self.root / f"{_tenant_key(tenant_id)}.generation"
        try:
            self._check_root()
            _cache_file(path)
        except FileNotFoundError:
            return b""
        with _disk_lock(self.root / "index.lock", deadline, shared=True):
            with path.open("rb") as source:
                token = source.read(17)
            if len(token) != 16:
                raise ValueError("Invalid snapshot cache generation")
            return token

    def evict_tenant(self, tenant_id: str) -> None:
        self._check_root(create=True)
        tenant = _tenant_key(tenant_id)
        with _disk_lock(self.root / "index.lock", None):
            generation = self.root / f"{tenant}.generation"
            _check_existing_file(generation)
            pending = NamedTemporaryFile(dir=self.root, delete=False)
            try:
                with pending:
                    pending.write(secrets.token_bytes(16))
                Path(pending.name).replace(generation)
            finally:
                Path(pending.name).unlink(missing_ok=True)
            for path, digest, _ in self._entries():
                if path.name.startswith(tenant + "-"):
                    try:
                        (path / "revoked").touch(exist_ok=False)
                    except FileExistsError:
                        _cache_file(path / "revoked")
                    self._remove_idle(path, digest)

    def _reserve(self, target: Path, size: int, deadline: float) -> bool:
        with _disk_lock(self.root / "index.lock", deadline):
            if target.exists():
                _cache_directory(target)
                shutil.rmtree(target)
            entries = list(self._entries())
            excess = size + sum(entry[2] for entry in entries) - self.max_bytes
            count = len(entries)
            if excess > 0 or count >= self.max_entries:
                for path, digest, cost in sorted(entries, key=lambda entry: entry[0].stat().st_mtime_ns):
                    _check_deadline(deadline)
                    if self._remove_idle(path, digest):
                        excess -= cost
                        count -= 1
                        if excess <= 0 and count < self.max_entries:
                            break
                else:
                    return False
            target.mkdir(mode=0o700)
            return True

    def _read(self, target: Path, manifest: DatasetManifest, digest: str,
              deadline: float) -> StagedSnapshot | None:
        files = target / "files"
        paths = tuple(files / f"part-{i}.parquet" for i in range(len(manifest.files)))
        try:
            _cache_directory(target)
            revoked = target / "revoked"
            if revoked.exists():
                return None
            _cache_directory(files)
            identity = _staged_identity(paths, manifest, digest)
            _cache_file(files / "verified")
            with (files / "verified").open("rb") as marker:
                if marker.read(len(identity) + 1) != identity:
                    return None
            with self._lock:
                trusted = self._verified.get(digest) == hashlib.sha256(identity).digest()
                if trusted:
                    self._verified.move_to_end(digest)
            if not trusted:
                for path, file in zip(paths, manifest.files, strict=True):
                    with path.open("rb") as source:
                        if _hash_file(source, deadline) != (file.sha256, file.bytes):
                            return None
                self._remember(digest, identity)
            os.utime(target)
            _check_deadline(deadline)
            return StagedSnapshot(paths, identity, revoked)
        except (FileNotFoundError, ValueError):
            return None

    @contextmanager
    def lease(self, manifest: DatasetManifest, digest: str, deadline: float,
              stage: Callable[[Path, bool], tuple[Path, ...]]) -> Iterator[StagedSnapshot]:
        self._check_root(create=True)
        size = sum(file.bytes for file in manifest.files)
        target = self.root / f"{_tenant_key(manifest.tenant_id)}-{digest}-{size}"
        lock = self._lock_path(digest)
        try:
            with _disk_lock(lock, deadline, shared=True):
                existing = self._read(target, manifest, digest, deadline)
                if existing is not None:
                    yield existing
                    return
            with _disk_lock(lock, deadline):
                existing = self._read(target, manifest, digest, deadline)
                if existing is not None:
                    yield existing
                    return
                damaged = target.exists()
                if not self._reserve(target, size, deadline):
                    with TemporaryDirectory(dir=self.root.parent) as directory:
                        yield StagedSnapshot(stage(Path(directory), damaged), None)
                    return
                try:
                    pending = target / "pending"
                    pending.mkdir()
                    paths = stage(pending, damaged)
                    identity = _staged_identity(paths, manifest, digest)
                    (pending / "verified").write_bytes(identity)
                    _check_deadline(deadline)
                    files = target / "files"
                    pending.rename(files)
                except BaseException:
                    with _disk_lock(self.root / "index.lock", None):
                        shutil.rmtree(target)
                    raise
                self._remember(digest, identity)
                yield StagedSnapshot(tuple(files / path.name for path in paths), identity,
                                     target / "revoked")
        finally:
            if (target / "revoked").exists():
                with _disk_lock(self.root / "index.lock", None):
                    if (target / "revoked").exists():
                        self._remove_idle(target, digest)


class DatasetSnapshotStorage:

    def __init__(self, backend: StreamingObjectBackend, *,
                 staging_directory: Path = Path(".cache/dataset_snapshots"),
                 max_snapshot_bytes: int = 1024**3,
                 max_cache_bytes: int | None = None,
                 max_cache_entries: int = _QUERY_CACHE_MAX_ENTRIES,
                 max_disk_cache_bytes: int = 4 * 1024**3,
                 max_disk_cache_entries: int = 1024,
                 batch_rows: int = 8192,
                 row_group_rows: int = 122_880,
                 row_group_bytes: int = 64 * 1024**2,
                 rust_config: RustSnapshotConfig | None = None) -> None:
        if any(type(v) is not int or v < 1 for v in (
            max_snapshot_bytes, batch_rows, row_group_rows, row_group_bytes,
        )):
            raise ValueError("Snapshot budgets must be positive")
        budgets = (max_cache_entries, max_disk_cache_bytes, max_disk_cache_entries)
        if max_cache_bytes is not None:
            budgets = (*budgets, max_cache_bytes)
        if any(type(v) is not int or v < 0 for v in budgets):
            raise ValueError("Snapshot cache budgets must be non-negative integers")
        self.backend = backend
        self.staging_directory = staging_directory
        self.max_snapshot_bytes = max_snapshot_bytes
        self.max_cache_bytes = max_cache_bytes
        self.max_cache_entries = max_cache_entries
        self.disk_cache = _SnapshotDiskCache(staging_directory / "verified", max_disk_cache_bytes,
                                             max_disk_cache_entries)
        self.batch_rows = batch_rows
        self.row_group_rows = row_group_rows
        self.row_group_bytes = row_group_bytes
        self.rust_config = rust_config
        self._query_cache: OrderedDict[tuple[str, str], _QuerySnapshot] = OrderedDict()
        self._query_loads: WeakValueDictionary[tuple[str, str], LockType] = WeakValueDictionary()
        self._query_cache_bytes = 0
        self._query_cache_lock = Lock()

    def _resolve_rust_config(self) -> RustSnapshotConfig:
        return self.rust_config if self.rust_config is not None else RustSnapshotConfig.from_environment()

    @staticmethod
    def _prefix(tenant_id: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", tenant_id):
            raise ValueError("Invalid dataset tenant")
        return f"tenants/{tenant_id}/datasets"

    def _collection_fence_key(self, tenant_id: str) -> str:
        self._prefix(tenant_id)
        return f"tenants/{tenant_id}/dataset-gc/fence.json"

    def assert_publication_unfenced(self, tenant_id: str) -> None:
        if self.backend.exists(self._collection_fence_key(tenant_id)):
            raise RuntimeMaterializationError(
                "Dataset snapshot collection is fenced; recovery requires collector quiescence.")

    @staticmethod
    def _collection_fence_body(tenant_id: str, owner: str) -> bytes:
        return canonical_json({"format_version": 1, "tenant_id": tenant_id, "owner": owner})

    def begin_collection(self, tenant_id: str) -> str:
        owner = secrets.token_hex(32)
        key = self._collection_fence_key(tenant_id)
        body = self._collection_fence_body(tenant_id, owner)
        try:
            created = self.backend.put_if_absent(key, body)
        except BaseException:
            self.abort_collection(tenant_id, owner)
            raise
        if not created:
            raise RuntimeMaterializationError(
                "Dataset snapshot collection is fenced; recovery requires collector quiescence.")
        try:
            self._verify_collection_fence(tenant_id, owner)
        except BaseException:
            self.abort_collection(tenant_id, owner)
            raise
        return owner

    def _verify_collection_fence(self, tenant_id: str, owner: str) -> None:
        if self.backend.get(self._collection_fence_key(tenant_id)) != self._collection_fence_body(tenant_id, owner):
            raise RuntimeMaterializationError("Dataset snapshot collection fence ownership mismatch.")

    def finish_collection(self, tenant_id: str, owner: str) -> None:
        self._verify_collection_fence(tenant_id, owner)
        self.backend.delete(self._collection_fence_key(tenant_id))

    def abort_collection(self, tenant_id: str, owner: str) -> None:
        try:
            self.finish_collection(tenant_id, owner)
        except ResourceNotFoundError:
            pass
        except Exception:
            _LOGGER.exception("snapshot_gc_fence_cleanup_failed tenant=%s", tenant_id)

    def _uploaded_snapshots(self, tenant_id: str) -> dict[str, datetime]:
        prefix = self._prefix(tenant_id) + "/"
        listing = getattr(self.backend, "list_uploaded", None)
        return (listing(prefix) if listing is not None else
                dict.fromkeys(self.backend.list(prefix), datetime.now(UTC)))

    def _retained_snapshot_keys(
        self, tenant_id: str, bound: set[str], uploaded: Mapping[str, datetime], cutoff: datetime,
        observed: dict[tuple[str, datetime], set[str]],
    ) -> set[str]:
        prefix = self._prefix(tenant_id)
        reachable = set(bound)
        for key, uploaded_at in uploaded.items():
            if key in bound or uploaded_at <= cutoff:
                continue
            if not key.startswith((prefix + "/logical/", prefix + "/manifests/")):
                continue
            identity = (key, uploaded_at)
            if identity not in observed:
                body = self.backend.get(key)
                manifest = manifest_from_dict(json.loads(body))
                if manifest.tenant_id != tenant_id:
                    raise ValueError("GC retained manifest tenant mismatch")
                references = {file.reference for file in manifest.files}
                if key.startswith(prefix + "/logical/"):
                    references.add(f"{prefix}/manifests/{hashlib.sha256(body).hexdigest()}.json")
                observed[identity] = references
            reachable.update(observed[identity])
        return reachable

    def scan_unreachable(
        self, tenant_id: str, reachable: set[str], *, as_of: datetime, grace: timedelta,
    ) -> tuple[dict[str, datetime], dict[tuple[str, datetime], set[str]]]:
        prefix = self._prefix(tenant_id)
        logger = logging.getLogger("dataviz_service.storage.lifecycle")
        uploaded = self._uploaded_snapshots(tenant_id)
        cutoff = as_of - grace
        observed: dict[tuple[str, datetime], set[str]] = {}
        retained = self._retained_snapshot_keys(tenant_id, reachable, uploaded, cutoff, observed)
        candidates: dict[str, datetime] = {}
        self.staging_directory.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=self.staging_directory) as directory:
            for key, uploaded_at in sorted(uploaded.items()):
                if key in retained or uploaded_at > cutoff:
                    logger.info("snapshot_gc_skip tenant=%s key=%s reason=%s", tenant_id, key,
                                "reachable" if key in retained else "grace")
                    continue
                relative = key.removeprefix(prefix + "/")
                match = re.fullmatch(r"(?:blobs/sha256/[0-9a-f]{2}/([0-9a-f]{64})\.parquet|manifests/([0-9a-f]{64})\.json|logical/([0-9a-f]{64})\.json)", relative)
                if match is None:
                    logger.warning("snapshot_gc_skip tenant=%s key=%s reason=unknown_key", tenant_id, key)
                    continue
                with (Path(directory) / "verify-gc").open("w+b") as target:
                    self.backend.download_to(key, target, max_bytes=self.max_snapshot_bytes)
                    digest, size = _hash_file(target)
                    if match[3] is not None:
                        target.seek(0)
                        manifest = manifest_from_dict(json.load(target))
                        body = canonical_json(asdict(manifest))
                        if (manifest.tenant_id != tenant_id
                                or manifest.logical_content_sha256 != match[3]
                                or hashlib.sha256(body).hexdigest() != digest):
                            raise ValueError("GC logical index integrity mismatch")
                        manifest_key = f"{prefix}/manifests/{digest}.json"
                        self._verify(manifest_key, digest, size, Path(directory) / "verify-index")
                    elif digest != (match[1] or match[2]):
                        raise ValueError("GC object integrity mismatch")
                candidates[key] = uploaded_at
        return candidates, observed

    def collect_unreachable(self, tenant_id: str, reachable: set[str], *,
                            as_of: datetime, grace: timedelta, fence: str,
                            before_delete: Callable[[], None] | None = None,
                            scan: tuple[dict[str, datetime], dict[tuple[str, datetime], set[str]]] | None = None) -> int:
        self._verify_collection_fence(tenant_id, fence)
        candidates, observed = (scan if scan is not None else
                                self.scan_unreachable(tenant_id, reachable, as_of=as_of, grace=grace))
        if not candidates:
            return 0
        uploaded = self._uploaded_snapshots(tenant_id)
        retained = self._retained_snapshot_keys(tenant_id, reachable, uploaded, as_of - grace, observed)
        keys = sorted(
            (key for key, timestamp in candidates.items() if uploaded.get(key) == timestamp and key not in retained),
            key=lambda key: ("/logical/" not in key, "/manifests/" not in key, key),
        )
        if keys:
            self.evict_tenant(tenant_id)
            self._verify_collection_fence(tenant_id, fence)
            if before_delete is not None:
                before_delete()
            logger = logging.getLogger("dataviz_service.storage.lifecycle")
            try:
                for key in keys:
                    self.backend.delete(key)
                    logger.info("snapshot_gc_deleted tenant=%s key=%s", tenant_id, key)
            finally:
                self.evict_tenant(tenant_id)
        return len(keys)

    def evict_tenant(self, tenant_id: str) -> None:
        self._prefix(tenant_id)
        with self._query_cache_lock:
            for cache_key in tuple(self._query_cache):
                if cache_key[0] == tenant_id:
                    self._query_cache_bytes -= self._query_cache.pop(cache_key).size
            for cache_key in tuple(self._query_loads):
                if cache_key[0] == tenant_id:
                    self._query_loads.pop(cache_key, None)
        self.disk_cache.evict_tenant(tenant_id)

    def _verify(self, key: str, expected_hash: str, size: int, path: Path,
                deadline: float | None = None) -> None:
        with path.open("w+b") as target:
            count = _download(self.backend, key, target, size, deadline)
            digest, actual_size = _hash_file(target, deadline)
        if (count, actual_size, digest) != (size, size, expected_hash):
            raise ValueError("Dataset object integrity mismatch")

    def stage_query_files(self, tenant_id: str, manifest: DatasetManifest, directory: Path, *,
                          manifest_sha256: str | None,
                          deadline: float | None = None) -> tuple[Path, ...]:
        cached = self._query_snapshot(tenant_id, manifest, manifest_sha256, decode=False,
                                      deadline=deadline)
        paths = tuple(directory / f"part-{index}.parquet" for index in range(len(manifest.files)))
        if cached is not None:
            for path, body in zip(paths, cached.files, strict=True):
                _check_deadline(deadline)
                path.write_bytes(body)
        else:
            prefix = self._prefix(tenant_id)
            for file, path in zip(manifest.files, paths, strict=True):
                self._stage_verified_file(prefix, file, path, deadline)
        _check_deadline(deadline)
        return paths

    @contextmanager
    def query_files(self, manifest: DatasetManifest, directory: Path, *,
                    manifest_sha256: str | None, deadline: float) -> Iterator[StagedSnapshot]:
        def stage(path: Path, damaged: bool = False) -> tuple[Path, ...]:
            if damaged and manifest_sha256:
                key = (manifest.tenant_id, manifest_sha256)
                with self._query_cache_lock:
                    self._query_loads.pop(key, None)
                    if key in self._query_cache:
                        self._query_cache_bytes -= self._query_cache.pop(key).size
            return self.stage_query_files(manifest.tenant_id, manifest, path,
                                          manifest_sha256=manifest_sha256, deadline=deadline)

        size = sum(file.bytes for file in manifest.files)
        if (not manifest_sha256 or size > self.disk_cache.max_bytes
                or not self.disk_cache.max_entries):
            yield StagedSnapshot(stage(directory), None)
            return
        if hashlib.sha256(canonical_json(asdict(manifest))).hexdigest() != manifest_sha256:
            raise ValueError("Snapshot manifest digest mismatch")
        prefix = self._prefix(manifest.tenant_id)
        for file in manifest.files:
            self._check_reference(prefix, file)
        if size > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        with self.disk_cache.lease(manifest, manifest_sha256, deadline, stage) as snapshot:
            yield snapshot

    def _query_snapshot(
        self, tenant_id: str, manifest: DatasetManifest, manifest_sha256: str | None,
        *, decode: bool, cache_files: bool = True, deadline: float | None = None,
    ) -> _QuerySnapshot | None:
        prefix = self._prefix(tenant_id)
        if manifest.tenant_id != tenant_id:
            raise ValueError("Snapshot tenant mismatch")
        if ((decode or manifest_sha256 is not None)
                and hashlib.sha256(canonical_json(asdict(manifest))).hexdigest() != manifest_sha256):
            raise ValueError("Snapshot manifest digest mismatch")
        total_bytes = sum(file.bytes for file in manifest.files)
        if total_bytes > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        limit = _QUERY_CACHE_MAX_BYTES if self.max_cache_bytes is None else self.max_cache_bytes
        if not cache_files or manifest_sha256 is None or total_bytes > limit or not self.max_cache_entries:
            return None
        key = (tenant_id, manifest_sha256)
        with self._query_cache_lock:
            load_lock = self._query_loads.setdefault(key, Lock())
        with _acquired(load_lock, deadline):
            generation = self.disk_cache.generation(tenant_id, deadline)
            with self._query_cache_lock:
                cached = self._query_cache.get(key)
                if cached is not None and cached.generation != generation:
                    self._query_cache_bytes -= self._query_cache.pop(key).size
                    cached = None
                if cached is not None and (not decode or cached.batches is not None):
                    self._query_cache.move_to_end(key)
                    return cached
                if cached is not None:
                    self._query_cache_bytes -= self._query_cache.pop(key).size

            if cached is None:
                files = tuple(self._verified_bytes(prefix, file, deadline) for file in manifest.files)
                cached = _QuerySnapshot(files, total_bytes, generation)
            result = cached
            if decode:
                import pyarrow as pa

                sources = (pa.BufferReader(body) for body in cached.files)
                batches, size = self._decode_python(manifest, sources, cache_budget=limit - total_bytes)
                result = _QuerySnapshot(cached.files, total_bytes + size, generation, batches)
                if result.size <= limit:
                    cached = result

            with self._query_cache_lock:
                if self._query_loads.get(key) is load_lock:
                    while self._query_cache and (
                        len(self._query_cache) >= self.max_cache_entries
                        or self._query_cache_bytes + cached.size > limit
                    ):
                        _, evicted = self._query_cache.popitem(last=False)
                        self._query_cache_bytes -= evicted.size
                    self._query_cache[key] = cached
                    self._query_cache_bytes += cached.size
            return result

    @staticmethod
    def _check_reference(prefix: str, file: DatasetFileReference) -> None:
        expected_key = f"{prefix}/blobs/sha256/{file.sha256[:2]}/{file.sha256}.parquet"
        if file.reference != expected_key:
            raise ValueError("Invalid snapshot object reference")

    def _verified_bytes(self, prefix: str, file: DatasetFileReference,
                        deadline: float | None = None) -> bytes:
        self._check_reference(prefix, file)
        with io.BytesIO() as target:
            count = _download(self.backend, file.reference, target, file.bytes, deadline)
            body = target.getvalue()
        if count != file.bytes or len(body) != file.bytes or hashlib.sha256(body).hexdigest() != file.sha256:
            raise ValueError("Dataset object integrity mismatch")
        return body

    def _stage_verified_file(self, prefix: str, file: DatasetFileReference, path: Path,
                             deadline: float | None = None) -> None:
        self._check_reference(prefix, file)
        self._verify(file.reference, file.sha256, file.bytes, path, deadline)

    def _publish_manifest(self, manifest: DatasetManifest, dataset_name: str,
                          directory: Path) -> PreparedSnapshot:
        body = canonical_json(asdict(manifest))
        manifest_hash = hashlib.sha256(body).hexdigest()
        key = f"{self._prefix(manifest.tenant_id)}/manifests/{manifest_hash}.json"
        self.backend.put_stream_if_absent(key, io.BytesIO(body), len(body))
        self._verify(key, manifest_hash, len(body), directory / "verify-manifest")
        return PreparedSnapshot(manifest, manifest_hash, key, dataset_name)

    def _resolve_logical(self, tenant_id: str, datasource: str, dataset_name: str,
                         logical_digest: str, directory: Path) -> PreparedSnapshot | None:
        key = f"{self._prefix(tenant_id)}/logical/{logical_digest}.json"
        if not self.backend.exists(key):
            return None
        with (directory / "logical.json").open("w+b") as target:
            self.backend.download_to(key, target, max_bytes=1024 * 1024)
            target.seek(0)
            manifest = manifest_from_dict(json.load(target))
        if manifest.tenant_id != tenant_id or manifest.logical_content_sha256 != logical_digest:
            raise ValueError("Snapshot logical index identity mismatch")
        body = canonical_json(asdict(manifest))
        manifest_hash = hashlib.sha256(body).hexdigest()
        manifest_key = f"{self._prefix(tenant_id)}/manifests/{manifest_hash}.json"
        self._verify(manifest_key, manifest_hash, len(body), directory / "verify-manifest")
        self.load(tenant_id, manifest, dataset_name=dataset_name, manifest_sha256=manifest_hash)
        if manifest.datasource != datasource:
            return self._publish_manifest(replace(manifest, datasource=datasource), dataset_name, directory)
        return PreparedSnapshot(manifest, manifest_hash, manifest_key, dataset_name)

    def _stage_python_parquet(
        self,
        dataset: Dataset,
        schema: tuple[DatasetPhysicalField, ...],
        path: Path,
    ) -> tuple[str, int]:
        import pandas as pd
        import pyarrow as pa

        arrow_schema = _arrow_schema(schema)

        def tables() -> Iterator[Any]:
            for start in range(0, len(dataset.rows), self.batch_rows):
                records = [{field.name: _scalar(field, row[field.name], pd)[0] for field in schema}
                           for row in dataset.rows[start:start + self.batch_rows]]
                yield pa.Table.from_pylist(records, schema=arrow_schema)

        return self._write_parquet(path, arrow_schema, tables())

    def _write_parquet(self, path: Path, schema: Any, tables: Iterator[Any]) -> tuple[str, int]:
        import pyarrow as pa
        import pyarrow.parquet as pq

        with pq.ParquetWriter(path, schema, compression="zstd") as writer:
            pending = []
            rows = size = 0
            for table in tables:
                if pending and (rows + table.num_rows > self.row_group_rows
                                or size + table.nbytes > self.row_group_bytes):
                    writer.write_table(pa.concat_tables(pending), row_group_size=self.row_group_rows)
                    pending.clear()
                    rows = size = 0
                    if path.stat().st_size > self.max_snapshot_bytes:
                        raise ValueError("Snapshot exceeds byte budget")
                pending.append(table)
                rows += table.num_rows
                size += table.nbytes
            if pending:
                writer.write_table(pa.concat_tables(pending), row_group_size=self.row_group_rows)
                if path.stat().st_size > self.max_snapshot_bytes:
                    raise ValueError("Snapshot exceeds byte budget")
        with path.open("rb") as source:
            file_hash, size = _hash_file(source)
        if size > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        return file_hash, size

    def _publish_staged(
        self,
        tenant_id: str,
        datasource: str,
        dataset: Dataset,
        schema: tuple[DatasetPhysicalField, ...],
        logical_digest: str,
        path: Path,
        file_hash: str,
        size: int,
        directory: Path,
    ) -> PreparedSnapshot:
        prefix = self._prefix(tenant_id)
        if size > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        key = f"{prefix}/blobs/sha256/{file_hash[:2]}/{file_hash}.parquet"
        with path.open("rb") as source:
            self.backend.put_stream_if_absent(key, source, size)
        self._verify(key, file_hash, size, directory / "verify")
        manifest = DatasetManifest(tenant_id, datasource, schema, logical_digest,
            (DatasetFileReference(key, file_hash, size, len(dataset.rows)),),
            len(dataset.rows), ())
        prepared = self._publish_manifest(manifest, dataset.name, directory)
        body = canonical_json(asdict(manifest))
        logical_key = f"{prefix}/logical/{logical_digest}.json"
        if not self.backend.put_stream_if_absent(logical_key, io.BytesIO(body), len(body)):
            winner = self._resolve_logical(tenant_id, datasource, dataset.name,
                                           logical_digest, directory)
            assert winner is not None
            return winner
        self._verify(logical_key, prepared.manifest_sha256, len(body), directory / "verify")
        return prepared

    def _prepare_python_logical(
        self,
        dataset: Dataset,
        schema: tuple[DatasetPhysicalField, ...] | None,
    ) -> tuple[tuple[DatasetPhysicalField, ...], str]:
        resolved = schema if schema is not None else infer_schema(dataset)
        if tuple(field.name for field in resolved) != dataset.columns:
            raise ValueError("Physical schema must match ordered dataset columns")
        digest = hashlib.sha256()
        for frame in canonical_frames(resolved, iter(dataset.rows)):
            digest.update(frame)
        return resolved, digest.hexdigest()

    def _prepare_python(
        self,
        tenant_id: str,
        datasource: str,
        dataset: Dataset,
        schema: tuple[DatasetPhysicalField, ...] | None,
    ) -> PreparedSnapshot:
        resolved, logical_digest = self._prepare_python_logical(dataset, schema)
        self.staging_directory.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=self.staging_directory) as directory:
            existing = self._resolve_logical(tenant_id, datasource, dataset.name,
                                             logical_digest, Path(directory))
            if existing is not None:
                return existing
            path = Path(directory) / "data.parquet"
            file_hash, size = self._stage_python_parquet(dataset, resolved, path)
            return self._publish_staged(
                tenant_id, datasource, dataset, resolved, logical_digest,
                path, file_hash, size, Path(directory),
            )

    def _prepare_parquet_dataset(
        self,
        tenant_id: str,
        datasource: str,
        dataset: Any,
        schema: tuple[DatasetPhysicalField, ...] | None,
    ) -> PreparedSnapshot:
        import pyarrow.parquet as pq

        if schema is None:
            resolved = tuple(
                DatasetPhysicalField(name, cast(PhysicalType, kind), True)
                for name, kind in zip(dataset.columns, dataset.column_types, strict=True)
            )
        else:
            resolved = schema
            if tuple(field.name for field in resolved) != dataset.columns:
                raise ValueError("Physical schema must match ordered dataset columns")
        arrow_schema = _arrow_schema(resolved)
        path = Path(dataset.parquet_path)
        with path.open("rb") as source:
            file_hash, size = _hash_file(source)
        if size > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        digest = hashlib.sha256()
        for frame in canonical_frames(resolved, iter(())):
            digest.update(frame)
        row_count = 0
        with pq.ParquetFile(path) as parquet:
            if parquet.metadata.num_rows != dataset.row_count or parquet.schema_arrow != arrow_schema:
                raise ValueError("Snapshot physical schema/count mismatch")
            for batch in parquet.iter_batches(batch_size=self.batch_rows):
                _, encoded = zip(
                    *(
                        _decode_column(field, column)
                        for field, column in zip(resolved, batch.columns, strict=True)
                    ),
                    strict=True,
                )
                row_count += batch.num_rows
                for row in zip(*encoded, strict=True):
                    body = canonical_json(row)
                    digest.update(len(body).to_bytes(8, "big"))
                    digest.update(body)
        if row_count != dataset.row_count:
            raise ValueError("Snapshot physical schema/count mismatch")
        logical_digest = digest.hexdigest()
        self.staging_directory.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=self.staging_directory) as directory:
            base = Path(directory)
            existing = self._resolve_logical(
                tenant_id, datasource, dataset.name, logical_digest, base
            )
            if existing is not None:
                return existing
            return self._publish_staged(
                tenant_id,
                datasource,
                dataset,
                resolved,
                logical_digest,
                path,
                file_hash,
                size,
                base,
            )

    def prepare(self, tenant_id: str, datasource: str, dataset: Dataset, *,
                schema: tuple[DatasetPhysicalField, ...] | None = None) -> PreparedSnapshot:
        from core.materialize_powerbi import ParquetDataset

        self._prefix(tenant_id)
        if isinstance(dataset, ParquetDataset):
            return self._prepare_parquet_dataset(tenant_id, datasource, dataset, schema)
        active = self._resolve_rust_config()
        if active.mode == "python":
            return self._prepare_python(tenant_id, datasource, dataset, schema)
        self.staging_directory.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=self.staging_directory) as directory:
            base = Path(directory)
            if active.mode == "rust":
                native_dir = base / "native"
                native_dir.mkdir()
                try:
                    staged = rust_prepare_snapshot(
                        dataset,
                        schema=schema,
                        staging_dir=native_dir,
                        max_snapshot_bytes=self.max_snapshot_bytes,
                        batch_rows=self.batch_rows,
                        config=active,
                    )
                except RustSnapshotResourceError as exc:
                    raise ValueError(str(exc)) from exc
                existing = self._resolve_logical(
                    tenant_id, datasource, dataset.name, staged.logical_content_sha256, base
                )
                if existing is not None:
                    return existing
                return self._publish_staged(
                    tenant_id, datasource, dataset, staged.schema,
                    staged.logical_content_sha256, staged.parquet_path,
                    staged.file_sha256, staged.file_bytes, base,
                )

            py_schema: tuple[DatasetPhysicalField, ...] | None = None
            py_logical: str | None = None
            py_hash: str | None = None
            py_size: int | None = None
            py_parquet = base / "python_data.parquet"
            expected_error: BaseException | None = None
            try:
                py_schema, py_logical = self._prepare_python_logical(dataset, schema)
                py_hash, py_size = self._stage_python_parquet(dataset, py_schema, py_parquet)
            except Exception as exc:
                expected_error = exc

            native_dir = base / "native"
            native_dir.mkdir()
            try:
                candidate = rust_prepare_snapshot(
                    dataset,
                    schema=schema,
                    staging_dir=native_dir,
                    max_snapshot_bytes=self.max_snapshot_bytes,
                    batch_rows=self.batch_rows,
                    config=active,
                )
            except RustSnapshotUnsupported as exc:
                _LOGGER.info("snapshot_prepare.shadow_unsupported reason=%s", exc)
            except (RustSnapshotError, RustSnapshotValidationError, TypeError, ValueError) as exc:
                if expected_error is None or not _preparation_errors_compatible(expected_error, exc):
                    _LOGGER.warning("snapshot_prepare.shadow_failed error=%s", exc)
            else:
                if (
                    expected_error is not None
                    or py_schema is None
                    or py_logical is None
                    or candidate.schema != py_schema
                    or candidate.logical_content_sha256 != py_logical
                    or candidate.row_count != len(dataset.rows)
                    or not _parquet_outputs_match(py_parquet, candidate.parquet_path)
                ):
                    _LOGGER.warning("snapshot_prepare.shadow_mismatch")

            if expected_error is not None:
                raise expected_error
            assert py_schema is not None and py_logical is not None and py_hash is not None and py_size is not None
            existing = self._resolve_logical(
                tenant_id, datasource, dataset.name, py_logical, base
            )
            if existing is not None:
                return existing
            return self._publish_staged(
                tenant_id, datasource, dataset, py_schema, py_logical,
                py_parquet, py_hash, py_size, base,
            )

    def _load_python(
        self,
        tenant_id: str,
        manifest: DatasetManifest,
        *,
        dataset_name: str,
        manifest_sha256: str,
        cache_files: bool = False,
    ) -> Dataset:
        cached = self._query_snapshot(
            tenant_id, manifest, manifest_sha256, decode=True, cache_files=cache_files,
        )
        if cached is not None:
            assert cached.batches is not None
            batches = cached.batches
        else:
            self.staging_directory.mkdir(parents=True, exist_ok=True)
            with TemporaryDirectory(dir=self.staging_directory) as directory:
                sources = self._staged_sources(tenant_id, manifest, Path(directory))
                batches, _ = self._decode_python(manifest, sources)

        columns = tuple(field.name for field in manifest.schema)
        rows = []
        for batch in batches:
            values = [col.to_list() if isinstance(col, _Nanoseconds) else col for col in batch]
            rows.extend(dict(zip(columns, row, strict=True)) for row in zip(*values, strict=True))
        return Dataset(dataset_name, columns, tuple(rows))

    def _staged_sources(
        self, tenant_id: str, manifest: DatasetManifest, directory: Path,
    ) -> Iterator[Path]:
        prefix = self._prefix(tenant_id)
        path = directory / "read.parquet"
        for file in manifest.files:
            self._stage_verified_file(prefix, file, path)
            yield path

    def _decode_python(
        self, manifest: DatasetManifest, sources: Iterator[Any], *, cache_budget: int = 0,
    ) -> tuple[tuple[_DecodedBatch, ...], int]:
        import pyarrow.parquet as pq

        schema = _arrow_schema(manifest.schema)
        batches: list[_DecodedBatch] = []
        size = row_count = 0
        digest = hashlib.sha256()
        for frame in canonical_frames(manifest.schema, iter(())):
            digest.update(frame)
        for file, source in zip(manifest.files, sources, strict=True):
            with pq.ParquetFile(source) as parquet:
                if parquet.metadata.num_rows != file.rows or parquet.schema_arrow != schema:
                    raise ValueError("Snapshot physical schema/count mismatch")
                for batch in parquet.iter_batches(batch_size=self.batch_rows):
                    values, encoded = zip(*(
                        _decode_column(field, column)
                        for field, column in zip(manifest.schema, batch.columns, strict=True)
                    ), strict=True)
                    batches.append(values)
                    row_count += batch.num_rows
                    if size < cache_budget:
                        size += _decoded_size(values)
                    for row in zip(*encoded, strict=True):
                        body = canonical_json(row)
                        digest.update(len(body).to_bytes(8, "big"))
                        digest.update(body)
        if row_count != manifest.total_rows or digest.hexdigest() != manifest.logical_content_sha256:
            raise ValueError("Snapshot logical content mismatch")
        decoded = tuple(batches)
        return decoded, size + getsizeof(decoded)

    def _load_rust(
        self,
        tenant_id: str,
        manifest: DatasetManifest,
        *,
        dataset_name: str,
        manifest_sha256: str,
        config: RustSnapshotConfig,
        cache_files: bool = False,
    ) -> Dataset:
        if manifest.tenant_id != tenant_id:
            raise ValueError("Snapshot tenant mismatch")
        body = canonical_json(asdict(manifest))
        if hashlib.sha256(body).hexdigest() != manifest_sha256:
            raise ValueError("Snapshot manifest digest mismatch")
        if sum(file.bytes for file in manifest.files) > self.max_snapshot_bytes:
            raise ValueError("Snapshot exceeds byte budget")
        self.staging_directory.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=self.staging_directory) as directory:
            base = Path(directory)
            paths = self.stage_query_files(tenant_id, manifest, base,
                                          manifest_sha256=manifest_sha256 if cache_files else None)
            staged_files = tuple((path, file.sha256, file.bytes, file.rows)
                                 for path, file in zip(paths, manifest.files, strict=True))
            ipc_dir = base / "ipc"
            ipc_dir.mkdir()
            rows = rust_load_snapshot(
                schema=manifest.schema,
                logical_content_sha256=manifest.logical_content_sha256,
                total_rows=manifest.total_rows,
                files=staged_files,
                max_snapshot_bytes=self.max_snapshot_bytes,
                batch_rows=self.batch_rows,
                output_dir=ipc_dir,
                config=config,
            )
        return Dataset(dataset_name, tuple(field.name for field in manifest.schema), rows)

    def load(self, tenant_id: str, manifest: DatasetManifest, *, dataset_name: str,
             manifest_sha256: str, cache_files: bool = False) -> Dataset:
        active = self._resolve_rust_config()
        if active.read_mode == "python":
            return self._load_python(
                tenant_id,
                manifest,
                dataset_name=dataset_name,
                manifest_sha256=manifest_sha256,
                cache_files=cache_files,
            )
        if active.read_mode == "rust":
            try:
                return self._load_rust(
                    tenant_id,
                    manifest,
                    dataset_name=dataset_name,
                    manifest_sha256=manifest_sha256,
                    config=active,
                    cache_files=cache_files,
                )
            except RustSnapshotResourceError as exc:
                raise ValueError(str(exc)) from exc

        expected_dataset: Dataset | None = None
        expected_error: BaseException | None = None
        try:
            expected_dataset = self._load_python(
                tenant_id,
                manifest,
                dataset_name=dataset_name,
                manifest_sha256=manifest_sha256,
                cache_files=cache_files,
            )
        except Exception as exc:
            expected_error = exc

        try:
            candidate_dataset = self._load_rust(
                tenant_id,
                manifest,
                dataset_name=dataset_name,
                manifest_sha256=manifest_sha256,
                config=active,
                cache_files=cache_files,
            )
        except RustSnapshotUnsupported as exc:
            _LOGGER.info("snapshot_load.shadow_unsupported reason=%s", exc)
        except (RustSnapshotError, RustSnapshotValidationError, TypeError, ValueError) as exc:
            if expected_error is None or not _preparation_errors_compatible(expected_error, exc):
                _LOGGER.warning("snapshot_load.shadow_failed error=%s", exc)
        else:
            if (
                expected_error is not None
                or expected_dataset is None
                or not _datasets_match(expected_dataset, candidate_dataset)
            ):
                _LOGGER.warning("snapshot_load.shadow_mismatch")

        if expected_error is not None:
            raise expected_error
        assert expected_dataset is not None
        return expected_dataset
