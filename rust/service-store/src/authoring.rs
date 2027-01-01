use dataviz_pycompat::strip;
use dataviz_semantic_authoring::interaction::InteractionTarget;
use dataviz_semantic_authoring::presentation::PresentationTarget;
use dataviz_semantic_authoring::value::{Equality, values_equal};
use dataviz_semantic_authoring::{
    InteractionOperation, Operation, PresentationOperation, SemanticModel, Target,
};
use dataviz_service_core::{Permission, ServiceError, ServiceResult, Version};
use serde_json::{Map, Value, json};
use tokio_postgres::{Client, Row};

use crate::authoring_read::StoredIr;
use crate::canonical::{canonical_sha256, is_sha256, sha256_hex};
use crate::catalog::{integer, json_column, version_from_row};
use crate::errors::{RUNTIME_MATERIALIZATION_ERROR, runtime_materialization};
use crate::grants::{APPLY_AUTHORING_PERMISSION, ProjectAccess, workspace_lock};
use crate::ir::{
    IrSnapshot, blocking, materialize_authoring_candidate, validate_cross_ir_consistency,
};
use crate::plan_edit::recompile_render_plan;
use crate::store::PostgresStore;

#[derive(Debug, Clone)]
pub struct AuthoringRequest {
    pub principal_id: String,
    pub idempotency_key: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub semantic_ops: Vec<Operation>,
    pub presentation_ops: Vec<PresentationOperation>,
    pub interaction_ops: Vec<InteractionOperation>,
    pub message: String,
    pub can_manage_rls: bool,
    pub applied_proposal_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RollbackRequest {
    pub principal_id: String,
    pub idempotency_key: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub target_version: i64,
    pub message: String,
    pub can_manage_rls: bool,
}

pub(crate) struct AuthoringHeadRow {
    pub id: String,
    pub version_number: i64,
    pub checksum: String,
    pub ir: StoredIr,
    pub render_plan: Option<Value>,
    pub datasets: Option<Value>,
    pub credential_scan: Option<Value>,
}

pub(crate) struct DraftVersion<'a> {
    pub id: &'a str,
    pub parent_id: &'a str,
    pub version_number: i64,
    pub created_by: &'a str,
    pub message: Option<&'a str>,
    pub snapshot: &'a IrSnapshot,
    pub render_plan: &'a Value,
    pub runtime_results: Option<&'a Value>,
    pub datasets: Option<&'a Value>,
    pub credential_scan: Option<&'a Value>,
}

struct Mutation<'a> {
    tenant_id: &'a str,
    project_id: &'a str,
    idempotency_key: &'a str,
    request_sha256: &'a str,
    base_version: i64,
    base_checksum: &'a str,
    result_version_id: &'a str,
    created_by: &'a str,
}

const VERSION_COLUMNS: &str = "id, project_id, version_number, checksum, is_active, created_at";
const STALE_BASE: &str = "The authoring base is stale or has been tampered with.";

fn conflict(message: &str) -> ServiceError {
    ServiceError::idempotency_conflict(message)
}

pub(crate) fn semantic_operation_value(operation: &Operation) -> Value {
    let mut payload = operation.payload.clone();
    if operation.target == Target::Relationship
        && let Some(Value::Object(relationship)) = &mut payload
    {
        relationship
            .entry("join_key_mode")
            .or_insert_with(|| Value::String("exact".to_owned()));
    }
    json!({
        "kind": operation.kind.label(),
        "target": operation.target.label(),
        "name": operation.name,
        "payload": payload,
    })
}

pub(crate) fn presentation_operation_value(operation: &PresentationOperation) -> Value {
    let (target, page_id) = match &operation.target {
        PresentationTarget::Page => ("page", None),
        PresentationTarget::Visual { page_id } => ("visual", Some(page_id)),
    };
    json!({
        "kind": operation.kind.label(),
        "target": target,
        "name": operation.name,
        "page_id": page_id,
        "payload": operation.payload,
    })
}

pub(crate) fn interaction_operation_value(operation: &InteractionOperation) -> Value {
    let target = match operation.target {
        InteractionTarget::Page => "page",
        InteractionTarget::GlobalFilter => "global_filter",
    };
    json!({
        "kind": operation.kind.label(),
        "target": target,
        "name": operation.name,
        "payload": operation.payload,
    })
}

fn values<T>(operations: &[T], value: fn(&T) -> Value) -> Vec<Value> {
    operations.iter().map(value).collect()
}

fn authoring_request_sha256(project_id: &str, request: &AuthoringRequest) -> ServiceResult<String> {
    let mut payload = Map::new();
    payload.insert("project_id".to_owned(), json!(project_id));
    payload.insert("base_version".to_owned(), json!(request.base_version));
    payload.insert("base_checksum".to_owned(), json!(request.base_checksum));
    payload.insert(
        "semantic_ops".to_owned(),
        Value::Array(values(&request.semantic_ops, semantic_operation_value)),
    );
    payload.insert(
        "presentation_ops".to_owned(),
        Value::Array(values(
            &request.presentation_ops,
            presentation_operation_value,
        )),
    );
    payload.insert(
        "interaction_ops".to_owned(),
        Value::Array(values(
            &request.interaction_ops,
            interaction_operation_value,
        )),
    );
    payload.insert("message".to_owned(), json!(request.message));
    if let Some(proposal_id) = &request.applied_proposal_id {
        payload.insert("applied_proposal_id".to_owned(), json!(proposal_id));
    }
    canonical_sha256(&Value::Object(payload))
}

fn rollback_request_sha256(project_id: &str, request: &RollbackRequest) -> ServiceResult<String> {
    canonical_sha256(&json!({
        "action": "rollback",
        "project_id": project_id,
        "base_version": request.base_version,
        "base_checksum": request.base_checksum,
        "target_version": request.target_version,
        "message": request.message,
    }))
}

fn draft_id(prefix: &str, project_id: &str, idempotency_key: &str) -> String {
    let digest = sha256_hex(format!("{project_id}:{idempotency_key}").as_bytes());
    format!("{prefix}-{}", &digest[..32])
}

fn validate_author(principal_id: &str, idempotency_key: &str) -> ServiceResult<()> {
    if strip(principal_id).is_empty() {
        return Err(conflict("An authenticated author is required."));
    }
    if strip(idempotency_key).is_empty() || idempotency_key.chars().count() > 255 {
        return Err(conflict("A valid authoring idempotency key is required."));
    }
    Ok(())
}

fn validate_content(base_checksum: &str, message: &str) -> ServiceResult<()> {
    if !is_sha256(base_checksum) {
        return Err(conflict(
            "base_checksum must be a lowercase SHA-256 hex string.",
        ));
    }
    if message.chars().count() > 500 {
        return Err(conflict(
            "Authoring message must not exceed 500 characters.",
        ));
    }
    Ok(())
}

impl AuthoringRequest {
    fn mutates_rls(&self) -> bool {
        self.semantic_ops
            .iter()
            .any(|operation| operation.target == Target::RlsIntent)
    }

    fn validate(&self) -> ServiceResult<()> {
        validate_author(&self.principal_id, &self.idempotency_key)?;
        if self.base_version < 1 {
            return Err(conflict("base_version must be a positive integer."));
        }
        validate_content(&self.base_checksum, &self.message)?;
        if self.mutates_rls() && !self.can_manage_rls {
            return Err(conflict(
                "General authoring cannot mutate semantic RLS policy without a dedicated security capability.",
            ));
        }
        Ok(())
    }
}

impl RollbackRequest {
    fn validate(&self) -> ServiceResult<()> {
        validate_author(&self.principal_id, &self.idempotency_key)?;
        if self.base_version < 1 {
            return Err(conflict("base_version must be a positive integer."));
        }
        if self.target_version < 1 {
            return Err(conflict("target_version must be a positive integer."));
        }
        if self.target_version >= self.base_version {
            return Err(conflict(
                "Rollback target must precede the current authoring base.",
            ));
        }
        validate_content(&self.base_checksum, &self.message)
    }
}

fn authoritative_base(
    head: &StoredIr,
    stored_checksum: &str,
    stored_version: i64,
    base: (i64, &str),
) -> ServiceResult<IrSnapshot> {
    let snapshot = head.snapshot()?;
    if stored_checksum != snapshot.checksum
        || stored_version != base.0
        || base.1 != snapshot.checksum
    {
        return Err(conflict(STALE_BASE));
    }
    Ok(snapshot)
}

fn rls_intents_differ(left: &SemanticModel, right: &SemanticModel) -> bool {
    let (left, right) = (
        left.section(Target::RlsIntent),
        right.section(Target::RlsIntent),
    );
    left.len() != right.len()
        || left
            .iter()
            .zip(right)
            .any(|(left, right)| !values_equal(left, right, Equality::Python))
}

pub(crate) fn with_render_plan(
    base: &IrSnapshot,
    stored: Option<&Value>,
    snapshot: IrSnapshot,
) -> ServiceResult<(IrSnapshot, Value)> {
    let plan = recompile_render_plan(&base.ir, stored, &snapshot.ir)?;
    Ok((snapshot, plan))
}

pub(crate) async fn lock_project(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
) -> ServiceResult<()> {
    client
        .query_opt(
            "SELECT id FROM projects WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            &[&tenant_id, &project_id],
        )
        .await?
        .ok_or_else(|| ServiceError::not_found("Project", project_id))?;
    Ok(())
}

pub(crate) async fn version_by_id(
    client: &Client,
    tenant_id: &str,
    version_id: &str,
) -> ServiceResult<Option<Version>> {
    let statement = format!("SELECT {VERSION_COLUMNS} FROM versions WHERE tenant_id=$1 AND id=$2");
    client
        .query_opt(statement.as_str(), &[&tenant_id, &version_id])
        .await?
        .as_ref()
        .map(version_from_row)
        .transpose()
}

async fn authoring_replay(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
    idempotency_key: &str,
    request_sha256: &str,
) -> ServiceResult<Option<Version>> {
    let replay = client
        .query_opt(
            "SELECT request_sha256, result_version_id
                   FROM authoring_mutations
                   WHERE tenant_id=$1 AND project_id=$2 AND idempotency_key=$3",
            &[&tenant_id, &project_id, &idempotency_key],
        )
        .await?;
    let Some(replay) = replay else {
        return Ok(None);
    };
    if replay.try_get::<_, &str>("request_sha256")? != request_sha256 {
        return Err(conflict(
            "The authoring idempotency key is already bound to different immutable content.",
        ));
    }
    version_by_id(client, tenant_id, replay.try_get("result_version_id")?)
        .await?
        .map(Some)
        .ok_or_else(|| conflict("Authoring replay references a missing durable version."))
}

pub(crate) async fn insert_draft(
    client: &Client,
    tenant_id: &str,
    project_id: &str,
    draft: &DraftVersion<'_>,
) -> ServiceResult<Version> {
    let statement = format!(
        "INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum, is_active,
                       semantic_model, presentation_ir, interaction_ir,
                       parent_version_id, created_by, message, created_at,
                       render_plan, runtime_results, datasets, credential_scan
                   ) VALUES ($1,$2,$3,$4::bigint,$5,true,$6,$7,$8,$9,$10,$11,now(),$12,$13,$14,$15)
                   RETURNING {VERSION_COLUMNS}"
    );
    let row = client
        .query_one(
            statement.as_str(),
            &[
                &tenant_id,
                &project_id,
                &draft.id,
                &draft.version_number,
                &draft.snapshot.checksum,
                &draft.snapshot.payload["semantic"],
                &draft.snapshot.payload["presentation"],
                &draft.snapshot.payload["interaction"],
                &draft.parent_id,
                &draft.created_by,
                &draft.message,
                draft.render_plan,
                &draft.runtime_results,
                &draft.datasets,
                &draft.credential_scan,
            ],
        )
        .await?;
    version_from_row(&row)
}

async fn record_mutation(client: &Client, mutation: &Mutation<'_>) -> ServiceResult<()> {
    client
        .execute(
            "INSERT INTO authoring_mutations(
                       tenant_id, project_id, idempotency_key, request_sha256,
                       base_version, base_checksum, result_version_id, created_by
                   ) VALUES ($1,$2,$3,$4,$5::bigint,$6,$7,$8)",
            &[
                &mutation.tenant_id,
                &mutation.project_id,
                &mutation.idempotency_key,
                &mutation.request_sha256,
                &mutation.base_version,
                &mutation.base_checksum,
                &mutation.result_version_id,
                &mutation.created_by,
            ],
        )
        .await?;
    Ok(())
}

impl PostgresStore {
    pub(crate) fn authoring_dataset_projection(&self) -> &'static str {
        if self.storage().is_some() {
            "CASE WHEN dataset_binding_sha256 IS NULL THEN datasets ELSE NULL END AS datasets"
        } else {
            "datasets"
        }
    }

    fn authoring_head_row(&self, row: &Row) -> ServiceResult<AuthoringHeadRow> {
        Ok(AuthoringHeadRow {
            id: row.try_get("id")?,
            version_number: integer(row, "version_number")?,
            checksum: row.try_get("checksum")?,
            ir: StoredIr::read(row)?,
            render_plan: json_column(row, "render_plan")?,
            datasets: json_column(row, "datasets")?,
            credential_scan: json_column(row, "credential_scan")?,
        })
    }

    pub(crate) async fn lock_authoring_head(
        &self,
        client: &Client,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<(AuthoringHeadRow, bool)>> {
        let statement = format!(
            "SELECT id, version_number, checksum, semantic_model, presentation_ir,
                    interaction_ir, render_plan, credential_scan, {},
                    dataset_binding_sha256 IS NOT NULL AS snapshot_backed
                   FROM versions
                   WHERE tenant_id=$1 AND project_id=$2
                   ORDER BY version_number DESC LIMIT 1 FOR UPDATE",
            self.authoring_dataset_projection()
        );
        let row = client
            .query_opt(statement.as_str(), &[&tenant_id, &project_id])
            .await?;
        match row {
            Some(row) => Ok(Some((
                self.authoring_head_row(&row)?,
                row.try_get("snapshot_backed")?,
            ))),
            None => Ok(None),
        }
    }

    pub(crate) fn assert_authoring_snapshot_reader(
        &self,
        snapshot_backed: bool,
    ) -> ServiceResult<()> {
        if snapshot_backed && self.storage().is_none() {
            return Err(runtime_materialization(
                "Snapshot-backed authoring requires configured snapshot storage.",
            ));
        }
        Ok(())
    }

    pub(crate) async fn derived_authoring_results(
        &self,
        snapshot: &IrSnapshot,
        render_plan: &Value,
        datasets: Option<&Value>,
    ) -> ServiceResult<Option<Value>> {
        let Some(datasets) = datasets.filter(|datasets| dataviz_pycompat::truthy(datasets)) else {
            return Ok(None);
        };
        if !snapshot.ir.semantic.section(Target::RlsIntent).is_empty() {
            return Ok(None);
        }
        let materializer = self.runtime_results.as_ref().ok_or_else(|| {
            ServiceError::internal("runtime results materializer is not configured")
        })?;
        match materializer
            .materialize_runtime_results(render_plan, &snapshot.payload["semantic"], datasets)
            .await
        {
            Ok(results) => Ok(Some(results)),
            Err(error)
                if error.code == RUNTIME_MATERIALIZATION_ERROR
                    || error.is_dataset_maintenance() =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    async fn lock_applied_proposal(
        &self,
        client: &Client,
        tenant_id: &str,
        project_id: &str,
        request: &AuthoringRequest,
    ) -> ServiceResult<bool> {
        let Some(proposal_id) = &request.applied_proposal_id else {
            return Ok(true);
        };
        ProjectAccess::new(tenant_id, &request.principal_id, project_id)
            .require(client, APPLY_AUTHORING_PERMISSION, &[])
            .await?;
        let proposal = client
            .query_opt(
                "SELECT status FROM agent_proposals
                       WHERE tenant_id=$1 AND project_id=$2 AND proposal_id=$3 FOR UPDATE",
                &[&tenant_id, &project_id, proposal_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Agent proposal", proposal_id))?;
        Ok(proposal.try_get::<_, &str>(0)? == "pending")
    }

    pub async fn apply_authoring_operations_to_draft(
        &self,
        tenant_id: &str,
        project_id: &str,
        request: &AuthoringRequest,
    ) -> ServiceResult<Version> {
        let transaction = self.transaction(tenant_id).await?;
        let version = self
            .apply_authoring_operations_in(&transaction, tenant_id, project_id, request)
            .await?;
        transaction.commit().await?;
        Ok(version)
    }

    pub async fn apply_authoring_operations_in(
        &self,
        client: &Client,
        tenant_id: &str,
        project_id: &str,
        request: &AuthoringRequest,
    ) -> ServiceResult<Version> {
        request.validate()?;
        let request_sha256 = authoring_request_sha256(project_id, request)?;
        let principal_id = request.principal_id.as_str();
        let access = ProjectAccess::new(tenant_id, principal_id, project_id);
        workspace_lock(client, tenant_id).await?;
        access
            .require(client, Permission::Author.as_str(), &[])
            .await?;
        if request.mutates_rls() {
            access
                .require(
                    client,
                    Permission::ManageRls.as_str(),
                    &[Permission::ManageSecurity],
                )
                .await?;
        }
        let pending = self
            .lock_applied_proposal(client, tenant_id, project_id, request)
            .await?;
        lock_project(client, tenant_id, project_id).await?;
        if let Some(version) = authoring_replay(
            client,
            tenant_id,
            project_id,
            &request.idempotency_key,
            &request_sha256,
        )
        .await?
        {
            return Ok(version);
        }
        if !pending {
            return Err(conflict("Proposal has already been decided."));
        }
        let (head, snapshot_backed) = self
            .lock_authoring_head(client, tenant_id, project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("Project version", project_id))?;
        self.assert_authoring_snapshot_reader(snapshot_backed)?;
        let AuthoringHeadRow {
            id: parent_id,
            version_number,
            checksum,
            ir,
            render_plan: stored,
            datasets,
            credential_scan,
        } = head;
        let work = request.clone();
        let (candidate, render_plan) = blocking(move || {
            let base = (work.base_version, work.base_checksum.as_str());
            let base = authoritative_base(&ir, &checksum, version_number, base)?;
            let candidate = materialize_authoring_candidate(
                &base.ir,
                &work.semantic_ops,
                &work.presentation_ops,
                &work.interaction_ops,
            )?;
            validate_cross_ir_consistency(&candidate)?;
            with_render_plan(&base, stored.as_ref(), candidate.snapshot()?)
        })
        .await?;
        let draft_id = draft_id("author", project_id, &request.idempotency_key);
        let results = self
            .derived_authoring_results(&candidate, &render_plan, datasets.as_ref())
            .await?;
        let version = insert_draft(
            client,
            tenant_id,
            project_id,
            &DraftVersion {
                id: &draft_id,
                parent_id: &parent_id,
                version_number: version_number + 1,
                created_by: principal_id,
                message: Some(request.message.as_str()).filter(|message| !message.is_empty()),
                snapshot: &candidate,
                render_plan: &render_plan,
                runtime_results: results.as_ref(),
                datasets: datasets.as_ref(),
                credential_scan: credential_scan.as_ref(),
            },
        )
        .await?;
        self.inherit_dataset_bindings(client, tenant_id, &parent_id, &draft_id)
            .await?;
        if let Some(proposal_id) = &request.applied_proposal_id {
            let decided = client
                .execute(
                    "UPDATE agent_proposals
                       SET status='approved', decided_by=$1, decided_at=now(), draft_version_id=$2
                       WHERE tenant_id=$3 AND project_id=$4 AND proposal_id=$5 AND status='pending'",
                    &[
                        &principal_id,
                        &draft_id,
                        &tenant_id,
                        &project_id,
                        proposal_id,
                    ],
                )
                .await?;
            if decided != 1 {
                return Err(conflict("Proposal decision raced with another approver."));
            }
        }
        record_mutation(
            client,
            &Mutation {
                tenant_id,
                project_id,
                idempotency_key: &request.idempotency_key,
                request_sha256: &request_sha256,
                base_version: request.base_version,
                base_checksum: &request.base_checksum,
                result_version_id: &draft_id,
                created_by: principal_id,
            },
        )
        .await?;
        Ok(version)
    }

    async fn rollback_target(
        &self,
        client: &Client,
        tenant_id: &str,
        project_id: &str,
        target_version: i64,
    ) -> ServiceResult<AuthoringHeadRow> {
        let statement = format!(
            "SELECT id, version_number, checksum, semantic_model, presentation_ir, interaction_ir,
                          render_plan, {}, credential_scan
                   FROM versions
                   WHERE tenant_id=$1 AND project_id=$2 AND version_number=$3::bigint",
            self.authoring_dataset_projection()
        );
        let row = client
            .query_opt(
                statement.as_str(),
                &[&tenant_id, &project_id, &target_version],
            )
            .await?
            .ok_or_else(|| {
                ServiceError::not_found("Project version", &target_version.to_string())
            })?;
        self.authoring_head_row(&row)
    }

    pub async fn rollback_authoring_to_draft(
        &self,
        tenant_id: &str,
        project_id: &str,
        request: &RollbackRequest,
    ) -> ServiceResult<Version> {
        request.validate()?;
        let request_sha256 = rollback_request_sha256(project_id, request)?;
        let principal_id = request.principal_id.as_str();
        let access = ProjectAccess::new(tenant_id, principal_id, project_id);
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        access
            .require(&transaction, Permission::Revert.as_str(), &[])
            .await?;
        lock_project(&transaction, tenant_id, project_id).await?;
        if let Some(version) = authoring_replay(
            &transaction,
            tenant_id,
            project_id,
            &request.idempotency_key,
            &request_sha256,
        )
        .await?
        {
            transaction.commit().await?;
            return Ok(version);
        }
        let (head, snapshot_backed) = self
            .lock_authoring_head(&transaction, tenant_id, project_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("Project version", project_id))?;
        self.assert_authoring_snapshot_reader(snapshot_backed)?;
        let work = request.clone();
        let head_ir = head.ir;
        let (head_checksum, head_version) = (head.checksum, head.version_number);
        let base = blocking(move || {
            let base = (work.base_version, work.base_checksum.as_str());
            authoritative_base(&head_ir, &head_checksum, head_version, base)
        })
        .await?;
        let target = self
            .rollback_target(&transaction, tenant_id, project_id, request.target_version)
            .await?;
        let (target_ir, target_checksum) = (target.ir, target.checksum);
        let stored = target.render_plan;
        let can_manage_rls = request.can_manage_rls;
        let (snapshot, changes_rls) = blocking(move || {
            let snapshot = target_ir.snapshot()?;
            if target_checksum != snapshot.checksum {
                return Err(conflict(
                    "The rollback target checksum does not match its canonical three-IR content.",
                ));
            }
            let changes_rls = rls_intents_differ(&base.ir.semantic, &snapshot.ir.semantic);
            Ok((snapshot, changes_rls))
        })
        .await?;
        if changes_rls {
            if !can_manage_rls {
                return Err(conflict(
                    "Rollback cannot mutate semantic RLS policy without a dedicated security capability.",
                ));
            }
            access
                .require(
                    &transaction,
                    Permission::ManageRls.as_str(),
                    &[Permission::ManageSecurity],
                )
                .await?;
        }
        let (snapshot, render_plan) = blocking(move || {
            let plan = recompile_render_plan(&snapshot.ir, stored.as_ref(), &snapshot.ir)?;
            Ok((snapshot, plan))
        })
        .await?;
        let results = self
            .derived_authoring_results(&snapshot, &render_plan, target.datasets.as_ref())
            .await?;
        let draft_id = draft_id("rollback", project_id, &request.idempotency_key);
        let message = if request.message.is_empty() {
            format!("Rollback to version {}", request.target_version)
        } else {
            request.message.clone()
        };
        let version = insert_draft(
            &transaction,
            tenant_id,
            project_id,
            &DraftVersion {
                id: &draft_id,
                parent_id: &head.id,
                version_number: head_version + 1,
                created_by: principal_id,
                message: Some(&message),
                snapshot: &snapshot,
                render_plan: &render_plan,
                runtime_results: results.as_ref(),
                datasets: target.datasets.as_ref(),
                credential_scan: target.credential_scan.as_ref(),
            },
        )
        .await?;
        self.inherit_dataset_bindings(&transaction, tenant_id, &target.id, &draft_id)
            .await?;
        record_mutation(
            &transaction,
            &Mutation {
                tenant_id,
                project_id,
                idempotency_key: &request.idempotency_key,
                request_sha256: &request_sha256,
                base_version: request.base_version,
                base_checksum: &request.base_checksum,
                result_version_id: &draft_id,
                created_by: principal_id,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(version)
    }
}

#[cfg(test)]
mod tests;
