
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from core.sql_dialect import get_dialect
from core.twb_column_auditor import audit_tableau_file


@dataclass
class OptimizedQuery:

    datasource_name: str
    schema: str
    table: str
    original_columns: int
    used_columns: int
    columns: list[str]
    sql: str
    savings_percent: float
    datasource_id: str
    db_type: str | None = None
    parameters: tuple[Any, ...] = ()


def generate_optimized_queries(file_path: str) -> list[OptimizedQuery]:
    return generate_optimized_queries_with_filters(file_path, None)


def _generate_optimized_queries_with_filters_python(
    file_path: str, filters_dict: dict | None = None
) -> list[OptimizedQuery]:
    audit = audit_tableau_file(file_path)
    queries = []

    seen = set()
    for ds in audit.datasources:
        if ds.name in seen:
            continue
        seen.add(ds.name)

        if ds.used_columns == 0 or not ds.table:
            continue

        used_cols = [c.name for c in ds.columns if c.is_used and not c.is_calculated]

        if not used_cols:
            continue

        table_name = ds.table.strip('[]`"') if ds.table else ""
        schema_name = ds.schema.strip('[]`"') if ds.schema else ""
        if not table_name:
            continue

        clean_cols = []
        for col in used_cols:
            clean = col.strip('[]`"')
            if ":" in clean:
                parts = clean.split(":")
                clean = parts[1] if len(parts) >= 2 else parts[0]
            clean_cols.append(clean)

        dialect = get_dialect(ds.connection_class)
        schema_table = dialect.quote_qualified_name(schema_name, table_name)
        columns_sql = ",\n    ".join(dialect.quote_identifier(column) for column in clean_cols)
        db_info = (
            f"-- Base de datos: {dialect.name}"
            if ds.connection_class
            else "-- Base de datos: No detectada (usando sintaxis Redshift)"
        )

        where_clause = "-- WHERE [agregar filtros según análisis de filtros]"

        suggested_where = ""
        if filters_dict:
            if ds.name in filters_dict:
                suggested_where = filters_dict[ds.name]
            elif ds.caption in filters_dict:
                suggested_where = filters_dict[ds.caption]

        parameters: tuple[Any, ...] = ()
        if isinstance(suggested_where, Mapping):
            filter_sql = suggested_where.get("sql")
            raw_parameters = suggested_where.get("params", ())
            if not isinstance(filter_sql, str) or not filter_sql.strip():
                raise ValueError("filter mappings require a non-empty sql value")
            if isinstance(raw_parameters, (str, bytes)):
                raise TypeError("filter params must be a sequence of driver values")
            where_clause = f"WHERE {filter_sql}"
            parameters = tuple(raw_parameters)
        elif isinstance(suggested_where, tuple) and len(suggested_where) == 2:
            filter_sql, raw_parameters = suggested_where
            if not isinstance(filter_sql, str) or not filter_sql.strip():
                raise ValueError("filter tuples require a non-empty sql value")
            if isinstance(raw_parameters, (str, bytes)):
                raise TypeError("filter params must be a sequence of driver values")
            where_clause = f"WHERE {filter_sql}"
            parameters = tuple(raw_parameters)
        elif suggested_where:
            raise TypeError("filters must provide SQL and driver parameters")

        sql = f"""-- Consulta optimizada para: {ds.caption}
{db_info}
-- Columnas originales: {ds.total_columns}, Usadas: {ds.used_columns}
-- Ahorro: {100 - ds.usage_percent:.1f}% menos columnas

SELECT
    {columns_sql}
FROM {schema_table}
{where_clause}
;"""

        savings = 100 - ds.usage_percent if ds.total_columns > 0 else 0

        queries.append(
            OptimizedQuery(
                datasource_name=ds.caption,
                schema=schema_name,
                table=table_name,
                original_columns=ds.total_columns,
                used_columns=ds.used_columns,
                columns=clean_cols,
                sql=sql,
                savings_percent=savings,
                datasource_id=ds.name,
                db_type=ds.connection_class,
                parameters=parameters,
            )
        )

    queries.sort(key=lambda x: x.savings_percent, reverse=True)

    return queries


def generate_optimized_queries_with_filters(
    file_path: str, filters_dict: dict | None = None
) -> list[OptimizedQuery]:
    from core.rust_sql_query_optimizer import dispatch_generate_optimized_queries_with_filters

    return dispatch_generate_optimized_queries_with_filters(
        file_path,
        filters_dict,
        _generate_optimized_queries_with_filters_python,
        audit_tableau_file,
    )


def _generate_create_view_sql_python(query: OptimizedQuery, view_suffix: str = "_optimized") -> str:
    dialect = get_dialect(query.db_type)
    table_name = query.table.strip('[]`"')
    schema_name = query.schema.strip('[]`"')
    view_name = f"{table_name}{view_suffix}"
    schema_table = dialect.quote_qualified_name(schema_name, table_name)
    schema_view = dialect.quote_qualified_name(schema_name, view_name)
    columns_sql = ",\n    ".join(dialect.quote_identifier(column) for column in query.columns)
    create_view = (
        "CREATE OR ALTER VIEW" if dialect.code == "sqlserver" else "CREATE OR REPLACE VIEW"
    )

    return f"""-- Vista optimizada para Tableau
-- Reduce {query.original_columns} columnas a {query.used_columns} ({query.savings_percent:.1f}% menos)

{create_view} {schema_view} AS
SELECT
    {columns_sql}
FROM {schema_table};

-- Para usar en Tableau:
-- 1. Editar conexión del datasource
-- 2. Cambiar tabla de {query.table} a {view_name}
-- 3. Regenerar extracto
"""


def generate_create_view_sql(query: OptimizedQuery, view_suffix: str = "_optimized") -> str:
    from core.rust_sql_query_optimizer import dispatch_generate_create_view_sql

    return dispatch_generate_create_view_sql(
        query,
        view_suffix,
        _generate_create_view_sql_python,
    )


def _rewrite_select_star_python(sql_query: str, used_columns: list[str]) -> str:
    import re

    match = re.search(r"SELECT\s+\*\s+FROM", sql_query, re.IGNORECASE)

    if match:
        columns_sql = ", ".join(used_columns)
        new_sql = re.sub(
            r"SELECT\s+\*\s+", f"SELECT {columns_sql} ", sql_query, count=1, flags=re.IGNORECASE
        )
        return new_sql

    return sql_query


def rewrite_select_star(sql_query: str, used_columns: list[str]) -> str:
    from core.rust_sql_query_optimizer import dispatch_rewrite_select_star

    return dispatch_rewrite_select_star(
        sql_query,
        used_columns,
        _rewrite_select_star_python,
    )


def export_all_queries(file_path: str, output_path: str) -> int:
    queries = generate_optimized_queries(file_path)

    with open(output_path, "w", encoding="utf-8") as f:
        f.write("-- =====================================================\n")
        f.write("-- CONSULTAS SQL OPTIMIZADAS PARA TABLEAU\n")
        f.write("-- Generado por BI Bridge Studio\n")
        f.write("-- =====================================================\n\n")

        for i, q in enumerate(queries, 1):
            f.write(f"-- [{i}] {q.datasource_name}\n")
            f.write(f"-- Ahorro: {q.savings_percent:.1f}%\n")
            f.write("-" * 60 + "\n\n")
            f.write(q.sql)
            f.write("\n\n")
            f.write(generate_create_view_sql(q))
            f.write("\n" + "=" * 60 + "\n\n")

    return len(queries)

if __name__ == "__main__":
    import sys

    if len(sys.argv) < 2:
        print("Uso: python -m core.sql_query_optimizer <archivo.twb>")
        sys.exit(1)

    file_path = sys.argv[1]
    output_path = file_path.replace(".twb", "_optimized_queries.sql")

    count = export_all_queries(file_path, output_path)
    print(f"✅ Generadas {count} consultas optimizadas en: {output_path}")
