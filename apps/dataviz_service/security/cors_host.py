from __future__ import annotations

import logging
from collections.abc import Sequence

from apps.dataviz_service.contracts import SanitizedServiceError

logger = logging.getLogger("dataviz_service.security.cors_host")


class CorsHostError(SanitizedServiceError):

    def __init__(self, message: str = "Origin or Host header is not permitted.") -> None:
        super().__init__(message, status_code=403, error_code="INVALID_CORS_OR_HOST")


def _validate_origin_python(origin: str, allowed_origins: Sequence[str]) -> str:
    if not isinstance(origin, str) or not origin.strip():
        raise CorsHostError("Origin header must not be empty.")

    cleaned = origin.strip()

    if "\r" in cleaned or "\n" in cleaned:
        logger.warning("CorsHost boundary: CRLF detected in Origin header")
        raise CorsHostError("CRLF characters in header are forbidden.")

    valid_set = set(allowed_origins)

    if cleaned not in valid_set:
        logger.warning(
            "CorsHost boundary: Origin '%s' not in allowed set %s", cleaned, valid_set
        )
        raise CorsHostError("Origin is not allowed by CORS policy.")

    return cleaned


def _validate_host_python(host: str, allowed_hosts: Sequence[str]) -> str:
    if not isinstance(host, str) or not host.strip():
        raise CorsHostError("Host header must not be empty.")

    cleaned = host.strip()

    if "\r" in cleaned or "\n" in cleaned:
        logger.warning("CorsHost boundary: CRLF detected in Host header")
        raise CorsHostError("CRLF characters in Host header are forbidden.")

    if "@" in host or "/" in host or "\\" in host or " " in host or "\t" in host:
        logger.warning(
            "CorsHost boundary: malformed or injection payload in Host header '%s'", host
        )
        raise CorsHostError("Host header contains forbidden characters (@, /, \\, or space).")

    cleaned = host.strip()

    host_no_port = cleaned.split(":")[0].lower() if ":" in cleaned else cleaned.lower()
    valid_set = set(h.lower() for h in allowed_hosts)

    if host_no_port not in valid_set and cleaned.lower() not in valid_set:
        logger.warning("CorsHost boundary: Host '%s' not in trusted host set", cleaned)
        raise CorsHostError("Host header is not in the trusted host list.")

    return cleaned


class CorsHostBoundary:

    @staticmethod
    def validate_origin(origin: str, allowed_origins: Sequence[str]) -> str:
        from apps.dataviz_service.security.rust_cors_host import dispatch_validate_origin

        return dispatch_validate_origin(origin, allowed_origins, _validate_origin_python)

    @staticmethod
    def validate_host(host: str, allowed_hosts: Sequence[str]) -> str:
        from apps.dataviz_service.security.rust_cors_host import dispatch_validate_host

        return dispatch_validate_host(host, allowed_hosts, _validate_host_python)
