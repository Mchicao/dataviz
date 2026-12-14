from __future__ import annotations

import io
import logging
import os
import warnings
import zipfile
from pathlib import Path
from typing import Any

import pytest

from core import rust_twbx_extractor as bridge
from core.rust_binary import workspace_binary
from core.twbx_extractor import TWBXExtractor, cleanup_temp_dir, extract_twb_from_twbx

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-twbx-extractor")
LOGGER = "core.rust_twbx_extractor"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release twbx-extractor worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _make_zip_bytes(
    members: list[tuple[str, bytes, int | None]],
    compression: int = zipfile.ZIP_DEFLATED,
) -> bytes:
    buf = io.BytesIO()
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with zipfile.ZipFile(buf, "w", compression=compression) as zf:
            for name, data, ext_attr in members:
                info = zipfile.ZipInfo(name)
                info.compress_type = compression
                if ext_attr is not None:
                    info.external_attr = ext_attr
                zf.writestr(info, data)
    return buf.getvalue()


def test_three_mode_parity_normal_nested_and_multiple_twb_for_path_and_stream(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    caplog: pytest.LogCaptureFixture,
) -> None:
    archive_bytes = _make_zip_bytes(
        [
            ("Data/", b"", None),
            ("Data/", b"", None),
            ("Archive/first.twb", b"<workbook version='1'/>", None),
            ("Data/Extracts/orders.hyper", b"hyper-payload-bytes", None),
            ("Nested/Sub/Main.TWB", b"<workbook version='2'/>", None),
        ]
    )
    twbx_path = tmp_path / "bundle.twbx"
    twbx_path.write_bytes(archive_bytes)

    trees: dict[tuple[str, str], dict[str, tuple[bool, bytes | None]]] = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for kind in ("path", "stream"):
            out_dir = tmp_path / f"out_{mode}_{kind}"
            source: Any = twbx_path if kind == "path" else io.BytesIO(archive_bytes)
            caplog.clear()
            with caplog.at_level(logging.INFO, logger=LOGGER):
                twb_path = TWBXExtractor().extract(source, out_dir)
            if kind == "stream":
                assert not source.closed
            assert twb_path == (out_dir / "Nested" / "Sub" / "Main.TWB").resolve()
            assert twb_path.read_bytes() == b"<workbook version='2'/>"
            assert (out_dir / "Archive" / "first.twb").read_bytes() == b"<workbook version='1'/>"
            assert (
                out_dir / "Data" / "Extracts" / "orders.hyper"
            ).read_bytes() == b"hyper-payload-bytes"
            trees[(mode, kind)] = bridge._snapshot_tree(out_dir.resolve())
            if mode == "shadow":
                assert caplog.messages == ["rust_twbx_extractor status=match"]
            else:
                assert caplog.messages == []

            helper_src: Any = twbx_path if kind == "path" else io.BytesIO(archive_bytes)
            twb_str, temp_dir = extract_twb_from_twbx(helper_src)
            assert Path(twb_str).is_file()
            assert Path(twb_str).read_bytes() == b"<workbook version='2'/>"
            cleanup_temp_dir(temp_dir)
            assert not Path(temp_dir).exists()

    baseline = trees[("python", "path")]
    for key, snap in trees.items():
        assert snap == baseline, key


@pytest.mark.parametrize(
    ("members", "max_size", "max_ratio", "exc_type", "pattern"),
    [
        (
            [("workbook.twb", b"<workbook/>", None), ("../outside.txt", b"x", None)],
            10_000,
            100.0,
            ValueError,
            "Zip Slip",
        ),
        (
            [("workbook.twb", b"<workbook/>", None), ("Data/../../outside.txt", b"x", None)],
            10_000,
            100.0,
            ValueError,
            "Zip Slip",
        ),
        (
            [("/abs/workbook.twb", b"<workbook/>", None)],
            10_000,
            100.0,
            ValueError,
            "Zip Slip",
        ),
        (
            [("workbook.twb", b"target.twb", 0o120777 << 16)],
            10_000,
            100.0,
            ValueError,
            "Ruta de extracción insegura",
        ),
        (
            [("Data/LPT\u00b9.hyper", b"dev", None), ("workbook.twb", b"<workbook/>", None)],
            10_000,
            100.0,
            ValueError,
            "Ruta de extracción insegura",
        ),
        (
            [("Data/file.hyper::$DATA", b"ads", None), ("workbook.twb", b"<workbook/>", None)],
            10_000,
            100.0,
            ValueError,
            "Ruta de extracción insegura",
        ),
        (
            [("Data/file.hyper.", b"dot", None), ("workbook.twb", b"<workbook/>", None)],
            10_000,
            100.0,
            ValueError,
            "Ruta de extracción insegura",
        ),
        (
            [
                ("workbook.twb", b"<workbook/>", None),
                ("Data/../workbook.twb", b"<workbook/>", None),
            ],
            10_000,
            100.0,
            ValueError,
            "Ruta de extracción duplicada",
        ),
        (
            [("Data/only.hyper", b"hyper", None)],
            10_000,
            100.0,
            FileNotFoundError,
            "No se encontró ningún archivo .twb principal",
        ),
        (
            [("workbook.twb", b"a" * 600, None)],
            500,
            100.0,
            ValueError,
            "Límite de tamaño descomprimido superado",
        ),
        (
            [("workbook.twb", b"a" * 5000, None)],
            100_000,
            1.5,
            ValueError,
            "Ratio de expansión anormal detectado",
        ),
    ],
)
def test_three_mode_parity_rejects_unsafe_archives_and_cleans_up(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    members: list[tuple[str, bytes, int | None]],
    max_size: int,
    max_ratio: float,
    exc_type: type[Exception],
    pattern: str,
) -> None:
    archive_bytes = _make_zip_bytes(members)
    twbx_path = tmp_path / "case.twbx"
    twbx_path.write_bytes(archive_bytes)

    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for kind in ("path", "stream"):
            if pattern == "Ratio de expansión anormal detectado" and kind == "stream":
                continue
            out_dir = tmp_path / f"fail_{mode}_{kind}"
            src: Any = twbx_path if kind == "path" else io.BytesIO(archive_bytes)
            extractor = TWBXExtractor(max_size_bytes=max_size, max_ratio=max_ratio)
            with pytest.raises(exc_type, match=pattern) as exc_info:
                extractor.extract(src, out_dir)
            assert type(exc_info.value) is exc_type
            assert not out_dir.exists()
            if kind == "stream":
                assert not src.closed


def test_bad_zip_and_non_empty_output_dir_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    not_a_zip = tmp_path / "invalid.twbx"
    not_a_zip.write_bytes(b"not-a-valid-zip-archive")
    valid_bytes = _make_zip_bytes([("workbook.twb", b"<workbook/>", None)])

    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        bad_out = tmp_path / f"bad_out_{mode}"
        with pytest.raises(ValueError, match="no es un archivo ZIP válido"):
            TWBXExtractor().extract(not_a_zip, bad_out)
        assert not bad_out.exists()

        bad_stream_out = tmp_path / f"bad_stream_{mode}"
        with pytest.raises(zipfile.BadZipFile):
            TWBXExtractor().extract(io.BytesIO(b"corrupt-zip"), bad_stream_out)
        assert not bad_stream_out.exists()

        with pytest.raises(zipfile.BadZipFile):
            extract_twb_from_twbx(io.BytesIO(b"corrupt-zip"))

        non_empty = tmp_path / f"non_empty_{mode}"
        non_empty.mkdir()
        keep = non_empty / "keep.txt"
        keep.write_text("preserve", encoding="utf-8")
        with pytest.raises(ValueError, match="directorio de extracción debe estar vacío"):
            TWBXExtractor().extract(io.BytesIO(valid_bytes), non_empty)
        assert keep.read_text(encoding="utf-8") == "preserve"


def test_rust_mode_rejects_missing_relative_symlink_or_junction_binary_and_links(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    archive_bytes = _make_zip_bytes([("workbook.twb", b"<workbook/>", None)])
    twbx_path = tmp_path / "valid.twbx"
    twbx_path.write_bytes(archive_bytes)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_bin in (
        "",
        "relative/dataviz-twbx-extractor.exe",
        str(tmp_path / "missing.exe"),
    ):
        monkeypatch.setenv(bridge.BINARY_ENV, bad_bin)
        with pytest.raises(bridge.RustTwbxExtractorError):
            TWBXExtractor().extract(twbx_path, tmp_path / "out_bad_bin")

    wrong_ext = tmp_path / "worker.txt"
    wrong_ext.write_bytes(b"MZ")
    monkeypatch.setenv(bridge.BINARY_ENV, str(wrong_ext))
    with pytest.raises(bridge.RustTwbxExtractorError):
        TWBXExtractor().extract(twbx_path, tmp_path / "out_ext")

    real_dir = tmp_path / "real_bin"
    real_dir.mkdir()
    copied_bin = real_dir / BINARY.name
    copied_bin.write_bytes(BINARY.read_bytes())
    real_twbx = real_dir / "inner.twbx"
    real_twbx.write_bytes(archive_bytes)

    link_dir = tmp_path / "link_bin"
    created_link = False
    try:
        os.symlink(real_dir, link_dir, target_is_directory=True)
        created_link = True
    except OSError:
        if os.name == "nt":
            import _winapi

            _winapi.CreateJunction(str(real_dir), str(link_dir))
            created_link = True

    if created_link:
        monkeypatch.setenv(bridge.BINARY_ENV, str(link_dir / BINARY.name))
        with pytest.raises(bridge.RustTwbxExtractorError):
            TWBXExtractor().extract(twbx_path, tmp_path / "out_link_bin")

        monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
        with pytest.raises(bridge.RustTwbxExtractorError):
            TWBXExtractor().extract(link_dir / "inner.twbx", tmp_path / "out_link_input")
        with pytest.raises(bridge.RustTwbxExtractorError):
            TWBXExtractor().extract(twbx_path, link_dir / "sub_out")


def test_rust_worker_and_bridge_reject_bad_json_duplicate_keys_and_budgets(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    dup_req = (
        b'{"protocol":"dataviz.twbx_extractor.v1","op":"plan_extract",'
        b'"op":"plan_extract"}'
    )
    raw_dup = bridge._invoke(dup_req, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_dup) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing_req = b'{"protocol":"dataviz.twbx_extractor.v1","op":"plan_extract"}{}'
    raw_trailing = bridge._invoke(trailing_req, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    for bad_raw in (
        b"",
        b"not-json",
        b'{"protocol":"wrong","status":"ok"}',
        b'{"protocol":"dataviz.twbx_extractor.v1","status":"ok","status":"ok"}',
        b'{"protocol":"dataviz.twbx_extractor.v1","status":"ok","x":NaN}',
        b"[" * (bridge.MAX_RESPONSE_DEPTH + 2) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 2),
    ):
        with pytest.raises(bridge.RustTwbxExtractorError):
            bridge.parse_response(bad_raw)

    archive_bytes = _make_zip_bytes([("workbook.twb", b"<workbook/>", None)])
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for spoofed in (
        b'{"protocol":"dataviz.twbx_extractor.v1","status":"rejected","reason":"bad_request"}',
        b'{"protocol":"dataviz.twbx_extractor.v1","status":"ok","unexpected":1}',
        (
            b'{"protocol":"dataviz.twbx_extractor.v1","status":"ok",'
            b'"twb_relative_path":"other.twb","total_uncompressed_size":11,'
            b'"total_compressed_size":11,'
            b'"plan":[{"index":0,"relative_path":"workbook.twb","is_dir":false}]}'
        ),
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _p, _d, r=spoofed: r)
        out_dir = tmp_path / "spoofed_out"
        with pytest.raises(bridge.RustTwbxExtractorError):
            TWBXExtractor().extract(io.BytesIO(archive_bytes), out_dir)
        assert not out_dir.exists()

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 16)
    with pytest.raises(bridge.RustTwbxExtractorError):
        TWBXExtractor().extract(io.BytesIO(archive_bytes), tmp_path / "budget_out")


def test_selective_three_mode_parity_and_budget_rejections(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    caplog: pytest.LogCaptureFixture,
) -> None:
    twb_xml = (
        b"<workbook><datasources><datasource name='Orders'>"
        b"<extract><connection class='hyper' dbname='Data/Extracts/used.hyper' /></extract>"
        b"</datasource></datasources></workbook>"
    )
    archive_bytes = _make_zip_bytes(
        [
            ("book.twb", twb_xml, None),
            ("Data/Extracts/used.hyper", b"hyper-data-payload", None),
            ("Data/Extracts/unused.hyper", b"unused-payload" * 200, None),
            ("Images/logo.png", b"png-bytes" * 200, None),
        ]
    )
    twbx_path = tmp_path / "selective.twbx"
    twbx_path.write_bytes(archive_bytes)

    trees: dict[tuple[str, str], dict[str, tuple[bool, bytes | None]]] = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for kind in ("path", "stream"):
            out_dir = tmp_path / f"sel_{mode}_{kind}"
            source: Any = twbx_path if kind == "path" else io.BytesIO(archive_bytes)
            caplog.clear()
            with caplog.at_level(logging.INFO, logger=LOGGER):
                twb_path = TWBXExtractor(
                    max_file_bytes=1024, max_total_bytes=1024
                ).extract_selective(source, out_dir)
            if kind == "stream":
                assert not source.closed
            assert twb_path == (out_dir / "book.twb").resolve()
            assert (out_dir / "Data/Extracts/used.hyper").read_bytes() == b"hyper-data-payload"
            assert not (out_dir / "Data/Extracts/unused.hyper").exists()
            assert not (out_dir / "Images/logo.png").exists()
            trees[(mode, kind)] = bridge._snapshot_tree(out_dir.resolve())
            if mode == "shadow":
                assert caplog.messages == ["rust_twbx_extractor status=match"]
            else:
                assert caplog.messages == []

            out_fail = tmp_path / f"sel_fail_{mode}_{kind}"
            fail_src: Any = twbx_path if kind == "path" else io.BytesIO(archive_bytes)
            with pytest.raises(ValueError, match="Límite de tamaño descomprimido"):
                TWBXExtractor(max_file_bytes=200, max_total_bytes=10).extract_selective(
                    fail_src, out_fail
                )
            assert not out_fail.exists()

    baseline = trees[("python", "path")]
    for key, snap in trees.items():
        assert snap == baseline, key
