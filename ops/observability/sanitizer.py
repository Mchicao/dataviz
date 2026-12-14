
from __future__ import annotations

import re
from typing import Any

REDACTED = "[REDACTED]"

_EMAIL_RE = re.compile(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}")

_CC_RE = re.compile(r"\b(?:\d[ \-]?){13,19}\b")

_JWT_RE = re.compile(r"\beyJ[A-Za-z0-9_\-]{4,}\.[A-Za-z0-9_\-]{4,}\.[A-Za-z0-9_\-]{4,}\b")

_CONN_STR_RE = re.compile(r"(?i)([a-z0-9+.\-]+://[^:]+:)([^@]+)(@[^/\s]+)")

_PEM_KEY_RE = re.compile(r"-----BEGIN\s+[A-Z0-9\s]+KEY-----[\s\S]+?-----END\s+[A-Z0-9\s]+KEY-----")

_SECRET_KV_RE = re.compile(
    r"(?i)(\b(?:token|api[_\-]?key|x[_\-]?api[_\-]?key|secret|password|passwd|pwd|bearer|authorization|"
    r"auth[_\-]?token|client[_\-]?secret|access[_\-]?key|private[_\-]?key|conn[_\-]?str|connection[_\-]?string)\b\s*[:=]\s*)"
    r"([\"']?)([A-Za-z0-9_\-./+=:\\]{6,})([\"']?)"
)

_BLOB_RE = re.compile(r"[A-Za-z0-9+/=_\-]{32,}")

_SENSITIVE_KEY_RE = re.compile(
    r"(?i)(token|secret|password|passwd|pwd|api[_\-]?key|authorization|bearer|"
    r"email|customer|user[_\-]?id|ssn|phone|credit[_\-]?card|pan)"
)


def redact_string(value: str) -> str:
    if not isinstance(value, str):
        return value

    sanitized = _PEM_KEY_RE.sub(REDACTED, value)
    sanitized = _CONN_STR_RE.sub(f"\\1{REDACTED}\\3", sanitized)
    sanitized = _SECRET_KV_RE.sub(
        lambda m: f"{m.group(1)}{m.group(2)}{REDACTED}{m.group(4)}", sanitized
    )
    sanitized = _JWT_RE.sub(REDACTED, sanitized)
    sanitized = _EMAIL_RE.sub(REDACTED, sanitized)
    sanitized = _CC_RE.sub(REDACTED, sanitized)
    sanitized = _BLOB_RE.sub(REDACTED, sanitized)
    return sanitized


def is_sensitive_key(key: Any) -> bool:
    return isinstance(key, str) and bool(_SENSITIVE_KEY_RE.search(key))


def sanitize_value(value: Any) -> Any:
    if isinstance(value, str):
        return redact_string(value)
    if isinstance(value, dict):
        sanitized: dict[Any, Any] = {}
        for key, val in value.items():
            sanitized[key] = REDACTED if is_sensitive_key(key) else sanitize_value(val)
        return sanitized
    if isinstance(value, (list, tuple, set)):
        return [sanitize_value(item) for item in value]
    return value
