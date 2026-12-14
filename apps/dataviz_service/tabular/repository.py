
from __future__ import annotations

import hashlib
import re
from collections.abc import Callable
from dataclasses import asdict
from typing import TYPE_CHECKING, Any

from apps.dataviz_service.contracts import IdempotencyConflictError, ResourceNotFoundError, Version
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.snapshots import (
    PreparedSnapshot,
    canonical_frames,
    canonical_json,
    manifest_from_dict,
)
from apps.dataviz_service.tabular.csv import MAX_IMPORT_ROWS, read_csv
from core.authoring.operations import add_entity, materialize
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import DataType, Entity, Field, SemanticModel

if TYPE_CHECKING:
    from apps.dataviz_service.storage.postgres import DatasetPhysicalField, PostgresStore


def source_state(store: PostgresStore, tenant_id: str, project_id: str, *, creating_source: str | None = None) -> dict[str, Any]:
    with store.transaction(tenant_id) as cursor:
        cursor.execute("""SELECT id,version_number,checksum,semantic_model,presentation_ir,
                   interaction_ir,dataset_binding_sha256,
                   COALESCE(datasets <> '{}'::jsonb, false) AS has_legacy_data FROM versions
                   WHERE tenant_id=%s AND project_id=%s ORDER BY version_number DESC LIMIT 1""",
                       (tenant_id, project_id))
        head = cursor.fetchone()
        if head is None:
            raise ResourceNotFoundError("Project version", project_id)
        cursor.execute("""SELECT b.datasource,b.manifest_sha256,b.dataset_name,s.manifest
                   FROM version_dataset_bindings b JOIN dataset_snapshots s
                   ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256
                   WHERE b.tenant_id=%s AND b.version_id=%s ORDER BY b.datasource COLLATE "C"
                   """,
                       (tenant_id, head["id"]))
        bindings = cursor.fetchall()
    checksum = publication_version_checksum(head["semantic_model"], head["presentation_ir"], head["interaction_ir"])
    if checksum != head["checksum"]:
        raise RuntimeMaterializationError("Canonical version checksum mismatch.")
    if (creating_source and not any(binding["datasource"].casefold() == creating_source.casefold() for binding in bindings)
            and any(entity.name.casefold() == creating_source.casefold()
                    for entity in SemanticModel.from_dict(head["semantic_model"]).entities)):
        raise IdempotencyConflictError("Entity already exists.")
    if head["dataset_binding_sha256"] is None:
        return {"base_version": head["version_number"], "base_checksum": checksum,
                "sources": [], "status": "requires_snapshot_backfill"
                if head.get("has_legacy_data", True) or bindings else "ready"}
    identity = [[b["datasource"], b["manifest_sha256"], b["dataset_name"]] for b in bindings]
    if hashlib.sha256(canonical_json(identity)).hexdigest() != head["dataset_binding_sha256"]:
        raise RuntimeMaterializationError("Version dataset binding digest mismatch.")
    sources = []
    for binding in bindings:
        manifest = manifest_from_dict(binding["manifest"])
        if (manifest.tenant_id != tenant_id or manifest.datasource != binding["datasource"]
                or hashlib.sha256(canonical_json(asdict(manifest))).hexdigest() != binding["manifest_sha256"]):
            raise RuntimeMaterializationError("Snapshot manifest identity mismatch.")
        sources.append({"id": binding["datasource"], "name": binding["dataset_name"],
                        "row_count": manifest.total_rows,
                        "schema": [asdict(field) for field in manifest.schema],
                        "refresh_modes": [] if re.fullmatch(r"pgsrc_[0-9a-f]{64}", binding["datasource"]) else ["csv_reimport"]})
    return {"base_version": head["version_number"], "base_checksum": checksum,
            "sources": sources, "status": "ready"}


def refresh_csv(store: PostgresStore, tenant_id: str, project_id: str, *, datasource: str,
                 body: bytes, principal_id: str, base_version: int, base_checksum: str,
                 idempotency_key: str, authorize: Callable[[], None],
                 create_schema: tuple[DatasetPhysicalField, ...] | None = None) -> dict[str, Any]:
    if isinstance(datasource, str) and re.fullmatch(r"pgsrc_[0-9a-f]{64}", datasource):
        raise ValueError("Configured source identities cannot be imported as CSV.")
    return import_source(store, tenant_id, project_id, datasource=datasource,
        principal_id=principal_id, base_version=base_version, base_checksum=base_checksum,
        idempotency_key=idempotency_key, authorize=authorize, create_schema=create_schema,
        request_identity={"kind": "csv_create_v1" if create_schema else "csv_reimport_v1",
            "body_sha256": hashlib.sha256(body).hexdigest()},
        read=lambda schema, max_rows: read_csv(body, datasource, schema, max_rows=max_rows))


def import_source(store: PostgresStore, tenant_id: str, project_id: str, *, datasource: str,
                  principal_id: str, base_version: int, base_checksum: str,
                  idempotency_key: str, authorize: Callable[[], None],
                  request_identity: dict[str, Any],
                  read: Callable[[tuple[DatasetPhysicalField, ...], int], Dataset],
                  finalize: Callable[[Any, Version, int | None], None] | None = None,
                  create_schema: tuple[DatasetPhysicalField, ...] | None = None) -> dict[str, Any]:
    from psycopg2.extras import Json

    from apps.dataviz_service.storage.postgres import (
        DatasetPhysicalField,
        _derived_authoring_runtime,
        _publication_ir_payload,
    )

    storage = getattr(store, "_snapshot_storage", None)
    if storage is None:
        raise RuntimeMaterializationError("Managed snapshot storage is not configured.")
    if not principal_id or not idempotency_key or len(idempotency_key) > 255:
        raise ValueError("Authenticated author and bounded idempotency key required.")
    if (type(base_version) is not int or base_version < 1 or len(base_checksum) != 64
            or any(ch not in "0123456789abcdef" for ch in base_checksum)):
        raise ValueError("A valid canonical authoring base is required.")
    if (not isinstance(datasource, str) or not datasource.strip() or len(datasource) > 128
            or any(ord(ch) < 32 for ch in datasource)):
        raise ValueError("A bounded source name is required.")
    authorize()
    request_sha = hashlib.sha256(canonical_json({**request_identity, "source": datasource,
        **({"schema": [asdict(field) for field in create_schema]} if create_schema else {}),
        "principal": principal_id,
        "base_version": base_version, "base_checksum": base_checksum})).hexdigest()
    with store.transaction(tenant_id) as cursor:
        cursor.execute("""SELECT request_sha256,result_version_id FROM authoring_mutations
                   WHERE tenant_id=%s AND project_id=%s AND idempotency_key=%s""",
                       (tenant_id, project_id, idempotency_key))
        replay = cursor.fetchone()
        if replay is not None:
            if replay["request_sha256"] != request_sha:
                raise IdempotencyConflictError("Import idempotency key has different content.")
            authorize()
            version = store.get_version(tenant_id, replay["result_version_id"])
            if finalize is not None:
                finalize(cursor, version, None)
            return {"version": version, "replayed": True}
    state = source_state(store, tenant_id, project_id, creating_source=datasource if create_schema else None)
    if state["base_version"] != base_version or state["base_checksum"] != base_checksum:
        raise IdempotencyConflictError("The import base is stale.")
    source = next((source for source in state["sources"] if source["id"] == datasource), None)
    if state["status"] != "ready":
        raise ValueError("Existing project data requires snapshot backfill first.")
    if create_schema and any(item["id"].casefold() == datasource.casefold() for item in state["sources"]):
        raise IdempotencyConflictError("Source already exists.")
    if create_schema:
        schema = create_schema
    else:
        if source is None:
            raise ValueError("Only existing managed snapshot sources can be reimported.")
        schema = tuple(DatasetPhysicalField(**field) for field in source["schema"])
    max_rows = MAX_IMPORT_ROWS
    if getattr(store, "_duckdb_executor", None) is None:
        max_rows = min(max_rows, getattr(store, "_max_query_rows", 10_000))
    data = read(schema, max_rows)
    if source is not None:
        data = Dataset(source["name"], data.columns, data.rows)
    authorize()
    prepared = storage.prepare(tenant_id, datasource, data, schema=schema)
    restored = storage.load(tenant_id, prepared.manifest, dataset_name=data.name,
                            manifest_sha256=prepared.manifest_sha256)
    source_hash = hashlib.sha256()
    target_hash = hashlib.sha256()
    for frame in canonical_frames(schema, iter(data.rows)):
        source_hash.update(frame)
    for frame in canonical_frames(schema, iter(restored.rows)):
        target_hash.update(frame)
    source_digest, target_digest = source_hash.hexdigest(), target_hash.hexdigest()
    if len(data.rows) != len(restored.rows) or source_digest != target_digest:
        raise RuntimeMaterializationError("Imported snapshot failed source/target integrity verification.")
    authorize()
    with store.transaction(tenant_id) as cursor:
        cursor.execute("SELECT id FROM projects WHERE tenant_id=%s AND id=%s FOR UPDATE", (tenant_id, project_id))
        if cursor.fetchone() is None:
            raise ResourceNotFoundError("Project", project_id)
        cursor.execute("""SELECT request_sha256,result_version_id FROM authoring_mutations
                   WHERE tenant_id=%s AND project_id=%s AND idempotency_key=%s""",
                       (tenant_id, project_id, idempotency_key))
        replay = cursor.fetchone()
        if replay:
            if replay["request_sha256"] != request_sha:
                raise IdempotencyConflictError("Import idempotency key has different content.")
            cursor.execute("""SELECT id,project_id,version_number,checksum,is_active,created_at
                       FROM versions WHERE tenant_id=%s AND id=%s""", (tenant_id, replay["result_version_id"]))
            authorize()
            version = Version.model_validate(cursor.fetchone())
            if finalize is not None:
                finalize(cursor, version, None)
            return {"version": version, "replayed": True}
        cursor.execute("""SELECT id,version_number,checksum,semantic_model,presentation_ir,interaction_ir FROM versions WHERE tenant_id=%s
                   AND project_id=%s ORDER BY version_number DESC LIMIT 1 FOR UPDATE""", (tenant_id, project_id))
        head = cursor.fetchone()
        if head is None or head["version_number"] != base_version or head["checksum"] != base_checksum:
            raise IdempotencyConflictError("The import base is stale.")
        authorize()
        draft_id = "import-" + hashlib.sha256(f"{project_id}:{idempotency_key}".encode()).hexdigest()[:32]
        if create_schema:
            base_payload, authoritative_checksum = _publication_ir_payload(
                head["semantic_model"], head["presentation_ir"], head["interaction_ir"])
            if authoritative_checksum != base_checksum:
                raise IdempotencyConflictError("Canonical import base mismatch.")
            model = SemanticModel.from_dict(base_payload["semantic"])
            if datasource.casefold() in {entity.name.casefold() for entity in model.entities}:
                raise IdempotencyConflictError("Entity already exists.")
            types = {"string": DataType.STRING, "int64": DataType.INTEGER,
                     "decimal": DataType.DECIMAL, "boolean": DataType.BOOLEAN, "date": DataType.DATE,
                     "timestamp": DataType.DATETIME}
            model = materialize(model, [add_entity(Entity(name=datasource, fields=[
                Field(name=field.name, data_type=types[field.physical_type],
                      nullable=field.nullable, source_column=field.name) for field in schema]))])
            candidate, checksum = _publication_ir_payload(model.to_dict(),
                base_payload["presentation"], base_payload["interaction"])
            plan, _ = _derived_authoring_runtime(model,
                PresentationIR.from_dict(candidate["presentation"]),
                InteractionIR.from_dict(candidate["interaction"]), None)
            cursor.execute("""INSERT INTO versions(tenant_id,project_id,id,version_number,checksum,is_active,
                       semantic_model,presentation_ir,interaction_ir,parent_version_id,created_by,message,
                       created_at,render_plan,runtime_results,datasets,credential_scan)
                       SELECT tenant_id,project_id,%s,version_number+1,%s,true,%s,%s,%s,id,%s,
                       'Managed source creation',now(),%s,NULL,'{}'::jsonb,credential_scan
                       FROM versions WHERE tenant_id=%s AND id=%s
                       RETURNING id,project_id,version_number,checksum,is_active,created_at""",
                           (draft_id, checksum, Json(candidate["semantic"]), Json(candidate["presentation"]),
                            Json(candidate["interaction"]), principal_id, Json(plan), tenant_id, head["id"]))
        else:
            cursor.execute("""INSERT INTO versions(tenant_id,project_id,id,version_number,checksum,is_active,
                   semantic_model,presentation_ir,interaction_ir,parent_version_id,created_by,message,
                   created_at,render_plan,runtime_results,datasets,credential_scan)
                   SELECT tenant_id,project_id,%s,version_number+1,checksum,true,semantic_model,
                   presentation_ir,interaction_ir,id,%s,'Managed source refresh',now(),render_plan,NULL,
                   '{}'::jsonb,credential_scan FROM versions WHERE tenant_id=%s AND id=%s
                   RETURNING id,project_id,version_number,checksum,is_active,created_at""",
                           (draft_id, principal_id, tenant_id, head["id"]))
        version = Version.model_validate(cursor.fetchone())
        cursor.execute("""SELECT b.datasource,b.manifest_sha256,b.dataset_name,s.manifest,s.manifest_key
                   FROM version_dataset_bindings b JOIN dataset_snapshots s
                   ON s.tenant_id=b.tenant_id AND s.manifest_sha256=b.manifest_sha256
                   WHERE b.tenant_id=%s AND b.version_id=%s AND b.datasource<>%s""",
                       (tenant_id, head["id"], datasource))
        snapshots = {b["datasource"]: PreparedSnapshot(manifest_from_dict(b["manifest"]),
                     b["manifest_sha256"], b["manifest_key"], b["dataset_name"])
                     for b in cursor.fetchall()}
        snapshots[datasource] = prepared
        store._bind_prepared_snapshots(cursor, tenant_id, draft_id, snapshots)
        cursor.execute("""INSERT INTO authoring_mutations(tenant_id,project_id,idempotency_key,request_sha256,
                   base_version,base_checksum,result_version_id,created_by) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
                       (tenant_id, project_id, idempotency_key, request_sha, base_version, base_checksum, draft_id, principal_id))
        authorize()
        if finalize is not None:
            finalize(cursor, version, len(data.rows))
    return {"version": version, "replayed": False, "source_rows": len(data.rows),
            "target_rows": len(restored.rows), "logical_content_sha256": source_digest}
