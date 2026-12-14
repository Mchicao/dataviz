
from __future__ import annotations

import csv as stdlib_csv
import io
import logging
from dataclasses import asdict
from decimal import Decimal
from time import monotonic

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.storage.snapshots import _arrow_schema
from apps.dataviz_service.tabular.rust_engine import (
    RustTabularConfig,
    RustTabularError,
    RustTabularResourceError,
    RustTabularUnsupported,
    RustTabularValidationError,
    rust_preview_csv,
    rust_read_csv,
    rust_validate_schema,
)
from core.contracts.dataset import Dataset

MAX_IMPORT_BYTES = 8 * 1024 * 1024
MAX_IMPORT_ROWS = 100_000
MAX_IMPORT_SECONDS = 10
MAX_IMPORT_COLUMNS = 128

_LOGGER = logging.getLogger(__name__)


class TabularBudgetExceeded(ValueError):
    pass


def _resolve_config(config: RustTabularConfig | None) -> RustTabularConfig:
    return config if config is not None else RustTabularConfig.from_environment()


def _python_validate_schema(raw: object) -> tuple[DatasetPhysicalField, ...]:
    if not isinstance(raw, list) or not 1 <= len(raw) <= MAX_IMPORT_COLUMNS:
        raise ValueError("Between 1 and 128 columns are required.")
    fields = []
    for item in raw:
        if not isinstance(item, dict) or set(item) - {"name", "physical_type", "nullable", "precision", "scale"}:
            raise ValueError("Invalid column schema.")
        name = item.get("name")
        if (not isinstance(name, str) or not name.strip() or len(name) > 128
                or any(ord(ch) < 32 for ch in name) or type(item.get("nullable")) is not bool):
            raise ValueError("Invalid column name or nullability.")
        if item.get("physical_type") not in {"string", "int64", "decimal", "boolean", "date"}:
            raise ValueError("Unsupported CSV column type.")
        fields.append(DatasetPhysicalField(**item))
    if len({field.name.casefold() for field in fields}) != len(fields):
        raise ValueError("Duplicate column names.")
    schema = tuple(fields)
    _arrow_schema(schema)
    return schema


def _python_preview_csv(body: bytes) -> dict:
    if not body or len(body) > MAX_IMPORT_BYTES:
        raise TabularBudgetExceeded("CSV exceeds the import byte budget or is empty.")
    try:
        names = next(stdlib_csv.reader(io.StringIO(body.decode("utf-8-sig")), strict=True))
    except (UnicodeError, stdlib_csv.Error, StopIteration) as exc:
        raise ValueError("CSV header is invalid.") from exc
    schema = _python_validate_schema(
        [{"name": name, "physical_type": "string", "nullable": True} for name in names]
    )
    data = _python_read_csv(body, "preview", schema)
    return {
        "schema": [
            {key: value for key, value in asdict(field).items() if value is not None}
            for field in schema
        ],
        "row_count": len(data.rows),
    }


def _python_read_csv(
    body: bytes,
    name: str,
    schema: tuple[DatasetPhysicalField, ...],
    *,
    max_rows: int = MAX_IMPORT_ROWS,
) -> Dataset:
    if not body:
        raise ValueError("CSV is empty.")
    if len(body) > MAX_IMPORT_BYTES:
        raise TabularBudgetExceeded("CSV exceeds the import byte budget.")
    import pyarrow as pa
    import pyarrow.csv as csv

    started = monotonic()
    arrow_schema = _arrow_schema(schema)
    batches = []
    count = 0
    try:
        with csv.open_csv(
            io.BytesIO(body),
            read_options=csv.ReadOptions(block_size=64 * 1024, use_threads=False),
            parse_options=csv.ParseOptions(ignore_empty_lines=False),
            convert_options=csv.ConvertOptions(
                column_types=arrow_schema,
                strings_can_be_null=True,
                quoted_strings_can_be_null=False,
                null_values=[""],
                true_values=["true"],
                false_values=["false"],
            ),
        ) as reader:
            if reader.schema.names != arrow_schema.names:
                raise ValueError("CSV columns must exactly match the managed source schema and order.")
            for batch in reader:
                count += batch.num_rows
                if count > max_rows or monotonic() - started > MAX_IMPORT_SECONDS:
                    raise TabularBudgetExceeded("CSV exceeds the import row or time budget.")
                batches.append(batch)
        table = pa.Table.from_batches(batches, schema=reader.schema)
        data = Dataset.from_records(name, table.to_pylist(), columns=arrow_schema.names)
        if monotonic() - started > MAX_IMPORT_SECONDS:
            raise TabularBudgetExceeded("CSV exceeds the import time budget.")
        if len(data.rows) != count:
            raise ValueError("CSV source and target row counts differ.")
        return data
    except pa.ArrowException as exc:
        raise ValueError("CSV is malformed or contains values incompatible with the source schema.") from exc


def _errors_compatible(expected: BaseException, candidate: BaseException) -> bool:
    if isinstance(expected, TabularBudgetExceeded):
        return isinstance(candidate, RustTabularResourceError)
    if isinstance(expected, ValueError):
        return isinstance(candidate, RustTabularValidationError)
    return False


def _datasets_match(expected: Dataset, candidate: Dataset) -> bool:
    if (
        expected.name != candidate.name
        or expected.columns != candidate.columns
        or len(expected.rows) != len(candidate.rows)
    ):
        return False
    for left, right in zip(expected.rows, candidate.rows, strict=True):
        if left.keys() != right.keys():
            return False
        for key in expected.columns:
            a, b = left[key], right[key]
            if type(a) is not type(b):
                return False
            if isinstance(a, Decimal) and isinstance(b, Decimal):
                if a.as_tuple() != b.as_tuple():
                    return False
            elif a != b:
                return False
    return True


def validate_schema(
    raw: object,
    *,
    config: RustTabularConfig | None = None,
) -> tuple[DatasetPhysicalField, ...]:
    active = _resolve_config(config)
    if active.mode == "python":
        return _python_validate_schema(raw)
    if active.mode == "rust":
        try:
            return rust_validate_schema(raw, active)
        except RustTabularResourceError as exc:
            raise TabularBudgetExceeded(str(exc)) from exc
        except RustTabularValidationError as exc:
            raise ValueError(str(exc)) from exc
    expected: tuple[DatasetPhysicalField, ...] | None = None
    expected_error: BaseException | None = None
    try:
        expected = _python_validate_schema(raw)
    except Exception as exc:
        expected_error = exc
    try:
        candidate = rust_validate_schema(raw, active)
    except RustTabularUnsupported as exc:
        _LOGGER.info("tabular_ingest.shadow_unsupported op=validate_schema reason=%s", exc)
    except (RustTabularError, RustTabularValidationError) as exc:
        if expected_error is None or not _errors_compatible(expected_error, exc):
            _LOGGER.warning("tabular_ingest.shadow_failed op=validate_schema error=%s", exc)
    else:
        if expected_error is not None or candidate != expected:
            _LOGGER.warning("tabular_ingest.shadow_mismatch op=validate_schema")
    if expected_error is not None:
        raise expected_error
    assert expected is not None
    return expected


def preview_csv(
    body: bytes,
    *,
    config: RustTabularConfig | None = None,
) -> dict:
    active = _resolve_config(config)
    if active.mode == "python":
        return _python_preview_csv(body)
    if active.mode == "rust":
        started = monotonic()
        try:
            result = rust_preview_csv(body, active)
        except RustTabularResourceError as exc:
            raise TabularBudgetExceeded(str(exc)) from exc
        except RustTabularValidationError as exc:
            raise ValueError(str(exc)) from exc
        if monotonic() - started > active.timeout_seconds:
            raise TabularBudgetExceeded("CSV exceeds the import time budget.")
        return result
    expected: dict | None = None
    expected_error: BaseException | None = None
    try:
        expected = _python_preview_csv(body)
    except Exception as exc:
        expected_error = exc
    try:
        candidate = rust_preview_csv(body, active)
    except RustTabularUnsupported as exc:
        _LOGGER.info("tabular_ingest.shadow_unsupported op=preview_csv reason=%s", exc)
    except (RustTabularError, RustTabularValidationError) as exc:
        if expected_error is None or not _errors_compatible(expected_error, exc):
            _LOGGER.warning("tabular_ingest.shadow_failed op=preview_csv error=%s", exc)
    else:
        if expected_error is not None or candidate != expected:
            _LOGGER.warning("tabular_ingest.shadow_mismatch op=preview_csv")
    if expected_error is not None:
        raise expected_error
    assert expected is not None
    return expected


def read_csv(
    body: bytes,
    name: str,
    schema: tuple[DatasetPhysicalField, ...],
    *,
    max_rows: int = MAX_IMPORT_ROWS,
    config: RustTabularConfig | None = None,
) -> Dataset:
    active = _resolve_config(config)
    if active.mode == "python":
        return _python_read_csv(body, name, schema, max_rows=max_rows)
    if active.mode == "rust":
        started = monotonic()
        try:
            result = rust_read_csv(body, name, schema, max_rows=max_rows, config=active)
        except RustTabularResourceError as exc:
            raise TabularBudgetExceeded(str(exc)) from exc
        except RustTabularValidationError as exc:
            raise ValueError(str(exc)) from exc
        if monotonic() - started > active.timeout_seconds:
            raise TabularBudgetExceeded("CSV exceeds the import time budget.")
        return result
    expected: Dataset | None = None
    expected_error: BaseException | None = None
    try:
        expected = _python_read_csv(body, name, schema, max_rows=max_rows)
    except Exception as exc:
        expected_error = exc
    try:
        candidate = rust_read_csv(body, name, schema, max_rows=max_rows, config=active)
    except RustTabularUnsupported as exc:
        _LOGGER.info("tabular_ingest.shadow_unsupported op=read_csv reason=%s", exc)
    except (RustTabularError, RustTabularValidationError) as exc:
        if expected_error is None or not _errors_compatible(expected_error, exc):
            _LOGGER.warning("tabular_ingest.shadow_failed op=read_csv error=%s", exc)
    else:
        if expected_error is not None or expected is None or not _datasets_match(expected, candidate):
            _LOGGER.warning("tabular_ingest.shadow_mismatch op=read_csv")
    if expected_error is not None:
        raise expected_error
    assert expected is not None
    return expected
