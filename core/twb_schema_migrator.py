
import os
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from datetime import datetime
from enum import Enum

from core.db_connector import (
    DatabaseConfig,
    DatabaseConnector,
)


class AlertLevel(Enum):
    INFO = "INFO"
    WARNING = "WARNING"
    ERROR = "ERROR"
    CRITICAL = "CRITICAL"


@dataclass
class MigrationAlert:

    level: AlertLevel
    table: str
    message: str
    details: str | None = None

    @property
    def emoji(self) -> str:
        return {
            AlertLevel.INFO: "ℹ️",
            AlertLevel.WARNING: "⚠️",
            AlertLevel.ERROR: "❌",
            AlertLevel.CRITICAL: "🚫",
        }.get(self.level, "❓")


@dataclass
class TableMigrationStatus:

    source_schema: str
    target_schema: str
    table: str

    exists_in_target: bool = False
    has_data_in_target: bool = False
    structure_matches: bool = False

    source_columns: list[str] = field(default_factory=list)
    target_columns: list[str] = field(default_factory=list)
    missing_columns: list[str] = field(default_factory=list)
    extra_columns: list[str] = field(default_factory=list)

    source_row_count: int | None = None
    target_row_count: int | None = None
    row_count_diff_percent: float | None = None

    alerts: list[MigrationAlert] = field(default_factory=list)

    @property
    def can_migrate(self) -> bool:
        has_critical = any(a.level == AlertLevel.CRITICAL for a in self.alerts)
        return self.exists_in_target and not has_critical

    @property
    def status_emoji(self) -> str:
        if not self.exists_in_target:
            return "❌"
        elif not self.has_data_in_target:
            return "⚠️"
        elif not self.structure_matches:
            return "🟡"
        elif self.row_count_diff_percent and abs(self.row_count_diff_percent) > 50:
            return "🟡"
        else:
            return "✅"


@dataclass
class MigrationReport:

    source_schema: str
    target_schema: str
    twb_path: str
    timestamp: str

    tables: list[TableMigrationStatus] = field(default_factory=list)

    total_tables: int = 0
    tables_ready: int = 0
    tables_with_warnings: int = 0
    tables_blocked: int = 0

    alerts: list[MigrationAlert] = field(default_factory=list)

    migration_possible: bool = False
    migration_file: str | None = None

    def add_alert(self, level: AlertLevel, table: str, message: str, details: str | None = None):
        self.alerts.append(MigrationAlert(level, table, message, details))

    def calculate_summary(self):
        self.total_tables = len(self.tables)
        self.tables_ready = sum(1 for t in self.tables if t.can_migrate and not t.alerts)
        self.tables_with_warnings = sum(1 for t in self.tables if t.can_migrate and t.alerts)
        self.tables_blocked = sum(1 for t in self.tables if not t.can_migrate)
        self.migration_possible = self.tables_blocked == 0


def _extract_tables_from_twb_python(twb_path: str) -> list[dict]:
    tree = ET.parse(twb_path)
    root = tree.getroot()

    tables = []

    for ds in root.findall(".//datasources/datasource"):
        ds_name = ds.get("name", "")
        ds_caption = ds.get("caption", ds_name)

        if "Parameters" in ds_name:
            continue

        schema = ""
        server = ""
        dbname = ""
        for named_conn in ds.findall(".//named-connection"):
            conn = named_conn.find("connection")

            if conn is not None:
                schema = conn.get("schema", "")
                server = conn.get("server", "")
                dbname = conn.get("dbname", "")

        for relation in ds.findall(".//relation[@type='table']"):
            table_full = relation.get("table", "")
            table_name = relation.get("name", "")

            if table_full:
                parts = table_full.strip("[]").split("].[")
                if len(parts) == 2:
                    schema = parts[0]
                    table = parts[1]
                else:
                    table = parts[0]
            else:
                table = table_name

            tables.append(
                {
                    "datasource": ds_name,
                    "datasource_caption": ds_caption,
                    "schema": schema,
                    "table": table,
                    "server": server,
                    "database": dbname,
                }
            )

    return tables


def extract_tables_from_twb(twb_path: str) -> list[dict]:
    from core.rust_twb_schema_migrator import dispatch_extract_tables

    return dispatch_extract_tables(twb_path, _extract_tables_from_twb_python)


def _collect_migration_facts(
    tables: list[str], source_schema: str, target_schema: str, db_config: dict
) -> tuple[list[dict], str | None]:
    facts: list[dict] = []
    try:
        config = DatabaseConfig.from_dict(db_config)
        with DatabaseConnector(config) as conn:
            target_tables_list = conn.get_schema_tables(target_schema)
            target_tables_set = set(t.lower() for t in target_tables_list)

            for table in tables:
                fact: dict = {
                    "table": table,
                    "exists_in_target": table.lower() in target_tables_set,
                    "has_data_in_target": None,
                    "comparison": None,
                    "compare_error": None,
                }
                if fact["exists_in_target"]:
                    fact["has_data_in_target"] = conn.table_has_data(target_schema, table)
                    try:
                        comparison = conn.compare_table_structure(
                            source_schema, target_schema, table
                        )
                        fact["comparison"] = {
                            "source_columns": comparison.source_columns,
                            "target_columns": comparison.target_columns,
                            "missing_in_target": comparison.missing_in_target,
                            "extra_in_target": comparison.extra_in_target,
                            "columns_match": comparison.columns_match,
                            "source_row_count": comparison.source_row_count,
                            "target_row_count": comparison.target_row_count,
                            "row_count_diff_percent": comparison.row_count_diff_percent,
                        }
                    except Exception as e:
                        fact["compare_error"] = str(e)
                facts.append(fact)
    except Exception as e:
        return facts, str(e)
    return facts, None


def _build_migration_report_python(
    twb_path: str,
    source_schema: str,
    target_schema: str,
    timestamp: str,
    tables_info: list[dict],
    facts: list[dict],
    connection_error: str | None,
) -> MigrationReport:
    report = MigrationReport(
        source_schema=source_schema,
        target_schema=target_schema,
        twb_path=twb_path,
        timestamp=timestamp,
    )

    source_tables = [t for t in tables_info if t["schema"] == source_schema]

    if not source_tables:
        report.add_alert(
            AlertLevel.WARNING,
            "*",
            f"No se encontraron tablas con esquema '{source_schema}'",
        )
        return report

    for fact in facts:
        table = fact["table"]
        status = TableMigrationStatus(
            source_schema=source_schema,
            target_schema=target_schema,
            table=table,
        )

        status.exists_in_target = fact["exists_in_target"]

        if not status.exists_in_target:
            status.alerts.append(
                MigrationAlert(
                    AlertLevel.ERROR,
                    table,
                    f"Tabla NO existe en esquema '{target_schema}'",
                )
            )
            report.tables.append(status)
            continue

        status.has_data_in_target = fact["has_data_in_target"]

        if not status.has_data_in_target:
            status.alerts.append(
                MigrationAlert(
                    AlertLevel.WARNING,
                    table,
                    "Tabla existe pero está VACÍA en destino",
                )
            )

        comparison = fact["comparison"]
        if comparison is None:
            status.alerts.append(
                MigrationAlert(
                    AlertLevel.ERROR,
                    table,
                    f"Error al comparar estructura: {fact['compare_error']}",
                )
            )
        else:
            try:
                status.source_columns = comparison["source_columns"]
                status.target_columns = comparison["target_columns"]
                status.missing_columns = comparison["missing_in_target"]
                status.extra_columns = comparison["extra_in_target"]
                status.structure_matches = comparison["columns_match"]
                status.source_row_count = comparison["source_row_count"]
                status.target_row_count = comparison["target_row_count"]
                status.row_count_diff_percent = comparison["row_count_diff_percent"]

                if status.missing_columns:
                    status.alerts.append(
                        MigrationAlert(
                            AlertLevel.WARNING,
                            table,
                            f"Faltan {len(status.missing_columns)} columnas en destino",
                            f"Columnas faltantes: {', '.join(status.missing_columns[:5])}",
                        )
                    )

                if status.extra_columns:
                    status.alerts.append(
                        MigrationAlert(
                            AlertLevel.INFO,
                            table,
                            f"Destino tiene {len(status.extra_columns)} columnas extra",
                            f"Columnas extra: {', '.join(status.extra_columns[:5])}",
                        )
                    )

                if status.row_count_diff_percent:
                    diff = status.row_count_diff_percent
                    if abs(diff) > 80:
                        status.alerts.append(
                            MigrationAlert(
                                AlertLevel.WARNING,
                                table,
                                f"Gran diferencia en filas: {diff:+.1f}%",
                                f"Origen: {status.source_row_count:,} | Destino: {status.target_row_count:,}",
                            )
                        )
                    elif abs(diff) > 50:
                        status.alerts.append(
                            MigrationAlert(
                                AlertLevel.INFO,
                                table,
                                f"Diferencia moderada en filas: {diff:+.1f}%",
                            )
                        )

            except Exception as e:
                status.alerts.append(
                    MigrationAlert(
                        AlertLevel.ERROR,
                        table,
                        f"Error al comparar estructura: {str(e)}",
                    )
                )

        report.tables.append(status)

    if connection_error is not None:
        report.add_alert(AlertLevel.CRITICAL, "*", f"Error de conexión: {connection_error}")

    report.calculate_summary()
    return report


def validate_migration(
    twb_path: str, source_schema: str, target_schema: str, db_config: dict
) -> MigrationReport:
    from core.rust_twb_schema_migrator import dispatch_build_migration_report

    timestamp = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    tables_info = extract_tables_from_twb(twb_path)
    source_tables = [t["table"] for t in tables_info if t["schema"] == source_schema]
    facts: list[dict] = []
    connection_error = None
    if source_tables:
        facts, connection_error = _collect_migration_facts(
            source_tables, source_schema, target_schema, db_config
        )
    return dispatch_build_migration_report(
        twb_path,
        source_schema,
        target_schema,
        timestamp,
        tables_info,
        facts,
        connection_error,
        _build_migration_report_python,
    )


def _rewrite_twb_schema_python(twb_path: str, source_schema: str, target_schema: str) -> str:
    with open(twb_path, encoding="utf-8") as f:
        content = f.read()

    patterns = [
        (f"schema='{source_schema}'", f"schema='{target_schema}'"),
        (f'schema="{source_schema}"', f'schema="{target_schema}"'),
        (f"[{source_schema}].", f"[{target_schema}]."),
        (f"'{source_schema}.", f"'{target_schema}."),
        (f"({source_schema})", f"({target_schema})"),
    ]

    new_content = content
    for old, new in patterns:
        new_content = new_content.replace(old, new)

    return new_content


def migrate_twb_schema(
    twb_path: str,
    source_schema: str,
    target_schema: str,
    output_path: str | None = None,
) -> str:
    from core.rust_twb_schema_migrator import check_output_path, dispatch_rewrite_twb_schema

    new_content = dispatch_rewrite_twb_schema(
        twb_path, source_schema, target_schema, _rewrite_twb_schema_python
    )

    if not output_path:
        base = os.path.splitext(twb_path)[0]
        timestamp = datetime.now().strftime("%Y%m%d_%H%M%S")
        output_path = f"{base}_migrated_{timestamp}.twb"

    check_output_path(output_path)
    with open(output_path, "w", encoding="utf-8") as f:
        f.write(new_content)

    return output_path


def _generate_migration_report_text_python(report: MigrationReport) -> str:
    lines = []
    lines.append("=" * 70)
    lines.append("REPORTE DE VALIDACIÓN DE MIGRACIÓN")
    lines.append("=" * 70)
    lines.append(f"Archivo: {report.twb_path}")
    lines.append(f"Fecha: {report.timestamp}")
    lines.append(f"Migración: {report.source_schema} → {report.target_schema}")
    lines.append("")
    lines.append("-" * 50)
    lines.append("RESUMEN")
    lines.append("-" * 50)
    lines.append(f"Total tablas: {report.total_tables}")
    lines.append(f"✅ Listas para migrar: {report.tables_ready}")
    lines.append(f"⚠️ Con advertencias: {report.tables_with_warnings}")
    lines.append(f"❌ Bloqueadas: {report.tables_blocked}")
    lines.append("")

    if report.migration_possible:
        lines.append("✅ MIGRACIÓN POSIBLE")
    else:
        lines.append("❌ MIGRACIÓN BLOQUEADA - Resolver errores primero")

    lines.append("")
    lines.append("-" * 50)
    lines.append("DETALLE POR TABLA")
    lines.append("-" * 50)

    for table_status in report.tables:
        status = table_status.status_emoji
        lines.append(f"\n{status} {table_status.table}")

        if table_status.exists_in_target:
            lines.append(
                f"   Existe: ✅ | Datos: {'✅' if table_status.has_data_in_target else '⚠️ vacía'}"
            )
            lines.append(f"   Columnas origen: {len(table_status.source_columns)}")
            lines.append(f"   Columnas destino: {len(table_status.target_columns)}")

            if table_status.source_row_count is not None:
                lines.append(f"   Filas origen: {table_status.source_row_count:,}")
                lines.append(f"   Filas destino: {table_status.target_row_count:,}")
                if table_status.row_count_diff_percent is not None:
                    lines.append(f"   Diferencia: {table_status.row_count_diff_percent:+.1f}%")

        for alert in table_status.alerts:
            lines.append(f"   {alert.emoji} {alert.message}")
            if alert.details:
                lines.append(f"      {alert.details}")

    if report.alerts:
        lines.append("")
        lines.append("-" * 50)
        lines.append("ALERTAS GLOBALES")
        lines.append("-" * 50)
        for alert in report.alerts:
            lines.append(f"{alert.emoji} [{alert.level.value}] {alert.message}")

    lines.append("")
    lines.append("=" * 70)
    return "\n".join(lines)


def generate_migration_report_text(report: MigrationReport) -> str:
    from core.rust_twb_schema_migrator import dispatch_generate_migration_report_text

    return dispatch_generate_migration_report_text(report, _generate_migration_report_text_python)

if __name__ == "__main__":
    import argparse
    import sys

    parser = argparse.ArgumentParser(description="Migrador de esquemas TWB")
    parser.add_argument("twb_file", help="Archivo .twb a migrar")
    parser.add_argument("--from", dest="source_schema", required=True, help="Esquema origen")
    parser.add_argument("--to", dest="target_schema", required=True, help="Esquema destino")
    parser.add_argument("--validate-only", action="store_true", help="Solo validar, no migrar")
    parser.add_argument("--force", action="store_true", help="Migrar aunque haya advertencias")

    parser.add_argument("--server", required=True)
    parser.add_argument("--port", type=int, default=5439)
    parser.add_argument("--database", required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--password", default=os.getenv("REDSHIFT_PASSWORD"))

    args = parser.parse_args()
    if not args.password:
        parser.error("--password or the REDSHIFT_PASSWORD environment variable is required")

    if not os.path.exists(args.twb_file):
        print(f"Error: No se encuentra el archivo {args.twb_file}")
        sys.exit(1)

    db_config = {
        "server": args.server,
        "port": args.port,
        "database": args.database,
        "username": args.user,
        "password": args.password,
        "driver": "redshift",
    }

    print(f"[INFO] Validando migración: {args.source_schema} → {args.target_schema}")
    print(f"[INFO] Archivo: {args.twb_file}")
    print("")

    report = validate_migration(args.twb_file, args.source_schema, args.target_schema, db_config)

    print(generate_migration_report_text(report))

    report_path = args.twb_file.replace(
        ".twb", f"_migration_report_{datetime.now().strftime('%Y%m%d_%H%M%S')}.txt"
    )
    with open(report_path, "w", encoding="utf-8") as f:
        f.write(generate_migration_report_text(report))
    print(f"\n[INFO] Reporte guardado en: {report_path}")

    if args.validate_only:
        print("\n[INFO] Modo validación - no se realizó migración")
    elif report.migration_possible or args.force:
        if not report.migration_possible:
            print("\n[WARN] Forzando migración con errores...")

        output = migrate_twb_schema(args.twb_file, args.source_schema, args.target_schema)
        print(f"\n✅ Archivo migrado creado: {output}")
    else:
        print("\n❌ Migración cancelada - resolver errores primero")
        print("   Use --force para migrar de todas formas")
