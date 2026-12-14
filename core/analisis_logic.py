
import json
import logging
import os
import re
import xml.etree.ElementTree as ET
import zipfile
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pandas as pd

from core import config_manager as config
from core import rust_core_contracts_engine as engine

logger = logging.getLogger(__name__)


@contextmanager
def _abrir_twb(ruta: str):
    if str(ruta).lower().endswith(".twbx"):
        with zipfile.ZipFile(ruta, "r") as archive:
            member = next((name for name in archive.namelist() if name.endswith(".twb")), None)
            if member is None:
                yield None
            else:
                with archive.open(member) as stream:
                    yield stream
    else:
        with open(ruta, "rb") as stream:
            yield stream


def _texto_xml(data: bytes) -> str:
    if data.startswith((b"\xff\xfe", b"\xfe\xff")):
        return data.decode("utf-16")
    if data.startswith(b"<\x00"):
        return data.decode("utf-16-le")
    if data.startswith(b"\x00<"):
        return data.decode("utf-16-be")
    declaration = re.match(rb"^(?:\xef\xbb\xbf)?<\?xml\s+[^?]*?encoding\s*=\s*(['\"])([\w.-]+)\1", data)
    encoding = declaration[2].decode("ascii") if declaration else "utf-8-sig"
    return data.decode(encoding).removeprefix("\ufeff")


def _conexiones_xml(root: ET.Element) -> list[dict]:
    conexiones = []
    for ds in root.findall(".//datasource"):
        ds_name = ds.get("caption") or ds.get("name")
        if not ds_name or "Parameters" in ds_name:
            continue

        info_conn = {
            "Fuente_Datos_Tableau": ds_name,
            "DataSource_Name_Internal": ds.get("name", ""),
            "Tipo": "Unknown",
            "Nombre_Tabla_Redshift": None,
            "Query_SQL_Completa": "",
            "Server": "",
            "Database": "",
            "Schema": "",
        }

        conn = ds.find(".//connection")
        if conn is not None:
            info_conn["Server"] = conn.get("server") or conn.get("host") or ""
            info_conn["Database"] = conn.get("dbname") or conn.get("database") or ""
            info_conn["Schema"] = conn.get("schema") or ""

            relation = conn.find(".//relation")
            if relation is not None:
                rel_type = relation.get("type")
                info_conn["Tipo"] = rel_type
                if rel_type == "text":
                    info_conn["Nombre_Tabla_Redshift"] = "CUSTOM SQL"
                    info_conn["Query_SQL_Completa"] = (relation.text or "").strip()
                else:
                    tabla_raw = relation.get("table") or relation.get("name")
                    if tabla_raw:
                        tabla_limpia = tabla_raw.replace("[", "").replace("]", "")
                        info_conn["Nombre_Tabla_Redshift"] = tabla_limpia
                        if "." in tabla_limpia:
                            info_conn["Schema"] = tabla_limpia.split(".")[0]

        if not info_conn["Nombre_Tabla_Redshift"] and "_" in ds_name and " " not in ds_name:
            info_conn["Nombre_Tabla_Redshift"] = ds_name
        conexiones.append(info_conn)
    return conexiones


def obtener_conexiones_tableau(ruta_archivo_tableau: str) -> list[dict]:
    def read(stream):
        def python() -> list[dict]:
            return _conexiones_xml(ET.parse(stream).getroot())

        def native() -> list[dict]:
            stream.seek(0)
            data = stream.read(engine.MAX_REQUEST_BYTES + 1)
            if len(data) > engine.MAX_REQUEST_BYTES:
                raise engine.RustCoreContractsEngineError("Core contracts engine request byte budget exceeded.")
            try:
                xml = _texto_xml(data)
            except (LookupError, UnicodeError):
                xml = None
            if xml is not None and "<!ATTLIST" not in xml:
                result = engine.execute("analisis_extract_connections", {"xml": xml})
                if result is not None:
                    return [engine.result_as(row, dict) for row in engine.result_as(result, list)]
            stream.seek(0)
            return python()

        return engine.dispatch("analisis_extract_connections", python, native)

    try:
        with _abrir_twb(ruta_archivo_tableau) as stream:
            return [] if stream is None else read(stream)
    except Exception as exc:
        logger.error(f"Error obteniendo conexiones: {exc}")
        return []


def extraer_conexiones_tableau(ruta_archivo_tableau: str) -> str:
    logger.info(f"Extrayendo conexiones de: {Path(ruta_archivo_tableau).name}")

    try:
        conexiones = obtener_conexiones_tableau(ruta_archivo_tableau)

        if not conexiones:
            logger.warning("No se encontraron conexiones a tablas")
            return "⚠️ No se encontraron conexiones a tablas. Revisa si es un extracto puro (.hyper) sin conexión viva."

        df = pd.DataFrame(conexiones)
        df = df.drop_duplicates(
            subset=["Fuente_Datos_Tableau", "Nombre_Tabla_Redshift"], keep="first"
        )
        output_file = config.PROJECT_ROOT / "Inventario_Tablas_Redshift.xlsx"
        df.to_excel(output_file, index=False)

        logger.info(f"Éxito. {len(df)} tablas/consultas encontradas (filtradas)")
        return (
            f"✅ ÉXITO. Se encontraron {len(df)} tablas/consultas (Extract.Extract filtradas).\n"
            f"📊 Reporte guardado en: {output_file.name}\n"
            f"📁 Ubicación: {output_file.parent}"
        )

    except Exception as e:
        error_msg = f"❌ Error: {e}"
        logger.error(error_msg, exc_info=True)
        return error_msg


def mapear_fuentes_pbi(carpeta_semantic_model: str) -> str:
    logger.info(f"Radiografía de modelo PBI: {Path(carpeta_semantic_model).name}")

    def encontrar_carpeta_tablas(ruta_base: str) -> tuple:
        rutas_posibles = [
            os.path.join(ruta_base, "tables"),
            os.path.join(ruta_base, "definition", "tables"),
        ]

        for r in rutas_posibles:
            if os.path.exists(r):
                logger.debug(f"Carpeta de tablas encontrada: {r}")
                return r, "TMDL"

        archivo_bim = os.path.join(ruta_base, "model.bim")
        if os.path.exists(archivo_bim):
            logger.debug("Encontrado archivo único model.bim")
            return archivo_bim, "BIM"

        return None, None

    def extraer_fuente_tmdl(contenido: str) -> tuple:
        origen = "Desconocido"
        schema = "Desconocido"
        tipo = "Tabla Directa"

        match_item = re.search(r'Item="([^"]+)"', contenido)
        match_name = re.search(r'Name="([^"]+)"', contenido)
        match_schema = re.search(r'Schema="([^"]+)"', contenido)

        if "Value.NativeQuery" in contenido or "select " in contenido.lower():
            tipo = "Custom SQL"
            match_sql = re.search(
                r'select\s+.*?\s+from\s+([^\s"]+)', contenido, re.IGNORECASE | re.DOTALL
            )
            if match_sql:
                origen = match_sql.group(1)

        if match_item:
            origen = match_item.group(1)
        elif match_name and tipo != "Custom SQL":
            origen = match_name.group(1)
        if match_schema:
            schema = match_schema.group(1)

        full_name = f"{schema}.{origen}" if schema != "Desconocido" else origen
        return full_name, tipo

    def extraer_fuente_json(json_data: dict) -> list[dict]:
        lista_tablas = []
        for t in json_data.get("model", {}).get("tables", []):
            nombre_pbi = t.get("name")
            if nombre_pbi.startswith("DateTable") or nombre_pbi.startswith("LocalDate"):
                continue

            origen = "Desconocido"
            tipo = "Import"

            try:
                partitions = t.get("partitions", [])
                if partitions:
                    expression = partitions[0].get("source", {}).get("expression", "")
                    if isinstance(expression, list):
                        expression = "".join(expression)

                    if 'Schema="' in expression:
                        sch = re.search(r'Schema="([^"]+)"', expression).group(1)
                        itm = re.search(r'Item="([^"]+)"', expression).group(1)
                        origen = f"{sch}.{itm}"
                    elif 'Item="' in expression:
                        origen = re.search(r'Item="([^"]+)"', expression).group(1)
            except Exception:
                pass

            lista_tablas.append(
                {
                    "Nombre_en_PowerBI": nombre_pbi,
                    "Fuente_Real_Redshift": origen,
                    "Tipo_Conexion": tipo,
                }
            )
        return lista_tablas

    try:
        ruta_objetivo, modo = encontrar_carpeta_tablas(carpeta_semantic_model)

        datos = []

        if not ruta_objetivo:
            error_msg = f"❌ ERROR CRÍTICO: No se encontraron definiciones de tablas en {carpeta_semantic_model}"
            logger.error(error_msg)
            return error_msg

        if modo == "TMDL":
            archivos = [f for f in os.listdir(ruta_objetivo) if f.endswith(".tmdl")]
            logger.info(f"Procesando {len(archivos)} archivos .tmdl")

            for archivo in archivos:
                path = os.path.join(ruta_objetivo, archivo)
                nombre_pbi = archivo.replace(".tmdl", "")

                if nombre_pbi.startswith("LocalDate") or nombre_pbi.startswith(
                    "DateTable"
                ):
                    continue

                try:
                    with open(path, encoding="utf-8") as f:
                        contenido = f.read()
                        fuente, tipo = extraer_fuente_tmdl(contenido)
                        datos.append(
                            {
                                "Nombre_en_PowerBI": nombre_pbi,
                                "Fuente_Real_Redshift": fuente,
                                "Tipo_Conexion": tipo,
                            }
                        )
                except Exception as e:
                    logger.warning(f"Error leyendo {archivo}: {e}")

        elif modo == "BIM":
            logger.info("Procesando archivo JSON...")
            with open(ruta_objetivo, encoding="utf-8") as f:
                data = json.load(f)
                datos = extraer_fuente_json(data)

        if datos:
            df = pd.DataFrame(datos)
            output = config.PROJECT_ROOT / "Mapa_Real_PBI_Redshift.xlsx"
            df.to_excel(output, index=False)
            logger.info(f"Radiografía completada. Archivo: {output.name}")
            return f"✅ EXCEL GENERADO: {output.name}\n{len(df)} tablas mapeadas."
        else:
            logger.warning("No se extrajeron datos")
            return "⚠️ No se extrajeron datos."

    except Exception as e:
        error_msg = f"❌ Error: {e}"
        logger.error(error_msg, exc_info=True)
        return error_msg


def _pares_comparacion(tableau: pd.Series, power_bi: pd.Series) -> list[tuple[int, int | None]]:
    def python() -> list[tuple[int, int | None]]:
        left = pd.DataFrame({"key": tableau, "left": range(len(tableau))})
        right = pd.DataFrame({"key": power_bi, "right": range(len(power_bi))})
        merged = pd.merge(left, right, on="key", how="left")
        return [
            (left_index, None if pd.isna(right_index) else int(right_index))
            for left_index, right_index in zip(merged["left"], merged["right"], strict=True)
        ]

    def native() -> list[tuple[int, int | None]]:
        result = engine.result_as(engine.execute("analisis_compare_models", {
            "tableau_keys": [None if pd.isna(name) else name for name in tableau],
            "power_bi_keys": [None if pd.isna(name) else name for name in power_bi],
        }), list)
        rows = []
        for pair in result:
            left, right = engine.result_as(pair, list)
            if (type(left) is not int or not 0 <= left < len(tableau)
                    or (right is not None and (type(right) is not int or not 0 <= right < len(power_bi)))):
                raise engine.RustCoreContractsEngineError("Invalid model comparison response.")
            rows.append((left, right))
        return rows

    return engine.dispatch("analisis_compare_models", python, native)


def _comparar_tablas(tableau: pd.DataFrame, pbi: pd.DataFrame) -> pd.DataFrame:
    left = tableau["Nombre_Tabla_Redshift"].astype(str).str.lower().str.strip()
    right = pbi["Nombre_Tabla_PBI"].astype(str).str.lower().str.strip()
    if set(tableau.columns) & {"Nombre_Tabla_PBI", "_merge", "_left_indicator", "_right_indicator"}:
        merged = pd.merge(
            tableau.assign(Key=left), pbi.assign(Key=right), on="Key", how="left", indicator=True,
        )
        merged["ESTADO"] = merged["_merge"].apply(lambda x: "✅ MIGRADA" if x == "both" else "⚠️ FALTA")
        return merged

    pairs = _pares_comparacion(left, right)
    merged = tableau.iloc[[left_index for left_index, _ in pairs]].reset_index(drop=True)
    merged["Nombre_Tabla_PBI"] = pbi["Nombre_Tabla_PBI"].reindex([r for _, r in pairs]).to_numpy()
    merged["ESTADO"] = ["✅ MIGRADA" if r is not None else "⚠️ FALTA" for _, r in pairs]
    return merged


def comparar_modelos(ruta_excel_tableau: str, carpeta_semantic_model: str) -> str:
    logger.info("Iniciando comparación Tableau vs Power BI...")

    try:
        if not os.path.exists(ruta_excel_tableau):
            error_msg = f"❌ No encuentro el Excel de Tableau en: {ruta_excel_tableau}"
            logger.error(error_msg)
            return error_msg

        df_tableau = pd.read_excel(ruta_excel_tableau)
        logger.info(f"Tableau: {len(df_tableau)} tablas detectadas")

        from smart_mapping import escanear_modelo_pbi

        modelo_pbi = escanear_modelo_pbi(carpeta_semantic_model)

        if not modelo_pbi:
            error_msg = "❌ No se encontraron tablas en la carpeta del Power BI."
            logger.error(error_msg)
            return error_msg

        tablas_pbi = []
        for tabla in modelo_pbi:
            tablas_pbi.append({"Nombre_Tabla_PBI": tabla})
        df_pbi = pd.DataFrame(tablas_pbi)

        logger.info(f"Power BI: {len(df_pbi)} tablas detectadas")

        if "Nombre_Tabla_Redshift" not in df_tableau.columns:
            error_msg = (
                "❌ El Excel de Tableau no tiene la columna 'Nombre_Tabla_Redshift'"
            )
            logger.error(error_msg)
            return error_msg

        df_merge = _comparar_tablas(df_tableau, df_pbi)

        cols_finales = ["ESTADO"]
        for col in [
            "Fuente_Datos_Tableau",
            "Nombre_Tabla_Redshift",
            "Nombre_Tabla_PBI",
            "Query_SQL_Completa",
        ]:
            if col in df_merge.columns:
                cols_finales.append(col)

        df_final = df_merge[cols_finales]

        output_file = config.PROJECT_ROOT / "Reporte_GAP_Tableau_vs_PBI.xlsx"
        df_final.to_excel(output_file, index=False)

        estado_counts = df_final["ESTADO"].value_counts()
        logger.info(f"Reporte generado: {output_file.name}")
        logger.info(
            f"Migradas: {estado_counts.get('✅ MIGRADA', 0)}, Faltantes: {estado_counts.get('⚠️ FALTA', 0)}"
        )

        return (
            f"✅ REPORTE GENERADO: {output_file.name}\n"
            f"Migradas: {estado_counts.get('✅ MIGRADA', 0)}\n"
            f"Faltantes: {estado_counts.get('⚠️ FALTA', 0)}"
        )

    except Exception as e:
        error_msg = f"❌ Error: {e}"
        logger.error(error_msg, exc_info=True)
        return error_msg


def extraer_hojas_tableau(ruta_archivo_tableau: str) -> list[dict[str, Any]]:
    logger.info(
        f"Extrayendo hojas/vistas detalladas de: {Path(ruta_archivo_tableau).name}"
    )

    try:
        tree = None

        if ruta_archivo_tableau.lower().endswith(".twbx"):
            with zipfile.ZipFile(ruta_archivo_tableau, "r") as z:
                archivos_twb = [f for f in z.namelist() if f.endswith(".twb")]
                if not archivos_twb:
                    logger.error("No hay .twb dentro del .twbx")
                    return []
                with z.open(archivos_twb[0]) as f:
                    tree = ET.parse(f)
        else:
            tree = ET.parse(ruta_archivo_tableau)

        root = tree.getroot()

        elementos_migrables = []

        mapa_datasources = {}
        for ds in root.findall(".//datasource"):
            internal_name = ds.get("name")
            caption = ds.get("caption") or internal_name
            if internal_name:
                mapa_datasources[internal_name] = caption

        mapa_worksheets = {}
        all_worksheets = root.findall(".//worksheet")
        for ws in all_worksheets:
            name = ws.get("name")
            if name:
                mapa_worksheets[name] = ws

        dashboards = root.findall(".//dashboard")

        worksheets_en_dashboards = set()

        for dashboard in dashboards:
            dash_name = dashboard.get("name") or "Dashboard Sin Nombre"

            zonas = dashboard.findall(".//zone")
            hojas_del_dashboard = []

            for zona in zonas:
                ws_name = zona.get("name")
                if ws_name and ws_name in mapa_worksheets:
                    if ws_name not in [
                        h["Nombre_Hoja"] for h in hojas_del_dashboard
                    ]:
                        info_ws = _extraer_info_worksheet(
                            mapa_worksheets[ws_name], mapa_datasources
                        )
                        if info_ws:
                            hojas_del_dashboard.append(info_ws)
                            worksheets_en_dashboards.add(ws_name)

            if hojas_del_dashboard:
                elementos_migrables.append(
                    {
                        "Tipo": "Dashboard",
                        "Nombre": dash_name,
                        "Hojas": hojas_del_dashboard,
                    }
                )

        for name, ws_xml in mapa_worksheets.items():
            if name not in worksheets_en_dashboards:
                if ws_xml.get("hidden") == "true":
                    continue
                if name.startswith(("tooltip", "Tooltip", "__", "TOOLTIP")):
                    continue

                info_ws = _extraer_info_worksheet(ws_xml, mapa_datasources)
                if info_ws:
                    elementos_migrables.append(
                        {
                            "Tipo": "Hoja",
                            "Nombre": name,
                            "Hojas": [
                                info_ws
                            ],
                        }
                    )

        logger.info(
            f"Encontrados {len(elementos_migrables)} elementos migrables (Dashboards + Hojas sueltas)"
        )
        return elementos_migrables

    except Exception as e:
        logger.error(f"Error extrayendo hojas: {e}", exc_info=True)
        return []


def _extraer_info_worksheet(
    worksheet, mapa_datasources: dict[str, str] = None
) -> dict | None:
    nombre = worksheet.get("name") or worksheet.get("caption") or "Sin nombre"

    tiene_contenido = (
        worksheet.find(".//mark") is not None
        or worksheet.find(".//visualization") is not None
    )
    if not tiene_contenido:
        return None

    mark_type = "unknown"

    graph_style = worksheet.find(".//style/graph")
    if graph_style is not None:
        mark_type = graph_style.get("type")
        logger.debug(f"Mark type from style/graph: {mark_type}")

    if mark_type == "unknown":
        style_rules = worksheet.findall(
            './/style/style-rule[@element="mark"]/format[@attr="mark-type"]'
        )
        if style_rules:
            mark_type = style_rules[0].get("value", "unknown")

    if mark_type in ["unknown", "automatic"]:
        pane_marks = worksheet.findall(".//panes/pane/mark")
        if pane_marks:
            val = pane_marks[0].get("class")
            if val and val != "automatic":
                mark_type = val.lower()

    campos_filas = []
    campos_columnas = []
    campos_medidas = []

    datasource_name = "Desconocido"
    ds_dep_principal = worksheet.find(".//datasource-dependencies")
    if ds_dep_principal is not None:
        internal_name = ds_dep_principal.get("datasource", "")
        if mapa_datasources and internal_name in mapa_datasources:
            datasource_name = mapa_datasources[internal_name]
        else:
            datasource_name = internal_name

    for dep in worksheet.findall(".//datasource-dependencies"):
        for col_ref in dep.findall(".//column"):
            col_name = col_ref.get("name", "")
            col_role = col_ref.get("role", "")
            col_type = col_ref.get("datatype", "")

            if not col_name:
                continue

            col_name_clean = col_name.replace("[", "").replace("]", "")

            is_measure = col_role == "measure" or col_type in ["real", "integer"]
            if col_type == "string":
                is_measure = False

            if is_measure:
                if col_name_clean not in campos_medidas:
                    campos_medidas.append(col_name_clean)
            else:
                if (
                    col_name_clean not in campos_filas
                    and col_name_clean not in campos_columnas
                ):
                    campos_filas.append(col_name_clean)

    rows_elem = worksheet.find(".//rows")
    cols_elem = worksheet.find(".//cols")

    has_rows_content = (
        rows_elem is not None and rows_elem.text and rows_elem.text.strip()
    )
    has_cols_content = (
        cols_elem is not None and cols_elem.text and cols_elem.text.strip()
    )

    logger.debug(
        f"Worksheet {nombre}: rows={has_rows_content}, cols={has_cols_content}"
    )

    campos_en_rows = []
    campos_en_cols = []

    def extraer_campos_de_shelf(shelf_text):
        campos = []
        if not shelf_text:
            return campos
        import re

        matches = re.findall(r"\[(?:[^\]]*)\]\.\[(?:none:)?([^:\]]+)", shelf_text)
        for m in matches:
            if m and not m.startswith("usr:"):
                campos.append(m)
        return campos

    if has_rows_content:
        campos_en_rows = extraer_campos_de_shelf(rows_elem.text)
        logger.debug(f"  campos_en_rows: {campos_en_rows}")

    if has_cols_content:
        campos_en_cols = extraer_campos_de_shelf(cols_elem.text)
        logger.debug(f"  campos_en_cols: {campos_en_cols}")

    if campos_en_rows or campos_en_cols:
        if campos_en_rows:
            campos_filas = campos_en_rows
        if campos_en_cols:
            campos_columnas = campos_en_cols

    mark_type_normalized = mark_type.lower()

    if mark_type_normalized in ["automatic", "auto", "unknown"]:
        if has_cols_content:
            mark_type_normalized = "text"
            logger.debug("  -> Tipo detectado: MATRIX (cols tiene contenido)")
        elif has_rows_content:
            mark_type_normalized = "text"
            logger.debug("  -> Tipo detectado: TEXT TABLE (solo rows)")
        elif campos_medidas:
            mark_type_normalized = "text"
        else:
            mark_type_normalized = "text"

    return {
        "Nombre_Hoja": nombre,
        "Tipo_Marca": mark_type,
        "Tipo_Visual": mark_type_normalized,
        "Fuente_Datos": datasource_name,
        "Campos_Filas": campos_filas,
        "Campos_Columnas": campos_columnas,
        "Campos_Medidas": campos_medidas,
        "Filtros": _extraer_filtros_hoja_static(worksheet),
    }


def _extraer_filtros_hoja_static(worksheet_xml) -> list[dict]:
    filtros = []
    try:
        for filter_elem in worksheet_xml.findall(".//filter"):
            field = filter_elem.get("column")
            class_type = filter_elem.get("class")
            if field:
                filtros.append(
                    {
                        "Campo": field.replace("[", "").replace("]", ""),
                        "Tipo": class_type,
                        "Valores": [],
                    }
                )
    except Exception:
        pass
    return filtros
