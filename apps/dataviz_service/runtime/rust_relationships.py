from __future__ import annotations

import json
import logging
import math
import os
import subprocess
import threading
import time as clock
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from typing import TYPE_CHECKING, Any

from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.runtime.relationship_keys import BLANK_DATE_PART_KEY, date_part_key
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset

if TYPE_CHECKING:
    from apps.dataviz_service.runtime.relationships import LookupPlan

MAX_BYTES = 4 * 1024 * 1024
MAX_ROWS = 50_000
MAX_CELLS = 250_000
MAX_WIDTH = 256
MAX_LOOKUPS = 32
MAX_CELL_BYTES = 16_384
MAX_WORK = 2_000_000
MAX_MEMORY = 256 * 1024 * 1024
_logger = logging.getLogger(__name__)


class RustRelationshipError(RuntimeMaterializationError):
    pass


@dataclass(frozen=True)
class RustRelationshipConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = 5.0

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Relationship mode must be python, shadow or rust.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Relationship binary requires an absolute server-owned path.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 30:
            raise ValueError("Relationship timeout must be within (0, 30] seconds.")

    @classmethod
    def from_environment(cls) -> RustRelationshipConfig:
        binary = os.environ.get("DATAVIZ_RELATIONSHIP_BINARY")
        return cls(
            os.environ.get("DATAVIZ_RELATIONSHIP_MODE", "python"),
            Path(binary) if binary else None,
        )


def _cell(value: Any) -> dict[str, Any]:
    kind = type(value)
    if value is None:
        return {"type": "null"}
    if kind is bool:
        return {"type": "bool", "value": value}
    if kind is int:
        if value.bit_length() > 3400:
            raise RustRelationshipError("Relationship integer exceeds the supported bound.")
        raw, tag = str(value), "int"
        if len(raw.lstrip("-")) > 1024:
            raise RustRelationshipError("Relationship integer exceeds the supported bound.")
    elif kind is float:
        if not math.isfinite(value):
            raise RustRelationshipError("Non-finite relationship scalar is unsupported.")
        raw, tag = repr(value), "float"
    elif kind is Decimal:
        if not value.is_finite():
            raise RustRelationshipError("Non-finite relationship scalar is unsupported.")
        parts = value.as_tuple()
        if len(parts.digits) > 128 or abs(int(parts.exponent)) > 512:
            raise RustRelationshipError("Relationship decimal exceeds the supported bound.")
        raw, tag = str(value), "decimal"
    elif kind is str:
        raw, tag = value, "string"
    elif kind is datetime:
        offset = value.utcoffset()
        if value.tzinfo is not None and (
            type(value.tzinfo) is not timezone or offset is None
            or offset % timedelta(minutes=1)
        ):
            raise RustRelationshipError("Relationship timezone is unsupported.")
        raw, tag = value.isoformat(), "datetime"
    elif kind is date:
        raw, tag = value.isoformat(), "date"
    elif kind is time:
        if value.tzinfo is not None:
            raise RustRelationshipError("Relationship timezone is unsupported.")
        raw, tag = value.isoformat(), "time"
    else:
        raise RustRelationshipError("Relationship scalar type is unsupported.")
    if len(raw) > MAX_CELL_BYTES:
        raise RustRelationshipError("Relationship scalar exceeds the byte budget.")
    try:
        size = len(raw.encode("utf-8"))
    except UnicodeError:
        raise RustRelationshipError("Relationship string encoding is unsupported.") from None
    if size > MAX_CELL_BYTES:
        raise RustRelationshipError("Relationship scalar exceeds the byte budget.")
    return {"type": tag, "value": raw}


def _key(row: Mapping[str, Any], columns: list[str], date_part: bool = False) -> tuple[Any, ...] | None:
    values = tuple(row[column] for column in columns)
    for value in values:
        _cell(value)
    if date_part:
        values = tuple(date_part_key(value) for value in values)
    return None if any(v is None for v in values) else tuple((type(v), v) for v in values)


def _tick(check_budget: Callable[[], None] | None) -> None:
    if check_budget is not None:
        check_budget()


def _invoke(
    payload: bytes, config: RustRelationshipConfig, check_budget: Callable[[], None] | None,
) -> bytes:
    if len(payload) > MAX_BYTES:
        raise RustRelationshipError("Relationship input byte budget exceeded.")
    binary = config.binary
    if binary is None or not binary.is_file() or (os.name == "nt" and binary.suffix != ".exe"):
        raise RustRelationshipError("Relationship native binary is unavailable.")
    _tick(check_budget)
    environment = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "TEMP", "TMP")
                   if k in os.environ}
    try:
        process = subprocess.Popen(
            [str(binary)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, shell=False, env=environment, bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError:
        raise RustRelationshipError("Relationship native binary could not start.") from None
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout
    output = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            pending = memoryview(payload)
            while pending:
                count = stdin.write(pending)
                if count is None or count <= 0:
                    break
                pending = pending[count:]
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except OSError:
                pass

    def read() -> None:
        try:
            while chunk := stdout.read(min(65_536, MAX_BYTES + 1 - len(output))):
                output.extend(chunk)
                if len(output) > MAX_BYTES:
                    flooded.set()
                    break
        except (OSError, ValueError):
            pass

    writer = threading.Thread(target=write, daemon=True)
    reader = threading.Thread(target=read, daemon=True)
    deadline = clock.monotonic() + config.timeout_seconds
    writer.start()
    reader.start()
    try:
        while process.poll() is None:
            _tick(check_budget)
            if flooded.is_set() or clock.monotonic() >= deadline:
                raise RustRelationshipError("Relationship native process exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - clock.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        _tick(check_budget)
        if process.returncode:
            raise RustRelationshipError("Relationship native process failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise RustRelationshipError("Relationship native response exceeded its budget.")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate response key.")
        result[key] = value
    return result


def _constant(value: str) -> Any:
    raise ValueError("Unsupported JSON constant.")


def execute_rust_relationships(
    plan: LookupPlan, datasets: Mapping[str, Dataset], config: RustRelationshipConfig, *,
    check_budget: Callable[[], None] | None = None,
    principal: Principal | None = None, rls_roles: frozenset[str] = frozenset(),
) -> Dataset:
    from apps.dataviz_service.runtime.executor import QueryExecutor
    from apps.dataviz_service.runtime.relationships import MAX_LOOKUP_DEPTH, _visible_rows

    _tick(check_budget)
    base = plan.query.from_datasource
    steps = plan.resolved_steps()
    required = plan.resolved_required()
    owners = [base, *(step.child for step in steps)]
    if len(set(owners)) != len(owners) or len(owners) > MAX_LOOKUPS + 1:
        raise RustRelationshipError("Relationship plan is unsupported.")
    if (set(plan.secured) - set(owners) or set(plan.semijoin_filters) - set(owners)
            or len(plan.columns) > MAX_WIDTH):
        raise RustRelationshipError("Relationship plan is unsupported.")
    if sum(len(datasets[o].rows) for o in owners) > MAX_ROWS:
        raise RustRelationshipError("Relationship row budget exceeded.")
    if sum(len(datasets[o].rows) * len(datasets[o].columns) for o in owners) > MAX_CELLS:
        raise RustRelationshipError("Relationship cell budget exceeded.")
    owner_set = set(owners)
    for (owner, _), column in plan.physical.items():
        if owner not in owner_set or not datasets[owner].has_column(column):
            raise RuntimeMaterializationError("Relationship physical source_column is missing.")
    columns: dict[str, list[str]] = {o: [] for o in owners}
    for owner, name in plan.columns:
        column = plan.physical[owner, name]
        if column not in columns[owner]:
            columns[owner].append(column)
    for step in steps:
        for owner, fields in ((step.parent, step.parent_fields), (step.child, step.child_fields)):
            for name in fields:
                column = plan.physical[owner, name]
                if column not in columns[owner]:
                    columns[owner].append(column)
    if any(len(c) > MAX_WIDTH for c in columns.values()):
        raise RustRelationshipError("Relationship width budget exceeded.")
    work = len(datasets[base].rows) * len(plan.columns)
    depths = {base: 0}
    modes = {base: "lookup"}
    for step in steps:
        parent = step.parent
        relationship = step.relationship
        if (depths.get(parent, MAX_LOOKUP_DEPTH) >= MAX_LOOKUP_DEPTH or not relationship.active
                or not step.parent_fields or len(step.parent_fields) != len(step.child_fields)
                or (step.mode == "lookup" and (modes.get(parent) != "lookup" or not step.child_unique))
                or (step.mode == "semijoin" and step.child not in required)):
            raise RustRelationshipError("Relationship plan is unsupported.")
        depths[step.child] = depths[parent] + 1
        modes[step.child] = step.mode
        if (step.parent_unique or step.child in required) and parent != base:
            work += len(datasets[parent].rows) * len(step.parent_fields)
        work += (len(datasets[base].rows) + len(datasets[step.child].rows)) * len(step.parent_fields)
    if any(modes.get(owner) != "lookup" for owner, _ in plan.columns):
        raise RustRelationshipError("Relationship plan is unsupported.")
    if work > MAX_WORK or len(datasets[base].rows) * len(plan.columns) > MAX_CELLS:
        raise RustRelationshipError("Relationship work budget exceeded.")
    visible: dict[str, Any] = {}
    for owner in owners:
        _tick(check_budget)
        visible[owner] = (_visible_rows(plan.secured[owner], owner, datasets[owner], principal, rls_roles)
                          if owner in plan.secured else datasets[owner].rows)
    if plan.semijoin_filters:
        filter_executor = QueryExecutor(parameters=plan.parameters)
        for owner, predicates in plan.semijoin_filters.items():
            filtered = []
            for row in visible[owner]:
                _tick(check_budget)
                if all(filter_executor._predicate_ok(predicate, row) for predicate in predicates):
                    filtered.append(row)
            visible[owner] = filtered
    memory = 0
    for owner in owners:
        for row in datasets[owner].rows:
            _tick(check_budget)
            for column in columns[owner]:
                cell = _cell(row[column])
                memory += 512 + len(str(cell.get("value", ""))) * 256
                if memory > MAX_MEMORY:
                    raise RustRelationshipError("Relationship memory budget exceeded.")
    for step in steps:
        date_part = step.relationship.join_key_mode == "date_part"
        if date_part:
            for owner, fields in ((step.parent, step.parent_fields), (step.child, step.child_fields)):
                physical = [plan.physical[owner, name] for name in fields]
                for row in datasets[owner].rows:
                    _tick(check_budget)
                    _key(row, physical, True)
        constraints = []
        if step.child_unique:
            constraints.append((step.child, step.child_fields, "Duplicate lookup key would cause aggregate fanout."))
        if step.parent_unique:
            message = (
                "Duplicate fact key violates one-to-one relationship."
                if step.relationship.cardinality == "one_to_one"
                else "Duplicate key violates one-side relationship uniqueness."
            )
            constraints.append((step.parent, step.parent_fields, message))
        for owner, fields, message in constraints:
            seen = set()
            physical = [plan.physical[owner, name] for name in fields]
            for row in datasets[owner].rows:
                _tick(check_budget)
                identity = _key(row, physical, date_part)
                if identity is not None:
                    if identity in seen:
                        raise RuntimeMaterializationError(message)
                    seen.add(identity)
                elif date_part:
                    raise RuntimeMaterializationError(BLANK_DATE_PART_KEY)
    table_numbers = {owner: i for i, owner in enumerate(owners)}
    tables = []
    for owner in owners:
        rows = []
        for row in visible[owner]:
            _tick(check_budget)
            rows.append([_cell(row[c]) for c in columns[owner]])
        tables.append({"width": len(columns[owner]), "rows": rows})
    joins = []
    for step in steps:
        target = step.child
        parent = step.parent
        source_columns = [plan.physical[parent, name] for name in step.parent_fields]
        target_columns = [plan.physical[target, name] for name in step.child_fields]
        join_spec: dict[str, Any] = {
            "table": table_numbers[target],
            **({"parent": table_numbers[parent]} if parent != base else {}),
            "from": [columns[parent].index(c) for c in source_columns],
            "to": [columns[target].index(c) for c in target_columns],
            "one_to_one": step.parent_unique,
            "secured": target in required,
        }
        if step.mode == "semijoin":
            join_spec["semijoin"] = True
        if not step.child_unique:
            join_spec["child_unique"] = False
        if step.relationship.join_key_mode == "date_part":
            join_spec["date_part"] = True
        joins.append(join_spec)
    projections = [{"table": table_numbers[owner],
                    "column": columns[owner].index(plan.physical[owner, name]), "alias": alias}
                   for (owner, name), alias in plan.columns.items()]
    request = {"protocol": 1, "op": "materialize_lookups", "tables": tables,
               "joins": joins, "projections": projections}
    encoded = bytearray()
    for chunk in json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":")).iterencode(request):
        encoded.extend(chunk.encode("utf-8"))
        if len(encoded) > MAX_BYTES:
            raise RustRelationshipError("Relationship input byte budget exceeded.")
    cells = sum(len(t["rows"]) * t["width"] for t in tables)
    if len(encoded) * 64 + cells * 512 > MAX_MEMORY:
        raise RustRelationshipError("Relationship memory budget exceeded.")
    raw = _invoke(bytes(encoded), config, check_budget)
    if len(raw) > MAX_BYTES:
        raise RustRelationshipError("Relationship output byte budget exceeded.")
    try:
        response = json.loads(raw, object_pairs_hook=_pairs, parse_constant=_constant)
    except (ValueError, UnicodeError, RecursionError):
        raise RustRelationshipError("Relationship native response is invalid.") from None
    if (type(response) is not dict or set(response) != {"protocol", "status", "columns", "rows"}
            or type(response["protocol"]) is not int or response["protocol"] != 1
            or response["status"] != "ok" or response["columns"] != list(plan.columns.values())
            or type(response["rows"]) is not list):
        raise RustRelationshipError("Relationship native response is invalid.")
    alive = {owner: [True] * len(visible[owner]) for owner in owners}
    for step in reversed(steps):
        if step.child not in required:
            continue
        target = step.child
        parent = step.parent
        target_columns = [plan.physical[target, name] for name in step.child_fields]
        source_columns = [plan.physical[parent, name] for name in step.parent_fields]
        date_part = step.relationship.join_key_mode == "date_part"
        allowed_keys = set()
        for ordinal, row in enumerate(visible[target]):
            _tick(check_budget)
            if alive[target][ordinal]:
                identity = _key(row, target_columns, date_part)
                if identity is not None:
                    allowed_keys.add(identity)
        for ordinal, row in enumerate(visible[parent]):
            _tick(check_budget)
            if alive[parent][ordinal]:
                identity = _key(row, source_columns, date_part)
                if identity is None or identity not in allowed_keys:
                    alive[parent][ordinal] = False
    indexes: list[tuple[str, list[str], dict[tuple[Any, ...], int] | None, bool]] = []
    for step in steps:
        parent = step.parent
        target = step.child
        source_columns = [plan.physical[parent, name] for name in step.parent_fields]
        date_part = step.relationship.join_key_mode == "date_part"
        if step.mode == "semijoin":
            indexes.append((parent, source_columns, None, date_part))
            continue
        target_columns = [plan.physical[target, name] for name in step.child_fields]
        index = {}
        for ordinal, row in enumerate(visible[target]):
            _tick(check_budget)
            if alive[target][ordinal]:
                identity = _key(row, target_columns, date_part)
                if identity is not None:
                    index[identity] = ordinal
        indexes.append((parent, source_columns, index, date_part))
    output = []
    reply_index = 0
    for ordinal in range(len(visible[base])):
        _tick(check_budget)
        if not alive[base][ordinal]:
            continue
        sources: list[int | None] = [ordinal]
        for parent, source_columns, index, date_part in indexes:
            if index is None:
                sources.append(None)
                continue
            source = sources[table_numbers[parent]]
            sources.append(None if source is None else index.get(
                _key(visible[parent][source], source_columns, date_part)))
        if any(not join.get("semijoin") and join["secured"] and sources[join["table"]] is None for join in joins):
            continue
        if reply_index >= len(response["rows"]):
            raise RustRelationshipError("Relationship native response omitted rows.")
        reply = response["rows"][reply_index]
        reply_index += 1
        if (type(reply) is not dict or set(reply) != {"fact", "sources", "values"}
                or type(reply["fact"]) is not int or reply["fact"] != ordinal
                or type(reply["sources"]) is not list or len(reply["sources"]) != len(sources)
                or any(v is not None and type(v) is not int for v in reply["sources"])
                or reply["sources"] != sources):
            raise RustRelationshipError("Relationship native provenance is invalid.")
        values = []
        record = {}
        for ((owner, name), alias), projection in zip(plan.columns.items(), projections, strict=True):
            source = sources[projection["table"]]
            value = None if source is None else visible[owner][source].get(plan.physical[owner, name])
            values.append(_cell(value))
            record[alias] = value
        if (reply["values"] != values or type(reply["values"]) is not list
                or any(type(actual.get("value")) is not type(expected.get("value"))
                       for actual, expected in zip(reply["values"], values, strict=True))):
            raise RustRelationshipError("Relationship native values are invalid.")
        output.append(record)
    if reply_index != len(response["rows"]):
        raise RustRelationshipError("Relationship native response contains extra rows.")
    return Dataset(base, tuple(plan.columns.values()), tuple(output))


def dispatch_materialization(
    plan: LookupPlan, datasets: Mapping[str, Dataset], *, oracle: Callable[[], Dataset],
    check_budget: Callable[[], None] | None, principal: Principal | None,
    rls_roles: frozenset[str],
) -> Dataset:
    mode = os.environ.get("DATAVIZ_RELATIONSHIP_MODE", "python")
    if mode == "python":
        return oracle()
    if mode == "rust":
        config = RustRelationshipConfig.from_environment()
        return execute_rust_relationships(plan, datasets, config, check_budget=check_budget,
                                        principal=principal, rls_roles=rls_roles)
    if mode != "shadow":
        raise RustRelationshipError("Relationship mode must be python, shadow or rust.")
    try:
        result = oracle()
    except Exception:
        _logger.info("relationship_shadow status=python_error")
        raise
    try:
        config = RustRelationshipConfig.from_environment()
        native = execute_rust_relationships(plan, datasets, config, check_budget=check_budget,
                                           principal=principal, rls_roles=rls_roles)
        matched = (native.columns == result.columns
                   and [[_cell(row[c]) for c in result.columns] for row in native.rows]
                   == [[_cell(row[c]) for c in result.columns] for row in result.rows])
        status = "match" if matched else "mismatch"
    except Exception:
        status = "native_error"
    _logger.info("relationship_shadow status=%s", status)
    return result
