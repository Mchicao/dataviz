from dataclasses import dataclass

from core.rust_sql_dialect import (
    dispatch_format_column_list,
    dispatch_format_sql_select,
    dispatch_get_dialect,
    dispatch_quote_identifier,
    dispatch_quote_qualified_name,
)


class UnsupportedDialectError(ValueError):
    pass


_COMMON_SQL_KEYWORDS = frozenset(
    {
        "all",
        "and",
        "as",
        "by",
        "case",
        "column",
        "count",
        "create",
        "date",
        "delete",
        "from",
        "group",
        "having",
        "insert",
        "join",
        "limit",
        "order",
        "select",
        "table",
        "then",
        "union",
        "update",
        "user",
        "when",
        "where",
        "with",
    }
)


def _remove_outer_quotes(identifier: str) -> str:
    if len(identifier) >= 2 and (identifier[0], identifier[-1]) in {
        ("[", "]"),
        ("`", "`"),
        ('"', '"'),
    }:
        return identifier[1:-1]
    return identifier


@dataclass
class SQLDialect:

    name: str
    code: str
    open_quote: str
    close_quote: str
    supports_ilike: bool = True
    date_format: str = "YYYY-MM-DD"

    def _quote_identifier_python(self, identifier: str) -> str:
        if not isinstance(identifier, str) or not identifier.strip():
            raise ValueError("SQL identifiers must be non-empty strings")
        if "\x00" in identifier:
            raise ValueError("SQL identifiers cannot contain NUL bytes")
        value = identifier.strip()
        if (
            self.code in ("redshift", "postgres")
            and value.islower()
            and value.isidentifier()
            and value not in _COMMON_SQL_KEYWORDS
        ):
            return value
        escaped = value.replace(self.close_quote, self.close_quote * 2)
        return f"{self.open_quote}{escaped}{self.close_quote}"

    def quote_identifier(self, identifier: str) -> str:
        return dispatch_quote_identifier(self, identifier, self._quote_identifier_python)

    def _quote_qualified_name_python(self, *parts: str) -> str:
        values = [part.strip() for part in parts if part and part.strip()]
        if not values:
            raise ValueError("a qualified SQL name needs at least one part")
        return ".".join(
            self._quote_identifier_python(_remove_outer_quotes(part)) for part in values
        )

    def quote_qualified_name(self, *parts: str) -> str:
        return dispatch_quote_qualified_name(
            self, parts, self._quote_qualified_name_python
        )

    def _format_column_list_python(
        self, columns: list[str], indent: str = "    "
    ) -> str:
        return f",\n{indent}".join(columns)

    def format_column_list(self, columns: list[str], indent: str = "    ") -> str:
        return dispatch_format_column_list(
            self, columns, indent, self._format_column_list_python
        )


DIALECTS: dict[str, SQLDialect] = {
    "redshift": SQLDialect(
        name="Amazon Redshift",
        code="redshift",
        open_quote='"',
        close_quote='"',
        supports_ilike=True,
        date_format="YYYY-MM-DD",
    ),
    "postgres": SQLDialect(
        name="PostgreSQL",
        code="postgres",
        open_quote='"',
        close_quote='"',
        supports_ilike=True,
        date_format="YYYY-MM-DD",
    ),
    "sqlserver": SQLDialect(
        name="SQL Server",
        code="sqlserver",
        open_quote="[",
        close_quote="]",
        supports_ilike=False,
        date_format="YYYY-MM-DD",
    ),
    "mysql": SQLDialect(
        name="MySQL",
        code="mysql",
        open_quote="`",
        close_quote="`",
        supports_ilike=False,
        date_format="%Y-%m-%d",
    ),
    "oracle": SQLDialect(
        name="Oracle",
        code="oracle",
        open_quote='"',
        close_quote='"',
        supports_ilike=False,
        date_format="YYYY-MM-DD",
    ),
    "bigquery": SQLDialect(
        name="Google BigQuery",
        code="bigquery",
        open_quote="`",
        close_quote="`",
        supports_ilike=False,
        date_format="%Y-%m-%d",
    ),
    "snowflake": SQLDialect(
        name="Snowflake",
        code="snowflake",
        open_quote='"',
        close_quote='"',
        supports_ilike=True,
        date_format="YYYY-MM-DD",
    ),
    "hyper": SQLDialect(
        name="Tableau Hyper",
        code="hyper",
        open_quote='"',
        close_quote='"',
        supports_ilike=False,
        date_format="YYYY-MM-DD",
    ),
}

DEFAULT_DIALECT = DIALECTS["redshift"]


def _get_dialect_python(
    connection_class: str | None, *, strict: bool = True
) -> SQLDialect:
    if not connection_class:
        return DEFAULT_DIALECT

    key = connection_class.lower().strip()

    tableau_mappings = {
        "amazon redshift": "redshift",
        "postgres": "postgres",
        "postgresql": "postgres",
        "sql server": "sqlserver",
        "mssql": "sqlserver",
        "amazon-redshift": "redshift",
        "google bigquery": "bigquery",
        "snowflake": "snowflake",
    }

    if key in tableau_mappings:
        key = tableau_mappings[key]

    dialect = DIALECTS.get(key)
    if dialect is not None:
        return dialect
    if strict:
        raise UnsupportedDialectError(f"unsupported SQL backend: {connection_class!r}")
    return DEFAULT_DIALECT


def get_dialect(connection_class: str | None, *, strict: bool = True) -> SQLDialect:
    return dispatch_get_dialect(connection_class, strict, _get_dialect_python)


def _format_sql_select_python(
    columns: list[str],
    schema: str,
    table: str,
    where_clause: str | None = None,
    dialect: SQLDialect | None = None,
    comment_header: str | None = None,
) -> str:
    if dialect is None:
        dialect = DEFAULT_DIALECT

    if not columns:
        raise ValueError("SELECT requires at least one column")

    cols_sql = dialect._format_column_list_python(
        [dialect._quote_identifier_python(column) for column in columns]
    )

    from_clause = dialect._quote_qualified_name_python(schema, table)

    lines = []

    if comment_header:
        lines.append(f"-- {comment_header}")

    lines.append("SELECT")
    lines.append(f"    {cols_sql}")
    lines.append(f"FROM {from_clause}")

    if where_clause:
        lines.append(f"WHERE {where_clause}")

    lines.append(";")

    return "\n".join(lines)


def format_sql_select(
    columns: list[str],
    schema: str,
    table: str,
    where_clause: str | None = None,
    dialect: SQLDialect | None = None,
    comment_header: str | None = None,
) -> str:
    return dispatch_format_sql_select(
        columns,
        schema,
        table,
        where_clause,
        dialect,
        comment_header,
        _format_sql_select_python,
    )
