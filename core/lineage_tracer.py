import re

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox


def _generate_mermaid_lineage_python(audit_result, calc_analysis) -> str:

    lines = ["graph LR"]

    lines.append("    classDef datasource fill:#2c3e50,stroke:#ebdbe,color:white;")
    lines.append("    classDef column fill:#27ae60,stroke:#1e8449,color:white;")
    lines.append("    classDef calc fill:#f39c12,stroke:#d35400,color:white;")
    lines.append("    classDef unused fill:#95a5a6,stroke:#7f8c8d,color:white;")

    processed_nodes = set()

    for ds in audit_result.datasources:
        ds_id = _clean_id(ds.name)
        caption = ds.caption.replace('"', "'")
        if len(caption) > 25:
            caption = caption[:22] + "..."

        lines.append(f'    ds_{ds_id}["📦 {caption}"]:::datasource')
        processed_nodes.add(f"ds_{ds_id}")

        used_cols = [c for c in ds.columns if c.is_used][:5]
        unused_count = len([c for c in ds.columns if not c.is_used])

        for col in used_cols:
            col_id = _clean_id(col.name)
            col_label = col.local_name.replace('"', "'")
            if len(col_label) > 20:
                col_label = col_label[:17] + "..."

            if col_id not in processed_nodes:
                lines.append(f'    col_{col_id}["✓ {col_label}"]:::column')
                lines.append(f"    ds_{ds_id} --> col_{col_id}")
                processed_nodes.add(col_id)

        if unused_count > 0:
            lines.append(f'    unused_{ds_id}["⚠️ {unused_count} no usadas"]:::unused')
            lines.append(f"    ds_{ds_id} -.-> unused_{ds_id}")

    if calc_analysis and calc_analysis.calculated_fields:
        complex_calcs = [c for c in calc_analysis.calculated_fields if c.complexity_score > 2][:5]

        for calc in complex_calcs:
            c_id = _clean_id(calc.name)
            caption = calc.caption.replace('"', "'")
            if len(caption) > 25:
                caption = caption[:22] + "..."

            if c_id not in processed_nodes:
                lines.append(f'    calc_{c_id}["ƒ {caption}"]:::calc')
                processed_nodes.add(c_id)

    return "\n".join(lines)


def _lineage_payload(audit_result, calc_analysis) -> dict[str, object]:
    datasources = [
        {
            "name": ds.name,
            "caption": ds.caption,
            "columns": [
                {"name": col.name, "local_name": col.local_name, "is_used": bool(col.is_used)}
                for col in ds.columns
            ],
        }
        for ds in audit_result.datasources
    ]
    calculated_fields = None
    if calc_analysis and calc_analysis.calculated_fields:
        calculated_fields = [
            {"name": calc.name, "caption": calc.caption, "complexity_score": calc.complexity_score}
            for calc in calc_analysis.calculated_fields
        ]
    return {"datasources": datasources, "calculated_fields": calculated_fields}


def _generate_mermaid_lineage_rust(audit_result, calc_analysis) -> str:
    result = toolbox.execute(
        "generate_mermaid_lineage", _lineage_payload(audit_result, calc_analysis)
    )
    return toolbox.require(result, str, "lineage")


def generate_mermaid_lineage(audit_result, calc_analysis) -> str:
    return toolbox.dispatch(
        "generate_mermaid_lineage",
        lambda: _generate_mermaid_lineage_python(audit_result, calc_analysis),
        lambda: _generate_mermaid_lineage_rust(audit_result, calc_analysis),
    )


def _clean_id(text: str) -> str:
    if not text:
        return "unknown"
    s = re.sub(r"[^a-zA-Z0-9]", "_", text)
    if s and s[0].isdigit():
        s = "n" + s
    return s.strip("_")
