
from __future__ import annotations

import hashlib
import json
import tempfile
from collections.abc import Mapping
from datetime import date
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING, Any
from zipfile import BadZipFile, ZipFile

from apps.dataviz_service.contracts import Job, SanitizedServiceError
from apps.dataviz_service.job_worker import CheckpointWriter, JobHandlerResult, VersionJobCompletion
from apps.dataviz_service.runtime import relative_dates
from apps.dataviz_service.runtime.errors import (
    DataVizRuntimeError,
    OpaqueDAXExecutionUnavailableError,
)
from apps.dataviz_service.runtime.materializer import materialize_runtime_results
from apps.dataviz_service.storage.backend import ObjectBackend, StreamingObjectBackend
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import SemanticModel, walk_expression
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi import PowerBIImporter, import_powerbi_with_security
from core.importers.powerbi.pbix_partial import import_pbix_with_security
from core.rust_core_pbi_analyzers import RustCorePbiAnalyzersError
from core.security.credential_safety import (
    CredentialFinding,
    CredentialScanReport,
    sanitize_json_value,
    scan_artifact,
)

if TYPE_CHECKING:
    from core.materialize_powerbi import EmbeddedMDecoder, HydrationLimits, PowerBIHydration


class InvalidMigrationInput(SanitizedServiceError):
    def __init__(self, message: str = "The migration input is invalid.") -> None:
        super().__init__(message, status_code=422, error_code="INVALID_MIGRATION_INPUT")


class SourceSecurityPolicyUnsupported(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "The source contains a security policy that requires manual review before migration.",
            status_code=422,
            error_code="SOURCE_SECURITY_POLICY_UNSUPPORTED",
        )


class PBIXExtractionUnavailable(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "The PBIX import worker is unavailable.",
            status_code=503,
            error_code="PBIX_EXTRACTION_UNAVAILABLE",
        )


class PBIXExtractionFailed(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "The embedded PBIX model could not be decoded within the import limits.",
            status_code=422,
            error_code="PBIX_EXTRACTION_FAILED",
        )


class EmbeddedMDecoderFailed(SanitizedServiceError):
    def __init__(self) -> None:
        super().__init__(
            "The configured embedded M decoder did not complete; retry the import later.",
            status_code=503,
            error_code="EMBEDDED_M_DECODER_FAILED",
        )


def _source_security_nodes(source_ast: SourceAST) -> tuple[SourceNode, ...]:
    from core.migration_pipeline import source_security_nodes

    return source_security_nodes(source_ast)


def _reject_untranslated_source_security(source_ast: SourceAST) -> None:
    if _source_security_nodes(source_ast):
        raise SourceSecurityPolicyUnsupported()


def _sanitize_tableau_node(
    node: SourceNode,
    *,
    findings: list[CredentialFinding],
    source_prefix: str = "",
) -> tuple[SourceNode, int]:
    redactions = 0
    if node.kind is NodeKind.RELATIONSHIP or node.origin_tag in {"relation", "connection"}:
        safe_attrs, attr_report = sanitize_json_value(
            dict(node.attributes), source=f"{source_prefix}.attributes"
        )
        findings.extend(attr_report.findings)
        redactions += attr_report.redactions
    else:
        safe_attrs = dict(node.attributes)
    if node.raw_payload is not None:
        safe_payload, payload_report = sanitize_json_value(
            dict(node.raw_payload), source=f"{source_prefix}.raw_payload"
        )
        findings.extend(payload_report.findings)
        redactions += payload_report.redactions
    else:
        safe_payload = None
    safe_children_list: list[SourceNode] = []
    for child in node.children:
        safe_child, child_redactions = _sanitize_tableau_node(
            child, findings=findings, source_prefix=f"{source_prefix}.{child.name}"
        )
        safe_children_list.append(safe_child)
        redactions += child_redactions
    return (
        SourceNode(
            node_id=node.node_id,
            kind=node.kind,
            origin_kind=node.origin_kind,
            origin_tag=node.origin_tag,
            name=node.name,
            attributes=safe_attrs,
            raw_payload=safe_payload,
            children=tuple(safe_children_list),
        ),
        redactions,
    )


def _sanitize_tableau_ast(source_ast: SourceAST) -> tuple[SourceAST, CredentialScanReport]:
    findings: list[CredentialFinding] = []
    safe_root, redactions = _sanitize_tableau_node(
        source_ast.root, findings=findings, source_prefix=source_ast.root.name
    )
    safe_metadata, meta_report = sanitize_json_value(dict(source_ast.metadata), source="metadata")
    findings.extend(meta_report.findings)
    redactions += meta_report.redactions
    sanitized = SourceAST(
        schema_version=source_ast.schema_version,
        origin_kind=source_ast.origin_kind,
        root=safe_root,
        provenance=source_ast.provenance,
        metadata=safe_metadata,
    )
    sanitized.validate()
    return sanitized, CredentialScanReport(tuple(dict.fromkeys(findings)), redactions=redactions)


def _materialize_json_results(
    plan: RenderPlan,
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    *,
    query_runner: Any = None,
    anchor: date | None = None,
) -> dict[str, Any]:
    from apps.dataviz_service.server import JsonModelEncoder

    return JsonModelEncoder.encode(
        materialize_runtime_results(plan, model, datasets, query_runner=query_runner, anchor=anchor)
    )


class TableauMigrationHandler:

    def __init__(
        self,
        object_store: ObjectBackend,
        *,
        max_source_bytes: int = 512 * 1024 * 1024,
        max_runtime_rows: int = 1_000_000,
    ) -> None:
        if max_source_bytes <= 0:
            raise ValueError("max_source_bytes must be positive")
        if max_runtime_rows <= 0:
            raise ValueError("max_runtime_rows must be positive")
        self.object_store = object_store
        self.max_source_bytes = max_source_bytes
        self.max_runtime_rows = max_runtime_rows

    def __call__(
        self,
        job: Job,
        input_payload: Mapping[str, Any],
        checkpoint: CheckpointWriter,
        resume: Mapping[str, Any] | None = None,
    ) -> JobHandlerResult:
        source_key = validate_migration_source(
            job.tenant_id, job.project_id, input_payload.get("source_key"),
            input_payload.get("source_actor_id"),
        )
        source_name = str(input_payload.get("source_name", ""))
        suffix = Path(source_name).suffix.lower()
        if suffix not in {".twb", ".twbx"}:
            raise InvalidMigrationInput("The source must be a Tableau TWB or TWBX file.")

        from core.compilers.ast_render_plan import compile_source_ast
        from core.compilers.pbip import PBIPAdapter
        from core.importers.tableau import TableauImporter, open_tableau_package
        from core.materialize_tableau import materialize_tableau_datasets

        with tempfile.TemporaryDirectory(prefix="dataviz-job-") as temporary:
            source_path = Path(temporary) / f"source{suffix}"
            _download_source(self.object_store, source_key, source_path, self.max_source_bytes)
            with open_tableau_package(source_path) as package:
                scan_target = (
                    package.data_root
                    if package.workbook_path != source_path
                    and package.data_root.is_dir()
                    and package.data_root in package.workbook_path.parents
                    else package.workbook_path
                )
                file_report = scan_artifact(scan_target)
                raw_source_ast = TableauImporter(
                    source_path, workspace_root=temporary
                ).import_package(package)
                source_ast, ast_report = _sanitize_tableau_ast(raw_source_ast)
                credential_report = CredentialScanReport(
                    tuple(dict.fromkeys(file_report.findings + ast_report.findings)),
                    scanned_files=file_report.scanned_files,
                    redactions=file_report.redactions + ast_report.redactions,
                    skipped_files=file_report.skipped_files,
                )
                _reject_untranslated_source_security(source_ast)
                checkpoint({"step": "source_ast"})
                compilation = compile_source_ast(source_ast)
                checkpoint({"step": "neutral_ir"})
                datasets = materialize_tableau_datasets(
                    source_ast, package, max_rows=self.max_runtime_rows
                )
                runtime_results = _materialize_json_results(
                    RenderPlan.from_dict(compilation.render_plan.body),
                    compilation.semantic_model,
                    datasets,
                )
                serving = _serving_metadata(source_ast, datasets)
                runtime_results["serving"] = serving
                checkpoint({"step": "runtime_results"})
                display_name = str(input_payload.get("display_name") or Path(source_name).stem)
                project = PBIPAdapter(
                    datasets=datasets,
                    origin="tableau",
                    presentation=compilation.presentation_ir,
                    interaction=compilation.interaction_ir,
                    display_name=display_name,
                    relationship_strategy=_tableau_relationship_strategy(source_ast, datasets),
                ).build_project(compilation.semantic_model)

        prefix = (
            f"{job.tenant_id}/projects/{job.project_id}/versions/{job.version_id}"
            f"/staging/{job.id}"
        )
        neutral = {
            "source_ast.json": source_ast.to_json(indent=None),
            "semantic_model.json": compilation.semantic_model.to_json(indent=None),
            "capability_report.json": compilation.capability_report.to_json(indent=None),
            "presentation_ir.json": compilation.presentation_ir.to_json(indent=None),
            "interaction_ir.json": compilation.interaction_ir.to_json(indent=None),
            "render_plan.json": json.dumps(compilation.render_plan.body, sort_keys=True),
            "runtime_results.json": json.dumps(runtime_results, sort_keys=True),
            "security_scan.json": json.dumps(credential_report.to_dict(), sort_keys=True),
        }
        keys: list[str] = []
        for name, content in neutral.items():
            key = f"{prefix}/neutral/{name}"
            _put_immutable(self.object_store, key, content.encode("utf-8"))
            keys.append(key)
        for artifact in project.files:
            key = f"{prefix}/pbip/{artifact.relative_path}"
            _put_immutable(self.object_store, key, artifact.content.encode("utf-8"))
            keys.append(key)
        checkpoint({"step": "staged", "artifact_count": len(keys)})
        return VersionJobCompletion(
            result={
                "artifact_keys": keys,
                "runtime_materialized": True,
                "serving": serving,
                "cache": {"kind": "idempotency_result", "resumed": resume is not None},
                "credential_scan": credential_report.to_dict(),
            },
            materialization={
                "render_plan": compilation.render_plan.body,
                "runtime_results": runtime_results,
                "datasets": datasets,
                "semantic_model": compilation.semantic_model,
                "presentation_ir": compilation.presentation_ir,
                "interaction_ir": compilation.interaction_ir,
                "credential_scan": credential_report.to_dict(),
            },
        )


class PowerBIMigrationHandler:

    def __init__(
        self,
        object_store: ObjectBackend,
        *,
        max_source_bytes: int = 512 * 1024 * 1024,
        max_archive_files: int = 20_000,
        max_expanded_bytes: int = 2 * 1024 * 1024 * 1024,
        embedded_m_decoder: EmbeddedMDecoder | None = None,
        hydration_limits: HydrationLimits | None = None,
    ) -> None:
        if (
            max_source_bytes <= 0
            or max_archive_files <= 0
            or max_expanded_bytes <= 0
        ):
            raise ValueError("Power BI migration limits must be positive")
        self.object_store = object_store
        self.max_source_bytes = max_source_bytes
        self.max_archive_files = max_archive_files
        self.max_expanded_bytes = max_expanded_bytes
        self.embedded_m_decoder = embedded_m_decoder
        self.hydration_limits = hydration_limits

    def _model_cache(self, workspace: Path) -> Path | None:
        return PowerBIImporter(
            _locate_powerbi_project(workspace / "powerbi-project"), workspace_root=workspace,
            max_archive_files=self.max_archive_files, max_expanded_bytes=self.max_expanded_bytes,
        ).pbip_model_cache()

    def _import_source(self, source: Path) -> tuple[SourceAST, CredentialScanReport, PowerBIHydration | None]:
        workspace = source.parent
        expanded = workspace / "powerbi-project"
        if source.suffix == ".pbit":
            _validate_pbit_archive(
                source, max_files=self.max_archive_files, max_expanded_bytes=self.max_expanded_bytes,
            )
            import_path = source
        elif source.suffix == ".pbix":
            from core.importers.powerbi.pbix_model import PbixModelError

            try:
                importer = PowerBIImporter(
                    source, workspace_root=workspace, max_archive_files=self.max_archive_files,
                    max_expanded_bytes=self.max_expanded_bytes,
                )
                return import_pbix_with_security(importer, self.hydration_limits)
            except RustCorePbiAnalyzersError as exc:
                raise PBIXExtractionUnavailable() from exc
            except PbixModelError as exc:
                if exc.reason == "pbix_model_security":
                    raise SourceSecurityPolicyUnsupported() from exc
                if exc.reason == "pbix_model_worker_failed":
                    raise PBIXExtractionUnavailable() from exc
                raise PBIXExtractionFailed() from exc
            except ValueError as exc:
                raise InvalidMigrationInput("The PBIX archive is invalid or unsupported.") from exc
        else:
            _extract_powerbi_archive(
                source, expanded, max_files=self.max_archive_files, max_expanded_bytes=self.max_expanded_bytes,
            )
            import_path = _locate_powerbi_project(expanded)
        doc, report = import_powerbi_with_security(
            import_path, workspace_root=workspace, max_archive_files=self.max_archive_files,
            max_expanded_bytes=self.max_expanded_bytes,
        )
        return doc, report, None

    def __call__(
        self,
        job: Job,
        input_payload: Mapping[str, Any],
        checkpoint: CheckpointWriter,
        resume: Mapping[str, Any] | None = None,
    ) -> JobHandlerResult:
        source_key = validate_migration_source(
            job.tenant_id, job.project_id, input_payload.get("source_key"),
            input_payload.get("source_actor_id"),
        )
        source_name = str(input_payload.get("source_name", ""))
        suffix = Path(source_name).suffix.lower()
        if suffix not in {".pbit", ".pbix", ".zip"}:
            raise InvalidMigrationInput(
                "Power BI imports require PBIX, PBIT, or a ZIP containing one PBIP/PbixProj project."
            )
        from core.compilers.powerbi import compile_powerbi_render_plan
        from core.importers.powerbi.pbip_cache import hydrate_pbip_model_cache
        from core.materialize_powerbi import DecoderUnavailable, hydrate_powerbi_datasets

        with tempfile.TemporaryDirectory(prefix="dataviz-job-") as temporary:
            temporary_path = Path(temporary)
            source_path = temporary_path / f"source{suffix}"
            _download_source(self.object_store, source_key, source_path, self.max_source_bytes)
            source_ast, credential_report, hydration = self._import_source(source_path)
            layout_only = source_ast.metadata.get("mode") == "layout_only"
            _reject_untranslated_source_security(source_ast)
            checkpoint({"step": "source_ast"})
            compilation = compile_powerbi_render_plan(source_ast)
            checkpoint({"step": "neutral_ir"})

            render_plan_body = compilation.render_plan.body
            if layout_only:
                datasets = {}
                runtime_results, serving = _pbix_layout_runtime(RenderPlan.from_dict(render_plan_body))
            else:
                try:
                    if hydration is None:
                        hydration = hydrate_pbip_model_cache(
                            source_ast,
                            self._model_cache(temporary_path) if suffix == ".zip" else None,
                            hydrate_powerbi_datasets(
                                source_ast, self.embedded_m_decoder, self.hydration_limits
                            ),
                            self.hydration_limits,
                        )
                except DecoderUnavailable as exc:
                    raise EmbeddedMDecoderFailed() from exc
                datasets = hydration.datasets
                if datasets:
                    render_plan_body, runtime_results = _hydrated_powerbi_runtime(compilation, hydration)
                else:
                    runtime_results = _unmaterialized_powerbi_runtime(
                        RenderPlan.from_dict(render_plan_body), compilation.semantic_model,
                        decoder_missing=any(
                            status.reason == "decoder_not_configured" for status in hydration.sources.values()
                        ),
                    )
                serving = _powerbi_serving(hydration, runtime_results, vertipaq=suffix == ".pbix")
            if suffix == ".pbix":
                render_plan_body = {**render_plan_body, "metadata": {
                    **render_plan_body.get("metadata", {}), "origin": "power_bi",
                    "page_titles": {p.page_id: p.display_name or p.name for p in compilation.presentation_ir.pages},
                }}
            checkpoint({"step": "runtime_results"})

        prefix = (
            f"{job.tenant_id}/projects/{job.project_id}/versions/{job.version_id}"
            f"/staging/{job.id}"
        )
        diagnostics = [
            {"code": "POWER_BI_IMPORT_NOTE", "severity": "warning", "message": note}
            for note in compilation.notes
        ]
        diagnostics.extend(runtime_results["diagnostics"])
        neutral = {
            "source_ast.json": source_ast.to_json(indent=None),
            "semantic_model.json": compilation.semantic_model.to_json(indent=None),
            "presentation_ir.json": compilation.presentation_ir.to_json(indent=None),
            "interaction_ir.json": compilation.interaction_ir.to_json(indent=None),
            "render_plan.json": json.dumps(render_plan_body, sort_keys=True),
            "runtime_results.json": json.dumps(runtime_results, sort_keys=True),
            "migration_diagnostics.json": json.dumps(diagnostics, sort_keys=True),
            "security_scan.json": json.dumps(credential_report.to_dict(), sort_keys=True),
        }
        keys: list[str] = []
        for name, content in neutral.items():
            key = f"{prefix}/neutral/{name}"
            _put_immutable(self.object_store, key, content.encode("utf-8"))
            keys.append(key)
        checkpoint({"step": "staged", "artifact_count": len(keys)})
        return VersionJobCompletion(
            result={
                "artifact_keys": keys,
                "runtime_materialized": serving["mode"] == "extract",
                "serving": serving,
                "diagnostic_count": len(diagnostics),
                "export_status": (
                    "not_generated"
                    if serving["mode"] == "extract"
                    else "not_generated_layout_only" if layout_only else "not_generated_external_data"
                ),
                "cache": {"kind": "idempotency_result", "resumed": resume is not None},
                "credential_scan": credential_report.to_dict(),
            },
            materialization={
                "render_plan": render_plan_body,
                "runtime_results": runtime_results,
                "datasets": datasets,
                "semantic_model": compilation.semantic_model,
                "presentation_ir": compilation.presentation_ir,
                "interaction_ir": compilation.interaction_ir,
                "credential_scan": credential_report.to_dict(),
            },
        )


def _put_immutable(store: ObjectBackend, key: str, payload: bytes) -> None:
    if store.put_if_absent(key, payload):
        return
    try:
        existing = store.get(key)
    except Exception as exc:
        raise SanitizedServiceError(
            "An immutable migration artifact already exists.",
            status_code=409,
            error_code="ARTIFACT_IMMUTABLE",
        ) from exc
    if existing != payload:
        raise SanitizedServiceError(
            "An immutable migration artifact already exists.",
            status_code=409,
            error_code="ARTIFACT_IMMUTABLE",
        )


def _pbix_layout_runtime(plan: RenderPlan) -> tuple[dict[str, Any], dict[str, Any]]:
    visuals = {visual.name: _data_unavailable("data_model_absent") for visual in plan.visuals}
    if not visuals or len(visuals) != len(plan.visuals):
        raise InvalidMigrationInput("The PBIX report has missing or ambiguous visual identities.")
    serving = {
        "mode": "layout_only", "extractor": "rust_pbix_layout", "data_model_member_present": False,
        "materialized_datasources": [], "cache": "idempotency_result",
        "visuals": {"total": len(visuals), "data_unavailable": len(visuals)},
    }
    return {
        "schema_version": "2.0.0", "visuals": visuals, "forecast_models": {},
        "diagnostics": [{
            "code": "PBIX_LAYOUT_ONLY", "severity": "warning",
            "message": "Only report layout was imported. Data, calculations and model security were not imported.",
        }],
    }, serving


def _unmaterialized_powerbi_runtime(
    plan: RenderPlan, model: SemanticModel, *, decoder_missing: bool = False
) -> dict[str, Any]:
    opaque_metrics = {metric.name for metric in model.metrics if metric.expression.kind == "opaque"}
    visuals: dict[str, dict[str, object]] = {}
    requires_dax = False
    for visual in plan.visuals:
        measure_refs = {
            reference.partition(":")[2]
            for reference in visual.data_roles.values()
            if reference.startswith("measure:")
        }
        if visual.query is not None:
            measure_refs.update(
                node.name
                for item in visual.query.select
                for node in walk_expression(item.expression)
                if node.kind == "measure_ref"
            )
        state: dict[str, object] = {
            "status": "data_unavailable",
            "reason": "decoder_not_configured" if decoder_missing else "external_datasource_requires_connector",
        }
        if measure_refs & opaque_metrics:
            state["required_capabilities"] = ["dax_execution"]
            requires_dax = True
        visuals[visual.name] = state

    diagnostics: list[dict[str, str]] = [
        {
            "code": "DECODER_NOT_CONFIGURED" if decoder_missing else "EXTERNAL_DATA_REQUIRED",
            "severity": "warning",
            "message": (
                "Power BI partitions were not evaluated because the embedded M decoder is not configured."
                if decoder_missing else
                "Power BI model metadata imported; runtime data requires a configured connector."
            ),
        }
    ]
    if requires_dax:
        diagnostics.append(
            {
                "code": "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
                "severity": "warning",
                "message": (
                    "One or more visuals require opaque DAX execution; the neutral runtime "
                    "will not evaluate it without an authorized DAX execution capability."
                ),
            }
        )
    return {
        "schema_version": "2.0.0",
        "visuals": visuals,
        "forecast_models": {},
        "diagnostics": diagnostics,
    }


def _data_unavailable(reason: str) -> dict[str, object]:
    return {"status": "data_unavailable", "reason": reason}


_MAX_PYTHON_FALLBACK_ROWS = 1_000_000


class _LocalParquetStore:
    def __init__(self, paths: Mapping[str, Path], max_snapshot_bytes: int) -> None:
        self._paths = paths
        self.max_snapshot_bytes = max_snapshot_bytes

    def evict_tenant(self, tenant_id: str) -> None:
        return None

    def query_files(
        self,
        manifest: Any,
        directory: Path,
        *,
        manifest_sha256: str | None,
        deadline: float,
    ) -> Any:
        from contextlib import nullcontext

        from apps.dataviz_service.storage.snapshots import StagedSnapshot

        return nullcontext(StagedSnapshot((self._paths[manifest.datasource],), None))


def _make_parquet_query_runner(
    model: SemanticModel,
    datasets: Mapping[str, Dataset],
    duck: Any,
) -> Any:
    from dataclasses import asdict

    from apps.dataviz_service.runtime.duckdb_executor import (
        QueryDeadlineExceededError,
        UnsupportedQueryError,
    )
    from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
    from apps.dataviz_service.runtime.executor import QueryExecutor
    from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups
    from apps.dataviz_service.storage.postgres import (
        DatasetFileReference,
        DatasetManifest,
        DatasetPhysicalField,
    )
    from apps.dataviz_service.storage.snapshots import canonical_json
    from core.materialize_powerbi import ParquetDataset

    tenant_id = "pbix-local"
    manifests: dict[str, tuple[DatasetManifest, str]] = {}
    paths: dict[str, Path] = {}
    max_bytes = 4 * 1024**3
    for name, dataset in datasets.items():
        if not isinstance(dataset, ParquetDataset):
            continue
        fields = tuple(
            DatasetPhysicalField(col, kind, True)
            for col, kind in zip(dataset.columns, dataset.column_types, strict=True)
        )
        file_ref = DatasetFileReference(
            f"tenants/{tenant_id}/datasets/blobs/sha256/{dataset.file_sha256[:2]}/{dataset.file_sha256}.parquet",
            dataset.file_sha256,
            dataset.file_bytes,
            dataset.row_count,
        )
        manifest = DatasetManifest(
            tenant_id,
            name,
            fields,
            dataset.file_sha256,
            (file_ref,),
            dataset.row_count,
            (),
        )
        digest = hashlib.sha256(canonical_json(asdict(manifest))).hexdigest()
        manifests[name] = (manifest, digest)
        paths[name] = dataset.parquet_path
        max_bytes = max(max_bytes, dataset.file_bytes)
    storage = _LocalParquetStore(paths, max_bytes)
    fallback_executor = QueryExecutor(model)

    def run_query(query: Any) -> Dataset:
        dataset = datasets.get(query.from_datasource)
        if dataset is None:
            raise RuntimeMaterializationError(
                f"Datasource {query.from_datasource!r} is not materialized"
            )
        if model.relationships:
            lookup = plan_lookups(model, query)
            if lookup is not None:
                if any(owner not in datasets for owner, _ in lookup.physical):
                    raise RuntimeMaterializationError("Relationship datasource is not materialized")
                if all(entity in manifests for entity in lookup.entities):
                    parameters = {p.name: p.default_value for p in model.parameters}
                    try:
                        return duck.execute_relationships(
                            tenant_id=tenant_id,
                            plan=lookup,
                            sources={entity: manifests[entity] for entity in lookup.entities},
                            parameters=parameters,
                            principal=None,
                            rls_roles=frozenset(),
                            storage=storage,
                        )
                    except UnsupportedQueryError:
                        pass
                    except (QueryDeadlineExceededError, RuntimeError) as exc:
                        raise RuntimeMaterializationError(str(exc)) from exc
                total_rows = sum(len(datasets[entity].rows) for entity in lookup.entities)
                if total_rows > _MAX_PYTHON_FALLBACK_ROWS:
                    raise RuntimeMaterializationError(
                        "Relationship query outside DuckDB subset exceeds row fallback limit."
                    )
                joined = materialize_lookups(lookup, datasets)
                return QueryExecutor(parameters=fallback_executor.parameters).execute(
                    lookup.query, joined
                )
        if query.from_datasource in manifests:
            manifest, digest = manifests[query.from_datasource]
            try:
                return duck.execute_snapshot(
                    tenant_id=tenant_id,
                    version_id="pbix-local",
                    query=query,
                    model=model,
                    principal=None,
                    rls_roles=frozenset(),
                    storage=storage,
                    manifest=manifest,
                    dataset_name=dataset.name,
                    manifest_sha256=digest,
                )
            except UnsupportedQueryError:
                pass
            except (QueryDeadlineExceededError, RuntimeError) as exc:
                raise RuntimeMaterializationError(str(exc)) from exc
        if len(dataset.rows) > _MAX_PYTHON_FALLBACK_ROWS:
            raise RuntimeMaterializationError(
                "Query outside DuckDB subset exceeds row fallback limit."
            )
        return fallback_executor.execute(query, dataset)

    return run_query


def _hydrated_powerbi_runtime(
    compilation: Any,
    hydration: PowerBIHydration,
    *,
    visual_names: frozenset[str] | None = None,
    anchor: date | None = None,
) -> tuple[Mapping[str, Any], dict[str, Any]]:
    from apps.dataviz_service.runtime.duckdb_executor import DuckDBLimits, DuckDBQueryExecutor
    from core.materialize_powerbi import ParquetDataset

    model = compilation.semantic_model
    imported = RenderPlan.from_dict(compilation.render_plan.body)
    try:
        derived_body = (
            DataVIZRenderPlanCompiler()
            .compile(model, compilation.presentation_ir, compilation.interaction_ir)
            .body
        )
        derived = RenderPlan.from_dict(derived_body)
    except ValueError:
        derived_body = None
        derived = None
    if derived_body is None or derived is None or sorted(visual.name for visual in derived.visuals) != sorted(
        visual.name for visual in imported.visuals
    ):
        runtime = _unmaterialized_powerbi_runtime(imported, model)
        runtime["diagnostics"].append(
            {
                "code": "RENDER_PLAN_DERIVATION_MISMATCH",
                "severity": "warning",
                "message": "The executable render plan does not match the imported visuals.",
            }
        )
        return compilation.render_plan.body, runtime
    visuals: dict[str, dict[str, object]] = {}
    forecast_models: dict[str, Any] = {}
    reasons: set[str] = set()
    today = relative_dates.utc_today() if anchor is None else anchor
    relative = False
    opaque_metrics = {metric.name for metric in model.metrics if metric.expression.kind == "opaque"}
    has_parquet = any(isinstance(ds, ParquetDataset) for ds in hydration.datasets.values())
    duck_tmp = tempfile.TemporaryDirectory(prefix="dataviz-pbix-duck-") if has_parquet else None
    duck = (
        DuckDBQueryExecutor(
            limits=DuckDBLimits(
                memory_limit="512MiB",
                threads=2,
                deadline_seconds=60.0,
                max_result_rows=50_000,
            ),
            work_dir=Path(duck_tmp.name),
        )
        if duck_tmp is not None
        else None
    )
    query_runner = (
        _make_parquet_query_runner(model, hydration.datasets, duck) if duck is not None else None
    )
    try:
        for visual in derived.visuals:
            if visual_names is not None and visual.name not in visual_names:
                continue
            datasource = visual.query.from_datasource if visual.query is not None else None
            measure_refs = {
                reference.partition(":")[2]
                for reference in visual.data_roles.values()
                if reference.startswith("measure:")
            }
            if measure_refs & opaque_metrics:
                state = _data_unavailable("opaque_dax_execution_unavailable")
                state["required_capabilities"] = ["dax_execution"]
            elif datasource is not None and datasource not in hydration.datasets:
                source = hydration.sources.get(datasource)
                state = _data_unavailable(
                    source.reason
                    if source is not None and source.reason
                    else "external_datasource_requires_connector"
                )
            else:
                relative |= visual.query is not None and relative_dates.has_relative_dates(visual.query)
                try:
                    result = _materialize_json_results(
                        RenderPlan(schema_version=derived.schema_version, visuals=[visual]),
                        model,
                        hydration.datasets,
                        query_runner=query_runner,
                        anchor=today,
                    )
                except OpaqueDAXExecutionUnavailableError:
                    state = _data_unavailable("opaque_dax_execution_unavailable")
                    state["required_capabilities"] = ["dax_execution"]
                except DataVizRuntimeError:
                    state = _data_unavailable(
                        "query_execution_unavailable"
                        if visual.query is not None
                        else "executable_query_unavailable"
                    )
                else:
                    visuals[visual.name] = result["visuals"][visual.name]
                    forecast_models.update(result["forecast_models"])
                    continue
            reasons.add(str(state["reason"]))
            visuals[visual.name] = state
    finally:
        if duck is not None:
            duck.close()
        if duck_tmp is not None:
            duck_tmp.cleanup()
    diagnostics = [
        {
            "code": "POWER_BI_SOURCE_UNAVAILABLE",
            "severity": "warning",
            "message": f"Table {name!r} was not materialized: {status.reason}.",
        }
        for name, status in hydration.sources.items()
        if status.status != "materialized"
    ]
    if "opaque_dax_execution_unavailable" in reasons:
        diagnostics.append(
            {
                "code": "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
                "severity": "warning",
                "message": (
                    "One or more visuals require opaque DAX execution; the neutral runtime "
                    "will not evaluate it without an authorized DAX execution capability."
                ),
            }
        )
    if reasons & {"query_execution_unavailable", "executable_query_unavailable"}:
        diagnostics.append(
            {
                "code": "QUERY_EXECUTION_UNAVAILABLE",
                "severity": "warning",
                "message": "One or more visual queries cannot run on the materialized tables.",
            }
        )
    hydrated: dict[str, Any] = {
        "schema_version": "2.0.0",
        "visuals": visuals,
        "forecast_models": forecast_models,
        "diagnostics": diagnostics,
    }
    if relative:
        hydrated["as_of"] = today.isoformat()
    return derived_body, hydrated


def _powerbi_serving(
    hydration: PowerBIHydration, runtime_results: Mapping[str, Any], *, vertipaq: bool = False,
) -> dict[str, Any]:
    from core.importers.powerbi.pbix_model import PROTOCOL as PBIX_MODEL_PROTOCOL
    from core.importers.powerbi.pbix_model import PbixModelHydration
    from core.materialize_powerbi import PROTOCOL as EMBEDDED_M_PROTOCOL

    materialized = sorted(hydration.datasets)
    unavailable = sorted(
        name for name, status in hydration.sources.items() if status.status != "materialized"
    )
    unavailable_visuals = sum(
        1
        for state in runtime_results["visuals"].values()
        if state.get("status") == "data_unavailable"
    )
    if not materialized:
        mode = "external_data_required"
    elif unavailable or unavailable_visuals:
        mode = "partial"
    else:
        mode = "extract"
    decoder: dict[str, Any] = {
        "protocol": PBIX_MODEL_PROTOCOL if vertipaq else EMBEDDED_M_PROTOCOL,
        "sha256": hydration.decoder_sha256,
    }
    if isinstance(hydration, PbixModelHydration):
        decoder["versions"] = hydration.decoder_versions
    return {
        "mode": mode,
        "materialized_datasources": materialized,
        "unavailable_datasources": unavailable,
        "sources": {name: status.to_dict() for name, status in hydration.sources.items()},
        "visuals": {
            "total": len(runtime_results["visuals"]),
            "data_unavailable": unavailable_visuals,
        },
        "decoder": decoder,
        "cache": "idempotency_result",
    }


def _validate_pbit_archive(
    archive_path: Path,
    *,
    max_files: int,
    max_expanded_bytes: int,
) -> None:
    try:
        with ZipFile(archive_path) as archive:
            members = [item for item in archive.infolist() if not item.is_dir()]
            if len(members) > max_files:
                raise InvalidMigrationInput("The Power BI archive contains too many files.")
            declared_bytes = sum(item.file_size for item in members)
            if declared_bytes > max_expanded_bytes:
                raise InvalidMigrationInput(
                    "The Power BI archive expands beyond the configured limit."
                )
            actual_total = 0
            for info in members:
                relative = PurePosixPath(info.filename.replace("\\", "/"))
                if relative.is_absolute() or any(part in {"", ".", ".."} for part in relative.parts):
                    raise InvalidMigrationInput("The Power BI archive contains an unsafe path.")
                if relative.as_posix().lower() in {"datamodelschema", "report/layout"}:
                    with archive.open(info) as source:
                        while True:
                            chunk = source.read(min(1024 * 1024, max_expanded_bytes - actual_total + 1))
                            if not chunk:
                                break
                            actual_total += len(chunk)
                            if actual_total > max_expanded_bytes:
                                raise InvalidMigrationInput(
                                    "The Power BI archive expands beyond the configured limit."
                                )
    except BadZipFile as exc:
        raise InvalidMigrationInput("The Power BI template archive is not a valid ZIP file.") from exc


def _extract_powerbi_archive(
    archive_path: Path,
    destination: Path,
    *,
    max_files: int,
    max_expanded_bytes: int,
) -> None:
    destination.mkdir(parents=True, exist_ok=True)
    try:
        with ZipFile(archive_path) as archive:
            members = [item for item in archive.infolist() if not item.is_dir()]
            if len(members) > max_files:
                raise InvalidMigrationInput("The Power BI archive contains too many files.")
            expanded_bytes = sum(item.file_size for item in members)
            if expanded_bytes > max_expanded_bytes:
                raise InvalidMigrationInput("The Power BI archive expands beyond the configured limit.")
            destination_resolved = destination.resolve()
            for info in archive.infolist():
                relative = PurePosixPath(info.filename.replace("\\", "/"))
                if relative.is_absolute() or any(part in {"", ".", ".."} for part in relative.parts):
                    raise InvalidMigrationInput("The Power BI archive contains an unsafe path.")
                target = destination.joinpath(*relative.parts).resolve()
                if target != destination_resolved and destination_resolved not in target.parents:
                    raise InvalidMigrationInput("The Power BI archive contains an unsafe path.")
                if info.is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.open(info) as source, target.open("wb") as output:
                    remaining = info.file_size
                    while remaining:
                        chunk = source.read(min(1024 * 1024, remaining))
                        if not chunk:
                            break
                        output.write(chunk)
                        remaining -= len(chunk)
    except BadZipFile as exc:
        raise InvalidMigrationInput("The Power BI project archive is not a valid ZIP file.") from exc


def _locate_powerbi_project(root: Path) -> Path:
    pbip_entries = sorted(root.rglob("*.pbip"))
    if len(pbip_entries) == 1:
        return pbip_entries[0].parent
    if len(pbip_entries) > 1:
        raise InvalidMigrationInput("The Power BI archive must contain exactly one PBIP project.")

    candidates = sorted(
        path
        for path in [root, *[item for item in root.iterdir() if item.is_dir()]]
        if (path / "Model").is_dir() and (path / "Report").is_dir()
    )
    if len(candidates) == 1:
        return candidates[0]
    raise InvalidMigrationInput("The ZIP does not contain a recognizable PBIP/PbixProj project.")


def _tableau_relationship_strategy(
    source_ast: SourceAST, datasets: Mapping[str, Dataset]
) -> str:
    joined = [
        datasource
        for datasource in source_ast.root.children
        if datasource.kind is NodeKind.DATASOURCE
        and isinstance(datasource.attributes.get("federation"), Mapping)
        and datasource.attributes["federation"].get("kind") == "join"
    ]
    if joined and all(datasource.name in datasets for datasource in joined):
        return "materialized_federation"
    return ""


def _serving_metadata(source_ast: Any, datasets: Mapping[str, Dataset]) -> dict[str, Any]:
    from core.materialize_tableau import tableau_serving_mode

    packaged = {
        datasource.name
        for datasource in source_ast.root.children
        if datasource.name != "Parameters" and datasource.attributes.get("packaged_files")
    }
    materialized = set(datasets)
    return {
        "mode": tableau_serving_mode(source_ast, materialized),
        "materialized_datasources": sorted(materialized),
        "unavailable_datasources": sorted(packaged - materialized),
        "cache": "idempotency_result",
    }


def _source_key(tenant_id: str, value: object) -> str:
    if (not isinstance(value, str) or not value or "\\" in value
            or any(ord(character) < 32 for character in value)):
        raise InvalidMigrationInput()
    path = PurePosixPath(value)
    if path.is_absolute() or any(part in {"", ".", ".."} for part in value.split("/")):
        raise InvalidMigrationInput()
    if not path.parts or path.parts[0] != tenant_id:
        raise InvalidMigrationInput()
    return value


def validate_migration_source(
    tenant_id: str, project_id: str, value: object, actor_id: object = None,
) -> str:
    key = _source_key(tenant_id, value)
    parts = key.split("/")
    if not project_id or parts[:3] != [tenant_id, "uploads", project_id]:
        raise InvalidMigrationInput()
    if len(parts) == 4:
        return key
    if (len(parts) == 5 and isinstance(actor_id, str) and actor_id
            and parts[3] == hashlib.sha256(actor_id.encode()).hexdigest()):
        return key
    raise InvalidMigrationInput()


def _download_source(
    store: ObjectBackend, key: str, destination: Path, max_bytes: int,
) -> None:
    if not isinstance(store, StreamingObjectBackend):
        raise InvalidMigrationInput("The source store does not support bounded downloads.")
    try:
        with destination.open("wb") as target:
            store.download_to(key, target, max_bytes=max_bytes)
    except ValueError as exc:
        raise InvalidMigrationInput("The source exceeds the configured size limit.") from exc
