import json
import os
import shutil
import stat
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any

from . import tom_engine
from .migration_pipeline import reject_untranslated_tableau_security
from .report_json_generator import generate_legacy_report, remove_pbir_structure
from .visual_mapper import VisualMapper


class _PBIPRollbackError(RuntimeError):
    pass


class PBIPManager:
    def __init__(self, config):
        self.config = config
        from core.interfaces.migration_types import MigrationMode

        self.project_name = config.project_name
        self.output_dir = str(config.output_dir)

        self.use_pbir = config.mode == MigrationMode.PBIR

        self.pbip_folder = os.path.join(self.output_dir, f"{self.project_name}.pbip")
        self.report_folder = os.path.join(self.output_dir, f"{self.project_name}.Report")
        self.semantic_model_folder = os.path.join(
            self.output_dir, f"{self.project_name}.SemanticModel"
        )
        self.mapper = VisualMapper()
        self._tom_failed = False

    def _remove_readonly(self, func, path, excinfo):
        os.chmod(path, stat.S_IWRITE)
        func(path)

    def _force_delete(self, path):
        if os.path.exists(path):
            try:
                shutil.rmtree(path, onexc=self._remove_readonly)
            except Exception:
                time.sleep(1)
                try:
                    shutil.rmtree(path, onexc=self._remove_readonly)
                except Exception as e:
                    print(f"Advertencia: No se pudo borrar {path}. {e}")

    def create_structure(self, audit_results=None):
        source = Path(self.config.source_file)
        if source.suffix.lower() != ".twb" or source.stat().st_size:
            reject_untranslated_tableau_security(source)
        output_dir = Path(self.output_dir)
        created_output = False
        try:
            output_dir.mkdir(parents=True)
            created_output = True
        except FileExistsError:
            if not output_dir.is_dir():
                raise
        staging_dir = None
        try:
            staging_dir = tempfile.mkdtemp(
                prefix=f".{self.project_name}.staging-", dir=output_dir
            )
            self._execute_creation(audit_results, target_dir=staging_dir)
            self._publish_staged_structure(staging_dir)
        except _PBIPRollbackError:
            raise
        except Exception:
            if self.config.cleanup_on_failure:
                if staging_dir is not None:
                    self._force_delete(staging_dir)
                if created_output:
                    try:
                        output_dir.rmdir()
                    except OSError:
                        pass
            raise
        self._force_delete(staging_dir)

    def _publish_staged_structure(self, staging_dir: str) -> None:
        backup_dir = os.path.join(staging_dir, "__backup")
        os.makedirs(backup_dir, exist_ok=True)
        entries = [
            (
                os.path.join(staging_dir, f"{self.project_name}.Report"),
                self.report_folder,
                "report",
            ),
            (
                os.path.join(staging_dir, f"{self.project_name}.SemanticModel"),
                self.semantic_model_folder,
                "semantic_model",
            ),
            (
                os.path.join(staging_dir, f"{self.project_name}.pbip"),
                self.pbip_folder,
                "pbip",
            ),
            (
                os.path.join(staging_dir, ".pbixproj.json"),
                os.path.join(self.output_dir, ".pbixproj.json"),
                "pbixproj",
            ),
        ]
        backups: list[tuple[str, str]] = []
        published: list[tuple[str, str]] = []
        try:
            for staged_path, final_path, backup_name in entries:
                if os.path.lexists(final_path):
                    backup_path = os.path.join(backup_dir, backup_name)
                    os.replace(final_path, backup_path)
                    backups.append((final_path, backup_path))
                os.replace(staged_path, final_path)
                published.append((staged_path, final_path))
        except Exception as publish_error:
            errors: list[str] = []
            for staged_path, final_path in reversed(published):
                try:
                    os.replace(final_path, staged_path)
                except Exception as exc:
                    errors.append(f"Could not withdraw {final_path}: {exc}")
            for final_path, backup_path in reversed(backups):
                try:
                    if os.path.lexists(final_path):
                        raise FileExistsError(final_path)
                    os.replace(backup_path, final_path)
                except Exception as exc:
                    errors.append(f"Could not restore {final_path}: {exc}")
            if errors:
                raise _PBIPRollbackError(
                    f"PBIP rollback failed. Retained backups at {backup_dir}. {'; '.join(errors)}"
                ) from publish_error
            raise

    def _execute_creation(self, audit_results, target_dir=None):
        base_dir = target_dir or self.output_dir
        pbip_folder = os.path.join(base_dir, f"{self.project_name}.pbip")
        report_folder = os.path.join(base_dir, f"{self.project_name}.Report")
        semantic_model_folder = os.path.join(
            base_dir, f"{self.project_name}.SemanticModel"
        )

        self._force_delete(report_folder)
        self._force_delete(semantic_model_folder)

        if os.path.exists(pbip_folder):
            for attempt in range(3):
                try:
                    os.chmod(pbip_folder, stat.S_IWRITE)
                    os.remove(pbip_folder)
                    break
                except Exception as e:
                    if attempt == 2:
                        raise RuntimeError(f"No se pudo eliminar {pbip_folder}: {e}")
                    time.sleep(0.5)

        os.makedirs(report_folder, exist_ok=True)
        os.makedirs(semantic_model_folder, exist_ok=True)

        pbip_content = {
            "$schema": "https://developer.microsoft.com/json-schemas/fabric/pbip/pbipProperties/1.0.0/schema.json",
            "version": "1.0",
            "artifacts": [{"report": {"path": f"{self.project_name}.Report"}}],
            "settings": {"enableAutoRecovery": True},
        }
        with open(pbip_folder, "w", encoding="utf-8") as f:
            json.dump(pbip_content, f, indent=4)

        with open(pbip_folder, encoding="utf-8") as f:
            content = f.read()
            if not content or content[0] != "{" or "\x00" in content:
                raise RuntimeError(
                    f"Archivo .pbip corrupto después de escritura: {pbip_folder}"
                )

        with open(os.path.join(report_folder, "definition.pbir"), "w", encoding="utf-8") as f:
            json.dump(
                {
                    "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/report/definitionProperties/2.0.0/schema.json",
                    "version": "4.0",
                    "datasetReference": {
                        "byPath": {"path": f"../{self.project_name}.SemanticModel"}
                    },
                },
                f,
                indent=4,
            )

        with open(
            os.path.join(semantic_model_folder, "definition.pbism"), "w", encoding="utf-8"
        ) as f:
            json.dump(
                {
                    "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/semanticModel/definitionProperties/1.0.0/schema.json",
                    "version": "4.2",
                    "settings": {},
                },
                f,
                indent=4,
            )

        import uuid

        logical_id = str(uuid.uuid4())

        with open(os.path.join(report_folder, ".platform"), "w", encoding="utf-8") as f:
            json.dump(
                {
                    "$schema": "https://developer.microsoft.com/json-schemas/fabric/gitIntegration/platformProperties/2.0.0/schema.json",
                    "metadata": {"type": "Report", "displayName": self.project_name},
                    "config": {"version": "2.0", "logicalId": logical_id},
                },
                f,
                indent=2,
            )

        with open(
            os.path.join(semantic_model_folder, ".platform"), "w", encoding="utf-8"
        ) as f:
            json.dump(
                {
                    "$schema": "https://developer.microsoft.com/json-schemas/fabric/gitIntegration/platformProperties/2.0.0/schema.json",
                    "metadata": {"type": "SemanticModel", "displayName": self.project_name},
                    "config": {"version": "2.0", "logicalId": str(uuid.uuid4())},
                },
                f,
                indent=2,
            )

        pbixproj_path = os.path.join(base_dir, ".pbixproj.json")
        with open(pbixproj_path, "w", encoding="utf-8") as f:
            json.dump(
                {"version": "1.0.0", "settings": {"model": {"serializationMode": "Default"}}},
                f,
                indent=2,
            )

        tables = []
        if audit_results:
            for ds in audit_results.datasources:
                t_name = ds.caption.replace("[", "").replace("]", "").replace(".", " ").strip()
                if "Parameters" in t_name:
                    continue

                columns = []
                for col in ds.columns:
                    if col.is_used and not col.is_calculated:
                        c_name = col.local_name.replace("[", "").replace("]", "").strip()
                        tp = "string"
                        if col.data_type in ["integer", "real", "i4", "i2", "r8"]:
                            tp = "int64"
                        elif col.data_type in ["date", "datetime"]:
                            tp = "dateTime"
                        elif col.data_type in ["boolean", "bool"]:
                            tp = "boolean"

                        columns.append({"name": c_name, "dataType": tp, "sourceColumn": col.name})

                if columns:
                    from core.tom_engine import generate_m_expression

                    schema = ds.schema or "public"
                    table_nm = ds.table or t_name

                    m_code = generate_m_expression(
                        connection_class=ds.connection_class or "genérico",
                        server=getattr(ds, "server", "SERVER_PLACEHOLDER"),
                        db=getattr(ds, "database", "DB_PLACEHOLDER"),
                        schema=schema,
                        table=table_nm,
                        custom_sql=ds.custom_sql,
                    )

                    tables.append(
                        {
                            "name": t_name,
                            "columns": columns,
                            "partitions": [
                                {
                                    "name": "Partición Importada",
                                    "mode": "import",
                                    "source": {"type": "m", "expression": m_code},
                                }
                            ],
                        }
                    )

        pass

    def generate_semantic_model_with_tom(self, tableau_xml_path, dll_path):
        from core.interfaces.migration_types import MigrationMode

        is_legacy = self.config.mode == MigrationMode.PBIRS

        self._tom_failed = True
        count = tom_engine.ejecutar_migracion_tom(
            tableau_xml_path,
            self.semantic_model_folder,
            dll_path,
            legacy_mode=is_legacy,
        )
        if count <= 0:
            raise RuntimeError("El modelo semántico no generó ninguna tabla.")
        self._tom_failed = False
        return count

    @staticmethod
    def filter_migration_items(
        items: list[dict[str, Any]], page_names: list[str] | None
    ) -> list[dict[str, Any]]:
        if not page_names:
            return items
        requested = {name.casefold().strip() for name in page_names}
        return [
            item
            for item in items
            if str(item.get("Nombre") or item.get("Nombre_Hoja") or "").casefold().strip()
            in requested
        ]

    def generate_report_visuals(
        self,
        tableau_xml_path: str,
        worksheets_data: list[dict[str, Any]] | None = None,
        page_names: list[str] | None = None,
    ) -> None:
        if self._tom_failed:
            raise RuntimeError("El modelo semántico quedó incompleto; no se generó el reporte.")
        if not self.use_pbir:
            generate_legacy_report(
                report_folder=self.report_folder,
                tableau_xml_path=tableau_xml_path,
                semantic_model_name=f"{self.project_name}.SemanticModel",
                project_name=self.project_name,
            )
            remove_pbir_structure(self.report_folder)
            return

        from core import pbir_logic

        if worksheets_data is None:
            worksheets_data = self._extract_worksheets_data(tableau_xml_path)
        worksheets_data = self.filter_migration_items(worksheets_data, page_names)

        if worksheets_data:
            pbir_logic.crear_paginas_desde_tableau(
                carpeta_report=self.report_folder,
                hojas_tableau=worksheets_data,
                carpeta_semantic_model=self.semantic_model_folder,
                ruta_tableau=tableau_xml_path,
            )
        else:
            self._create_basic_pbir_structure(tableau_xml_path)

    def _extract_worksheets_data(self, tableau_xml_path):
        try:
            from core.tableau_parser import TableauReader

            reader = TableauReader(tableau_xml_path)
            return reader.get_detailed_worksheets()
        except Exception:
            return self._extract_worksheets_data_legacy(tableau_xml_path)

    def _extract_worksheets_data_legacy(self, tableau_xml_path):
        try:
            tree = ET.parse(tableau_xml_path)
            root = tree.getroot()
        except Exception:
            return []

        worksheets_data = []
        worksheets = root.findall(".//worksheet")

        for ws in worksheets:
            ws_name = ws.get("name", "Sin nombre")

            mark_elem = ws.find(".//mark")
            tipo_visual = mark_elem.get("class", "text") if mark_elem is not None else "text"

            campos_filas = []
            campos_columnas = []
            campos_medidas = []

            rows_elem = ws.find(".//rows")
            cols_elem = ws.find(".//cols")

            if rows_elem is not None and rows_elem.text:
                for field_ref in rows_elem.text.split("]"):
                    if "[" in field_ref:
                        clean = field_ref.split("[")[-1].strip()
                        if clean:
                            campos_filas.append(clean)

            if cols_elem is not None and cols_elem.text:
                for field_ref in cols_elem.text.split("]"):
                    if "[" in field_ref:
                        clean = field_ref.split("[")[-1].strip()
                        if clean:
                            campos_columnas.append(clean)

            for pane in ws.findall(".//pane"):
                for enc in pane.findall(".//encodings/*"):
                    field_name = enc.get("column")
                    if field_name:
                        clean = field_name.replace("[", "").replace("]", "")
                        if enc.tag in ("size", "color", "text"):
                            campos_medidas.append(clean)
                        elif enc.tag == "row-header":
                            campos_filas.append(clean)

            if not campos_filas and not campos_columnas and not campos_medidas:
                for col in ws.findall(".//datasource-dependencies//column"):
                    role = col.get("role", "")
                    raw_name = col.get("name", "")
                    clean_name = raw_name.replace("[", "").replace("]", "")
                    if role == "measure":
                        campos_medidas.append(clean_name)
                    else:
                        campos_filas.append(clean_name)

            campos_filas = list(dict.fromkeys(campos_filas))
            campos_columnas = list(dict.fromkeys(campos_columnas))
            campos_medidas = list(dict.fromkeys(campos_medidas))

            ds_dep = ws.find(".//datasource-dependencies")
            fuente_datos = ds_dep.get("datasource", "") if ds_dep is not None else ""

            worksheets_data.append(
                {
                    "Nombre": ws_name,
                    "Nombre_Hoja": ws_name,
                    "Tipo_Visual": tipo_visual,
                    "Tipo_Marca": tipo_visual,
                    "Campos_Filas": campos_filas,
                    "Campos_Columnas": campos_columnas,
                    "Campos_Medidas": campos_medidas,
                    "Fuente_Datos": fuente_datos,
                }
            )

        return worksheets_data

    def _create_basic_pbir_structure(self, tableau_xml_path):
        try:
            tree = ET.parse(tableau_xml_path)
            reader = tree.getroot()
        except Exception:
            return

        first_ds = reader.find(".//datasource")
        ds_name = "Data"
        if first_ds is not None:
            raw = first_ds.get("caption", first_ds.get("name"))
            if raw:
                ds_name = raw.replace("[", "").replace("]", "").replace(".", "").strip()

        worksheets = reader.findall(".//worksheet")

        pages_dir = os.path.join(self.report_folder, "definition", "pages")
        os.makedirs(pages_dir, exist_ok=True)

        for i, ws in enumerate(worksheets):
            ws_name = ws.get("name", f"Page {i}")
            safe_name = "".join([c for c in ws_name if c.isalnum()]) or f"Page{i}"

            page_dir = os.path.join(pages_dir, safe_name)
            os.makedirs(page_dir, exist_ok=True)

            with open(os.path.join(page_dir, "page.json"), "w", encoding="utf-8") as f:
                json.dump(
                    {
                        "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/page/2.0.0/schema.json",
                        "name": safe_name,
                        "displayName": ws_name,
                        "displayOption": "ActualSize",
                        "height": 1000,
                        "width": 1300,
                    },
                    f,
                    indent=4,
                )

            visuals_dir = os.path.join(page_dir, "visuals")
            os.makedirs(visuals_dir, exist_ok=True)

            vis_config = self.mapper.map_worksheet(ws, ds_name)
            vis_folder = os.path.join(visuals_dir, vis_config["name"])
            os.makedirs(vis_folder, exist_ok=True)

            with open(os.path.join(vis_folder, "visual.json"), "w", encoding="utf-8") as f:
                json.dump(vis_config, f, indent=4)
