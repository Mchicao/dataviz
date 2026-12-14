from __future__ import annotations

import json
import logging
import time
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import Any, TypeVar

from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.security import authorization as authorization_module
from apps.dataviz_service.security.identity import Principal
from core.contracts.permissions import ACTION_PERMISSION, AuthoringAction, Permission
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.service_authorization.v1"
MODE_ENV = "DATAVIZ_SERVICE_AUTHORIZATION_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_AUTHORIZATION_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0

_ACCESS_DENIED_REASONS = frozenset(
    {
        "cross_tenant_denied",
        "insufficient_role",
        "missing_apply_authoring",
    }
)
_VALID_SCOPES = frozenset({"organization", "project", "version"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceAuthorizationError(RuntimeError):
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
    "rust_service_authorization",
    "Service authorization",
    RustServiceAuthorizationError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-authorization", BINARY_ENV, RustServiceAuthorizationError, "Service authorization",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustServiceAuthorizationError("Service authorization request budget exceeded.")
    deadline = time.monotonic() + TIMEOUT_SECONDS
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def _reject_constant(_value: str) -> Any:
    raise RustServiceAuthorizationError("Service authorization response contains non-finite number.")


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustServiceAuthorizationError(
                "Service authorization response contains duplicate keys."
            )
        result[key] = value
    return result


def parse_response(
    raw: bytes, expected_result_keys: set[str] | frozenset[str] | None = None
) -> dict[str, Any]:
    if not raw or len(raw) > MAX_RESPONSE_BYTES:
        raise RustServiceAuthorizationError("Service authorization response budget exceeded.")
    depth = 0
    nodes = 1
    quoted = False
    escaped = False
    for byte in raw:
        if quoted:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                quoted = False
        elif byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
            nodes += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            nodes += 1
        if depth < 0 or depth > MAX_DEPTH or nodes > MAX_RESPONSE_NODES:
            raise RustServiceAuthorizationError(
                "Service authorization response nesting budget exceeded."
            )
    if depth != 0 or quoted:
        raise RustServiceAuthorizationError("Service authorization response is malformed JSON.")
    try:
        envelope = json.loads(
            raw.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
        )
    except RustServiceAuthorizationError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustServiceAuthorizationError("Service authorization response is invalid JSON.") from None
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustServiceAuthorizationError("Service authorization response protocol mismatch.")
    status = envelope.get("status")
    if status == "rejected":
        if set(envelope) != {"protocol", "status", "reason"} or type(envelope["reason"]) is not str:
            raise RustServiceAuthorizationError("Service authorization rejection shape is invalid.")
        raise RustServiceAuthorizationError("Service authorization worker rejected the request.")
    if status == "access_denied":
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
            raise RustServiceAuthorizationError(
                "Service authorization denial shape is invalid."
            )
        if (
            envelope["error_class"] != "AccessDeniedError"
            or envelope["error_code"] != "ACCESS_DENIED"
            or type(envelope["status_code"]) is not int
            or envelope["status_code"] != 403
            or type(envelope["reason"]) is not str
            or envelope["reason"] not in _ACCESS_DENIED_REASONS
            or type(envelope["message"]) is not str
        ):
            raise RustServiceAuthorizationError(
                "Service authorization denial payload is invalid."
            )
        return envelope
    if status == "value_error":
        if (
            set(envelope) != {"protocol", "status", "error_class", "message"}
            or envelope["error_class"] != "ValueError"
            or type(envelope["message"]) is not str
        ):
            raise RustServiceAuthorizationError(
                "Service authorization value error payload is invalid."
            )
        return envelope
    if status != "ok" or set(envelope) != {"protocol", "status", "result"}:
        raise RustServiceAuthorizationError("Service authorization response shape is invalid.")
    result = envelope["result"]
    if not isinstance(result, dict):
        raise RustServiceAuthorizationError("Service authorization result payload is invalid.")
    result_keys = set(result)
    if expected_result_keys is not None:
        if result_keys != set(expected_result_keys):
            raise RustServiceAuthorizationError("Service authorization result shape is invalid.")
    elif result_keys not in (
        {"authorized"},
        {"permissions", "scope"},
        {"roles", "permissions", "scope"},
    ):
        raise RustServiceAuthorizationError("Service authorization result shape is invalid.")
    return envelope


def _call(
    operation: str,
    expected_result_keys: set[str] | frozenset[str],
    **fields: Any,
) -> dict[str, Any]:
    request = {"protocol": PROTOCOL, "op": operation, **fields}
    return parse_response(_invoke(_BRIDGE.encode(request)), expected_result_keys)


def _normalize_grants(
    role_values: Iterable[str],
    permission_values: Iterable[str],
) -> tuple[list[str], list[str]]:
    roles: list[str] = []
    for role in role_values:
        if not isinstance(role, str):
            raise RustServiceAuthorizationError(
                "Service authorization repository returned non-string role."
            )
        roles.append(role)
    permissions: list[str] = []
    for permission in permission_values:
        if not isinstance(permission, str):
            raise RustServiceAuthorizationError(
                "Service authorization repository returned non-string permission."
            )
        permissions.append(permission)
    return sorted(set(roles)), sorted(set(permissions))


def _fetch_grants(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> tuple[list[str], list[str]]:
    if not isinstance(principal, Principal):
        raise RustServiceAuthorizationError("Service authorization principal must be a Principal.")
    if not isinstance(resource, authorization_module.ResourceRef):
        raise RustServiceAuthorizationError(
            "Service authorization resource must be a ResourceRef."
        )
    if principal.tenant_id != resource.tenant_id:
        return [], []
    role_values, permission_values = service._repository.authorization_grants(
        principal.tenant_id,
        principal.id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
    )
    return _normalize_grants(role_values, permission_values)


def _emit_denied_warning(
    principal: Principal,
    permission_name: str,
    resource: authorization_module.ResourceRef,
) -> None:
    authorization_module.logger.warning(
        "Authorization denied: principal=%s tenant=%s permission=%s resource=%s",
        principal.id,
        principal.tenant_id,
        permission_name,
        (resource.organization_id, resource.project_id, resource.version_id),
    )


def effective_permissions_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> frozenset[Permission]:
    roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "effective_permissions",
        {"permissions", "scope"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        role_values=roles,
        permission_values=permissions,
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] != "ok":
        raise RustServiceAuthorizationError(
            "Service authorization returned unexpected effective_permissions status."
        )
    result = envelope["result"]
    raw_permissions = result["permissions"]
    scope = result["scope"]
    if not isinstance(raw_permissions, list) or scope not in _VALID_SCOPES:
        raise RustServiceAuthorizationError(
            "Service authorization effective_permissions payload is invalid."
        )
    resolved: set[Permission] = set()
    for item in raw_permissions:
        if type(item) is not str:
            raise RustServiceAuthorizationError(
                "Service authorization permission item must be a string."
            )
        try:
            resolved.add(Permission(item))
        except ValueError:
            raise RustServiceAuthorizationError(
                "Service authorization returned unknown permission."
            ) from None
    return frozenset(resolved)


def is_authorized_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    permission: Permission,
    resource: authorization_module.ResourceRef,
) -> bool:
    if not isinstance(permission, Permission):
        raise RustServiceAuthorizationError(
            "Service authorization permission must be a Permission."
        )
    roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "authorize",
        {"authorized"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        permission=permission.value,
        role_values=roles,
        permission_values=permissions,
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] == "access_denied":
        return False
    if envelope["result"]["authorized"] is not True:
        raise RustServiceAuthorizationError(
            "Service authorization result shape is invalid."
        )
    return True


def authorize_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    permission: Permission,
    resource: authorization_module.ResourceRef,
    *,
    emit_warnings: bool = True,
) -> None:
    if not isinstance(permission, Permission):
        raise RustServiceAuthorizationError(
            "Service authorization permission must be a Permission."
        )
    roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "authorize",
        {"authorized"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        permission=permission.value,
        role_values=roles,
        permission_values=permissions,
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] == "access_denied":
        if emit_warnings:
            _emit_denied_warning(principal, permission.value, resource)
        raise AccessDeniedError(envelope["message"])
    if envelope["result"]["authorized"] is not True:
        raise RustServiceAuthorizationError(
            "Service authorization result shape is invalid."
        )


def authorize_action_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    action: AuthoringAction,
    resource: authorization_module.ResourceRef,
    *,
    emit_warnings: bool = True,
) -> None:
    if not isinstance(action, AuthoringAction):
        raise RustServiceAuthorizationError(
            "Service authorization action must be an AuthoringAction."
        )
    roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "authorize_action",
        {"authorized"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        action=action.value,
        role_values=roles,
        permission_values=permissions,
    )
    if envelope["status"] == "value_error":
        raise ValueError(envelope["message"])
    if envelope["status"] == "access_denied":
        if emit_warnings:
            _emit_denied_warning(principal, ACTION_PERMISSION[action].value, resource)
        raise AccessDeniedError(envelope["message"])
    if envelope["result"]["authorized"] is not True:
        raise RustServiceAuthorizationError(
            "Service authorization result shape is invalid."
        )


def is_apply_authoring_authorized_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> bool:
    _roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "authorize_apply_authoring",
        {"authorized"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        permission_values=permissions,
    )
    if envelope["status"] == "access_denied":
        return False
    if envelope["status"] != "ok" or envelope["result"]["authorized"] is not True:
        raise RustServiceAuthorizationError(
            "Service authorization apply_authoring result shape is invalid."
        )
    return True


def authorize_apply_authoring_native(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
    *,
    emit_warnings: bool = True,
) -> None:
    _roles, permissions = _fetch_grants(service, principal, resource)
    envelope = _call(
        "authorize_apply_authoring",
        {"authorized"},
        principal_id=principal.id,
        principal_tenant_id=principal.tenant_id,
        resource_tenant_id=resource.tenant_id,
        organization_id=resource.organization_id,
        project_id=resource.project_id,
        version_id=resource.version_id,
        permission_values=permissions,
    )
    if envelope["status"] == "access_denied":
        if emit_warnings:
            _emit_denied_warning(
                principal, authorization_module.APPLY_AUTHORING_PERMISSION, resource
            )
        raise AccessDeniedError(envelope["message"])
    if envelope["status"] != "ok" or envelope["result"]["authorized"] is not True:
        raise RustServiceAuthorizationError(
            "Service authorization apply_authoring result shape is invalid."
        )


def evaluate_grants_native(
    repository: authorization_module.InMemoryAuthorizationRepository,
    tenant_id: str,
    principal_id: str,
    *,
    organization_id: str,
    project_id: str | None,
    version_id: str | None,
) -> tuple[set[str], set[str]]:
    role_assignments = [
        {
            "tenant_id": tenant,
            "principal_id": principal,
            "scope": scope,
            "resource_id": resource_id,
            "role": role,
        }
        for (tenant, principal, scope, resource_id), role in repository.roles.items()
    ]
    permission_assignments = [
        {
            "tenant_id": tenant,
            "principal_id": principal,
            "scope": scope,
            "resource_id": resource_id,
            "permission": permission,
        }
        for tenant, principal, scope, resource_id, permission in repository.permissions
    ]
    envelope = _call(
        "evaluate_grants",
        {"roles", "permissions", "scope"},
        tenant_id=tenant_id,
        principal_id=principal_id,
        organization_id=organization_id,
        project_id=project_id,
        version_id=version_id,
        role_assignments=role_assignments,
        permission_assignments=permission_assignments,
    )
    if envelope["status"] != "ok":
        raise RustServiceAuthorizationError(
            "Service authorization evaluate_grants failed."
        )
    result = envelope["result"]
    roles = result["roles"]
    permissions = result["permissions"]
    scope = result["scope"]
    if (
        not isinstance(roles, list)
        or not isinstance(permissions, list)
        or scope not in _VALID_SCOPES
        or any(type(item) is not str for item in roles)
        or any(type(item) is not str for item in permissions)
    ):
        raise RustServiceAuthorizationError(
            "Service authorization evaluate_grants payload is invalid."
        )
    return set(roles), set(permissions)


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
    except AccessDeniedError as py_err:
        try:
            native_call(False)
        except AccessDeniedError as rust_err:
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
        _logger.info("rust_service_authorization status=%s", status)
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
        _logger.info("rust_service_authorization status=%s", status)
        raise
    except Exception:
        _logger.info("rust_service_authorization status=python_error")
        raise
    try:
        native_result = native_call(False)
        status = (
            "match"
            if (type(native_result) is type(original) and native_result == original)
            else "mismatch"
        )
    except (AccessDeniedError, ValueError):
        status = "mismatch"
    except Exception:
        status = "rejected"
    _logger.info("rust_service_authorization status=%s", status)
    return original


def authorize_action(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    action: AuthoringAction,
    resource: authorization_module.ResourceRef,
) -> None:
    _dispatch(
        lambda: service._authorize_action_python(principal, action, resource),
        lambda emit_warnings: authorize_action_native(
            service, principal, action, resource, emit_warnings=emit_warnings
        ),
    )


def authorize(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    permission: Permission,
    resource: authorization_module.ResourceRef,
) -> None:
    _dispatch(
        lambda: service._authorize_python(principal, permission, resource),
        lambda emit_warnings: authorize_native(
            service, principal, permission, resource, emit_warnings=emit_warnings
        ),
    )


def authorize_apply_authoring(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> None:
    _dispatch(
        lambda: service._authorize_apply_authoring_python(principal, resource),
        lambda emit_warnings: authorize_apply_authoring_native(
            service, principal, resource, emit_warnings=emit_warnings
        ),
    )


def is_apply_authoring_authorized(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> bool:
    return _dispatch(
        lambda: service._is_apply_authoring_authorized_python(principal, resource),
        lambda _emit_warnings: is_apply_authoring_authorized_native(service, principal, resource),
    )


def is_authorized(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    permission: Permission,
    resource: authorization_module.ResourceRef,
) -> bool:
    return _dispatch(
        lambda: service._is_authorized_python(principal, permission, resource),
        lambda _emit_warnings: is_authorized_native(service, principal, permission, resource),
    )


def effective_permissions(
    service: authorization_module.AuthorizationService,
    principal: Principal,
    resource: authorization_module.ResourceRef,
) -> frozenset[Permission]:
    return _dispatch(
        lambda: service._effective_permissions_python(principal, resource),
        lambda _emit_warnings: effective_permissions_native(service, principal, resource),
    )


def evaluate_grants(
    repository: authorization_module.InMemoryAuthorizationRepository,
    tenant_id: str,
    principal_id: str,
    *,
    organization_id: str,
    project_id: str | None,
    version_id: str | None,
) -> tuple[set[str], set[str]]:
    return _dispatch(
        lambda: repository._authorization_grants_python(
            tenant_id,
            principal_id,
            organization_id=organization_id,
            project_id=project_id,
            version_id=version_id,
        ),
        lambda _emit_warnings: evaluate_grants_native(
            repository,
            tenant_id,
            principal_id,
            organization_id=organization_id,
            project_id=project_id,
            version_id=version_id,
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
    "RustServiceAuthorizationError",
    "TIMEOUT_SECONDS",
    "authorize",
    "authorize_action",
    "authorize_action_native",
    "authorize_apply_authoring",
    "authorize_apply_authoring_native",
    "authorize_native",
    "configured_binary",
    "configured_mode",
    "effective_permissions",
    "effective_permissions_native",
    "evaluate_grants",
    "evaluate_grants_native",
    "is_apply_authoring_authorized",
    "is_apply_authoring_authorized_native",
    "is_authorized",
    "is_authorized_native",
    "parse_response",
]
