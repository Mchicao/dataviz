from __future__ import annotations

import re
from collections.abc import Iterable, Mapping
from datetime import date, datetime
from typing import Any

from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from core.contracts.semantic_ir import Relationship

ISO_TEMPORAL_PATTERN = (
    r"[0-9]{4}-[0-9]{2}-[0-9]{2}(T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](\.[0-9]{1,9})?)?"
)
_ISO_TEMPORAL = re.compile(ISO_TEMPORAL_PATTERN)
_DATE_PART_STORAGE = frozenset({"date", "timestamp", "string"})
INVALID_DATE_PART_KEY = "Date-part relationship key is not a naive date or timestamp."
BLANK_DATE_PART_KEY = "Date-part relationship one-side keys must not be blank."


def date_part_key(value: Any) -> date | None:
    if value is None:
        return None
    if isinstance(value, datetime):
        if value.tzinfo is None:
            return value.date()
    elif isinstance(value, date):
        return value
    elif isinstance(value, str) and _ISO_TEMPORAL.fullmatch(value):
        try:
            return date(int(value[:4]), int(value[5:7]), int(value[8:10]))
        except ValueError:
            pass
    raise RuntimeMaterializationError(INVALID_DATE_PART_KEY)


def check_key_schemas(
    relationships: Iterable[Relationship],
    physical: Mapping[tuple[str, str], str],
    schemas: Mapping[str, Mapping[str, Any]],
) -> None:
    for relationship in relationships:
        for left, right in zip(relationship.from_fields, relationship.to_fields, strict=True):
            left_field = schemas[relationship.from_entity][physical[relationship.from_entity, left]]
            right_field = schemas[relationship.to_entity][physical[relationship.to_entity, right]]
            if relationship.join_key_mode == "date_part":
                if any(
                    field.physical_type not in _DATE_PART_STORAGE or field.timezone is not None
                    for field in (left_field, right_field)
                ):
                    raise RuntimeMaterializationError(
                        "Date-part relationship keys require naive date, timestamp or ISO text storage."
                    )
            elif (left_field.physical_type, left_field.time_unit, left_field.timezone) != (
                right_field.physical_type, right_field.time_unit, right_field.timezone
            ):
                raise RuntimeMaterializationError("Relationship keys require identical physical types.")
