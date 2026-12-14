
from __future__ import annotations

from enum import StrEnum

from core import rust_core_contracts_engine as engine


class Permission(StrEnum):

    READ = "read"
    WRITE = "write"
    DELETE = "delete"
    MANAGE = "manage"

    CONSUME = "consume"
    AUTHOR = "author"
    REQUEST_PUBLISH = "request_publish"
    PUBLISH = "publish"
    REVERT = "revert"
    MANAGE_CONNECTIONS = "manage_connections"
    MANAGE_SECURITY = "manage_security"
    MANAGE_RLS = "manage_rls"


class AuthoringAction(StrEnum):

    CONSUME = "consume"
    AUTHOR = "author"
    REQUEST_PUBLISH = "request_publish"
    PUBLISH = "publish"
    REVERT = "revert"
    MANAGE_CONNECTIONS = "manage_connections"
    MANAGE_SECURITY = "manage_security"
    MANAGE_RLS = "manage_rls"

def _authoring_permissions() -> dict[AuthoringAction, Permission]:
    def native() -> dict[AuthoringAction, Permission]:
        actions = [action.value for action in AuthoringAction]
        result = engine.result_as(engine.execute("permissions_evaluate", {"actions": actions}), dict)
        if list(result) != actions or any(action != permission for action, permission in result.items()):
            raise engine.RustCoreContractsEngineError("Invalid authoring permissions response.")
        return {AuthoringAction(action): Permission(permission) for action, permission in result.items()}

    return engine.dispatch(
        "permissions_evaluate",
        lambda: {action: Permission(action.value) for action in AuthoringAction},
        native,
    )


ACTION_PERMISSION: dict[AuthoringAction, Permission] = _authoring_permissions()
AUTHORING_PERMISSIONS: frozenset[Permission] = frozenset(ACTION_PERMISSION.values())

__all__ = ["ACTION_PERMISSION", "AUTHORING_PERMISSIONS", "AuthoringAction", "Permission"]
