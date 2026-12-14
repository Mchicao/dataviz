
from __future__ import annotations

import re
from dataclasses import dataclass, is_dataclass
from dataclasses import fields as dc_fields
from datetime import UTC, datetime
from enum import Enum
from typing import Any
from uuid import uuid4

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.agent_tools.proposal import Proposal
from apps.dataviz_service.contracts import SanitizedServiceError
from core.authoring.diff import SemanticDiff, preview
from core.authoring.operations import VALID_TARGET_KINDS, Operation
from core.authoring.versioning import Document
from core.contracts.semantic_ir import SemanticModel

ALLOWED_TOOLS: frozenset[str] = frozenset(
    {
        "inspect_model",
        "inspect_element",
        "list_versions",
        "preview_operations",
        "validate_operations",
        "propose_operations",
    }
)

_SAFE_NAME = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_ .&%()/\-]*$")
MAX_OPERATION_COUNT = 100
MAX_MESSAGE_LENGTH = 2000
MAX_AUTHOR_LENGTH = 200
MAX_ELEMENT_NAME_LENGTH = 512

_FORBIDDEN_SECRET_TOKENS: frozenset[str] = frozenset(
    {"secret_access_key", "session_token", "password", "api_key", "access_token"}
)

_TARGET_TO_ATTR: dict[str, str] = {
    "entity": "entities",
    "metric": "metrics",
    "parameter": "parameters",
    "filter": "filters",
    "relationship": "relationships",
    "rls_intent": "rls_intents",
}


class ToolError(SanitizedServiceError):

    def __init__(self, message: str, error_code: str = "TOOL_ERROR") -> None:
        super().__init__(message, status_code=400, error_code=error_code)


def _now_iso() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


def _to_jsonable(obj: Any) -> Any:
    if isinstance(obj, Enum):
        return obj.value
    if is_dataclass(obj) and not isinstance(obj, type):
        return {f.name: _to_jsonable(getattr(obj, f.name)) for f in dc_fields(obj)}
    if isinstance(obj, (list, tuple)):
        return [_to_jsonable(x) for x in obj]
    if isinstance(obj, dict):
        return {str(k): _to_jsonable(v) for k, v in obj.items()}
    return obj


def _py_validate_element_name(name: str) -> None:
    if not isinstance(name, str):
        raise ToolError("name must be a string", "TOOL_BAD_NAME")
    if name == "":
        raise ToolError("name must not be empty", "TOOL_BAD_NAME")
    if len(name) > MAX_ELEMENT_NAME_LENGTH:
        raise ToolError("name exceeds maximum length", "TOOL_BAD_NAME")
    if not _SAFE_NAME.fullmatch(name):
        raise ToolError(f"name contains disallowed characters: {name!r}", "TOOL_BAD_NAME")
    if name.startswith("__"):
        raise ToolError(f"dunder names are not allowed: {name!r}", "TOOL_BAD_NAME")


def _validate_element_name(name: str) -> None:
    rust_domain_core.dispatch(
        "toolkit_validate_element_name",
        lambda: {"name": name if isinstance(name, str) else None},
        lambda: _py_validate_element_name(name),
        rust_domain_core.none_result,
    )


def _py_validate_target(target: str) -> None:
    if target not in VALID_TARGET_KINDS:
        raise ToolError(
            f"target not allowed: {target!r}; allowlist={sorted(VALID_TARGET_KINDS)}",
            "TOOL_BAD_TARGET",
        )


def _validate_target(target: str) -> None:
    rust_domain_core.dispatch(
        "toolkit_validate_target",
        lambda: {
            "target": target if isinstance(target, str) else None,
            "target_repr": repr(target),
        },
        lambda: _py_validate_target(target),
        rust_domain_core.none_result,
    )


def _validate_ops(ops: object) -> None:
    if not isinstance(ops, list):
        raise ToolError("ops must be a list", "TOOL_BAD_OPS")
    if not ops:
        raise ToolError("ops must not be empty", "TOOL_BAD_OPS")
    if len(ops) > MAX_OPERATION_COUNT:
        raise ToolError(
            f"ops exceeds the maximum of {MAX_OPERATION_COUNT}", "TOOL_OPS_TOO_LARGE"
        )
    for op in ops:
        if not isinstance(op, Operation):
            raise ToolError(
                "ops must contain only Operation instances; raw dicts/strings are rejected",
                "TOOL_BAD_OPS",
            )


def _section_index(model: SemanticModel, target: str) -> dict[str, object]:
    return {item.name: item for item in getattr(model, _TARGET_TO_ATTR[target])}


def _diff_view(base_version: int, diff: SemanticDiff) -> dict[str, Any]:
    return {
        "base_version": base_version,
        "is_empty": diff.is_empty,
        "added": [(c.target, c.name) for c in diff.added],
        "removed": [(c.target, c.name) for c in diff.removed],
        "changed": [(c.target, c.name) for c in diff.changed],
    }


@dataclass(frozen=True)
class AgentToolkit:

    document: Document
    tenant_id: str

    def __post_init__(self) -> None:
        if not isinstance(self.document, Document):
            raise TypeError("AgentToolkit.document must be a core.authoring Document")
        if not isinstance(self.tenant_id, str) or not self.tenant_id.strip():
            raise ToolError("tenant_id is required", "TOOL_TENANT_REQUIRED")
        object.__setattr__(self, "tenant_id", self.tenant_id.strip())

    def call(self, name: str, /, **kwargs: Any) -> Any:
        if not isinstance(name, str) or name not in ALLOWED_TOOLS:
            raise ToolError(
                f"tool not allowed: {name!r}; allowlist={sorted(ALLOWED_TOOLS)}",
                "TOOL_NOT_ALLOWED",
            )
        return getattr(self, name)(**kwargs)

    def inspect_model(self) -> dict[str, Any]:
        doc = self.document
        model = doc.head.model
        sections = {
            attr: [item.name for item in getattr(model, attr)] for attr in _TARGET_TO_ATTR.values()
        }
        return {
            "doc_id": doc.doc_id,
            "tenant_id": self.tenant_id,
            "head_version": doc.head.number,
            "head_status": doc.head.status,
            "published_version": doc.published.number if doc.published else None,
            "model_name": model.name,
            "schema_version": model.schema_version,
            "counts": {k: len(v) for k, v in sections.items()},
            **{k: sorted(v) for k, v in sections.items()},
        }

    def inspect_element(self, *, target: str, name: str) -> dict[str, Any]:
        _validate_target(target)
        _validate_element_name(name)
        element = _section_index(self.document.head.model, target).get(name)
        if element is None:
            raise ToolError(
                f"{target} {name!r} not found",
                f"TOOL_{target.upper()}_NOT_FOUND",
            )
        return {"target": target, "name": name, "data": _to_jsonable(element)}

    def list_versions(self) -> list[dict[str, Any]]:
        return [
            {
                "number": v.number,
                "status": v.status,
                "parent": v.parent,
                "message": v.message,
                "created_at": v.created_at,
            }
            for v in self.document.versions
        ]

    def preview_operations(self, *, ops: list[Operation]) -> dict[str, Any]:
        _validate_ops(ops)
        diff = preview(self.document.head.model, ops)
        return _diff_view(self.document.head.number, diff)

    def validate_operations(self, *, ops: list[Operation]) -> dict[str, Any]:
        _validate_ops(ops)
        preview(self.document.head.model, ops)
        return {
            "ok": True,
            "op_count": len(ops),
            "base_version": self.document.head.number,
        }

    def propose_operations(
        self, *, ops: list[Operation], message: str = "", author: str = ""
    ) -> Proposal:
        _validate_ops(ops)
        if not isinstance(message, str):
            raise ToolError("message must be a string", "TOOL_BAD_MESSAGE")
        if not isinstance(author, str):
            raise ToolError("author must be a string", "TOOL_BAD_AUTHOR")
        if len(message) > MAX_MESSAGE_LENGTH:
            raise ToolError(
                f"message exceeds the maximum of {MAX_MESSAGE_LENGTH} characters",
                "TOOL_MESSAGE_TOO_LARGE",
            )
        if len(author) > MAX_AUTHOR_LENGTH:
            raise ToolError(
                f"author exceeds the maximum of {MAX_AUTHOR_LENGTH} characters",
                "TOOL_AUTHOR_TOO_LARGE",
            )
        diff = preview(self.document.head.model, ops)
        return Proposal(
            proposal_id=uuid4().hex,
            doc_id=self.document.doc_id,
            tenant_id=self.tenant_id,
            base_version=self.document.head.number,
            message=message,
            ops=tuple(ops),
            diff=diff,
            created_at=_now_iso(),
            author=author,
        )


def assert_no_secret_tokens(payload: Any) -> None:
    blob = repr(payload).lower()
    leaked = {tok for tok in _FORBIDDEN_SECRET_TOKENS if tok in blob}
    if leaked:
        raise ToolError(
            f"tool output leaked forbidden secret token(s): {sorted(leaked)}",
            "TOOL_SECRET_LEAK",
        )

__all__ = [
    "ALLOWED_TOOLS",
    "AgentToolkit",
    "ToolError",
    "assert_no_secret_tokens",
]
