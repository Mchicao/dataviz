
from __future__ import annotations

import hashlib
import json
import zipfile
import zlib
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from typing import TYPE_CHECKING, Any, BinaryIO

from core import rust_core_pbi_analyzers as rust_analyzers
from core.contracts.provenance import OriginKind, ProvenanceRecord
from core.contracts.source_ast import (
    SCHEMA_VERSION,
    NodeKind,
    SourceAST,
    SourceNode,
    stable_node_id,
)
from core.importers.powerbi.importer import (
    _MAX_PBIT_ARCHIVE_FILES,
    _MAX_PBIT_EXPANDED_BYTES,
    _PBIT_READ_CHUNK_BYTES,
    PowerBIImporter,
    _decode_layout_bytes,
    _json_loads,
    _layout_pages,
    _sanitize_path,
)
from core.security.credential_safety import CredentialScanReport, sanitize_json_value, sanitize_text

if TYPE_CHECKING:
    from core.materialize_powerbi import HydrationLimits, PowerBIHydration

_PBI_ORIGIN = OriginKind.POWER_BI

UNSUPPORTED_DATA_MODEL_STATUS = "unsupported_data_model"
_DATA_MODEL_CAUSE = "vertipaq_binary_model"

_PBIX_EXT = ".pbix"
_MAX_ARCHIVE_BYTES = _MAX_PBIT_EXPANDED_BYTES
_MAX_ZIP_DIRECTORY_BYTES = 8 * 1024 * 1024
_MAX_JSON_BYTES = 16 * 1024 * 1024


@contextmanager
def _open_bounded_archive(
    stream: BinaryIO, label: str, *, max_files: int = _MAX_PBIT_ARCHIVE_FILES,
    max_expanded_bytes: int = _MAX_PBIT_EXPANDED_BYTES,
) -> Iterator[zipfile.ZipFile]:
    max_files = min(max_files, _MAX_PBIT_ARCHIVE_FILES)
    max_expanded_bytes = min(max_expanded_bytes, _MAX_PBIT_EXPANDED_BYTES)
    if stream.seek(0, 2) > _MAX_ARCHIVE_BYTES:
        raise ValueError(f"{label} archive exceeds file size budget")
    read_directory = getattr(zipfile, "_EndRecData", None)
    entries_index = getattr(zipfile, "_ECD_ENTRIES_TOTAL", None)
    size_index = getattr(zipfile, "_ECD_SIZE", None)
    if read_directory is None or entries_index is None or size_index is None:
        raise ValueError(f"{label} archive directory preflight unavailable")
    directory = read_directory(stream)
    if directory is None:
        raise zipfile.BadZipFile("ZIP central directory not found")
    if (
        directory[entries_index] > max_files
        or directory[size_index] > _MAX_ZIP_DIRECTORY_BYTES
    ):
        raise ValueError(f"{label} archive exceeds central directory budget")
    with zipfile.ZipFile(stream) as archive:
        members = archive.infolist()
        if len(members) > max_files:
            raise ValueError(f"{label} archive exceeds member count budget")
        if sum(info.file_size for info in members) > max_expanded_bytes:
            raise ValueError(f"{label} archive exceeds expanded size budget")
        yield archive


def _read_archive_json(archive: zipfile.ZipFile, info: zipfile.ZipInfo, label: str) -> bytes:
    if info.file_size > _MAX_JSON_BYTES:
        raise ValueError(f"{label} JSON member exceeds size budget")
    if info.compress_type not in {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED}:
        raise ValueError(f"{label} JSON member uses an unsupported ZIP compression method")
    return PowerBIImporter._read_pbit_member(archive, info, _MAX_JSON_BYTES)


def _hash_archive(stream: BinaryIO) -> str:
    if stream.seek(0, 2) > _MAX_ARCHIVE_BYTES:
        raise ValueError("PBIX archive exceeds file size budget")
    stream.seek(0)
    digest = hashlib.sha256()
    total = 0
    while chunk := stream.read(min(_PBIT_READ_CHUNK_BYTES, _MAX_ARCHIVE_BYTES - total + 1)):
        total += len(chunk)
        if total > _MAX_ARCHIVE_BYTES:
            raise ValueError("PBIX archive exceeds file size budget")
        digest.update(chunk)
    return digest.hexdigest()


def _sanitize_layout(data: dict[str, Any]) -> dict[str, Any]:
    safe, _ = sanitize_json_value(data, source="Report/Layout")
    for section in safe.get("sections", []):
        for visual in section.get("visualContainers", []):
            for key in ("config", "query", "dataTransforms", "filters"):
                embedded = visual.get(key)
                if not isinstance(embedded, str) or not embedded:
                    continue
                try:
                    value = json.loads(embedded)
                except ValueError:
                    continue
                sanitized, report = sanitize_json_value(value, source=f"Report/Layout.{key}")
                if report.redactions:
                    visual[key] = json.dumps(sanitized, ensure_ascii=False)
    return safe


def _pbix_members(archive: zipfile.ZipFile) -> tuple[zipfile.ZipInfo | None, bool]:
    layout = None
    model_present = False
    for member in archive.infolist():
        name = member.filename.replace("\\", "/").lower()
        if name == "report/layout":
            if layout is not None:
                raise ValueError("PBIX archive contains duplicate report layout members")
            layout = member
        elif name == "datamodel":
            if model_present:
                raise ValueError("PBIX archive contains duplicate model members")
            model_present = True
    return layout, model_present


def import_pbix_report_layout(
    path: Path, *, workspace_root: Path | None, max_archive_files: int, max_expanded_bytes: int,
) -> tuple[SourceAST, CredentialScanReport]:
    with path.open("rb") as stream:
        try:
            with _open_bounded_archive(
                stream, "PBIX", max_files=max_archive_files, max_expanded_bytes=max_expanded_bytes,
            ) as archive:
                for info in archive.infolist():
                    name = info.orig_filename.replace("\\", "/").rstrip("/")
                    if (info.flag_bits & 1 or "\0" in name or ":" in name
                            or any(part in {"", ".", ".."} for part in name.split("/"))
                            or name.lower() == "datamodelschema"
                            or (name.lower() == "datamodel" and (
                                info.filename != "DataModel" or info.file_size == 0
                                or info.compress_type not in {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED}
                            ))):
                        raise ValueError("Unsupported PBIX member")
                layout, model_present = _pbix_members(archive)
                if layout is None:
                    raise ValueError("Missing PBIX report layout")
                skipped = sum(not info.is_dir() for info in archive.infolist()) - 1
                text, encoding = _decode_layout_bytes(_read_archive_json(archive, layout, "PBIX"))
        except (zipfile.BadZipFile, zlib.error, NotImplementedError, EOFError) as exc:
            raise ValueError("Invalid PBIX archive") from exc
        digest = _hash_archive(stream)

    projected = rust_analyzers.result_as(rust_analyzers.execute(
        "pbix_report_layout", {"name": path.stem, "layout_json": text},
    ), dict)
    safe, report = sanitize_json_value(projected, source="Report/Layout")
    root = SourceNode.from_dict(safe)
    if len(root.children) != 1 or root.children[0].origin_tag != "report_layout":
        raise rust_analyzers.RustCorePbiAnalyzersError("Missing projected report layout")
    pages = [node for node in root.children[0].children if node.kind is NodeKind.PAGE]
    page_ids = {page.attributes["page_id"] for page in pages}
    if not pages or len(page_ids) != len(pages):
        raise ValueError("Missing or ambiguous PBIX pages")
    doc = SourceAST(
        origin_kind=_PBI_ORIGIN, root=root,
        provenance=ProvenanceRecord(
            artifact_path=_sanitize_path(path, workspace_root), artifact_hash=digest,
            origin=_PBI_ORIGIN.value,
        ),
        metadata={
            "source_name": root.name, "format": "pbix", "mode": "layout_only",
            "data_model_member_present": model_present,
            "layout": {"encoding": encoding, "pages": len(pages),
                       "visuals": sum(n.kind is NodeKind.VISUAL for p in pages for n in p.children)},
        },
    )
    doc.validate()
    return doc, replace(report, scanned_files=1, skipped_files=skipped)


def import_pbix_with_security(
    importer: PowerBIImporter, limits: HydrationLimits | None = None,
) -> tuple[SourceAST, CredentialScanReport, PowerBIHydration]:
    from core.materialize_powerbi import HydrationLimits, PowerBIHydration

    path = importer.source_path
    if path.suffix.lower() != _PBIX_EXT or not path.is_file():
        raise ValueError("Expected a PBIX file")
    doc, report = import_pbix_report_layout(
        path, workspace_root=importer.workspace_root, max_archive_files=importer.max_archive_files,
        max_expanded_bytes=importer.max_expanded_bytes,
    )
    if not doc.metadata["data_model_member_present"]:
        return doc, report, PowerBIHydration({}, {}, None)

    from core.importers.powerbi.pbix_model import decode_pbix_model

    model, hydration = decode_pbix_model(path, limits or HydrationLimits())
    safe, scan = _verify_model_scan(model, hydration.model_scan)
    for table in safe["tables"]:
        if not table["columns"]:
            continue
        dataset = hydration.datasets[table["name"]]
        whole_days = getattr(dataset, "whole_day_columns", None)
        for column in table["columns"]:
            name = column["name"]
            if column["dataType"] == "dateTime":
                if whole_days is not None:
                    if name in whole_days:
                        column["snapshotWholeDays"] = True
                elif dataset.rows and all(
                    isinstance(value := row[name], str) and value.endswith("T00:00:00") for row in dataset.rows
                ):
                    column["snapshotWholeDays"] = True
    invalid_measures = [
        {"table": table["name"], "name": measure["name"], "reason": measure["invalidReason"]}
        for table in safe["tables"]
        for measure in table.get("measures", ())
        if isinstance(measure, dict) and "invalidReason" in measure
    ]
    model_node = importer.tom_model_node(safe)
    root = replace(
        doc.root, children=(*doc.root.children, model_node),
        attributes={**doc.root.attributes, "mode": "vertipaq"},
    )
    metadata = {**doc.metadata, "mode": "vertipaq"}
    if invalid_measures:
        metadata["invalid_measures"] = invalid_measures
    doc = replace(doc, root=root, metadata=metadata)
    doc.validate()
    merged = CredentialScanReport(
        tuple(dict.fromkeys(report.findings + scan.findings)),
        scanned_files=2, redactions=report.redactions + scan.redactions,
        skipped_files=report.skipped_files - 1,
    )
    return doc, merged, hydration


def _verify_model_scan(
    model: dict[str, Any], previous: CredentialScanReport,
) -> tuple[dict[str, Any], CredentialScanReport]:
    safe, scan = sanitize_json_value(model, source="DataModel")
    return safe, replace(
        previous, findings=tuple(dict.fromkeys(previous.findings + scan.findings)),
        redactions=previous.redactions + (scan.redactions if safe != model else 0),
    )


def import_pbix(
    path: Path, *, workspace_root: Path | None = None, limits: HydrationLimits | None = None,
) -> tuple[SourceAST, PowerBIHydration]:
    doc, _, hydration = import_pbix_with_security(PowerBIImporter(path, workspace_root), limits)
    return doc, hydration


def import_powerbi_pbix_partial(
    source_path: str | Path,
    *,
    workspace_root: str | Path | None = None,
) -> SourceAST:
    path = Path(source_path).resolve()
    if not path.exists():
        raise FileNotFoundError(f"Source artifact not found: {source_path}")
    if path.suffix.lower() != _PBIX_EXT:
        raise ValueError(f"import_powerbi_pbix_partial expects a .pbix file, got: {path.name}")

    data = None
    unsupported: list[dict[str, Any]] = []
    data_model_member_present = False
    layout_meta: dict[str, Any] = {
        "member_present": False,
        "encoding": None,
        "pages": 0,
        "visuals": 0,
    }

    with path.open("rb") as stream:
        artifact_hash = _hash_archive(stream)
        try:
            with _open_bounded_archive(stream, "PBIX") as zf:
                layout, data_model_member_present = _pbix_members(zf)
                if layout is not None:
                    layout_meta["member_present"] = True
                    raw_layout = _read_archive_json(zf, layout, "PBIX")
                else:
                    raw_layout = None
                if raw_layout is not None:
                    try:
                        text, encoding = _decode_layout_bytes(raw_layout)
                        layout_meta["encoding"] = encoding
                        data = _json_loads(text, "Report/Layout")
                        if not isinstance(data, dict):
                            raise ValueError("Report/Layout must contain a JSON object")
                        data = _sanitize_layout(data)
                    except (AttributeError, TypeError, ValueError, RecursionError) as exc:
                        data = None
                        unsupported.append(
                            {
                                "element": "report_layout",
                                "status": "unsupported",
                                "cause": f"layout_unreadable: {type(exc).__name__}",
                            }
                        )
        except zipfile.BadZipFile as exc:
            unsupported.append(
                {
                    "element": "report_layout",
                    "status": "unsupported",
                    "cause": f"bad_zip_file: {type(exc).__name__}",
                }
            )

    name, _ = sanitize_text(path.stem, source="source_name")
    root, raw_metadata = rust_analyzers.dispatch(
        "pbix_partial_build_ast",
        lambda: _build_partial_ast_python(path.stem, name, data, layout_meta, unsupported, data_model_member_present),
        lambda: _build_partial_ast_rust(path.stem, name, data, layout_meta, unsupported, data_model_member_present),
    )
    provenance_path, _ = sanitize_text(
        _sanitize_path(path, Path(workspace_root) if workspace_root else None),
        source="artifact_path",
    )
    metadata, _ = sanitize_json_value(raw_metadata, source="metadata")
    doc = SourceAST(
        schema_version=SCHEMA_VERSION,
        origin_kind=_PBI_ORIGIN,
        root=root,
        provenance=ProvenanceRecord(
            artifact_path=provenance_path,
            artifact_hash=artifact_hash,
            origin=_PBI_ORIGIN.value,
        ),
        metadata=metadata,
    )
    doc.validate()
    return doc


def _build_partial_ast_python(
    stem: str,
    name: str,
    data: dict[str, Any] | None,
    layout_meta: dict[str, Any],
    unsupported: list[dict[str, Any]],
    data_model_member_present: bool,
) -> tuple[SourceNode, dict[str, Any]]:
    children: list[SourceNode] = []
    layout_meta = layout_meta.copy()
    unsupported = unsupported.copy()
    if data is not None:
        try:
            pages = _layout_pages(data, "pbix_section")
            children.append(SourceNode(
                node_id=stable_node_id(_PBI_ORIGIN, "pbix", stem, "report_layout"),
                kind=NodeKind.DATASOURCE,
                origin_kind=_PBI_ORIGIN,
                origin_tag="report_layout",
                name="ReportLayout",
                attributes={"format": "layout"},
                children=tuple(pages),
                raw_payload=data or None,
            ))
            layout_meta["pages"] = len(pages)
            layout_meta["visuals"] = sum(len(page.children) for page in pages)
        except (AttributeError, TypeError, ValueError, RecursionError) as exc:
            unsupported.append({
                "element": "report_layout", "status": "unsupported",
                "cause": f"layout_unreadable: {type(exc).__name__}",
            })

    if not layout_meta["member_present"] and not any(
        u["element"] == "report_layout" for u in unsupported
    ):
        unsupported.append(
            {
                "element": "report_layout",
                "status": "missing",
                "cause": "report_layout_member_absent",
            }
        )

    unsupported.append(
        {
            "element": "data_model",
            "status": UNSUPPORTED_DATA_MODEL_STATUS,
            "cause": _DATA_MODEL_CAUSE,
            "detail": "El modo parcial de PBIX conserva el diseño del informe sin leer el modelo binario VertiPaq.",
            "member_present": data_model_member_present,
        }
    )
    children.append(
        SourceNode(
            node_id=stable_node_id(_PBI_ORIGIN, "pbix", stem, "data_model"),
            kind=NodeKind.UNKNOWN,
            origin_kind=_PBI_ORIGIN,
            origin_tag="data_model",
            name="DataModel",
            attributes={
                "status": UNSUPPORTED_DATA_MODEL_STATUS,
                "cause": _DATA_MODEL_CAUSE,
            },
        )
    )

    root = SourceNode(
        node_id=stable_node_id(_PBI_ORIGIN, "pbix", name),
        kind=NodeKind.DOCUMENT,
        origin_kind=_PBI_ORIGIN,
        origin_tag="pbix",
        name=name,
        attributes={"format": "pbix", "mode": "partial"},
        children=tuple(children),
    )
    return root, {
        "source_name": name, "format": "pbix", "mode": "partial",
        "layout": layout_meta, "unsupported_elements": unsupported,
    }


def _build_partial_ast_rust(
    stem: str,
    name: str,
    data: dict[str, Any] | None,
    layout_meta: dict[str, Any],
    unsupported: list[dict[str, Any]],
    data_model_member_present: bool,
) -> tuple[SourceNode, dict[str, Any]]:
    node_ids = {} if name == stem else {
        tag: stable_node_id(_PBI_ORIGIN, "pbix", stem, tag)
        for tag in ("report_layout", "data_model")
    }
    result = rust_analyzers.result_as(rust_analyzers.execute("pbix_partial_build_ast", {
        "name": name, "node_ids": node_ids, "sanitized_layout": data, "layout_meta": layout_meta,
        "unsupported": unsupported, "data_model_member_present": data_model_member_present,
    }), dict)
    return (
        SourceNode.from_dict(rust_analyzers.result_as(result.get("root"), dict)),
        rust_analyzers.result_as(result.get("metadata"), dict),
    )

__all__ = ["UNSUPPORTED_DATA_MODEL_STATUS", "import_pbix", "import_pbix_with_security", "import_powerbi_pbix_partial"]
