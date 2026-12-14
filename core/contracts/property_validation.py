
from __future__ import annotations

import re
from collections.abc import Mapping
from typing import Any

_FORBIDDEN_CARRIER_KEYS: frozenset[str] = frozenset(
    {"raw_sql", "query", "secret", "password", "token", "connection_string", "dsn", "sql"}
)
_FORBIDDEN_CARRIER_KEYS_CF: frozenset[str] = frozenset(k.casefold() for k in _FORBIDDEN_CARRIER_KEYS)

_EXECUTABLE_SQL_VALUE: re.Pattern[str] = re.compile(
    r"\b(select|insert|update|delete|merge|create|drop|alter|truncate)\b"
    r"[^;\n]{0,60}?\b(from|into|table|values|set)\b",
    re.IGNORECASE | re.DOTALL,
)

_USERINFO_VALUE: re.Pattern[str] = re.compile(r"://[^\s/@]+:[^\s/@]+@")

_SECRET_ASSIGNMENT_VALUE: re.Pattern[str] = re.compile(
    r"\b(password|passwd|pwd|secret|token|api[_-]?key|connection[_-]?string|dsn)"
    r"\s*[:=]\s*\S+",
    re.IGNORECASE,
)

_PRIVATE_KEY_VALUE: re.Pattern[str] = re.compile(r"-----BEGIN [^-]+ PRIVATE KEY-----")


def scan_property_value(value: Any, context: str) -> None:
    if value is None:
        return
    if isinstance(value, str):
        if _USERINFO_VALUE.search(value):
            raise ValueError(f"{context} property value embeds userinfo credentials")
        if _SECRET_ASSIGNMENT_VALUE.search(value):
            raise ValueError(f"{context} property value embeds a secret assignment")
        if _PRIVATE_KEY_VALUE.search(value):
            raise ValueError(f"{context} property value embeds a private key")
        if _EXECUTABLE_SQL_VALUE.search(value):
            raise ValueError(f"{context} property value embeds executable SQL")
        return
    if isinstance(value, (bool, int, float)):
        return
    if isinstance(value, Mapping):
        for sub_key, sub_value in value.items():
            if not isinstance(sub_key, str):
                raise TypeError(
                    f"{context} property key must be a string, got {type(sub_key).__name__}"
                )
            if sub_key.casefold() in _FORBIDDEN_CARRIER_KEYS_CF:
                raise ValueError(
                    f"{context} properties contains forbidden carrier key {sub_key!r}"
                )
            scan_property_value(sub_value, context)
        return
    if isinstance(value, (list, tuple)):
        for item in value:
            scan_property_value(item, context)
        return
    raise ValueError(
        f"{context} property must be a scalar, mapping, or list of scalars, got {type(value).__name__}"
    )


def validate_safe_properties(props: Mapping[str, Any], context: str) -> dict[str, Any]:
    if not isinstance(props, Mapping):
        raise TypeError(f"{context} properties must be an object")
    for k, v in props.items():
        if not isinstance(k, str):
            raise TypeError(f"{context} property key must be a string, got {type(k).__name__}")
        if k.casefold() in _FORBIDDEN_CARRIER_KEYS_CF:
            raise ValueError(f"{context} properties contains forbidden carrier key {k!r}")
        scan_property_value(v, context)
    return dict(props)


__all__ = ["scan_property_value", "validate_safe_properties"]
