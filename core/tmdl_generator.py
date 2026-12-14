
import logging
import os
import uuid
from collections.abc import Iterator

from core import config_manager as config
from core import rust_core_toolbox as toolbox

logger = logging.getLogger(__name__)


def _uuid_from_bytes(raw: bytes) -> str:
    return str(uuid.UUID(bytes=raw, version=4))


def _new_lineage_tags(count: int) -> list[str]:
    return [str(uuid.uuid4()) for _ in range(count)]


def generar_uuid() -> str:
    raw = os.urandom(16)
    return toolbox.dispatch(
        "tmdl_generar_uuid",
        lambda: _uuid_from_bytes(raw),
        lambda: toolbox.require(
            toolbox.execute("tmdl_generar_uuid", {"random_bytes": raw.hex()}), str, "uuid"
        ),
    )


def _crear_tabla_python(
    nombre_tabla: str,
    columnas: list[str],
    conexion_info: dict,
    dev_mode: bool,
    lineage_tags: Iterator[str],
) -> str:
    nombre_safe = (
        f"'{nombre_tabla}'"
        if " " in nombre_tabla or (nombre_tabla and nombre_tabla[0].isdigit())
        else nombre_tabla
    )

    lineas = [f"table {nombre_safe}", f"\tlineageTag: {next(lineage_tags)}", ""]

    for col in columnas:
        lineas.append(f"\tcolumn {col}")
        dtype = "string"
        if any(
            keyword in col.lower()
            for keyword in ["monto", "total", "importe", "cantidad", "dias", "count"]
        ):
            dtype = "double"
        elif any(keyword in col.lower() for keyword in ["fecha", "date"]):
            dtype = "dateTime"

        lineas.append(f"\t\tdataType: {dtype}")
        lineas.append(f"\t\tlineageTag: {next(lineage_tags)}")
        lineas.append(f"\t\tsummarizeBy: {'sum' if dtype == 'double' else 'none'}")
        lineas.append(f"\t\tsourceColumn: {col}")
        lineas.append("")
        lineas.append("\t\tannotation SummarizationSetBy = Automatic")
        if dtype == "double":
            lineas.append('\t\tannotation PBI_FormatHint = {"isGeneralNumber":true}')
        lineas.append("")

    server = conexion_info.get("Server") or "SERVER_PLACEHOLDER"
    database = conexion_info.get("Database") or "DB_PLACEHOLDER"
    schema = conexion_info.get("Schema") or "public"
    sql = conexion_info.get("Query_SQL_Completa")
    nombre_redshift = conexion_info.get("Nombre_Tabla_Redshift")

    lineas.append(f"\tpartition {nombre_safe} = m")
    lineas.append("\t\tmode: import")
    lineas.append("\t\tsource =")

    limit_clause = " LIMIT 1000" if dev_mode else ""

    if sql and sql != "CUSTOM SQL":
        sql_clean = sql.strip()
        if sql_clean.endswith(";"):
            sql_clean = sql_clean[:-1].strip()

        if dev_mode and "limit " not in sql_clean.lower():
            sql_clean += limit_clause

        sql_m = sql_clean.replace('"', '""').replace("\n", " #(lf) ").replace("\r", "")

        lineas.append(
            f'\t\t\tlet Origen = Value.NativeQuery(AmazonRedshift.Database("{server}","{database}"), "{sql_m}", null, [EnableFolding=true]) in Origen'
        )
    else:
        tabla_real = nombre_redshift

        if not tabla_real:
            tabla_real = nombre_tabla.split(" ")[0]

        if "." not in tabla_real and schema:
            tabla_full = f"{schema}.{tabla_real}"
        else:
            tabla_full = tabla_real

        sql_directo = f"SELECT * FROM {tabla_full}{limit_clause}"
        sql_m = sql_directo.replace('"', '""')

        lineas.append(
            f'\t\t\tlet Origen = Value.NativeQuery(AmazonRedshift.Database("{server}","{database}"), "{sql_m}", null, [EnableFolding=true]) in Origen'
        )

    lineas.append("")
    lineas.append("\tannotation PBI_ResultType = Table")

    return "\n".join(lineas)


def crear_tabla_tmdl(
    nombre_tabla: str, columnas: list[str], conexion_info: dict
) -> str:
    dev_mode = bool(config.DEV_MODE)
    columnas = list(columnas)
    tags = _new_lineage_tags(len(columnas) + 1)
    args = {
        "nombre_tabla": nombre_tabla,
        "columnas": columnas,
        "conexion_info": conexion_info,
        "dev_mode": dev_mode,
        "lineage_tags": tags,
    }
    return toolbox.dispatch(
        "tmdl_crear_tabla",
        lambda: _crear_tabla_python(nombre_tabla, columnas, conexion_info, dev_mode, iter(tags)),
        lambda: toolbox.require(toolbox.execute("tmdl_crear_tabla", args), str, "TMDL table"),
    )


def _generar_medida_python(nombre: str, formula: str, lineage_tag: str) -> str:
    lineas = []

    usar_bloque = "\n" in formula or len(formula) > 80

    if usar_bloque:
        lineas.append(f"\tmeasure '{nombre}' = ```")
        lineas.append(f"\t\t{formula.strip()}")
        lineas.append("\t\t```")
    else:
        lineas.append(f"\tmeasure '{nombre}' = {formula.strip()}")

    lineas.append(f"\t\tlineageTag: {lineage_tag}")
    lineas.append("")

    return "\n".join(lineas)


def generar_medida_tmdl(
    nombre: str, formula: str, original_name: str = "", original_formula: str = ""
) -> str:
    tag = _new_lineage_tags(1)[0]
    args = {"nombre": nombre, "formula": formula, "lineage_tag": tag}
    return toolbox.dispatch(
        "tmdl_generar_medida",
        lambda: _generar_medida_python(nombre, formula, tag),
        lambda: toolbox.require(toolbox.execute("tmdl_generar_medida", args), str, "TMDL measure"),
    )
