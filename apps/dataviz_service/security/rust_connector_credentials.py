from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Iterable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar, cast
from urllib.parse import urlsplit

from pydantic import ValidationError
from pydantic_core import InitErrorDetails

from apps.dataviz_service.contracts import SanitizedServiceError
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from apps.dataviz_service.security.connector_credentials import ConnectorCredentialSecret

PROTOCOL = "dataviz.service_connector_credentials.v1"
MODE_ENV = "DATAVIZ_SERVICE_CONNECTOR_CREDENTIALS_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_CONNECTOR_CREDENTIALS_BINARY"
MAX_REQUEST_BYTES = 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 16_384
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 100_000
TIMEOUT_SECONDS = 10.0

_SECRET_RESULT_KEYS = frozenset(
    {"base_url", "allowed_principals", "scope", "ttl_seconds", "auth_kind", "token", "hostname"}
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceConnectorCredentialsError(RuntimeError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_service_connector_credentials",
    "Service connector credentials",
    RustServiceConnectorCredentialsError,
    _limits,
    logger=_logger,
    messages={Failure.RESPONSE_UNSUPPORTED: "{label} worker returned an invalid rejection."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-connector-credentials", BINARY_ENV, RustServiceConnectorCredentialsError, "Service connector credentials",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "rejected":
        _BRIDGE.rejected(response)
    return response


def _to_json_safe(value: Any, depth: int = 0) -> Any:
    if depth >= MAX_RESPONSE_DEPTH - 4:
        return {"__non_json__": type(value).__name__}
    if value is None or type(value) is bool:
        return value
    if isinstance(value, int):
        return int(value)
    if isinstance(value, str):
        return str(value)
    if isinstance(value, float):
        return value if math.isfinite(value) else {"__non_json__": "float"}
    if isinstance(value, (list, tuple, set, frozenset)):
        return [_to_json_safe(item, depth + 1) for item in value]
    if isinstance(value, Mapping):
        out: dict[str, Any] = {}
        for key, item in value.items():
            if not isinstance(key, str):
                return {"__non_json__": "non_str_key"}
            out[str(key)] = _to_json_safe(item, depth + 1)
        return out
    return {"__non_json__": type(value).__name__}


def _raise_validation_error(errors: Any) -> Any:
    if not isinstance(errors, list) or not errors:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials validation error payload is invalid."
        )
    details: list[InitErrorDetails] = []
    for entry in errors:
        if not isinstance(entry, dict):
            raise RustServiceConnectorCredentialsError(
                "Service connector credentials validation error entry is invalid."
            )
        err_type = entry.get("type")
        loc = entry.get("loc")
        msg = entry.get("msg")
        if (
            type(err_type) is not str
            or not isinstance(loc, list)
            or any(type(part) not in (str, int) for part in loc)
            or type(msg) is not str
        ):
            raise RustServiceConnectorCredentialsError(
                "Service connector credentials validation error entry shape is invalid."
            )
        if err_type == "value_error":
            details.append(
                {
                    "type": "value_error",
                    "loc": tuple(loc),
                    "input": None,
                    "ctx": {"error": ValueError(msg)},
                }
            )
        else:
            details.append(
                {
                    "type": "value_error",
                    "loc": tuple(loc),
                    "input": None,
                    "ctx": {"error": ValueError(msg)},
                }
            )
    raise ValidationError.from_exception_data("ConnectorCredentialSecret", details)


def _handle_domain_error(response: dict[str, Any]) -> None:
    from apps.dataviz_service.security.connector_credentials import CredentialDecryptionError

    status = response.get("status")
    if status == "value_error":
        if (
            set(response) == {"protocol", "status", "error_class", "message"}
            and response["error_class"] == "ValueError"
            and type(response["message"]) is str
        ):
            raise ValueError(response["message"])
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials value_error shape is invalid."
        )
    if status == "sanitized_service_error":
        if (
            set(response)
            == {"protocol", "status", "error_class", "status_code", "error_code", "message"}
            and response["error_class"] == "SanitizedServiceError"
            and type(response["status_code"]) is int
            and type(response["error_code"]) is str
            and type(response["message"]) is str
        ):
            raise SanitizedServiceError(
                response["message"],
                status_code=response["status_code"],
                error_code=response["error_code"],
            )
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials sanitized_service_error shape is invalid."
        )
    if status == "credential_decryption_error":
        if (
            set(response) == {"protocol", "status", "error_class"}
            and response["error_class"] == "CredentialDecryptionError"
        ):
            raise CredentialDecryptionError()
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials decryption_error shape is invalid."
        )
    if status == "validation_error":
        if (
            set(response) == {"protocol", "status", "error_class", "errors"}
            and response["error_class"] == "ValidationError"
        ):
            _raise_validation_error(response["errors"])
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials validation_error shape is invalid."
        )


def _ok_result(response: dict[str, Any], expected_keys: frozenset[str]) -> dict[str, Any]:
    _handle_domain_error(response)
    if response.get("status") != "ok" or set(response) != {"protocol", "status", "result"}:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials response shape is invalid."
        )
    result = response["result"]
    if not isinstance(result, dict) or frozenset(result) != expected_keys:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials result shape is invalid."
        )
    return result


def _parse_secret_result(result: dict[str, Any]) -> dict[str, Any]:
    base_url = result["base_url"]
    allowed_principals = result["allowed_principals"]
    scope = result["scope"]
    ttl_seconds = result["ttl_seconds"]
    auth_kind = result["auth_kind"]
    token = result["token"]
    hostname = result["hostname"]
    if (
        type(base_url) is not str
        or not isinstance(allowed_principals, list)
        or any(type(p) is not str for p in allowed_principals)
        or type(scope) is not str
        or type(ttl_seconds) is not int
        or auth_kind != "token_ref"
        or type(token) is not str
        or type(hostname) is not str
    ):
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials secret result payload is invalid."
        )
    return {
        "base_url": base_url,
        "allowed_principals": tuple(allowed_principals),
        "scope": scope,
        "ttl_seconds": ttl_seconds,
        "auth_kind": "token_ref",
        "token": token,
        "hostname": hostname,
    }


def validate_secret_native(payload: Any) -> dict[str, Any]:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": _to_json_safe(payload),
        }
    )
    return _parse_secret_result(_ok_result(response, _SECRET_RESULT_KEYS))


def validate_secret_json_native(raw_json: str | bytes | bytearray) -> dict[str, Any]:
    if isinstance(raw_json, (bytes, bytearray)):
        try:
            text = bytes(raw_json).decode("utf-8")
        except UnicodeDecodeError:
            _raise_validation_error([{"type": "json_invalid", "loc": [], "msg": "Invalid JSON"}])
    elif isinstance(raw_json, str):
        text = str(raw_json)
    else:
        _raise_validation_error([{"type": "json_invalid", "loc": [], "msg": "Invalid JSON"}])
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_secret_json",
            "raw_json": text,
        }
    )
    return _parse_secret_result(_ok_result(response, _SECRET_RESULT_KEYS))


def extract_hostname_native(base_url: str) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "extract_hostname",
            "base_url": base_url,
        }
    )
    result = _ok_result(response, frozenset({"hostname"}))
    hostname = result["hostname"]
    if type(hostname) is not str:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials hostname payload is invalid."
        )
    return hostname


def validate_base64_key_native(raw: str) -> None:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_base64_key",
            "raw": raw,
        }
    )
    result = _ok_result(response, frozenset({"valid", "decoded_len"}))
    if result["valid"] is not True or result["decoded_len"] != 32:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials base64 key payload is invalid."
        )


def validate_cipher_keys_native(keys: Mapping[str, bytes], active_key_id: str) -> None:
    encoded_keys = [
        [
            str(key_id) if isinstance(key_id, str) else None,
            len(key) if isinstance(key, (bytes, bytearray)) else -1,
        ]
        for key_id, key in keys.items()
    ]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_cipher_keys",
            "keys": encoded_keys,
            "active_key_id": active_key_id if isinstance(active_key_id, str) else None,
        }
    )
    result = _ok_result(response, frozenset({"valid"}))
    if result["valid"] is not True:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials cipher keys payload is invalid."
        )


def validate_scope_id_native(value: Any, label: str) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_scope_id",
            "value": str(value) if isinstance(value, str) else None,
            "label": label,
        }
    )
    result = _ok_result(response, frozenset({"value"}))
    valid = result["value"]
    if type(valid) is not str:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials scope id payload is invalid."
        )
    return valid


def build_aad_native(tenant_id: str, source_id: str) -> bytes:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "build_aad",
            "tenant_id": tenant_id,
            "source_id": source_id,
        }
    )
    result = _ok_result(response, frozenset({"aad"}))
    aad = result["aad"]
    if type(aad) is not str:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials AAD payload is invalid."
        )
    return aad.encode("utf-8")


def validate_decrypt_envelope_native(
    tenant_id: str,
    source_id: str,
    key_id: str,
    known_key_ids: Iterable[str],
    blob: Any,
) -> bytes:
    blob_is_bytes = isinstance(blob, bytes)
    blob_len = len(blob) if blob_is_bytes else 0
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_decrypt_envelope",
            "tenant_id": tenant_id,
            "source_id": source_id,
            "key_id": key_id,
            "known_key_ids": list(known_key_ids),
            "blob_is_bytes": blob_is_bytes,
            "blob_len": blob_len,
        }
    )
    result = _ok_result(response, frozenset({"aad", "nonce_bytes"}))
    aad = result["aad"]
    if type(aad) is not str or result["nonce_bytes"] != 12:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials decrypt envelope payload is invalid."
        )
    return aad.encode("utf-8")


def prepare_save_native(
    has_cipher: bool,
    tenant_id: str,
    project_id: Any,
    source_id: Any,
) -> bytes:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "prepare_save",
            "has_cipher": has_cipher,
            "tenant_id": tenant_id,
            "project_id": str(project_id) if isinstance(project_id, str) else None,
            "source_id": str(source_id) if isinstance(source_id, str) else None,
        }
    )
    result = _ok_result(response, frozenset({"aad"}))
    aad = result["aad"]
    if type(aad) is not str:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials prepare_save payload is invalid."
        )
    return aad.encode("utf-8")


def prepare_resolve_native(
    has_cipher: bool,
    has_record: bool,
    tenant_id: str,
    source_id: str,
    key_id: str,
    known_key_ids: Iterable[str],
    blob: Any,
) -> bytes:
    blob_is_bytes = isinstance(blob, bytes)
    blob_len = len(blob) if blob_is_bytes else 0
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "prepare_resolve",
            "has_cipher": has_cipher,
            "has_record": has_record,
            "tenant_id": tenant_id,
            "source_id": source_id,
            "key_id": key_id,
            "known_key_ids": list(known_key_ids),
            "blob_is_bytes": blob_is_bytes,
            "blob_len": blob_len,
        }
    )
    result = _ok_result(response, frozenset({"aad", "nonce_bytes"}))
    aad = result["aad"]
    if type(aad) is not str or result["nonce_bytes"] != 12:
        raise RustServiceConnectorCredentialsError(
            "Service connector credentials prepare_resolve payload is invalid."
        )
    return aad.encode("utf-8")


class _CredentialShadowPolicy(ShadowPolicy):
    __slots__ = ()

    def same_error(self, left: BaseException, right: BaseException) -> bool:
        from apps.dataviz_service.security.connector_credentials import CredentialDecryptionError

        if isinstance(left, ValidationError) and isinstance(right, ValidationError):
            return True
        if isinstance(left, CredentialDecryptionError) and isinstance(right, CredentialDecryptionError):
            return True
        if isinstance(left, SanitizedServiceError) and isinstance(right, SanitizedServiceError):
            return (
                left.message == right.message
                and left.status_code == right.status_code
                and left.error_code == right.error_code
            )
        if type(left) is ValueError and type(right) is ValueError:
            return str(left) == str(right)
        return False


def _dispatch(
    python_call: Callable[[], _T],
    native_call: Callable[[], _T],
    *,
    compare: Callable[[_T, _T], bool] | None = None,
) -> _T:
    from apps.dataviz_service.security.connector_credentials import CredentialDecryptionError

    def equivalent(native: _T, original: _T) -> bool:
        if compare is not None:
            return compare(original, native)
        return type(native) is type(original) and native == original

    return _BRIDGE.dispatch(
        configured_mode(),
        python_call,
        native_call,
        policy=_CredentialShadowPolicy(
            compared_errors=(ValidationError, CredentialDecryptionError, SanitizedServiceError, ValueError),
        ),
        equivalent=equivalent,
    )


def _secret_to_dict(secret: ConnectorCredentialSecret) -> dict[str, Any]:
    return {
        "base_url": secret.base_url,
        "allowed_principals": secret.allowed_principals,
        "scope": secret.scope,
        "ttl_seconds": secret.ttl_seconds,
        "auth_kind": secret.auth_kind,
        "token": secret.token,
        "hostname": urlsplit(secret.base_url).hostname or "",
    }


def _dispatch_secret(
    python_call: Callable[[], ConnectorCredentialSecret],
    native_call: Callable[[], dict[str, Any]],
    construct_native: Callable[[dict[str, Any]], ConnectorCredentialSecret],
) -> ConnectorCredentialSecret:
    mode = configured_mode()
    if mode == "python":
        return python_call()
    if mode == "rust":
        return construct_native(native_call())
    return cast(
        "ConnectorCredentialSecret",
        _BRIDGE.shadow(
            python_call,
            native_call,
            policy=ShadowPolicy(compared_errors=(ValidationError,), error_attrs=()),
            equivalent=lambda native, original: native
            == _secret_to_dict(cast("ConnectorCredentialSecret", original)),
        ),
    )


def dispatch_validate_secret(
    payload: Any,
    python_call: Callable[[], ConnectorCredentialSecret],
    construct_native: Callable[[dict[str, Any]], ConnectorCredentialSecret],
) -> ConnectorCredentialSecret:
    return _dispatch_secret(python_call, lambda: validate_secret_native(payload), construct_native)


def dispatch_validate_secret_json(
    raw_json: str | bytes | bytearray,
    python_call: Callable[[], ConnectorCredentialSecret],
    construct_native: Callable[[dict[str, Any]], ConnectorCredentialSecret],
) -> ConnectorCredentialSecret:
    return _dispatch_secret(python_call, lambda: validate_secret_json_native(raw_json), construct_native)


def dispatch_extract_hostname(base_url: str, python_call: Callable[[], str]) -> str:
    return _dispatch(python_call, lambda: extract_hostname_native(base_url))


def dispatch_validate_base64_key(raw: str, python_call: Callable[[], None]) -> None:
    _dispatch(python_call, lambda: validate_base64_key_native(raw))


def dispatch_validate_cipher_keys(
    keys: Mapping[str, bytes],
    active_key_id: str,
    python_call: Callable[[], None],
) -> None:
    _dispatch(python_call, lambda: validate_cipher_keys_native(keys, active_key_id))


def dispatch_validate_scope_id(
    value: Any,
    label: str,
    python_call: Callable[[], str],
) -> str:
    return _dispatch(python_call, lambda: validate_scope_id_native(value, label))


def dispatch_build_aad(
    tenant_id: str,
    source_id: str,
    python_call: Callable[[], bytes],
) -> bytes:
    return _dispatch(python_call, lambda: build_aad_native(tenant_id, source_id))


def dispatch_validate_decrypt_envelope(
    tenant_id: str,
    source_id: str,
    key_id: str,
    known_key_ids: Iterable[str],
    blob: Any,
    python_call: Callable[[], bytes],
) -> bytes:
    return _dispatch(
        python_call,
        lambda: validate_decrypt_envelope_native(
            tenant_id, source_id, key_id, known_key_ids, blob
        ),
    )


def dispatch_prepare_save(
    has_cipher: bool,
    tenant_id: str,
    project_id: Any,
    source_id: Any,
    python_call: Callable[[], bytes],
) -> bytes:
    return _dispatch(
        python_call,
        lambda: prepare_save_native(has_cipher, tenant_id, project_id, source_id),
    )


def dispatch_prepare_resolve(
    has_cipher: bool,
    has_record: bool,
    tenant_id: str,
    source_id: str,
    key_id: str,
    known_key_ids: Iterable[str],
    blob: Any,
    python_call: Callable[[], bytes],
) -> bytes:
    return _dispatch(
        python_call,
        lambda: prepare_resolve_native(
            has_cipher, has_record, tenant_id, source_id, key_id, known_key_ids, blob
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceConnectorCredentialsError",
    "TIMEOUT_SECONDS",
    "build_aad_native",
    "configured_binary",
    "configured_mode",
    "dispatch_build_aad",
    "dispatch_extract_hostname",
    "dispatch_prepare_resolve",
    "dispatch_prepare_save",
    "dispatch_validate_base64_key",
    "dispatch_validate_cipher_keys",
    "dispatch_validate_decrypt_envelope",
    "dispatch_validate_scope_id",
    "dispatch_validate_secret",
    "dispatch_validate_secret_json",
    "extract_hostname_native",
    "parse_response",
    "prepare_resolve_native",
    "prepare_save_native",
    "validate_base64_key_native",
    "validate_cipher_keys_native",
    "validate_decrypt_envelope_native",
    "validate_scope_id_native",
    "validate_secret_json_native",
    "validate_secret_native",
]
