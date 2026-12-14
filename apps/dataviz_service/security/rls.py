
from __future__ import annotations

import logging
import re
from collections.abc import Callable

from pydantic import BaseModel, ConfigDict, Field

from apps.dataviz_service.contracts import SanitizedServiceError

logger = logging.getLogger("dataviz_service.security.rls")


class RLSContractError(SanitizedServiceError):

    def __init__(self, message: str = "Row-Level Security contract violation detected.") -> None:
        super().__init__(message, status_code=400, error_code="RLS_CONTRACT_VIOLATION")

_BYPASS_PREDICATE_RE = re.compile(
    r"(?i)\b(1\s*=\s*1|0\s*=\s*0|TRUE\s*\(\s*\)|\bTRUE\b|'a'\s*=\s*'a'|'\w+'\s*=\s*'\w+'|\d+\s*=\s*\d+)\b|--|/\*|//"
)
_PREDICATE_TOKENS = re.compile(
    r"'(?:''|[^'])*'|\"(?:\"\"|[^\"])*\"|`(?:``|[^`])*`|\[(?:\]\]|[^\]])*\]"
    r"|\|\||[@:$]?\w+|[^\s]"
)


_COMPARISON_TOKENS = frozenset(
    {"=", "<", ">", "!", "in", "is", "not", "like", "ilike", "distinct", "from"}
)


def _is_comparison_token(token: str) -> bool:
    return token.isascii() and token.lower() in _COMPARISON_TOKENS


def _is_operand_prefix(tokens: list[str], index: int) -> bool:
    token = tokens[index]
    following = tokens[index + 1] if index + 1 < len(tokens) else ""
    return (
        token in {"(", "."}
        or following in {".", "("}
        or (token.startswith("'") and following.startswith("["))
    )


def _has_self_comparison(tokens: list[str], is_column: Callable[[str], bool]) -> bool:
    count = len(tokens)
    for index, token in enumerate(tokens):
        if not is_column(token):
            continue
        start = index + 1
        while start < count and tokens[start] == ")":
            start += 1
        end = start
        while end < count and _is_comparison_token(tokens[end]):
            end += 1
        if end == start:
            continue
        in_list = any(op.lower() == "in" for op in tokens[start:end])
        if in_list and end < count and tokens[end] == "(":
            depth = 0
            for candidate in tokens[end:]:
                if candidate == "(":
                    depth += 1
                elif candidate == ")":
                    depth = max(depth - 1, 0)
                    if depth == 0:
                        break
                elif is_column(candidate):
                    return True
            continue
        while end < count and _is_operand_prefix(tokens, end):
            end += 1
        if end < count and is_column(tokens[end]):
            return True
    return False


def _predicate_shape(expr: str, tenant_column: str, *, dax_possible: bool = False) -> tuple[bool, bool]:
    depth = 0
    found_tenant_column = False
    expected = tenant_column.strip('[]"`').casefold()
    tokens = _PREDICATE_TOKENS.findall(expr)
    literal_quotes = ("'", '"') if dax_possible and any(token.startswith("[") for token in tokens) else ("'",)

    def is_column(token: str) -> bool:
        return bool(expected) and not token.startswith(literal_quotes) and (
            token.casefold().strip('[]"`') == expected
        )

    for token in tokens:
        keyword = token.casefold()
        if keyword in {"||", "or", "union", ";", "'", '"', "`", "[", "]"}:
            return False, False
        if token == "(":
            depth += 1
        elif token == ")":
            depth -= 1
            if depth < 0:
                return False, False
        elif is_column(token):
            found_tenant_column = True
    if depth != 0 or _has_self_comparison(tokens, is_column):
        return False, found_tenant_column
    return True, found_tenant_column


class RLSRoleContract(BaseModel):

    model_config = ConfigDict(frozen=True)

    role_name: str = Field(..., description="Name of the security role")
    table_name: str = Field(..., description="Target table for the security filter")
    filter_expression: str = Field(..., description="DAX or SQL filter predicate")
    tenant_key_column: str = Field(default="tenant_id", description="Target tenant column name")


def _validate_role_contract_python(contract: RLSRoleContract, expected_tenant_id: str) -> None:
    if not expected_tenant_id or not expected_tenant_id.strip():
        raise RLSContractError("Expected tenant ID must not be empty.")

    expr = contract.filter_expression.strip()

    if not expr:
        raise RLSContractError(
            f"RLS role '{contract.role_name}' filter expression cannot be empty."
        )

    if "\x00" in expr:
        logger.warning(
            "RLS boundary: null byte in filter expression for role '%s'", contract.role_name
        )
        raise RLSContractError("Null bytes in RLS filter expression are forbidden.")

    if _BYPASS_PREDICATE_RE.search(expr):
        logger.warning(
            "RLS boundary: bypass predicate detected in role '%s'", contract.role_name
        )
        raise RLSContractError(
            f"RLS role '{contract.role_name}' contains illegal bypass predicate."
        )

    valid, references_tenant = _predicate_shape(
        expr, contract.tenant_key_column, dax_possible=True)
    if not valid:
        logger.warning(
            "RLS boundary: bypass predicate detected in role '%s'", contract.role_name
        )
        raise RLSContractError(
            f"RLS role '{contract.role_name}' contains illegal bypass predicate."
        )

    if not references_tenant:
        logger.warning(
            "RLS boundary: tenant column '%s' not referenced in role '%s'",
            contract.tenant_key_column,
            contract.role_name,
        )
        raise RLSContractError(
            f"RLS role '{contract.role_name}' must reference tenant column '{contract.tenant_key_column}'."
        )


def _validate_sql_tenant_predicate_python(
    sql_predicate: str, tenant_column: str = "tenant_id"
) -> str:
    if not isinstance(sql_predicate, str) or not sql_predicate.strip():
        raise RLSContractError("SQL predicate must not be empty.")

    cleaned = sql_predicate.strip()

    if _BYPASS_PREDICATE_RE.search(cleaned):
        logger.warning("RLS boundary: SQL predicate contains bypass pattern")
        raise RLSContractError("Bypass pattern (1=1 / comments) detected in SQL RLS predicate.")

    valid, references_tenant = _predicate_shape(cleaned, tenant_column)
    if not valid:
        logger.warning("RLS boundary: SQL predicate contains bypass pattern")
        raise RLSContractError("Bypass pattern (1=1 / comments) detected in SQL RLS predicate.")

    if not references_tenant:
        raise RLSContractError(f"SQL predicate must filter by '{tenant_column}'.")

    return cleaned


class RLSContractValidator:

    @classmethod
    def validate_role_contract(cls, contract: RLSRoleContract, expected_tenant_id: str) -> None:
        from apps.dataviz_service.security import rust_rls

        rust_rls.validate_role_contract(contract, expected_tenant_id)
        valid, references_tenant = _predicate_shape(
            contract.filter_expression, contract.tenant_key_column, dax_possible=True)
        if not valid:
            raise RLSContractError(
                f"RLS role '{contract.role_name}' contains illegal bypass predicate."
            )
        if not references_tenant:
            raise RLSContractError(
                f"RLS role '{contract.role_name}' must reference tenant column '{contract.tenant_key_column}'."
            )

    @classmethod
    def validate_sql_tenant_predicate(
        cls, sql_predicate: str, tenant_column: str = "tenant_id"
    ) -> str:
        from apps.dataviz_service.security import rust_rls

        cleaned = rust_rls.validate_sql_tenant_predicate(sql_predicate, tenant_column)
        valid, references_tenant = _predicate_shape(cleaned, tenant_column)
        if not valid:
            raise RLSContractError("Bypass pattern (1=1 / comments) detected in SQL RLS predicate.")
        if not references_tenant:
            raise RLSContractError(f"SQL predicate must filter by '{tenant_column}'.")
        return cleaned
