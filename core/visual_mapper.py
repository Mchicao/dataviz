
import logging
import uuid

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox

logger = logging.getLogger(__name__)

MAPEO_TIPOS_VISUALES = {
    "bar": "clusteredColumnChart",
    "line": "lineChart",
    "circle": "scatterChart",
    "square": "scatterChart",
    "area": "areaChart",
    "text": "tableEx",
    "map": "map",
    "pie": "pieChart",
    "polygon": "shapeMap",
    "gantt": "table",
    "box": "clusteredColumnChart",
    "shape": "card",
    "automatic": "columnChart",
    "crosstab": "pivotTable",
    "heatmap": "pivotTable",
}


def _mapear_tipo_visual_python(tipo_tableau: str) -> str:
    tipo_lower = tipo_tableau.lower() if tipo_tableau else "desconocido"
    return MAPEO_TIPOS_VISUALES.get(tipo_lower, "columnChart")


def _mapear_tipo_visual_rust(tipo_tableau: str) -> str:
    result = toolbox.execute("visual_mapper_map_type", {"tipo": tipo_tableau or None})
    return toolbox.require(result, str, "visual type")


def mapear_tipo_visual_tableau_a_pbi(tipo_tableau: str) -> str:
    return toolbox.dispatch(
        "visual_mapper_map_type",
        lambda: _mapear_tipo_visual_python(tipo_tableau),
        lambda: _mapear_tipo_visual_rust(tipo_tableau),
    )


def _generar_visual_rust(
    tipo_pbi: str,
    campos_filas: list[str],
    campos_columnas: list[str],
    campos_medidas: list[str],
    campos_color: list[str] | None = None,
) -> dict:
    result = toolbox.execute(
        "visual_mapper_generate_basic",
        {
            "tipo_pbi": tipo_pbi,
            "campos_filas": campos_filas,
            "campos_columnas": campos_columnas,
            "campos_medidas": campos_medidas,
            "campos_color": campos_color or None,
        },
    )
    return toolbox.require(result, dict, "visual")


def generar_visual_pbi_basico(
    tipo_pbi: str,
    campos_filas: list[str],
    campos_columnas: list[str],
    campos_medidas: list[str],
    campos_color: list[str] | None = None,
) -> dict:
    return toolbox.dispatch(
        "visual_mapper_generate_basic",
        lambda: _generar_visual_python(
            tipo_pbi, campos_filas, campos_columnas, campos_medidas, campos_color
        ),
        lambda: _generar_visual_rust(
            tipo_pbi, campos_filas, campos_columnas, campos_medidas, campos_color
        ),
    )


def _generar_visual_python(
    tipo_pbi: str,
    campos_filas: list[str],
    campos_columnas: list[str],
    campos_medidas: list[str],
    campos_color: list[str] | None = None,
) -> dict:
    campos_color = campos_color or []

    visual = {
        "visualType": tipo_pbi,
        "config": {},
        "layout": {"x": 0, "y": 0, "z": 0, "width": 600, "height": 400},
    }

    if tipo_pbi == "columnChart":
        visual["config"] = {
            "dataRoles": {
                "Category": campos_filas[:1] if campos_filas else [],
                "Y": campos_medidas[:1] if campos_medidas else [],
            },
            "dataViewMappings": [
                {
                    "categorical": {
                        "categories": {"for": {"in": "Category"}},
                        "values": {"for": {"in": "Y"}},
                    }
                }
            ],
        }

    elif tipo_pbi == "lineChart":
        visual["config"] = {
            "dataRoles": {
                "Category": campos_filas[:1] if campos_filas else [],
                "Y": campos_medidas[:1] if campos_medidas else [],
            },
            "dataViewMappings": [
                {
                    "categorical": {
                        "categories": {"for": {"in": "Category"}},
                        "values": {"for": {"in": "Y"}},
                    }
                }
            ],
        }

    elif tipo_pbi == "scatterChart":
        visual["config"] = {
            "dataRoles": {
                "X": campos_filas[:1] if campos_filas else [],
                "Y": campos_columnas[:1] if campos_columnas else [],
                "Size": campos_medidas[:1] if campos_medidas else [],
            }
        }

    elif tipo_pbi in ("tableEx", "table"):
        visual["config"] = {
            "dataRoles": {"Values": campos_filas + campos_columnas + campos_medidas}
        }

    elif tipo_pbi == "pieChart":
        visual["config"] = {
            "dataRoles": {
                "Category": campos_filas[:1] if campos_filas else [],
                "Y": campos_medidas[:1] if campos_medidas else [],
            }
        }

    elif tipo_pbi == "card":
        visual["config"] = {"dataRoles": {"Fields": campos_medidas[:1] if campos_medidas else []}}

    if campos_color and "dataRoles" in visual["config"]:
        visual["config"]["dataRoles"]["Color"] = campos_color[:1]

    return visual


class VisualMapper:

    def __init__(self):
        self.chart_map = MAPEO_TIPOS_VISUALES

    def _get_pbi_id(self) -> str:
        return str(uuid.uuid4()).replace("-", "")[:20]

    def map_worksheet(self, worksheet_xml, datasource_name: str) -> dict:

        graph_style = worksheet_xml.find(".//style/graph")
        tableau_type = graph_style.get("type") if graph_style is not None else "text"
        pbi_type = mapear_tipo_visual_tableau_a_pbi(tableau_type)

        deps = worksheet_xml.findall(
            f".//datasource-dependencies[@datasource='{datasource_name}']//column"
        )

        rows = []
        values = []

        for dep in deps:
            raw_name = dep.get("name")
            role = dep.get("role")
            dtype = dep.get("datatype")

            clean_name = raw_name.replace("[", "").replace("]", "")

            field_obj = {
                "field": {
                    "Column": {
                        "Expression": {"SourceRef": {"Entity": datasource_name}},
                        "Property": clean_name,
                    }
                },
                "queryRef": f"{datasource_name}.{clean_name}",
            }

            if role == "measure" or dtype in ["real", "integer"]:
                field_obj["field"] = {
                    "Aggregation": {
                        "Expression": {
                            "Column": {
                                "Expression": {"SourceRef": {"Entity": datasource_name}},
                                "Property": clean_name,
                            }
                        },
                        "Function": 0,
                    }
                }
                values.append(field_obj)
            else:
                rows.append(field_obj)

        if pbi_type in ("tableEx", "table", "pivotTable"):
            query_state = {
                "Rows": {"projections": rows},
                "Values": {"projections": values},
            }
        else:
            query_state = {
                "Category": {"projections": rows},
                "Y": {"projections": values},
            }

        visual_json = {
            "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/visualContainer/1.0.0/schema.json",
            "name": self._get_pbi_id(),
            "visualType": pbi_type,
            "position": {"x": 10, "y": 10, "z": 0, "width": 1280, "height": 720},
            "visual": {
                "title": {
                    "show": True,
                    "text": worksheet_xml.get("name", "Visual Migrado"),
                },
                "query": {"queryState": query_state},
                "drillFilterOtherVisuals": True,
            },
            "metadata": {
                "source": "Tableau Migration",
                "originalType": tableau_type,
                "mappedType": pbi_type,
            },
        }
        return visual_json
