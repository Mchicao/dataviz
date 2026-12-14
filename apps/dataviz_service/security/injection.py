
from __future__ import annotations

import logging
import re

from sqlglot import exp, parse
from sqlglot.errors import SqlglotError

from apps.dataviz_service.contracts import SanitizedServiceError

logger = logging.getLogger("dataviz_service.security.injection")


class InjectionError(SanitizedServiceError):

    def __init__(
        self, message: str = "Query or payload contains forbidden injection patterns."
    ) -> None:
        super().__init__(message, status_code=400, error_code="INJECTION_DETECTED")

_SQL_DESTRUCTIVE_RE = re.compile(
    r"(?i)\b(DROP\s+(TABLE|DATABASE|SCHEMA|VIEW|PROCEDURE)|TRUNCATE\s+TABLE|ALTER\s+(TABLE|DATABASE|SCHEMA)|EXEC\s*\(|XP_CMDSHELL)\b"
)

_SQL_WRITE_RE = re.compile(
    r"(?i)\b(INSERT\s+INTO|UPDATE\s+\w+|DELETE\s+FROM|CREATE\s+(TABLE|DATABASE|SCHEMA|VIEW|PROCEDURE|INDEX)|MERGE\s+INTO|REPLACE\s+INTO)\b"
)

_SQL_STACKED_RE = re.compile(
    r";\s*(?:\b(?:DROP|DELETE|UPDATE|INSERT|CREATE|ALTER|TRUNCATE|EXEC)\b)"
)

_SQL_EXECUTABLE_COMMENT_RE = re.compile(r"/\*(?:M)?!", re.IGNORECASE)

_XSS_TAG_RE = re.compile(
    r"(?i)<\s*(script|iframe|object|embed|applet|form|link|style|meta|svg|img|body|input|button|a)\b[^>]*>",
    re.DOTALL,
)

_XSS_EVENT_RE = re.compile(r"(?i)\bon[a-z]+\s*=\s*[\"']?[^\"'>\s]+")

_XSS_URI_RE = re.compile(
    r"(?i)(j\s*a\s*v\s*a\s*s\s*c\s*r\s*i\s*p\s*t|v\s*b\s*s\s*c\s*r\s*i\s*p\s*t|data\s*:\s*text/html)\s*:"
)


def _validate_sql_query_python(sql: str, *, allow_write: bool = False) -> str:
    if not isinstance(sql, str) or not sql.strip():
        raise InjectionError("SQL query must not be empty.")

    cleaned = sql.strip()

    if "\x00" in cleaned:
        logger.warning("Injection boundary: null byte in SQL query")
        raise InjectionError("Null bytes in SQL query are forbidden.")

    if _SQL_DESTRUCTIVE_RE.search(cleaned):
        logger.warning("Injection boundary: destructive SQL keyword detected in query")
        raise InjectionError(
            "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden."
        )

    if not allow_write and _SQL_WRITE_RE.search(cleaned):
        logger.warning("Injection boundary: write SQL statement blocked in read-only mode")
        raise InjectionError(
            "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode."
        )

    if _SQL_STACKED_RE.search(cleaned):
        logger.warning("Injection boundary: stacked SQL statements detected")
        raise InjectionError("Multi-statement stacked SQL queries are forbidden.")

    return cleaned


def _assert_read_only_sql(sql: str) -> None:
    if _SQL_EXECUTABLE_COMMENT_RE.search(sql):
        raise InjectionError("Executable SQL comments are forbidden.")
    try:
        statements = [statement for statement in parse(sql) if statement is not None]
    except (SqlglotError, RecursionError) as exc:
        raise InjectionError("SQL query is not a supported read-only statement.") from exc
    if len(statements) > 1:
        raise InjectionError("Multi-statement stacked SQL queries are forbidden.")
    if (not statements or not isinstance(statements[0], (exp.Select, exp.SetOperation))
            or statements[0].find(exp.DDL, exp.DML, exp.Into, exp.Command, exp.Lock) is not None):
        raise InjectionError("SQL query is not a supported read-only statement.")


def _validate_dax_query_python(dax: str) -> str:
    if not isinstance(dax, str) or not dax.strip():
        raise InjectionError("DAX expression must not be empty.")

    cleaned = dax.strip()

    if "\x00" in cleaned:
        logger.warning("Injection boundary: null byte detected in DAX query")
        raise InjectionError("Null bytes in DAX query are forbidden.")

    return cleaned


def _sanitize_html_python(html: str) -> str:
    if not isinstance(html, str):
        return ""

    if "\x00" in html:
        logger.warning("Injection boundary: null byte in HTML string")
        raise InjectionError("Null bytes in HTML payload are forbidden.")

    sanitized = _XSS_TAG_RE.sub("", html)
    sanitized = _XSS_EVENT_RE.sub("", sanitized)
    sanitized = _XSS_URI_RE.sub("forbidden-uri:", sanitized)

    return sanitized


class InjectionBoundary:

    @staticmethod
    def validate_sql_query(sql: str, *, allow_write: bool = False) -> str:
        from apps.dataviz_service.security.rust_injection import dispatch_validate_sql_query

        cleaned = dispatch_validate_sql_query(sql, allow_write, _validate_sql_query_python)
        if not allow_write:
            _assert_read_only_sql(cleaned)
        return cleaned

    @staticmethod
    def validate_dax_query(dax: str) -> str:
        from apps.dataviz_service.security.rust_injection import dispatch_validate_dax_query

        return dispatch_validate_dax_query(dax, _validate_dax_query_python)

    @classmethod
    def sanitize_html(cls, html: str) -> str:
        from apps.dataviz_service.security.rust_injection import dispatch_sanitize_html

        sanitized = dispatch_sanitize_html(html, _sanitize_html_python)
        while (next_pass := _sanitize_html_python(sanitized)) != sanitized:
            sanitized = next_pass
        return sanitized
