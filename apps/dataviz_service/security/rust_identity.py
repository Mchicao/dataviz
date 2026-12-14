from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any, TypeVar

import jwt

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security import identity as identity_module
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.service_identity.v1"
MODE_ENV = "DATAVIZ_SERVICE_IDENTITY_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_IDENTITY_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0

_EPOCH_UTC = datetime(1970, 1, 1, tzinfo=UTC)
_SCOPE_TOKEN_TO_ENUM: dict[str, Scope] = {
    "dataviz:read": Scope.READ,
    "dataviz:write": Scope.WRITE,
    "jobs:run": Scope.RUN,
    "admin:all": Scope.ADMIN,
}
_VALID_OK_KEY_SETS: tuple[frozenset[str], ...] = (
    frozenset({"valid"}),
    frozenset({"issuer", "key_index"}),
    frozenset(
        {
            "id",
            "tenant_id",
            "issuer",
            "audiences",
            "scopes",
            "roles",
            "email",
            "expires_at_micros",
        }
    ),
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceIdentityError(RuntimeError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_service_identity",
    "Service identity",
    RustServiceIdentityError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-identity", BINARY_ENV, RustServiceIdentityError, "Service identity",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustServiceIdentityError("Service identity request budget exceeded.")
    deadline = time.monotonic() + TIMEOUT_SECONDS
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(
    raw: bytes, expected_result_keys: set[str] | frozenset[str] | None = None
) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    status = envelope.get("status")
    if status == "rejected":
        if set(envelope) != {"protocol", "status", "reason"} or type(envelope["reason"]) is not str:
            raise RustServiceIdentityError("Service identity rejection shape is invalid.")
        raise RustServiceIdentityError("Service identity worker rejected the request.")
    if status == "value_error":
        if (
            set(envelope) != {"protocol", "status", "error_class", "message"}
            or envelope["error_class"] != "ValueError"
            or type(envelope["message"]) is not str
        ):
            raise RustServiceIdentityError(
                "Service identity value error payload is invalid."
            )
        return envelope
    if status == "oidc_token_error":
        expected = {
            "protocol",
            "status",
            "error_class",
            "error_code",
            "status_code",
            "message",
            "warning",
        }
        if set(envelope) != expected:
            raise RustServiceIdentityError(
                "Service identity token error shape is invalid."
            )
        warning = envelope["warning"]
        if (
            envelope["error_class"] != "OIDCTokenError"
            or envelope["error_code"] != "OIDC_TOKEN_INVALID"
            or type(envelope["status_code"]) is not int
            or envelope["status_code"] != 401
            or type(envelope["message"]) is not str
            or (
                warning is not None
                and (not isinstance(warning, dict) or type(warning.get("code")) is not str)
            )
        ):
            raise RustServiceIdentityError(
                "Service identity token error payload is invalid."
            )
        return envelope
    if status != "ok" or set(envelope) != {"protocol", "status", "result"}:
        raise RustServiceIdentityError("Service identity response shape is invalid.")
    result = envelope["result"]
    if not isinstance(result, dict):
        raise RustServiceIdentityError("Service identity result payload is invalid.")
    result_keys = frozenset(result)
    if expected_result_keys is not None:
        if result_keys != frozenset(expected_result_keys):
            raise RustServiceIdentityError("Service identity result shape is invalid.")
    elif result_keys not in _VALID_OK_KEY_SETS:
        raise RustServiceIdentityError("Service identity result shape is invalid.")
    return envelope


def _call(
    operation: str,
    expected_result_keys: set[str] | frozenset[str],
    **fields: Any,
) -> dict[str, Any]:
    request = {"protocol": PROTOCOL, "op": operation, **fields}
    return parse_response(_invoke(_BRIDGE.encode(request)), expected_result_keys)


def _as_utc(value: datetime) -> datetime:
    if value.tzinfo is None:
        return value.replace(tzinfo=UTC)
    return value.astimezone(UTC)


def _datetime_to_epoch_micros(value: datetime) -> int:
    utc = _as_utc(value)
    delta = utc - _EPOCH_UTC
    return (delta.days * 86_400 + delta.seconds) * 1_000_000 + delta.microseconds


def _epoch_micros_to_datetime(micros: int) -> datetime:
    return _EPOCH_UTC + timedelta(microseconds=micros)


def _to_json_safe(value: Any, depth: int = 0) -> Any:
    if depth >= MAX_DEPTH - 8:
        return {"__non_json__": type(value).__name__}
    if value is None or type(value) is bool or type(value) is int or type(value) is str:
        return value
    if type(value) is float:
        return value if math.isfinite(value) else {"__non_json__": "float"}
    if type(value) is list:
        return [_to_json_safe(item, depth + 1) for item in value]
    if type(value) is dict:
        out: dict[str, Any] = {}
        for key, item in value.items():
            if type(key) is not str:
                return {"__non_json__": type(value).__name__}
            out[key] = _to_json_safe(item, depth + 1)
        return out
    return {"__non_json__": type(value).__name__}


def _encode_timestamp_claim(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    if isinstance(value, datetime):
        return {"kind": "datetime", "micros": _datetime_to_epoch_micros(value)}
    return {"kind": "other"}


def _encode_boundary_claims(claims: Mapping[str, Any]) -> dict[str, Any]:
    return {
        "sub": _to_json_safe(claims.get("sub")),
        "iss": _to_json_safe(claims.get("iss")),
        "aud": _to_json_safe(claims.get("aud")),
        "exp": _encode_timestamp_claim(claims.get("exp")),
        "nbf": _encode_timestamp_claim(claims.get("nbf")),
        "iat": _encode_timestamp_claim(claims.get("iat")),
        "tenant_id": _to_json_safe(claims.get("tenant_id")),
        "scope": _to_json_safe(claims.get("scope")),
        "roles": _to_json_safe(claims.get("roles")),
        "email": _to_json_safe(claims.get("email")),
    }


def _emit_jwt_warning(
    warning: dict[str, Any] | None,
    *,
    raw_alg: Any,
    raw_kid: Any,
) -> None:
    if warning is None:
        return
    code = warning.get("code")
    if code == "algorithm_not_permitted":
        identity_module.logger.warning("OIDC JWT algorithm not permitted: %s", raw_alg)
    elif code == "signature_validation_failed":
        exc_type = warning.get("exc_type")
        if type(exc_type) is not str:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning("OIDC JWT signature validation failed: %s", exc_type)
    elif code == "untrusted_or_missing_issuer":
        identity_module.logger.warning(
            "OIDC boundary: untrusted or missing issuer in unverified token"
        )
    elif code == "invalid_kid_type":
        kid_type = warning.get("kid_type")
        if type(kid_type) is not str:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning(
            "OIDC boundary: invalid kid header type '%s'", kid_type
        )
    elif code == "key_lookup_mismatch":
        issuer = warning.get("issuer")
        candidate_count = warning.get("candidate_count")
        if type(issuer) is not str or type(candidate_count) is not int:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning(
            "OIDC key lookup mismatch for issuer '%s', kid '%s': found %d candidates",
            issuer,
            raw_kid,
            candidate_count,
        )
    else:
        raise RustServiceIdentityError("Service identity returned unknown JWT warning code.")


def _emit_boundary_warning(warning: dict[str, Any] | None) -> None:
    if warning is None:
        return
    code = warning.get("code")
    if code == "untrusted_issuer":
        issuer = warning.get("issuer")
        if type(issuer) is not str:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning("OIDC boundary: untrusted issuer '%s'", issuer)
    elif code == "audience_mismatch":
        audiences = warning.get("audiences")
        if not isinstance(audiences, list) or any(type(item) is not str for item in audiences):
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning("OIDC boundary: audience mismatch (%s)", audiences)
    elif code == "token_expired":
        exp_micros = warning.get("exp_micros")
        now_micros = warning.get("now_micros")
        if type(exp_micros) is not int or type(now_micros) is not int:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning(
            "OIDC boundary: token expired (exp=%s, now=%s)",
            _epoch_micros_to_datetime(exp_micros),
            _epoch_micros_to_datetime(now_micros),
        )
    elif code == "token_not_yet_valid":
        nbf_micros = warning.get("nbf_micros")
        now_micros = warning.get("now_micros")
        if type(nbf_micros) is not int or type(now_micros) is not int:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning(
            "OIDC boundary: token not yet valid (nbf=%s, now=%s)",
            _epoch_micros_to_datetime(nbf_micros),
            _epoch_micros_to_datetime(now_micros),
        )
    elif code == "token_issued_in_future":
        iat_micros = warning.get("iat_micros")
        now_micros = warning.get("now_micros")
        if type(iat_micros) is not int or type(now_micros) is not int:
            raise RustServiceIdentityError("Service identity warning payload is invalid.")
        identity_module.logger.warning(
            "OIDC boundary: token issued in the future (iat=%s, now=%s)",
            _epoch_micros_to_datetime(iat_micros),
            _epoch_micros_to_datetime(now_micros),
        )
    elif code == "missing_or_empty_tenant_id":
        identity_module.logger.warning("OIDC boundary: missing or empty tenant_id claim")
    else:
        raise RustServiceIdentityError("Service identity returned unknown boundary warning code.")


def validate_verifier_config_native(
    jwks_by_issuer: Mapping[str, Mapping[str, Any]],
    trusted_audiences: set[str],
    algorithms: tuple[str, ...],
) -> None:
    envelope = _call(
        "validate_verifier_config",
        {"valid"},
        has_jwks=bool(jwks_by_issuer),
        trusted_audiences=sorted(trusted_audiences),
        algorithms=list(algorithms),
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] != "ok" or envelope["result"]["valid"] is not True:
        raise RustServiceIdentityError("Service identity verifier config response is invalid.")


def validate_boundary_config_native(
    trusted_issuers: set[str],
    trusted_audiences: set[str],
    clock_skew_seconds: int,
) -> None:
    envelope = _call(
        "validate_boundary_config",
        {"valid"},
        trusted_issuers=sorted(trusted_issuers),
        trusted_audiences=sorted(trusted_audiences),
        clock_skew_seconds=clock_skew_seconds,
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] != "ok" or envelope["result"]["valid"] is not True:
        raise RustServiceIdentityError("Service identity boundary config response is invalid.")


def validate_boundary_claims_native(
    trusted_issuers: list[str],
    trusted_audiences: list[str],
    clock_skew_seconds: int,
    now: datetime,
    claims: Mapping[str, Any],
    *,
    emit_warnings: bool = True,
) -> identity_module.Principal:
    envelope = _call(
        "validate_boundary_claims",
        {
            "id",
            "tenant_id",
            "issuer",
            "audiences",
            "scopes",
            "roles",
            "email",
            "expires_at_micros",
        },
        trusted_issuers=trusted_issuers,
        trusted_audiences=trusted_audiences,
        clock_skew_seconds=clock_skew_seconds,
        now_micros=_datetime_to_epoch_micros(now),
        claims=_encode_boundary_claims(claims),
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] == "oidc_token_error":
        if emit_warnings:
            _emit_boundary_warning(envelope["warning"])
        raise identity_module.OIDCTokenError(envelope["message"])
    if envelope["status"] != "ok":
        raise RustServiceIdentityError("Service identity boundary response status is invalid.")
    result = envelope["result"]
    principal_id = result["id"]
    tenant_id = result["tenant_id"]
    issuer = result["issuer"]
    audiences = result["audiences"]
    raw_scopes = result["scopes"]
    roles = result["roles"]
    email = result["email"]
    expires_at_micros = result["expires_at_micros"]
    if (
        type(principal_id) is not str
        or type(tenant_id) is not str
        or type(issuer) is not str
        or not isinstance(audiences, list)
        or any(type(item) is not str for item in audiences)
        or not isinstance(raw_scopes, list)
        or any(type(item) is not str for item in raw_scopes)
        or not isinstance(roles, list)
        or any(type(item) is not str for item in roles)
        or (email is not None and type(email) is not str)
        or type(expires_at_micros) is not int
    ):
        raise RustServiceIdentityError("Service identity principal payload is invalid.")
    scopes: set[Scope] = set()
    for token in raw_scopes:
        mapped = _SCOPE_TOKEN_TO_ENUM.get(token)
        if mapped is None:
            raise RustServiceIdentityError("Service identity returned unknown scope.")
        scopes.add(mapped)
    return identity_module.Principal(
        id=principal_id,
        tenant_id=tenant_id,
        issuer=issuer,
        audiences=frozenset(audiences),
        scopes=frozenset(scopes),
        roles=frozenset(roles),
        email=email,
        expires_at=_epoch_micros_to_datetime(expires_at_micros),
    )


def verify_jwt_native(
    verifier: identity_module.JWTVerifier,
    token: str,
    *,
    emit_warnings: bool = True,
) -> identity_module.Principal:
    key_ids_by_issuer = {
        issuer: [key.key_id for key in keys] for issuer, keys in verifier._keys.items()
    }
    if not isinstance(token, str) or not token.strip():
        envelope = _call(
            "select_jwk",
            {"issuer", "key_index"},
            token_empty=True,
            alg=None,
            kid=None,
            unverified_iss=None,
            unverified_error_type=None,
            allowed_algorithms=list(verifier._algorithms),
            key_ids_by_issuer=key_ids_by_issuer,
        )
        if envelope["status"] == "oidc_token_error":
            raise identity_module.OIDCTokenError(envelope["message"])
        raise RustServiceIdentityError("Service identity rejected empty token unexpectedly.")

    raw_token = token.strip()
    try:
        header = jwt.get_unverified_header(raw_token)
    except (jwt.PyJWTError, ValueError, TypeError) as exc:
        if emit_warnings:
            identity_module.logger.warning(
                "OIDC JWT signature validation failed: %s", type(exc).__name__
            )
        raise identity_module.OIDCTokenError() from exc

    raw_alg = header.get("alg")
    raw_kid = header.get("kid")
    unverified_error_type: str | None = None
    raw_unverified_iss: Any = None
    try:
        unverified = jwt.decode(raw_token, options={"verify_signature": False})
        raw_unverified_iss = unverified.get("iss")
    except (jwt.PyJWTError, ValueError, TypeError) as exc:
        unverified_error_type = type(exc).__name__

    envelope = _call(
        "select_jwk",
        {"issuer", "key_index"},
        token_empty=False,
        alg=_to_json_safe(raw_alg),
        kid=_to_json_safe(raw_kid),
        unverified_iss=_to_json_safe(raw_unverified_iss),
        unverified_error_type=unverified_error_type,
        allowed_algorithms=list(verifier._algorithms),
        key_ids_by_issuer=key_ids_by_issuer,
    )
    if envelope["status"] == "oidc_token_error":
        if emit_warnings:
            _emit_jwt_warning(envelope["warning"], raw_alg=raw_alg, raw_kid=raw_kid)
        raise identity_module.OIDCTokenError(envelope["message"])
    if envelope["status"] != "ok":
        raise RustServiceIdentityError("Service identity select_jwk response status is invalid.")

    result = envelope["result"]
    issuer = result["issuer"]
    key_index = result["key_index"]
    if type(issuer) is not str or type(key_index) is not int:
        raise RustServiceIdentityError("Service identity select_jwk payload is invalid.")
    keys = verifier._keys.get(issuer, ())
    if key_index < 0 or key_index >= len(keys):
        raise RustServiceIdentityError("Service identity select_jwk key_index out of bounds.")

    try:
        claims = jwt.decode(
            raw_token,
            key=keys[key_index].key,
            algorithms=list(verifier._algorithms),
            audience=list(verifier._audiences),
            issuer=issuer,
            leeway=verifier._leeway,
            options={"require": ["sub", "iss", "aud", "exp", "tenant_id"]},
        )
    except (jwt.PyJWTError, ValueError, TypeError) as exc:
        if emit_warnings:
            identity_module.logger.warning(
                "OIDC JWT signature validation failed: %s", type(exc).__name__
            )
        raise identity_module.OIDCTokenError() from exc

    normalized = dict(claims)
    for name in ("exp", "nbf", "iat"):
        value = normalized.get(name)
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            normalized[name] = datetime.fromtimestamp(value, tz=UTC)

    return validate_boundary_claims_native(
        [issuer],
        sorted(verifier._audiences),
        verifier._leeway,
        datetime.now(UTC),
        normalized,
        emit_warnings=emit_warnings,
    )


def _dispatch(
    python_call: Callable[[], _T],
    native_call: Callable[[bool], _T],
) -> _T:
    mode = configured_mode()
    if mode == "python":
        return python_call()
    if mode == "rust":
        return native_call(True)
    try:
        original = python_call()
    except identity_module.OIDCTokenError as py_err:
        try:
            native_call(False)
        except identity_module.OIDCTokenError as rust_err:
            status = (
                "match"
                if (
                    rust_err.message == py_err.message
                    and rust_err.status_code == py_err.status_code
                    and rust_err.error_code == py_err.error_code
                )
                else "mismatch"
            )
        except Exception:
            status = "rejected"
        else:
            status = "mismatch"
        _logger.info("rust_service_identity status=%s", status)
        raise
    except ValueError as py_val_err:
        try:
            native_call(False)
        except ValueError as rust_val_err:
            status = "match" if str(rust_val_err) == str(py_val_err) else "mismatch"
        except Exception:
            status = "rejected"
        else:
            status = "mismatch"
        _logger.info("rust_service_identity status=%s", status)
        raise
    except Exception:
        _logger.info("rust_service_identity status=python_error")
        raise
    try:
        native_result = native_call(False)
        status = (
            "match"
            if (type(native_result) is type(original) and native_result == original)
            else "mismatch"
        )
    except (identity_module.OIDCTokenError, ValueError):
        status = "mismatch"
    except Exception:
        status = "rejected"
    _logger.info("rust_service_identity status=%s", status)
    return original


def validate_verifier_config(
    jwks_by_issuer: Mapping[str, Mapping[str, Any]],
    trusted_audiences: set[str],
    algorithms: tuple[str, ...],
    python_call: Callable[[], None],
) -> None:
    _dispatch(
        python_call,
        lambda _emit_warnings: validate_verifier_config_native(
            jwks_by_issuer, trusted_audiences, algorithms
        ),
    )


def validate_boundary_config(
    trusted_issuers: set[str],
    trusted_audiences: set[str],
    clock_skew_seconds: int,
    python_call: Callable[[], None],
) -> None:
    _dispatch(
        python_call,
        lambda _emit_warnings: validate_boundary_config_native(
            trusted_issuers, trusted_audiences, clock_skew_seconds
        ),
    )


def validate_boundary(
    boundary: identity_module.OIDCBoundary,
    claims: Mapping[str, Any],
) -> identity_module.Principal:
    return _dispatch(
        lambda: boundary._validate_python(claims),
        lambda emit_warnings: validate_boundary_claims_native(
            sorted(boundary._trusted_issuers),
            sorted(boundary._trusted_audiences),
            int(boundary._skew.total_seconds()),
            boundary._clock(),
            claims,
            emit_warnings=emit_warnings,
        ),
    )


def verify_jwt(
    verifier: identity_module.JWTVerifier,
    token: str,
) -> identity_module.Principal:
    return _dispatch(
        lambda: verifier._verify_python(token),
        lambda emit_warnings: verify_jwt_native(
            verifier, token, emit_warnings=emit_warnings
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_DEPTH",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceIdentityError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "parse_response",
    "validate_boundary",
    "validate_boundary_claims_native",
    "validate_boundary_config",
    "validate_boundary_config_native",
    "validate_verifier_config",
    "validate_verifier_config_native",
    "verify_jwt",
    "verify_jwt_native",
]
