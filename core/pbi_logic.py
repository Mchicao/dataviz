
import logging
import os
import re
import shutil
import stat
import uuid
from datetime import datetime
from pathlib import Path

import pandas as pd

from core import analisis_logic, pbir_logic, rust_core_pbi_analyzers, tmdl_generator
from core import config_manager as config
from core.validation.validate_pbip_output import validar_proyecto


def remove_readonly(func, path, excinfo):
    os.chmod(path, stat.S_IWRITE)
    func(path)

logger = logging.getLogger(__name__)


def copiar_proyecto_pbip(
    ruta_archivo_pbip: str, carpeta_salida: str
) -> tuple[str | None, str | None]:
    try:
        dir_origen = os.path.dirname(ruta_archivo_pbip)
        nombre_pbip = os.path.basename(ruta_archivo_pbip)
        nombre_proyecto = os.path.splitext(nombre_pbip)[0]

        folder_semantic = f"{nombre_proyecto}.SemanticModel"
        folder_report = f"{nombre_proyecto}.Report"

        timestamp = datetime.now().strftime(config.FORMATO_TIMESTAMP_BACKUP)
        nombre_nueva_carpeta = f"{nombre_proyecto}_MIGRADO_{timestamp}"
        ruta_destino_raiz = os.path.join(carpeta_salida, nombre_nueva_carpeta)

        if os.path.exists(ruta_destino_raiz):
            logger.warning(
                f"La carpeta destino ya existe, eliminando: {ruta_destino_raiz}"
            )
            shutil.rmtree(ruta_destino_raiz)
        os.makedirs(ruta_destino_raiz)

        logger.info(f"Creando copia limpia en: {Path(ruta_destino_raiz).name}")

        shutil.copy2(ruta_archivo_pbip, os.path.join(ruta_destino_raiz, nombre_pbip))
        logger.debug("Archivo .pbip copiado")

        src_sem = os.path.join(dir_origen, folder_semantic)
        if os.path.exists(src_sem):
            shutil.copytree(src_sem, os.path.join(ruta_destino_raiz, folder_semantic))
            logger.debug("Carpeta SemanticModel copiada")
        else:
            error_msg = f"No encontré la carpeta del modelo: {folder_semantic}"
            logger.error(error_msg)
            return None, error_msg

        src_rep = os.path.join(dir_origen, folder_report)
        if os.path.exists(src_rep):
            shutil.copytree(src_rep, os.path.join(ruta_destino_raiz, folder_report))
            logger.debug("Carpeta Report copiada")

        src_git = os.path.join(dir_origen, ".gitignore")
        if os.path.exists(src_git):
            shutil.copy2(src_git, os.path.join(ruta_destino_raiz, ".gitignore"))
            logger.debug(".gitignore copiado")

        logger.info("Copia del proyecto completada exitosamente")
        return ruta_destino_raiz, None

    except Exception as e:
        error_msg = f"Error copiando proyecto: {str(e)}"
        logger.error(error_msg, exc_info=True)
        return None, error_msg


def limpiar_dax_ia(dax_raw: str, nombre_medida: str) -> str:
    return rust_core_pbi_analyzers.dispatch(
        "pbi_logic_clean_dax", lambda: _limpiar_dax_ia_python(dax_raw, nombre_medida),
        lambda: rust_core_pbi_analyzers.result_as(rust_core_pbi_analyzers.execute(
            "pbi_logic_clean_dax", {"dax": str(dax_raw), "name": nombre_medida}
        ), str),
    )


def _limpiar_dax_ia_python(dax_raw: str, nombre_medida: str) -> str:
    dax = str(dax_raw).strip()

    dax = dax.replace("```dax", "").replace("```", "").strip()

    pattern_asignacion = re.compile(
        r"^['\"]?" + re.escape(nombre_medida) + r"['\"]?\s*=\s*", re.IGNORECASE
    )
    dax = pattern_asignacion.sub("", dax)

    return dax


def inyectar_en_pbi(
    ruta_archivo_pbip: str,
    carpeta_salida_copias: str,
    ruta_excel_manual: str = "",
    ruta_tableau_original: str = "",
) -> str:
    logger.info(f"Iniciando migración SEGURA desde: {Path(ruta_archivo_pbip).name}")

    if ruta_excel_manual and os.path.exists(ruta_excel_manual):
        ruta_excel = ruta_excel_manual
    else:
        ruta_excel = str(config.RUTA_EXCEL_AUDITORIA)

    if not os.path.exists(ruta_excel):
        return f"❌ Falta Excel: {ruta_excel}"

    if not os.path.exists(ruta_archivo_pbip):
        return "❌ Archivo PBIP no existe."

    path_trabajo, error = copiar_proyecto_pbip(ruta_archivo_pbip, carpeta_salida_copias)
    if error:
        return f"❌ Error al copiar: {error}"

    target_semantico = None
    for item in os.listdir(path_trabajo):
        if item.endswith(".SemanticModel"):
            target_semantico = os.path.join(path_trabajo, item)
            break

    if not target_semantico:
        return "❌ Error crítico: La copia no tiene .SemanticModel"

    target_tables = os.path.join(target_semantico, "definition", "tables")
    os.makedirs(target_tables, exist_ok=True)

    mapa_tabla_redshift_a_tmdl = {}

    for tmdl_file in os.listdir(target_tables):
        if tmdl_file.endswith(".tmdl"):
            tmdl_path = os.path.join(target_tables, tmdl_file)
            with open(tmdl_path, encoding="utf-8") as f:
                first_line = f.readline()
                if first_line.startswith("table "):
                    nombre_tabla = (
                        first_line.replace("table ", "").strip().strip("'").strip('"')
                    )
                    f.seek(0)
                    contenido = f.read()
                    import re

                    match = re.search(
                        r"FROM\s+(?:public\.)?(\w+)", contenido, re.IGNORECASE
                    )
                    if match:
                        tabla_redshift = match.group(1).lower()
                        mapa_tabla_redshift_a_tmdl[tabla_redshift] = nombre_tabla
                        logger.debug(f"Mapeado: {tabla_redshift} -> {nombre_tabla}")

    if ruta_tableau_original and os.path.exists(ruta_tableau_original):
        try:
            logger.info("Sincronizando orígenes de datos Tableau -> PBI...")
            conexiones = analisis_logic.obtener_conexiones_tableau(
                ruta_tableau_original
            )

            tablas_existentes = {
                f.replace(".tmdl", "")
                for f in os.listdir(target_tables)
                if f.endswith(".tmdl")
            }

            nuevas_tablas = []
            for conn in conexiones:
                nombre_pbi = conn.get("Nombre_Tabla_Redshift") or conn.get(
                    "Fuente_Datos_Tableau"
                )
                if not nombre_pbi:
                    continue

                nombre_pbi = (
                    nombre_pbi.replace("[", "").replace("]", "").replace(".", "_")
                )

                if len(nombre_pbi) > 80:
                    import hashlib

                    hash_suffix = hashlib.md5(nombre_pbi.encode()).hexdigest()[:6]
                    nombre_pbi = f"{nombre_pbi[:70]}_{hash_suffix}"

                if (
                    nombre_pbi not in tablas_existentes
                    and nombre_pbi != config.NOMBRE_TABLA_MEDIDAS
                ):
                    logger.info(
                        f"Creando definición TMDL para nueva tabla: {nombre_pbi}"
                    )
                    columnas = []

                    tmdl_content = tmdl_generator.crear_tabla_tmdl(
                        nombre_pbi, columnas, conn
                    )
                    with open(
                        os.path.join(target_tables, f"{nombre_pbi}.tmdl"),
                        "w",
                        encoding="utf-8",
                    ) as f:
                        f.write(tmdl_content)

                    nuevas_tablas.append(nombre_pbi)
                    tablas_existentes.add(nombre_pbi)

            if nuevas_tablas:
                ruta_model_tmdl = os.path.join(
                    target_semantico, "definition", "model.tmdl"
                )
                if os.path.exists(ruta_model_tmdl):
                    with open(ruta_model_tmdl, encoding="utf-8") as f:
                        lineas_model = f.readlines()

                    indice_insercion = len(lineas_model)
                    for i, linea in enumerate(lineas_model):
                        if "ref cultureInfo" in linea or "ref role" in linea:
                            indice_insercion = i
                            break

                    for nt in nuevas_tablas:
                        nt_ref = f"'{nt}'" if " " in nt else nt
                        lineas_model.insert(indice_insercion, f"ref table {nt_ref}\n")
                        indice_insercion += 1

                    with open(ruta_model_tmdl, "w", encoding="utf-8") as f:
                        f.writelines(lineas_model)
                    logger.info(
                        f"model.tmdl actualizado con {len(nuevas_tablas)} tablas."
                    )

        except Exception as e:
            logger.error(f"Error sincronizando orígenes de datos: {e}", exc_info=True)

    mapa_ds_pbi = {}

    lista_conexiones_debug = []
    if ruta_tableau_original and os.path.exists(ruta_tableau_original):
        lista_conexiones_debug = analisis_logic.obtener_conexiones_tableau(
            ruta_tableau_original
        )

    for conn in lista_conexiones_debug:
        ds_tableau = conn.get("Fuente_Datos_Tableau")
        nombre_pbi = conn.get("Nombre_Tabla_Redshift") or ds_tableau
        if nombre_pbi:
            nombre_pbi_clean = (
                nombre_pbi.replace("[", "").replace("]", "").replace(".", "_")
            )
            if len(nombre_pbi_clean) > 80:
                import hashlib

                hash_suffix = hashlib.md5(nombre_pbi_clean.encode()).hexdigest()[:6]
                nombre_pbi_clean = f"{nombre_pbi_clean[:70]}_{hash_suffix}"

            mapa_ds_pbi[ds_tableau] = nombre_pbi_clean

    try:
        df = pd.read_excel(ruta_excel)
        df = df.drop_duplicates(subset=["Nombre_Campo"], keep="first")
        logger.info(f"Excel cargado: {len(df)} fórmulas únicas")
    except Exception as e:
        return f"❌ Error leyendo Excel: {e}"

    medidas_por_tabla = {}
    nombre_tabla_fallback = config.NOMBRE_TABLA_MEDIDAS
    medidas_por_tabla[nombre_tabla_fallback] = []

    count = 0
    nombres_usados = set()

    for index, row in df.iterrows():
        if pd.isna(row["Formula_Tableau"]):
            continue

        nombre_original = str(row["Nombre_Campo"]).strip()
        nombre_seguro = f"{config.PREFIJO_MEDIDA_MIGRADA} {nombre_original}"
        if nombre_seguro.lower() in nombres_usados:
            nombre_seguro = f"{nombre_seguro}_{count}"
        nombres_usados.add(nombre_seguro.lower())

        nombre_tmdl = nombre_seguro.replace("'", "''")
        dax_ia = (
            str(row["DAX_IA"])
            if ("DAX_IA" in df.columns and pd.notna(row["DAX_IA"]))
            else ""
        )
        dax_clean = limpiar_dax_ia(dax_ia, nombre_original)

        formula_final = "BLANK()"
        if dax_clean and "ERROR" not in dax_clean.upper():
            formula_final = dax_clean

        bloque_dax = tmdl_generator.generar_medida_tmdl(
            nombre=nombre_tmdl,
            formula=formula_final,
            original_name=nombre_original,
            original_formula=str(row["Formula_Tableau"]),
        )

        fuente_tableau = row.get("Fuente_Datos")
        tabla_destino = nombre_tabla_fallback

        if fuente_tableau and fuente_tableau in mapa_ds_pbi:
            posible_destino = mapa_ds_pbi[fuente_tableau]
            if os.path.exists(os.path.join(target_tables, f"{posible_destino}.tmdl")):
                tabla_destino = posible_destino

        if tabla_destino not in medidas_por_tabla:
            medidas_por_tabla[tabla_destino] = []

        medidas_por_tabla[tabla_destino].append(bloque_dax)
        count += 1

    try:
        for tabla_dest, bloques in medidas_por_tabla.items():
            if not bloques:
                continue

            file_path = os.path.join(target_tables, f"{tabla_dest}.tmdl")

            if tabla_dest == nombre_tabla_fallback and not os.path.exists(file_path):
                content_fallback = (
                    f"table '{nombre_tabla_fallback}'\n"
                    f"\tlineageTag: {str(uuid.uuid4())}\n"
                    f"\tpartition '{nombre_tabla_fallback}' = m\n"
                    f"\t\tmode: import\n"
                    f"\t\tsource =\n"
                    f"\t\t\tlet\n"
                    f'\t\t\t\tSource = Table.FromRows({{}},{{"Col"}})\n'
                    f"\t\t\tin\n"
                    f"\t\t\t\tSource\n\n"
                )
                with open(file_path, "w", encoding="utf-8") as f:
                    f.write(
                        content_fallback
                        + "".join(bloques)
                        + "\n\tannotation PBI_ResultType = Table"
                    )
                logger.info(
                    f"Creada tabla fallback {tabla_dest} con {len(bloques)} medidas."
                )

            elif os.path.exists(file_path):
                with open(file_path, "r+", encoding="utf-8") as f:
                    f.seek(0, 2)
                    f.write("\n" + "".join(bloques))
                logger.info(f"Inyectadas {len(bloques)} medidas en {tabla_dest}.")

    except Exception as e:
        return f"❌ Error escribiendo TMDL distribuido: {e}"

    schema_final = "ciclo_ingresos_prd"
    if ruta_tableau_original and os.path.exists(ruta_tableau_original):
        try:
            conexiones_temp = analisis_logic.obtener_conexiones_tableau(
                ruta_tableau_original
            )
            for conn in conexiones_temp:
                schema_extraido = conn.get("Schema", "")
                if schema_extraido and schema_extraido != "public":
                    schema_final = schema_extraido
                    break
        except Exception:
            pass

    logger.info(f"Corrigiendo schema global 'public' -> '{schema_final}'...")
    archivos_corregidos = 0
    for tmdl_file in os.listdir(target_tables):
        if tmdl_file.endswith(".tmdl"):
            tmdl_path = os.path.join(target_tables, tmdl_file)
            with open(tmdl_path, encoding="utf-8") as f:
                contenido = f.read()

            if "public." in contenido.lower():
                contenido_nuevo = re.sub(
                    r"FROM\s+public\.",
                    f"FROM {schema_final}.",
                    contenido,
                    flags=re.IGNORECASE,
                )
                with open(tmdl_path, "w", encoding="utf-8") as f:
                    f.write(contenido_nuevo)
                archivos_corregidos += 1

    if archivos_corregidos:
        logger.info(
            f"Schema corregido en {archivos_corregidos} archivos TMDL (incluyendo tablas nuevas)"
        )

    if ruta_tableau_original and os.path.exists(ruta_tableau_original):
        try:
            target_report = None
            for item in os.listdir(path_trabajo):
                if item.endswith(".Report"):
                    target_report = os.path.join(path_trabajo, item)
                    break

            if target_report:
                carpeta_pages = os.path.join(target_report, "definition", "pages")
                if os.path.exists(carpeta_pages):
                    logger.info(
                        f"Limpiando páginas preexistentes en {carpeta_pages}..."
                    )

                    try:
                        print(f"INTENTANDO BORRAR: {carpeta_pages}")
                        shutil.rmtree(carpeta_pages, onerror=remove_readonly)
                        os.makedirs(carpeta_pages)
                        logger.info("Carpeta 'pages' recreada vacía.")
                        print("CARPETA PAGES BORRADA Y RECREADA ELIMINANDO REMANENTES.")
                    except Exception as e:
                        logger.warning(f"No se pudo limpiar carpeta pages: {e}")
                        print(f"ERROR BORRANDO CARPETA PAGES: {e}")

                hojas_tableau = analisis_logic.extraer_hojas_tableau(
                    ruta_tableau_original
                )
                if hojas_tableau:
                    pbir_logic.crear_paginas_desde_tableau(
                        target_report,
                        hojas_tableau,
                        ruta_tableau=ruta_tableau_original,
                        carpeta_semantic_model=target_semantico,
                        mapa_tablas_tmdl=mapa_tabla_redshift_a_tmdl,
                    )
        except Exception as e:
            logger.error(f"Error creando páginas PBIR: {e}")

    logger.info("Iniciando validación final de hojas esperadas...")
    from core.validation.expected_sheets import HOJAS_ESPERADAS

    resultado_val = validar_proyecto(path_trabajo, expected_pages=HOJAS_ESPERADAS)

    if not resultado_val["exito"]:
        faltantes = resultado_val["faltantes"]
        logger.error(f"[ERROR] MIGRACION INCOMPLETA: Faltan {len(faltantes)} hojas.")

        logger.debug(f"Hojas creadas detectadas: {resultado_val['debug_creadas']}")
        logger.debug(f"Hojas faltantes: {faltantes}")

        logger.info(f"Borrando carpeta fallida: {path_trabajo}")
        try:
            shutil.rmtree(path_trabajo)
        except Exception as e:
            logger.warning(f"No se pudo borrar carpeta fallida: {e}")

        msg_error = (
            f"[FAIL] Falla: Migracion incompleta. Faltan {len(faltantes)} hojas:\n"
        )
        msg_error += "\n".join(f"  - {h}" for h in faltantes[:15])
        if len(faltantes) > 15:
            msg_error += f"\n  ... y {len(faltantes) - 15} hojas mas."

        return msg_error

    success_msg = (
        f"--- PROCESO TERMINADO (MODO SEGURO) ---\n"
        f"Carpeta: {Path(path_trabajo).name}\n"
        f"Medidas creadas: {count}\n"
        f"Páginas PBIR creadas: {resultado_val['total_creadas']}"
    )

    return success_msg
