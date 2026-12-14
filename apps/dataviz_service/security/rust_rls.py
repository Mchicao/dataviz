from __future__ import annotations

import logging
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any, TypeVar

from apps.dataviz_service.security import rls as rls_module
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_rls.v1"
MODE_ENV = "DATAVIZ_SERVICE_RLS_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_RLS_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0

_ROLE_CONTRACT_REASONS = frozenset(
    {
        "empty_expected_tenant_id",
        "empty_filter_expression",
        "null_byte",
        "bypass_predicate",
        "missing_tenant_column",
    }
)
_SQL_PREDICATE_REASONS = frozenset(
    {
        "empty_sql_predicate",
        "sql_bypass_predicate",
        "sql_missing_tenant_column",
    }
)
_ALL_CONTRACT_REASONS = _ROLE_CONTRACT_REASONS | _SQL_PREDICATE_REASONS
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceRLSError(RuntimeError):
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
    "rust_service_rls",
    "Service RLS",
    RustServiceRLSError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable."},
)
_SHADOW = ShadowPolicy(
    compared_errors=(rls_module.RLSContractError,),
    error_attrs=("message", "status_code", "error_code"),
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-rls", BINARY_ENV, RustServiceRLSError, "Service RLS",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(
    raw: bytes, expected_result_keys: set[str] | frozenset[str] | None = None
) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    status = envelope.get("status")
    if status == "rejected":
        if set(envelope) != {"protocol", "status", "reason"} or type(envelope["reason"]) is not str:
            raise RustServiceRLSError("Service RLS rejection shape is invalid.")
        raise RustServiceRLSError("Service RLS worker rejected the request.")
    if status == "contract_error":
        expected = {
            "protocol",
            "status",
            "error_class",
            "error_code",
            "status_code",
            "reason",
            "message",
        }
        if set(envelope) != expected:
            raise RustServiceRLSError("Service RLS contract error shape is invalid.")
        if (
            envelope["error_class"] != "RLSContractError"
            or envelope["error_code"] != "RLS_CONTRACT_VIOLATION"
            or type(envelope["status_code"]) is not int
            or envelope["status_code"] != 400
            or type(envelope["reason"]) is not str
            or envelope["reason"] not in _ALL_CONTRACT_REASONS
            or type(envelope["message"]) is not str
        ):
            raise RustServiceRLSError("Service RLS contract error payload is invalid.")
        return envelope
    if status != "ok" or set(envelope) != {"protocol", "status", "result"}:
        raise RustServiceRLSError("Service RLS response shape is invalid.")
    result = envelope["result"]
    if not isinstance(result, dict):
        raise RustServiceRLSError("Service RLS result payload is invalid.")
    result_keys = set(result)
    if expected_result_keys is not None:
        if result_keys != set(expected_result_keys):
            raise RustServiceRLSError("Service RLS result shape is invalid.")
    elif result_keys not in ({"valid"}, {"cleaned"}):
        raise RustServiceRLSError("Service RLS result shape is invalid.")
    return envelope


def _call(
    operation: str,
    expected_result_keys: set[str] | frozenset[str],
    **fields: Any,
) -> dict[str, Any]:
    request = {"protocol": PROTOCOL, "op": operation, **fields}
    return parse_response(_invoke(_BRIDGE.encode(request)), expected_result_keys)


def validate_role_contract_native(
    contract: rls_module.RLSRoleContract,
    expected_tenant_id: str,
    *,
    emit_warnings: bool = True,
) -> None:
    if not isinstance(contract, rls_module.RLSRoleContract):
        raise RustServiceRLSError("Service RLS contract must be an RLSRoleContract.")
    if expected_tenant_id is not None and not isinstance(expected_tenant_id, str):
        raise RustServiceRLSError("Service RLS expected_tenant_id must be a string.")
    envelope = _call(
        "validate_role_contract",
        {"valid"},
        role_name=contract.role_name,
        table_name=contract.table_name,
        filter_expression=contract.filter_expression,
        tenant_key_column=contract.tenant_key_column,
        expected_tenant_id=expected_tenant_id,
    )
    if envelope["status"] == "contract_error":
        reason = envelope["reason"]
        if reason not in _ROLE_CONTRACT_REASONS:
            raise RustServiceRLSError("Service RLS returned unexpected contract error reason.")
        if emit_warnings:
            if reason == "null_byte":
                rls_module.logger.warning(
                    "RLS boundary: null byte in filter expression for role '%s'",
                    contract.role_name,
                )
            elif reason == "bypass_predicate":
                rls_module.logger.warning(
                    "RLS boundary: bypass predicate detected in role '%s'",
                    contract.role_name,
                )
            elif reason == "missing_tenant_column":
                rls_module.logger.warning(
                    "RLS boundary: tenant column '%s' not referenced in role '%s'",
                    contract.tenant_key_column,
                    contract.role_name,
                )
        raise rls_module.RLSContractError(envelope["message"])
    result = envelope["result"]
    if set(result) != {"valid"} or result["valid"] is not True:
        raise RustServiceRLSError("Service RLS role validation result shape is invalid.")


def validate_sql_tenant_predicate_native(
    sql_predicate: Any,
    tenant_column: str = "tenant_id",
    *,
    emit_warnings: bool = True,
) -> str:
    if not isinstance(tenant_column, str):
        raise RustServiceRLSError("Service RLS tenant_column must be a string.")
    predicate_payload: str | None = sql_predicate if isinstance(sql_predicate, str) else None
    envelope = _call(
        "validate_sql_tenant_predicate",
        {"cleaned"},
        sql_predicate=predicate_payload,
        tenant_column=tenant_column,
    )
    if envelope["status"] == "contract_error":
        reason = envelope["reason"]
        if reason not in _SQL_PREDICATE_REASONS:
            raise RustServiceRLSError("Service RLS returned unexpected contract error reason.")
        if emit_warnings and reason == "sql_bypass_predicate":
            rls_module.logger.warning("RLS boundary: SQL predicate contains bypass pattern")
        raise rls_module.RLSContractError(envelope["message"])
    result = envelope["result"]
    if set(result) != {"cleaned"} or type(result["cleaned"]) is not str:
        raise RustServiceRLSError("Service RLS SQL validation result shape is invalid.")
    return result["cleaned"]


def _dispatch(
    python_call: Callable[[], _T],
    native_call: Callable[[bool], _T],
) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(),
        python_call,
        lambda: native_call(True),
        shadow_native=lambda: native_call(False),
        policy=_SHADOW,
    )


def validate_role_contract(contract: rls_module.RLSRoleContract, expected_tenant_id: str) -> None:
    _dispatch(
        lambda: rls_module._validate_role_contract_python(contract, expected_tenant_id),
        lambda emit_warnings: validate_role_contract_native(
            contract, expected_tenant_id, emit_warnings=emit_warnings
        ),
    )


def validate_sql_tenant_predicate(
    sql_predicate: str, tenant_column: str = "tenant_id"
) -> str:
    return _dispatch(
        lambda: rls_module._validate_sql_tenant_predicate_python(sql_predicate, tenant_column),
        lambda emit_warnings: validate_sql_tenant_predicate_native(
            sql_predicate, tenant_column, emit_warnings=emit_warnings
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
    "RustServiceRLSError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "parse_response",
    "validate_role_contract",
    "validate_role_contract_native",
    "validate_sql_tenant_predicate",
    "validate_sql_tenant_predicate_native",
]
