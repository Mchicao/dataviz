import sys
from pathlib import Path

import pytest

from core.hyper_extract import (
    HyperExport,
    export_excel_table,
    export_hyper_table,
    generate_csv_m_expression,
)
from core.twbx_extractor import extract_twb_from_twbx


def test_twbx_extractor_preserves_packaged_data(tmp_path: Path):
    import zipfile

    package = tmp_path / "sample.twbx"
    with zipfile.ZipFile(package, "w") as archive:
        archive.writestr("Book.twb", "<workbook />")
        archive.writestr("Data/Extracts/sample.hyper", b"hyper-data")

    with package.open("rb") as stream:
        twb_path, extracted_root = extract_twb_from_twbx(stream)

    assert Path(twb_path).read_text(encoding="utf-8") == "<workbook />"
    assert (Path(extracted_root) / "Data/Extracts/sample.hyper").read_bytes() == b"hyper-data"


def test_twbx_extractor_rejects_zip_slip(tmp_path: Path):
    import zipfile

    package = tmp_path / "unsafe.twbx"
    with zipfile.ZipFile(package, "w") as archive:
        archive.writestr("Book.twb", "<workbook />")
        archive.writestr("../outside.txt", "unsafe")

    with package.open("rb") as stream, pytest.raises(ValueError, match="Ruta insegura"):
        extract_twb_from_twbx(stream)


def test_csv_m_expression_uses_promoted_headers(tmp_path: Path):
    expression = generate_csv_m_expression(
        tmp_path / 'data "quoted".csv',
        {"Sales": "type number", "Order Date": "type date"},
        {"Order Date Year": "Order Date"},
        {"Order Date Month": "Order Date"},
    )

    assert "Csv.Document(File.Contents(" in expression
    assert 'data ""quoted"".csv' in expression
    assert "Table.PromoteHeaders" in expression
    assert 'Table.TransformColumnTypes(PromotedHeaders, {{"Sales", type number}' in expression
    assert '"en-US"' in expression
    assert 'Table.AddColumn(TypedColumns, "Order Date Year"' in expression
    assert 'Date.Year([#"Order Date"])' in expression
    assert 'Table.AddColumn(DerivedYear1, "Order Date Month"' in expression
    assert 'Date.StartOfMonth(Date.From([#"Order Date"]))' in expression


def test_export_excel_table_selects_preferred_sheet(tmp_path: Path):
    import pandas as pd

    source = tmp_path / "book.xlsx"
    with pd.ExcelWriter(source) as writer:
        pd.DataFrame({"Ignore": [1]}).to_excel(writer, sheet_name="People", index=False)
        pd.DataFrame(
            {"Order ID": [1, 2], "Sales": [10.5, 20.0], "Active": [True, False]}
        ).to_excel(writer, sheet_name="Orders", index=False)

    result = export_excel_table(source, tmp_path / "Orders.csv", "Orders$")

    assert result.path.exists()
    assert result.path.read_text(encoding="utf-8").splitlines()[0] == "Order ID,Sales,Active"
    assert result.column_types == {
        "Order ID": "Int64.Type",
        "Sales": "type number",
        "Active": "type logical",
    }


def _mock_large_hyper(monkeypatch, hyper: Path) -> None:
    hyper.write_bytes(b"hyper")
    target = hyper.resolve()
    original_stat = Path.stat

    def fake_stat(self, *args, **kwargs):
        result = original_stat(self, *args, **kwargs)
        if self.resolve() == target:
            return type("FakeStat", (), {"st_size": 128 * 1024 * 1024})()
        return result

    monkeypatch.setattr(Path, "stat", fake_stat)


def test_large_hyper_worker_publishes_csv_and_manifest_atomically(tmp_path, monkeypatch):
    hyper = tmp_path / "large.hyper"
    output = tmp_path / "nested" / "out.csv"
    _mock_large_hyper(monkeypatch, hyper)

    def fake_run(command, **kwargs):
        staged_output = Path(command[command.index("core.hyper_extract_worker") + 2])
        staged_manifest = Path(command[-1])
        staged_output.write_text("id\n1\n", encoding="utf-8")
        staged_manifest.write_text(
            '{"column_types": {"id": "Int64.Type"}}', encoding="utf-8"
        )
        return type("Completed", (), {"returncode": 0, "stderr": "", "stdout": ""})()

    monkeypatch.setattr("core.hyper_extract.subprocess.run", fake_run)
    result = export_hyper_table(hyper, output)

    assert result.path.name == output.name
    assert result.path == output.resolve()
    assert result.path.read_text(encoding="utf-8") == "id\n1\n"
    assert result.column_types == {"id": "Int64.Type"}
    assert (tmp_path / "nested" / "out.hyper-export.json").exists()
    assert (tmp_path / "nested" / ".hyper-export-generations").is_dir()


def test_large_hyper_worker_failure_does_not_expose_worker_output(tmp_path, monkeypatch):
    hyper = tmp_path / "large.hyper"
    output = tmp_path / "out.csv"
    _mock_large_hyper(monkeypatch, hyper)

    def fake_run(_command, **kwargs):
        return type(
            "Completed",
            (),
            {
                "returncode": 1,
                "stderr": "client table name and local path",
                "stdout": "client rows",
            },
        )()

    monkeypatch.setattr("core.hyper_extract.subprocess.run", fake_run)

    with pytest.raises(RuntimeError, match="exit code 1") as error:
        export_hyper_table(hyper, output)

    assert "client" not in str(error.value).lower()
    assert not output.exists()


def test_hyper_worker_publishes_output_and_manifest_atomically(tmp_path, monkeypatch):
    import core.hyper_extract_worker as worker

    hyper = tmp_path / "source.hyper"
    output = tmp_path / "nested" / "out.csv"
    manifest = tmp_path / "nested" / "out.json"
    hyper.write_bytes(b"hyper")

    def fake_export(_hyper_path, output_csv, _preferred_table):
        output_csv.write_text("id\n1\n", encoding="utf-8")
        return HyperExport(output_csv, {"id": "Int64.Type"})

    monkeypatch.setattr(worker, "_export_hyper_table_in_process", fake_export)
    monkeypatch.setattr(
        sys,
        "argv",
        ["hyper_extract_worker", str(hyper), str(output), "", str(manifest)],
    )

    assert worker.main() == 0
    assert output.read_text(encoding="utf-8") == "id\n1\n"
    assert '"id": "Int64.Type"' in manifest.read_text(encoding="utf-8")
    assert list(output.parent.glob("*.tmp")) == []
