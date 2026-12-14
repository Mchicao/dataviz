import os
import xml.etree.ElementTree as ET
from dataclasses import dataclass

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox


@dataclass
class BlendedWorksheet:
    worksheet_name: str
    primary_datasource: str
    secondary_datasources: list[str]

    @property
    def all_datasources(self) -> list[str]:
        return [self.primary_datasource] + self.secondary_datasources


def _detect_blending_python(twb_path: str) -> list[BlendedWorksheet]:
    if not os.path.exists(twb_path):
        return []

    try:
        tree = ET.parse(twb_path)
        root = tree.getroot()
    except Exception:
        return []

    blended_sheets = []

    for sheet in root.findall(".//worksheets/worksheet"):
        sheet_name = sheet.get("name")

        names = (dep.get("datasource") for dep in sheet.findall(".//datasource-dependencies"))
        ds_list = list(dict.fromkeys(n for n in names if n and "Parameters" not in n))

        if len(ds_list) > 1 and sheet_name:
            blended_sheets.append(
                BlendedWorksheet(
                    worksheet_name=sheet_name,
                    primary_datasource=ds_list[0],
                    secondary_datasources=ds_list[1:],
                )
            )

    return blended_sheets


def _detect_blending_rust(twb_path: str) -> list[BlendedWorksheet]:
    if not os.path.exists(twb_path):
        return []
    try:
        content = toolbox.read_xml_text(twb_path)
    except OSError:
        return []
    result = toolbox.attempt("detect_blending", {"content": content})
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "xml_parse":
            return []
        raise toolbox.unexpected(result)
    return [
        BlendedWorksheet(
            worksheet_name=toolbox.require(item.get("worksheet_name"), str, "worksheet"),
            primary_datasource=toolbox.require(item.get("primary_datasource"), str, "datasource"),
            secondary_datasources=toolbox.require_list(
                item.get("secondary_datasources"), str, "datasources"
            ),
        )
        for item in toolbox.require_list(result, dict, "blended worksheets")
    ]


def detect_blending(twb_path: str) -> list[BlendedWorksheet]:
    return toolbox.dispatch(
        "detect_blending",
        lambda: _detect_blending_python(twb_path),
        lambda: _detect_blending_rust(twb_path),
    )
