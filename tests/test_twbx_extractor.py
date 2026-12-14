import io
import os
import tempfile
import zipfile
from pathlib import Path

import pytest

from core.twbx_extractor import TWBXExtractor


def create_dummy_twbx(zip_data_dict: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as zf:
        for filename, data in zip_data_dict.items():
            zf.writestr(filename, data)
    return buffer.getvalue()


def test_successful_twbx_extraction() -> None:
    zip_contents = {
        "workbook.twb": b"<workbook>My Tableau Data</workbook>",
        "Data/Extracts/data.hyper": b"hyper data",
    }
    twbx_bytes = create_dummy_twbx(zip_contents)

    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        twbx_file = tmp_path / "test.twbx"
        twbx_file.write_bytes(twbx_bytes)

        output_dir = tmp_path / "output"
        extractor = TWBXExtractor()

        twb_path = extractor.extract(twbx_file, output_dir)

        assert twb_path.exists()
        assert twb_path.name == "workbook.twb"
        assert twb_path.read_text(encoding="utf-8") == "<workbook>My Tableau Data</workbook>"
        assert (output_dir / "Data" / "Extracts" / "data.hyper").exists()


def test_extraction_fails_if_no_twb_found() -> None:
    zip_contents = {
        "Data/Extracts/data.hyper": b"hyper data",
    }
    twbx_bytes = create_dummy_twbx(zip_contents)

    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        twbx_file = tmp_path / "test.twbx"
        twbx_file.write_bytes(twbx_bytes)

        output_dir = tmp_path / "output"
        extractor = TWBXExtractor()

        with pytest.raises(FileNotFoundError, match="No se encontró ningún archivo .twb principal"):
            extractor.extract(twbx_file, output_dir)


def test_zip_slip_mitigation() -> None:
    zip_contents = {
        "workbook.twb": b"<workbook></workbook>",
        "../outside.txt": b"evil text",
    }
    twbx_bytes = create_dummy_twbx(zip_contents)

    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        twbx_file = tmp_path / "test.twbx"
        twbx_file.write_bytes(twbx_bytes)

        output_dir = tmp_path / "output"
        extractor = TWBXExtractor()

        with pytest.raises(ValueError, match="Ruta de extracción maliciosa detectada"):
            extractor.extract(twbx_file, output_dir)

        assert not (output_dir / "workbook.twb").exists()


def test_zip_bomb_size_mitigation() -> None:
    zip_contents = {
        "workbook.twb": b"a" * 1000,
    }
    twbx_bytes = create_dummy_twbx(zip_contents)

    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        twbx_file = tmp_path / "test.twbx"
        twbx_file.write_bytes(twbx_bytes)

        output_dir = tmp_path / "output"
        extractor = TWBXExtractor(max_size_bytes=500)

        with pytest.raises(ValueError, match="Límite de tamaño descomprimido superado"):
            extractor.extract(twbx_file, output_dir)


@pytest.mark.parametrize(
    "alias",
    [
        "workbook.twb",
        "./workbook.twb",
        "Data/../workbook.twb",
        pytest.param(
            "WORKBOOK.TWB",
            marks=pytest.mark.skipif(os.name != "nt", reason="Windows path case folding"),
        ),
    ],
)
@pytest.mark.parametrize("input_kind", ["path", "stream"])
def test_extraction_rejects_colliding_file_paths(
    tmp_path: Path, alias: str, input_kind: str
) -> None:
    original = b"<workbook />"
    replacement = b"<workbook replaced='true' />"
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("workbook.twb", original)
        if alias == "workbook.twb":
            with pytest.warns(UserWarning, match="Duplicate name"):
                archive.writestr(alias, replacement)
        else:
            archive.writestr(alias, replacement)
    buffer.seek(0)
    output_dir = tmp_path / "output"
    package = tmp_path / "collision.twbx"
    package.write_bytes(buffer.getvalue())
    extractor = TWBXExtractor(max_size_bytes=len(original) + len(replacement))

    with pytest.raises(ValueError, match="Ruta de extracción duplicada"):
        extractor.extract(package if input_kind == "path" else buffer, output_dir)

    assert not output_dir.exists()
    assert not buffer.closed


def test_extraction_rejects_colliding_packaged_extracts(tmp_path: Path) -> None:
    buffer = io.BytesIO(
        create_dummy_twbx(
            {
                "workbook.twb": b"<workbook />",
                "Data/data.hyper": b"first extract",
                "Data/./data.hyper": b"second extract",
            }
        )
    )
    output_dir = tmp_path / "output"

    with pytest.raises(ValueError, match="Ruta de extracción duplicada"):
        TWBXExtractor().extract(buffer, output_dir)

    assert not output_dir.exists()


@pytest.mark.parametrize("alias", ["Data/data.hyper.", "Data/data.hyper ", "Data/data.hyper::$DATA"])
@pytest.mark.parametrize("alias_first", [False, True])
@pytest.mark.parametrize("input_kind", ["path", "stream"])
def test_extraction_rejects_windows_filename_aliases(
    tmp_path: Path, alias: str, alias_first: bool, input_kind: str
) -> None:
    names = [alias, "Data/data.hyper"] if alias_first else ["Data/data.hyper", alias]
    archive_bytes = create_dummy_twbx(
        {"workbook.twb": b"<workbook />", names[0]: b"first", names[1]: b"second"}
    )
    stream = io.BytesIO(archive_bytes)
    package = tmp_path / "aliases.twbx"
    package.write_bytes(archive_bytes)
    output_dir = tmp_path / "output"

    with pytest.raises(ValueError, match="Ruta.*insegura|Ruta.*duplicada"):
        TWBXExtractor().extract(package if input_kind == "path" else stream, output_dir)

    assert not output_dir.exists()
    assert not stream.closed


@pytest.mark.parametrize("member", ["NUL.twb", "Data/CON.hyper", "Data/AUX.hyper", "Data/COM1.hyper", "Data/LPT¹.hyper", "Data/CON/x.twb"])
@pytest.mark.parametrize("input_kind", ["path", "stream"])
def test_extraction_rejects_windows_devices_before_opening_files(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, member: str, input_kind: str
) -> None:
    archive_bytes = create_dummy_twbx({member: b"unsafe device entry", "workbook.twb": b"<workbook />"})
    stream = io.BytesIO(archive_bytes)
    package = tmp_path / "device.twbx"
    package.write_bytes(archive_bytes)
    output_dir = tmp_path / "output"

    def reject_file_io(*args, **kwargs):
        pytest.fail("Reserved device entry reached file I/O")

    original_mkdir = Path.mkdir

    def safe_mkdir(path: Path, *args, **kwargs):
        if "CON" in path.parts:
            pytest.fail("Reserved device directory reached filesystem creation")
        return original_mkdir(path, *args, **kwargs)

    monkeypatch.setattr(Path, "mkdir", safe_mkdir)
    monkeypatch.setattr("core.twbx_extractor.open", reject_file_io, raising=False)
    with pytest.raises(ValueError, match="Ruta.*insegura"):
        TWBXExtractor().extract(package if input_kind == "path" else stream, output_dir)
    assert not output_dir.exists()
    assert not stream.closed


def test_extraction_allows_repeated_directories_and_distinct_files(tmp_path: Path) -> None:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("Data/", b"")
        with pytest.warns(UserWarning, match="Duplicate name"):
            archive.writestr("Data/", b"")
        archive.writestr("Data/First/data.hyper", b"first extract")
        archive.writestr("Data/Second/data.hyper", b"second extract")
        archive.writestr("Nested/Book.TWB", b"<workbook />")
    buffer.seek(0)
    output_dir = tmp_path / "output"

    workbook = TWBXExtractor().extract(buffer, output_dir)

    assert workbook == output_dir / "Nested" / "Book.TWB"
    assert workbook.read_bytes() == b"<workbook />"
    assert (output_dir / "Data/First/data.hyper").read_bytes() == b"first extract"
    assert (output_dir / "Data/Second/data.hyper").read_bytes() == b"second extract"
    assert not buffer.closed


@pytest.mark.parametrize("unsafe_member", [False, True])
def test_extraction_preserves_existing_destination_content(tmp_path: Path, unsafe_member: bool) -> None:
    output_dir = tmp_path / "output"
    output_dir.mkdir()
    existing = output_dir / "workbook.twb"
    existing.write_bytes(b"original user work")
    members = {"workbook.twb": b"replacement"}
    if unsafe_member:
        members["../escape.txt"] = b"unsafe"
    archive = io.BytesIO(create_dummy_twbx(members))

    with pytest.raises(ValueError, match="directorio.*vacío"):
        TWBXExtractor().extract(archive, output_dir)

    assert existing.read_bytes() == b"original user work"
    assert list(output_dir.iterdir()) == [existing]
    assert not (tmp_path / "escape.txt").exists()


def test_calculate_sha256() -> None:
    content = b"sample twbx file data"
    with tempfile.NamedTemporaryFile(delete=False) as tmp_file:
        tmp_file.write(content)
        tmp_file_path = Path(tmp_file.name)

    try:
        extractor = TWBXExtractor()
        hash_val = extractor.calculate_sha256(tmp_file_path)

        expected_hash = "135be6814430389946bff5819f29f0b73e7ff96f1c919da7d39358e3c1a0065b"
        assert hash_val == expected_hash
    finally:
        tmp_file_path.unlink()


def test_selective_extraction_skips_unreferenced_members_and_enforces_budgets(
    tmp_path: Path,
) -> None:
    twb_xml = (
        b"<workbook><datasources><datasource name='Orders'>"
        b"<extract><connection class='hyper' dbname='Data/Extracts/used.hyper' /></extract>"
        b"</datasource></datasources></workbook>"
    )
    used_payload = bytes((i * 37 + 13) % 256 for i in range(2048))
    unused_payload = bytes((i * 53 + 7) % 256 for i in range(8192))
    banner_payload = bytes((i * 29 + 3) % 256 for i in range(4096))
    archive_bytes = create_dummy_twbx(
        {
            "book.twb": twb_xml,
            "Data/Extracts/used.hyper": used_payload,
            "Data/Extracts/unused.hyper": unused_payload,
            "Images/banner.png": banner_payload,
        }
    )
    twbx_path = tmp_path / "selective.twbx"
    twbx_path.write_bytes(archive_bytes)

    out_ok = tmp_path / "ok"
    extractor = TWBXExtractor(max_size_bytes=1024, max_file_bytes=4096, max_total_bytes=4096)
    twb_path = extractor.extract_selective(twbx_path, out_ok)
    assert twb_path == (out_ok / "book.twb").resolve()
    assert (out_ok / "Data/Extracts/used.hyper").read_bytes() == used_payload
    assert not (out_ok / "Data/Extracts/unused.hyper").exists()
    assert not (out_ok / "Images/banner.png").exists()

    out_per_file = tmp_path / "per_file_fail"
    with pytest.raises(ValueError, match="Límite de tamaño descomprimido por archivo superado"):
        TWBXExtractor(max_file_bytes=1024, max_total_bytes=10_000).extract_selective(
            twbx_path, out_per_file
        )
    assert not out_per_file.exists()

    out_total = tmp_path / "total_fail"
    with pytest.raises(ValueError, match="Límite de tamaño descomprimido superado"):
        TWBXExtractor(max_file_bytes=4096, max_total_bytes=2000).extract_selective(
            twbx_path, out_total
        )
    assert not out_total.exists()


def test_selective_extraction_rejects_dtd_zip_bomb_and_zip_slip(tmp_path: Path) -> None:
    dtd_bytes = create_dummy_twbx(
        {"book.twb": b"<!DOCTYPE foo [<!ENTITY xxe 'bad'>]><workbook/>"}
    )
    with pytest.raises(ValueError, match="DTD/ENTITY"):
        TWBXExtractor().extract_selective(io.BytesIO(dtd_bytes), tmp_path / "dtd_out")
    assert not (tmp_path / "dtd_out").exists()

    bomb_xml = (
        b"<workbook><datasources><datasource name='D'>"
        b"<connection class='hyper' dbname='Data/bomb.hyper' />"
        b"</datasource></datasources></workbook>"
    )
    bomb_bytes = create_dummy_twbx(
        {"book.twb": bomb_xml, "Data/bomb.hyper": b"A" * 50_000}
    )
    with pytest.raises(ValueError, match="Zip Bomb"):
        TWBXExtractor(max_ratio=5.0).extract_selective(io.BytesIO(bomb_bytes), tmp_path / "bomb_out")
    assert not (tmp_path / "bomb_out").exists()

    slip_bytes = create_dummy_twbx({"book.twb": b"<workbook/>", "../evil.txt": b"x"})
    with pytest.raises(ValueError, match="Zip Slip"):
        TWBXExtractor().extract_selective(io.BytesIO(slip_bytes), tmp_path / "slip_out")
    assert not (tmp_path / "slip_out").exists()
