import os
import xml.etree.ElementTree as ET

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox


def _optimized_content_python(
    twb_path: str, unused_columns_per_datasource: dict[str, list[str]]
) -> str:
    try:
        tree = ET.parse(twb_path)
        root = tree.getroot()
    except ET.ParseError as e:
        raise ValueError(f"Error parseando TWB: {e}")

    modified_count = 0

    for ds in root.findall(".//datasources/datasource"):
        ds_name = ds.get("name") or ""
        ds_caption = ds.get("caption", ds_name) or ""

        columns_to_hide = unused_columns_per_datasource.get(
            ds_caption
        ) or unused_columns_per_datasource.get(ds_name)

        if not columns_to_hide:
            continue

        normalized_targets = {c.replace("[", "").replace("]", "").strip() for c in columns_to_hide}

        for col in ds.findall("column"):
            col_name = col.get("name")
            if not col_name:
                continue

            clean_name = col_name.replace("[", "").replace("]", "").strip()

            if clean_name in normalized_targets:
                if col.get("hidden") != "true":
                    col.set("hidden", "true")
                    modified_count += 1

    xml_str = ET.tostring(root, encoding="utf-8").decode("utf-8")

    if not xml_str.startswith("<?xml"):
        xml_str = "<?xml version='1.0' encoding='utf-8' ?>\n" + xml_str

    return xml_str


def _optimized_content_rust(
    twb_path: str, unused_columns_per_datasource: dict[str, list[str]]
) -> str:
    content = toolbox.read_xml_text(twb_path)
    result = toolbox.attempt(
        "optimize_twb_content",
        {"content": content, "unused_columns": unused_columns_per_datasource},
    )
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "xml_parse":
            raise ValueError(f"Error parseando TWB: {result.detail.get('message')}")
        raise toolbox.unexpected(result)
    return toolbox.require(result, str, "TWB content")


def generate_optimized_twb_content(
    twb_path: str, unused_columns_per_datasource: dict[str, list[str]]
) -> str:

    if not os.path.exists(twb_path):
        raise FileNotFoundError(f"Archivo no encontrado: {twb_path}")

    return toolbox.dispatch(
        "optimize_twb_content",
        lambda: _optimized_content_python(twb_path, unused_columns_per_datasource),
        lambda: _optimized_content_rust(twb_path, unused_columns_per_datasource),
    )
