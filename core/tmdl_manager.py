import os
import re
import tempfile
from io import StringIO
from pathlib import Path

from core import rust_core_pbi_analyzers as rust_analyzers

_ALERT_MEASURE = re.compile(r"""measure\s+(?:'Alerta_(?:[^']|'')*'|"Alerta_[^"]*"|Alerta_\w*)\s*=""")


def _inject_alert_python(content: str, measures: list[dict]) -> tuple[str, list[str]]:
    indent = "\t"
    for line in content.splitlines():
        if line.startswith("    "):
            indent = "    "
            break
        if line.startswith("\t"):
            break

    chunks = [content.rstrip(), "\n\n"]
    skipped = []
    for measure in measures:
        name = measure["name"]
        if f"measure '{name}'" in content or f'measure "{name}"' in content:
            skipped.append(str(name))
            continue
        dax = measure["expression"].replace("\n", f"\n{indent}{indent}")
        chunks.append(f"{indent}measure '{name}' = {dax}\n")
        if measure.get("folder"):
            chunks.append(f"{indent}{indent}displayFolder: {measure['folder']}\n")
        chunks.append("\n")
    return "".join(chunks), skipped


def _inject_alert_rust(content: str, measures: list[dict]) -> tuple[str, list[str]]:
    result = rust_analyzers.result_as(rust_analyzers.execute("tmdl_manager_inject_alert", {
        "content": content,
        "measures": [
            {"name": str(measure["name"]), "expression": measure.get("expression"),
             "folder": str(measure["folder"]) if measure.get("folder") else None}
            for measure in measures
        ],
    }), dict)
    skipped = rust_analyzers.result_as(result.get("skipped"), list)
    if any(type(name) is not str for name in skipped):
        raise rust_analyzers.RustCorePbiAnalyzersError("Invalid TMDL skipped measures response.")
    return rust_analyzers.result_as(result.get("content"), str), skipped


def _remove_alert_python(content: str) -> tuple[str, int]:
    new_lines = []
    measure_indent: int | None = None
    fenced_expression = False
    removed_count = 0

    for line in StringIO(content, newline=""):
        stripped = line.lstrip()
        if not stripped:
            if not fenced_expression:
                new_lines.append(line)
            continue

        indent = len(line[: len(line) - len(stripped)].expandtabs(4))
        if fenced_expression and measure_indent is not None:
            if stripped.strip() == "```":
                fenced_expression = False
                continue
            if indent > measure_indent or not stripped.startswith(("measure ", "column ", "partition ", "hierarchy ")):
                continue
            fenced_expression = False
        if measure_indent is not None and indent > measure_indent:
            continue

        measure_indent = None
        if match := _ALERT_MEASURE.match(stripped):
            measure_indent = indent
            fenced_expression = stripped[match.end():].strip() == "```"
            removed_count += 1
            continue

        new_lines.append(line)

    return "".join(new_lines), removed_count


def _remove_alert_rust(content: str) -> tuple[str, int]:
    result = rust_analyzers.result_as(rust_analyzers.execute(
        "tmdl_manager_remove_alert", {"content": content}
    ), dict)
    count = rust_analyzers.result_as(result.get("removed"), int)
    if count < 0:
        raise rust_analyzers.RustCorePbiAnalyzersError("Invalid TMDL removed measures response.")
    return rust_analyzers.result_as(result.get("content"), str), count


class TMDLManager:
    def __init__(self, semantic_model_path: str):
        self.tables_path = os.path.join(semantic_model_path, "definition", "tables")

    def inject_measures(self, table_name: str, measures: list[dict]):

        target_file = None
        potential_path = os.path.join(self.tables_path, f"{table_name}.tmdl")
        if os.path.exists(potential_path):
            target_file = potential_path
        else:
            if os.path.exists(self.tables_path):
                for f in os.listdir(self.tables_path):
                    if f.endswith(".tmdl"):
                        pass

        if not target_file:
            print(f"Error: Could not find TMDL file for table '{table_name}' in {self.tables_path}")
            return False

        try:
            with open(target_file, encoding="utf-8") as f:
                content = f.read()

            new_content, skipped = rust_analyzers.dispatch(
                "tmdl_manager_inject_alert", lambda: _inject_alert_python(content, measures),
                lambda: _inject_alert_rust(content, measures),
            )
            for name in skipped:
                print(f"Skipping {name}, already exists.")

            with open(target_file, "w", encoding="utf-8") as f:
                f.write(new_content)

            return True

        except Exception as e:
            print(f"Error injecting TMDL: {e}")
            return False

    def remove_measures(self, table_name: str):
        target_file = os.path.join(self.tables_path, f"{table_name}.tmdl")
        if not os.path.exists(target_file):
            return False

        try:
            with open(target_file, encoding="utf-8", newline="") as f:
                content = f.read()
            new_content, removed_count = rust_analyzers.dispatch(
                "tmdl_manager_remove_alert", lambda: _remove_alert_python(content),
                lambda: _remove_alert_rust(content),
            )

            if removed_count > 0:
                staged = None
                try:
                    with tempfile.NamedTemporaryFile(
                        mode="w", encoding="utf-8", newline="", delete=False,
                        dir=self.tables_path, suffix=".tmp",
                    ) as f:
                        staged = Path(f.name)
                        f.write(new_content)
                    staged.replace(target_file)
                finally:
                    if staged is not None:
                        staged.unlink(missing_ok=True)
                print(f"Removed {removed_count} alert measures from {table_name}")
                return True

            return False

        except Exception as e:
            print(f"Error removing from TMDL: {e}")
            return False

    def get_model_metadata(self):
        metadata = {}
        if not os.path.exists(self.tables_path):
            return metadata

        for filename in os.listdir(self.tables_path):
            if filename.endswith(".tmdl"):
                table_name = filename[:-5]
                cols = []
                meas = []
                filepath = os.path.join(self.tables_path, filename)
                try:
                    with open(filepath, encoding="utf-8") as f:
                        for line in f:
                            stripped = line.strip()
                            if stripped.startswith("table "):
                                table_name = stripped[6:].strip("'\"")

                            if stripped.startswith("column "):
                                c_name = stripped[7:].split("=")[0].strip("'\" ")
                                if c_name:
                                    cols.append(c_name)

                            if stripped.startswith("measure "):
                                m_name = stripped[8:].split("=")[0].strip("'\" ")
                                if m_name:
                                    meas.append(m_name)
                except Exception as e:
                    print(f"Error reading TMDL {filename}: {e}")

                metadata[table_name] = {
                    "columns": sorted(list(set(cols))),
                    "measures": sorted(list(set(meas))),
                }
        return metadata
