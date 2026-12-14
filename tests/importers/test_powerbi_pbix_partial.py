
import json
import zipfile
from pathlib import Path

import pytest

from core.contracts.source_ast import NodeKind, SourceAST
from core.importers.powerbi import import_powerbi, import_powerbi_pbix_partial

_FIXTURES = Path(__file__).resolve().parent.parent / "fixtures" / "pbi_import"
_PBIX_FIXTURE = _FIXTURES / "synthetic_layout.pbix"


def _walk(node):
    yield node
    for child in node.children:
        yield from _walk(child)


def _build_pbix(tmp_path: Path, layout_bytes: bytes, member: str = "Report/Layout") -> Path:
    target = tmp_path / "demo.pbix"
    with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr(member, layout_bytes)
    return target


def test_pbix_partial_imports_utf16_le_layout_with_bom(tmp_path: Path) -> None:
    layout = {"sections": [{"displayName": "Resumen", "visualContainers": []}]}
    data = json.dumps(layout).encode("utf-16")
    pbix = _build_pbix(tmp_path, data)
    doc = import_powerbi_pbix_partial(pbix)
    assert isinstance(doc, SourceAST)
    assert doc.metadata["mode"] == "partial"
    assert doc.metadata["layout"]["encoding"] == "utf-16-bom"
    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert [p.name for p in pages] == ["Resumen"]
    doc.validate()


def test_pbix_partial_detects_utf16_le_without_bom(tmp_path: Path) -> None:
    layout = {"sections": [{"displayName": "S1", "visualContainers": []}]}
    data = json.dumps(layout).encode("utf-16-le")
    pbix = _build_pbix(tmp_path, data)
    doc = import_powerbi_pbix_partial(pbix)
    assert doc.metadata["layout"]["encoding"] == "utf-16-le"
    assert len([n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]) == 1


def test_pbix_chart_title_uses_bound_properties_unless_authored(tmp_path: Path) -> None:
    from core.importers.powerbi.pbix_partial import import_pbix_report_layout

    single = {
        "visualType": "areaChart",
        "projections": {"Category": [{"queryRef": "x"}], "Y": [{"queryRef": "y"}]},
        "prototypeQuery": {
            "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
            "Select": [
                {"Name": alias, kind: {"Expression": {"SourceRef": {"Source": "s"}}, "Property": name}}
                for alias, kind, name in (("x", "Column", "Month"), ("y", "Measure", "Revenue"))
            ],
        },
    }
    title = {"title": [{"properties": {"text": {"expr": {"Literal": {"Value": "'Sales trend'"}}}}}]}
    visuals = [
        {"config": json.dumps({"name": str(index), "singleVisual": {**single, "vcObjects": objects}})}
        for index, objects in enumerate(({}, title))
    ]
    textbox = {"visualType": "textbox", "vcObjects": title}
    visuals.append({"config": json.dumps({"name": "header", "singleVisual": textbox})})
    layout = {"sections": [{"displayName": "Report", "visualContainers": visuals}]}
    doc, _ = import_pbix_report_layout(
        _build_pbix(tmp_path, json.dumps(layout).encode("utf-16-le")),
        workspace_root=tmp_path, max_archive_files=5, max_expanded_bytes=65536,
    )
    assert [n.name for n in _walk(doc.root) if n.kind is NodeKind.VISUAL] == [
        "Revenue · Month", "Sales trend", "Sales trend",
    ]


def test_pbix_partial_imports_fixture_layout_and_visuals() -> None:
    doc = import_powerbi_pbix_partial(_PBIX_FIXTURE, workspace_root=_FIXTURES.parent)
    layout = doc.metadata["layout"]
    assert layout["member_present"] is True
    assert layout["pages"] == 1
    assert layout["visuals"] == 1
    visuals = [n for n in _walk(doc.root) if n.kind is NodeKind.VISUAL]
    assert len(visuals) == 1
    assert visuals[0].attributes["visual_type"] == "clusteredBarChart"
    assert ":" not in doc.provenance.artifact_path
    doc.validate()


def test_pbix_partial_declares_unsupported_data_model(tmp_path: Path) -> None:
    layout = {"sections": []}
    data = json.dumps(layout).encode("utf-16")
    pbix = _build_pbix(tmp_path, data)
    doc = import_powerbi_pbix_partial(pbix)
    unsupported = doc.metadata["unsupported_elements"]
    data_model = next(u for u in unsupported if u["element"] == "data_model")
    assert data_model["status"] == "unsupported_data_model"
    assert data_model["cause"] == "vertipaq_binary_model"
    assert data_model["member_present"] is False
    node = next(n for n in doc.root.children if n.origin_tag == "data_model")
    assert node.kind is NodeKind.UNKNOWN
    assert node.attributes["status"] == "unsupported_data_model"
    assert not any(n.origin_tag == "table" for n in _walk(doc.root))


def test_pbix_partial_records_missing_layout(tmp_path: Path) -> None:
    pbix = tmp_path / "demo.pbix"
    with zipfile.ZipFile(pbix, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("Metadata", "{}")
    doc = import_powerbi_pbix_partial(pbix)
    assert doc.metadata["layout"]["member_present"] is False
    layout_unsupported = [
        u for u in doc.metadata["unsupported_elements"] if u["element"] == "report_layout"
    ]
    assert layout_unsupported and layout_unsupported[0]["status"] == "missing"
    assert any(
        u["status"] == "unsupported_data_model" for u in doc.metadata["unsupported_elements"]
    )


def test_pbix_partial_unreadable_layout_is_unsupported_with_cause(tmp_path: Path) -> None:
    pbix = _build_pbix(tmp_path, b"\xff\xfe not-json")
    doc = import_powerbi_pbix_partial(pbix)
    entry = next(u for u in doc.metadata["unsupported_elements"] if u["element"] == "report_layout")
    assert entry["status"] == "unsupported"
    assert entry["cause"].startswith("layout_unreadable")


def test_pbix_partial_provenance_and_json_roundtrip() -> None:
    doc1 = import_powerbi_pbix_partial(_PBIX_FIXTURE)
    doc2 = import_powerbi_pbix_partial(_PBIX_FIXTURE)
    assert doc1.provenance.artifact_hash == doc2.provenance.artifact_hash
    assert len(doc1.provenance.artifact_hash) == 64
    assert doc1.to_json() == doc2.to_json()
    assert SourceAST.from_json(doc1.to_json()) == doc1


def test_pbix_partial_rejects_missing_file(tmp_path: Path) -> None:
    with pytest.raises(FileNotFoundError):
        import_powerbi_pbix_partial(tmp_path / "nope.pbix")


def test_pbix_partial_rejects_non_pbix_suffix(tmp_path: Path) -> None:
    other = tmp_path / "demo.zip"
    other.write_bytes(b"PK\x03\x04")
    with pytest.raises(ValueError, match="pbix"):
        import_powerbi_pbix_partial(other)


def test_import_powerbi_accepts_thin_pbix() -> None:
    doc = import_powerbi(_PBIX_FIXTURE)
    assert doc.metadata["mode"] == "layout_only"
    assert doc.metadata["data_model_member_present"] is False
    assert doc.metadata["layout"]["visuals"] == 1


def test_pbit_path_also_decodes_utf16_layout(tmp_path: Path) -> None:
    layout = {"sections": [{"displayName": "P16", "visualContainers": []}]}
    pbit = tmp_path / "demo.pbit"
    with zipfile.ZipFile(pbit, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("Report/Layout", json.dumps(layout).encode("utf-16"))
    doc = import_powerbi(pbit)
    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert [p.name for p in pages] == ["P16"]
