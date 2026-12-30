use chrono::{DateTime, Utc};
use dataviz_pycompat::strip;
use dataviz_semantic_authoring::value::{Equality, text, values_equal};
use dataviz_semantic_authoring::{
    CostBudgets, InteractionOperation, Operation, PresentationOperation, Target,
    estimate_presentation_operations,
};
use dataviz_service_core::{Permission, ServiceError, ServiceResult, Version};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::{Client, Row};

use crate::authoring::{
    AuthoringHeadRow, DraftVersion, insert_draft, interaction_operation_value, lock_project,
    presentation_operation_value, semantic_operation_value, version_by_id, with_render_plan,
};
use crate::authoring_read::StoredIr;
use crate::canonical::{canonical_sha256, normalize_stored_numbers};
use crate::catalog::{integer, json_column};
use crate::grants::{ProjectAccess, workspace_lock};
use crate::ir::{
    CanonicalIr, IrSnapshot, blocking, items, keep_withheld_actions,
    materialize_authoring_candidate,
};
use crate::store::PostgresStore;

pub const PROPOSAL_TYPE: &str = "authoring";

const PENDING: &str = "pending";
const APPROVED: &str = "approved";
const REJECTED: &str = "rejected";
const NATIVE_AGENT: &str = "native_agent";
const MAX_LISTED_PROPOSALS: i64 = 50;
const MAX_LISTED_CHANGES: usize = 50;
const COST_BUDGETS: CostBudgets = CostBudgets {
    render_unit_budget: 5_000,
    query_cell_budget: 20_000,
};
const OPERATION_GROUPS: [&str; 3] = ["semantic_ops", "presentation_ops", "interaction_ops"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOrigin {
    #[default]
    ExternalAgent,
    NativeAgent,
}

#[derive(Debug, Clone)]
pub struct Proposal {
    pub proposal_id: String,
    pub doc_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub head_checksum: String,
    pub message: String,
    pub author: String,
    pub origin: ProposalOrigin,
    pub status: String,
    pub created_at: String,
    pub semantic_ops: Vec<Operation>,
    pub presentation_ops: Vec<PresentationOperation>,
    pub interaction_ops: Vec<InteractionOperation>,
    pub candidate: Option<CanonicalIr>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalReview {
    pub project_id: Option<String>,
    pub author: String,
    pub status: String,
    pub proposal_sha256: String,
    pub base_checksum: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalDecision {
    pub proposal_id: String,
    pub status: String,
}

struct PreparedProposal {
    payload: Value,
    compacted: Value,
    digest: String,
    candidate_checksum: String,
}

struct StoredProposal {
    proposal_id: String,
    project_id: String,
    base_version: i64,
    base_checksum: Option<String>,
    head_checksum: Option<String>,
    payload: Value,
    digest: String,
    author: String,
    status: String,
    decided_by: Option<String>,
    draft_version_id: Option<String>,
}

const LISTED_COLUMNS: &str = "p.proposal_id, p.proposal_sha256, p.status, p.author,
    p.base_version, p.base_checksum, p.created_at, p.decided_at,
    p.draft_version_id, p.proposal_payload->'identity' AS identity,
    COALESCE((p.base_version, p.base_checksum) = (
        SELECT v.version_number, v.checksum FROM versions v
        WHERE v.tenant_id=p.tenant_id AND v.project_id=p.project_id
        ORDER BY v.version_number DESC LIMIT 1
    ), false) AS current";

fn conflict(message: &str) -> ServiceError {
    ServiceError::idempotency_conflict(message)
}

fn operation_values<T>(operations: &[T], value: fn(&T) -> Value) -> Value {
    Value::Array(operations.iter().map(value).collect())
}

impl Proposal {
    pub fn validated(mut self) -> ServiceResult<Self> {
        if self.proposal_id.is_empty() {
            return Err(ServiceError::bad_request("proposal_id is required"));
        }
        if self.doc_id.is_empty() {
            return Err(ServiceError::bad_request("doc_id is required"));
        }
        self.tenant_id = strip(&self.tenant_id).to_owned();
        if self.tenant_id.is_empty() {
            return Err(ServiceError::bad_request("tenant_id is required"));
        }
        if self.project_id.is_empty() {
            self.project_id.clone_from(&self.doc_id);
        }
        if self.base_version < 1 {
            return Err(ServiceError::bad_request("base_version must be >= 1"));
        }
        if ![PENDING, APPROVED, REJECTED].contains(&self.status.as_str()) {
            return Err(ServiceError::bad_request("invalid proposal status"));
        }
        Ok(self)
    }

    pub fn identity_payload(&self, candidate_checksum: Option<&str>) -> Value {
        let mut identity = Map::new();
        let mut insert = |key: &str, value: Value| identity.insert(key.to_owned(), value);
        insert("proposal_id", json!(self.proposal_id));
        insert("proposal_type", json!(PROPOSAL_TYPE));
        insert("tenant_id", json!(self.tenant_id));
        insert("project_id", json!(self.project_id));
        insert("doc_id", json!(self.doc_id));
        insert("base_version", json!(self.base_version));
        insert("base_checksum", json!(self.base_checksum));
        insert("head_checksum", json!(self.head_checksum));
        insert("candidate_checksum", json!(candidate_checksum));
        insert("author", json!(self.author));
        if self.origin == ProposalOrigin::NativeAgent {
            insert("origin", json!(NATIVE_AGENT));
        }
        insert("message", json!(self.message));
        insert(
            "semantic_ops",
            operation_values(&self.semantic_ops, semantic_operation_value),
        );
        insert(
            "presentation_ops",
            operation_values(&self.presentation_ops, presentation_operation_value),
        );
        insert(
            "interaction_ops",
            operation_values(&self.interaction_ops, interaction_operation_value),
        );
        let mut identity = Value::Object(identity);
        normalize_stored_numbers(&mut identity);
        identity
    }

    fn normalized(mut self) -> Self {
        let semantic = self.semantic_ops.iter_mut().map(|op| &mut op.payload);
        let presentation = self.presentation_ops.iter_mut().map(|op| &mut op.payload);
        let interaction = self.interaction_ops.iter_mut().map(|op| &mut op.payload);
        semantic
            .chain(presentation)
            .chain(interaction)
            .flatten()
            .for_each(normalize_stored_numbers);
        if let Some(candidate) = &mut self.candidate {
            candidate.normalize_numbers();
        }
        self
    }

    fn keeping_withheld_actions(mut self, base: &StoredIr) -> ServiceResult<Self> {
        if let Some(candidate) = &mut self.candidate {
            keep_withheld_actions(
                &base.snapshot()?.ir,
                &candidate.presentation,
                &mut candidate.interaction,
            )?;
            candidate.normalize_numbers();
        }
        Ok(self)
    }

    pub fn sha256(&self) -> ServiceResult<String> {
        let checksum = match &self.candidate {
            Some(candidate) => Some(canonical_sha256(&candidate.payload())?),
            None => None,
        };
        canonical_sha256(&self.identity_payload(checksum.as_deref()))
    }

    fn prepare(&self) -> ServiceResult<PreparedProposal> {
        if self.status != PENDING {
            return Err(conflict("Only pending agent proposals can be persisted."));
        }
        if strip(&self.author).is_empty() {
            return Err(conflict(
                "A durable proposal requires an authenticated author.",
            ));
        }
        if self
            .semantic_ops
            .iter()
            .any(|operation| operation.target == Target::RlsIntent)
        {
            return Err(conflict(
                "Agent proposals cannot mutate semantic RLS policy without a dedicated security capability.",
            ));
        }
        let Some(candidate) = &self.candidate else {
            return Err(conflict(
                "A durable proposal requires a complete three-IR candidate.",
            ));
        };
        if text(&candidate.presentation, "doc_id") != self.doc_id
            || text(&candidate.interaction, "doc_id") != self.doc_id
        {
            return Err(conflict(
                "Proposal document identity does not match its candidate IRs.",
            ));
        }
        let candidate = candidate.payload();
        let candidate_checksum = canonical_sha256(&candidate)?;
        let identity = self.identity_payload(Some(&candidate_checksum));
        let digest = canonical_sha256(&identity)?;
        Ok(PreparedProposal {
            payload: json!({
                "identity": identity,
                "candidate": candidate,
                "candidate_checksum": candidate_checksum,
            }),
            compacted: json!({
                "identity": identity,
                "candidate_checksum": candidate_checksum,
            }),
            digest,
            candidate_checksum,
        })
    }
}

fn validate_proposal_base(
    proposal: &Proposal,
    base: &StoredIr,
    stored_checksum: &str,
    candidate_checksum: &str,
) -> ServiceResult<()> {
    let snapshot = base.snapshot()?;
    if stored_checksum != snapshot.checksum {
        return Err(conflict(
            "The proposal base version has an invalid canonical checksum.",
        ));
    }
    if proposal.base_checksum != snapshot.checksum || proposal.head_checksum != snapshot.checksum {
        return Err(conflict(
            "The proposal is not bound to the authoritative base checksum.",
        ));
    }
    let expected = materialize_authoring_candidate(
        &snapshot.ir,
        &proposal.semantic_ops,
        &proposal.presentation_ops,
        &proposal.interaction_ops,
    )?;
    if canonical_sha256(&expected.payload())? != candidate_checksum {
        return Err(conflict(
            "The proposal candidate does not match its typed operations.",
        ));
    }
    Ok(())
}

fn is_proposal_replay(row: &Row, prepared: &PreparedProposal) -> ServiceResult<bool> {
    if row.try_get::<_, &str>("proposal_sha256")? != prepared.digest {
        return Ok(false);
    }
    let stored: Value = row.try_get("proposal_payload")?;
    let status: &str = row.try_get("status")?;
    Ok(values_equal(&stored, &prepared.payload, Equality::Python)
        || ([APPROVED, REJECTED].contains(&status)
            && values_equal(&stored, &prepared.compacted, Equality::Python)))
}

impl StoredProposal {
    fn read(row: &Row) -> ServiceResult<Self> {
        let project_id: Option<String> = row.try_get("project_id")?;
        let proposal_type: Option<&str> = row.try_get("proposal_type")?;
        let project_id = project_id
            .filter(|_| proposal_type == Some(PROPOSAL_TYPE))
            .ok_or_else(|| conflict("Legacy proposal lacks durable authoring identity."))?;
        Ok(Self {
            proposal_id: row.try_get("proposal_id")?,
            project_id,
            base_version: integer(row, "base_version")?,
            base_checksum: row.try_get("base_checksum")?,
            head_checksum: row.try_get("head_checksum")?,
            payload: json_column(row, "proposal_payload")?.unwrap_or(Value::Null),
            digest: row.try_get("proposal_sha256")?,
            author: row.try_get("author")?,
            status: row.try_get("status")?,
            decided_by: row.try_get("decided_by")?,
            draft_version_id: row.try_get("draft_version_id")?,
        })
    }

    fn validate_identity(&self, approver_id: &str) -> ServiceResult<()> {
        let identity = &self.payload["identity"];
        if !identity.is_object() {
            return Err(conflict("Stored proposal payload is invalid."));
        }
        if canonical_sha256(identity)? != self.digest {
            return Err(conflict(
                "Stored proposal immutable identity was tampered with.",
            ));
        }
        if self.author == approver_id && identity["origin"].as_str() != Some(NATIVE_AGENT) {
            return Err(ServiceError::new(
                "A proposal author cannot approve their own proposal.",
                409,
                "PROPOSAL_SELF_APPROVAL",
            ));
        }
        Ok(())
    }

    fn validate_confirmations(
        &self,
        confirm_destructive: bool,
        confirm_high_cost: bool,
    ) -> ServiceResult<()> {
        let identity = &self.payload["identity"];
        if is_destructive(identity) && !confirm_destructive {
            return Err(ServiceError::new(
                "Destructive proposal requires explicit human confirmation.",
                409,
                "PROPOSAL_CONFIRMATION_REQUIRED",
            ));
        }
        if is_high_cost(identity.get("presentation_ops"))? && !confirm_high_cost {
            return Err(ServiceError::new(
                "High-cost custom visual proposal requires explicit human confirmation (confirm_high_cost).",
                409,
                "PROPOSAL_CONFIRMATION_REQUIRED",
            ));
        }
        Ok(())
    }

    fn candidate(&self) -> ServiceResult<IrSnapshot> {
        let candidate = &self.payload["candidate"];
        if !candidate.is_object() {
            return Err(conflict("Stored proposal candidate is invalid."));
        }
        let snapshot = StoredIr {
            semantic: candidate.get("semantic").cloned(),
            presentation: candidate.get("presentation").cloned(),
            interaction: candidate.get("interaction").cloned(),
        }
        .snapshot()?;
        let checksum = Some(snapshot.checksum.as_str());
        if self.payload["candidate_checksum"].as_str() != checksum
            || self.payload["identity"]["candidate_checksum"].as_str() != checksum
        {
            return Err(conflict("Stored proposal candidate was tampered with."));
        }
        Ok(snapshot)
    }
}

fn operations(identity: &Value) -> impl Iterator<Item = &Value> {
    OPERATION_GROUPS
        .iter()
        .flat_map(|group| items(identity, group))
}

fn is_destructive(identity: &Value) -> bool {
    operations(identity).any(|operation| operation["kind"].as_str() == Some("remove"))
}

fn listed_proposal(row: &Row, identity: &Value, high_cost: bool) -> ServiceResult<Value> {
    let changes: Vec<Value> = operations(identity)
        .take(MAX_LISTED_CHANGES)
        .map(|operation| {
            json!({
                "kind": operation["kind"],
                "target": operation["target"],
                "name": operation["name"],
                "title": operation["payload"]["title"].as_str(),
            })
        })
        .collect();
    let decided_at: Option<DateTime<Utc>> = row.try_get("decided_at")?;
    Ok(json!({
        "proposal_id": row.try_get::<_, &str>("proposal_id")?,
        "proposal_sha256": row.try_get::<_, &str>("proposal_sha256")?,
        "status": row.try_get::<_, &str>("status")?,
        "author": row.try_get::<_, &str>("author")?,
        "origin": identity["origin"].as_str().unwrap_or("external_agent"),
        "message": identity["message"].as_str().unwrap_or_default(),
        "base_version": integer(row, "base_version")?,
        "base_checksum": row.try_get::<_, Option<&str>>("base_checksum")?,
        "current": row.try_get::<_, bool>("current")?,
        "destructive": is_destructive(identity),
        "high_cost": high_cost,
        "change_count": operations(identity).count(),
        "changes": changes,
        "created_at": row.try_get::<_, DateTime<Utc>>("created_at")?,
        "decided_at": decided_at,
        "draft_version_id": row.try_get::<_, Option<&str>>("draft_version_id")?,
    }))
}

fn listed_high_cost(identity: &Value) -> bool {
    is_high_cost(identity.get("presentation_ops")).unwrap_or(true)
}

fn is_high_cost(operations: Option<&Value>) -> ServiceResult<bool> {
    let invalid = || conflict("Stored proposal operations are invalid.");
    let operations = match operations {
        None => return Ok(false),
        Some(Value::Array(operations)) => operations
            .iter()
            .map(PresentationOperation::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid())?,
        Some(_) => return Err(invalid()),
    };
    let estimate =
        estimate_presentation_operations(&operations, COST_BUDGETS).map_err(|_| invalid())?;
    Ok(estimate["requires_user_confirmation"].as_bool() == Some(true))
}

fn validate_head(
    proposal: &StoredProposal,
    ir: &StoredIr,
    checksum: &str,
) -> ServiceResult<IrSnapshot> {
    let base = ir.snapshot()?;
    let authoritative = &base.checksum;
    if checksum != authoritative
        || proposal.base_checksum.as_ref() != Some(authoritative)
        || proposal.head_checksum.as_ref() != Some(authoritative)
    {
        return Err(conflict(
            "The authoritative proposal base changed after review.",
        ));
    }
    Ok(base)
}

async fn approved_replay(
    client: &Client,
    tenant_id: &str,
    proposal: &StoredProposal,
    approver_id: &str,
) -> ServiceResult<Version> {
    let draft_id = proposal
        .draft_version_id
        .as_deref()
        .filter(|id| !id.is_empty() && proposal.decided_by.as_deref() == Some(approver_id))
        .ok_or_else(|| conflict("The proposal was already decided by another principal."))?;
    version_by_id(client, tenant_id, draft_id)
        .await?
        .ok_or_else(|| conflict("Approved proposal is missing its durable draft."))
}

impl PostgresStore {
    pub async fn save_agent_proposal(&self, proposal: Proposal) -> ServiceResult<Proposal> {
        let proposal = proposal.validated()?;
        let (proposal, prepared) = blocking(move || {
            let proposal = proposal.normalized();
            let prepared = proposal.prepare()?;
            Ok((proposal, prepared))
        })
        .await?;
        let transaction = self.transaction(&proposal.tenant_id).await?;
        let existing = transaction
            .query_opt(
                "SELECT status, proposal_sha256, proposal_payload FROM agent_proposals
                   WHERE tenant_id=$1 AND proposal_id=$2 FOR SHARE",
                &[&proposal.tenant_id, &proposal.proposal_id],
            )
            .await?;
        let base = transaction
            .query_opt(
                "SELECT id, checksum, semantic_model, presentation_ir, interaction_ir
                   FROM versions
                   WHERE tenant_id=$1 AND project_id=$2 AND version_number=$3::bigint
                   FOR SHARE",
                &[
                    &proposal.tenant_id,
                    &proposal.project_id,
                    &proposal.base_version,
                ],
            )
            .await?;
        let base = match base {
            Some(row) => Some((StoredIr::read(&row)?, row.try_get::<_, String>("checksum")?)),
            None => None,
        };
        let (proposal, prepared, base) = blocking(move || {
            let Some((ir, _)) = base
                .as_ref()
                .filter(|_| !proposal.interaction_ops.is_empty())
            else {
                return Ok((proposal, prepared, base));
            };
            let proposal = proposal.keeping_withheld_actions(ir)?;
            let prepared = proposal.prepare()?;
            Ok((proposal, prepared, base))
        })
        .await?;
        if let Some(existing) = existing {
            if !is_proposal_replay(&existing, &prepared)? {
                return Err(conflict(
                    "The proposal_id is already bound to different immutable content.",
                ));
            }
            transaction.commit().await?;
            return Ok(proposal);
        }
        let (base_ir, base_checksum) = base.ok_or_else(|| {
            ServiceError::not_found("Version", &proposal.base_version.to_string())
        })?;
        let (proposal, prepared) = blocking(move || {
            validate_proposal_base(
                &proposal,
                &base_ir,
                &base_checksum,
                &prepared.candidate_checksum,
            )?;
            Ok((proposal, prepared))
        })
        .await?;
        let head = transaction
            .query_opt(
                "SELECT version_number, checksum FROM versions
                   WHERE tenant_id=$1 AND project_id=$2
                   ORDER BY version_number DESC LIMIT 1 FOR SHARE",
                &[&proposal.tenant_id, &proposal.project_id],
            )
            .await?;
        let current = match &head {
            Some(head) => {
                integer(head, "version_number")? == proposal.base_version
                    && head.try_get::<_, &str>("checksum")? == proposal.head_checksum
            }
            None => false,
        };
        if !current {
            return Err(conflict(
                "The proposal was created against a stale project head.",
            ));
        }
        transaction
            .execute(
                "INSERT INTO agent_proposals(
                       tenant_id, proposal_id, doc_id, project_id, proposal_type,
                       base_version, base_checksum, head_checksum, proposal_payload,
                       proposal_sha256, status, author, created_at
                   ) VALUES ($1,$2,$3,$4,$5,$6::bigint,$7,$8,$9,$10,'pending',$11,$12::text::timestamptz)",
                &[
                    &proposal.tenant_id,
                    &proposal.proposal_id,
                    &proposal.doc_id,
                    &proposal.project_id,
                    &PROPOSAL_TYPE,
                    &proposal.base_version,
                    &proposal.base_checksum,
                    &proposal.head_checksum,
                    &prepared.payload,
                    &prepared.digest,
                    &proposal.author,
                    &proposal.created_at,
                ],
            )
            .await?;
        transaction.commit().await?;
        Ok(proposal)
    }

    pub async fn list_agent_proposals(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Vec<Value>> {
        let transaction = self.transaction(tenant_id).await?;
        let rows = transaction
            .query(
                &format!(
                    "SELECT {LISTED_COLUMNS} FROM agent_proposals p
                       WHERE p.tenant_id=$1 AND p.project_id=$2 AND p.proposal_type=$3
                         AND jsonb_typeof(p.proposal_payload->'identity')='object'
                       ORDER BY (p.status='pending') DESC, p.created_at DESC, p.proposal_id
                       LIMIT $4"
                ),
                &[
                    &tenant_id,
                    &project_id,
                    &PROPOSAL_TYPE,
                    &MAX_LISTED_PROPOSALS,
                ],
            )
            .await?;
        transaction.commit().await?;
        rows.iter()
            .map(|row| {
                let identity: Value = row.try_get("identity")?;
                listed_proposal(row, &identity, listed_high_cost(&identity))
            })
            .collect()
    }

    pub async fn agent_proposal_detail(
        &self,
        tenant_id: &str,
        project_id: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        let transaction = self.transaction(tenant_id).await?;
        let row = transaction
            .query_opt(
                &format!(
                    "SELECT {LISTED_COLUMNS}, p.proposal_payload->'candidate' AS candidate,
                            b.semantic_model, b.presentation_ir, b.interaction_ir
                       FROM agent_proposals p
                       JOIN versions b ON b.tenant_id=p.tenant_id AND b.project_id=p.project_id
                         AND b.version_number=p.base_version
                       WHERE p.tenant_id=$1 AND p.project_id=$2 AND p.proposal_type=$3
                         AND p.proposal_id=$4
                         AND jsonb_typeof(p.proposal_payload->'identity')='object'"
                ),
                &[&tenant_id, &project_id, &PROPOSAL_TYPE, &proposal_id],
            )
            .await?;
        transaction.commit().await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Agent proposal", proposal_id))?;
        let identity: Value = row.try_get("identity")?;
        let high_cost = is_high_cost(identity.get("presentation_ops"))?;
        let mut detail = listed_proposal(&row, &identity, high_cost)?;
        let base = StoredIr::read(&row)?;
        let candidate: Option<Value> = row.try_get("candidate")?;
        blocking(move || {
            if detail["proposal_sha256"] != json!(canonical_sha256(&identity)?) {
                return Err(conflict(
                    "Stored proposal immutable identity was tampered with.",
                ));
            }
            if let Some(candidate) = &candidate
                && identity["candidate_checksum"] != json!(canonical_sha256(candidate)?)
            {
                return Err(conflict("Stored proposal candidate was tampered with."));
            }
            let base = base.snapshot()?;
            if detail["base_checksum"] != json!(base.checksum) {
                return Err(conflict(
                    "The proposal base version has an invalid canonical checksum.",
                ));
            }
            detail["base"] = base.ir.payload();
            detail["candidate"] = json!(candidate);
            Ok(detail)
        })
        .await
    }

    pub async fn review_agent_proposal(
        &self,
        tenant_id: &str,
        project_id: &str,
        proposal_id: &str,
    ) -> ServiceResult<ProposalReview> {
        let transaction = self.transaction(tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT project_id, author, status, proposal_sha256, base_checksum
                FROM agent_proposals WHERE tenant_id=$1 AND project_id=$2 AND proposal_id=$3",
                &[&tenant_id, &project_id, &proposal_id],
            )
            .await?;
        transaction.commit().await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Agent proposal", proposal_id))?;
        Ok(ProposalReview {
            project_id: row.try_get("project_id")?,
            author: row.try_get("author")?,
            status: row.try_get("status")?,
            proposal_sha256: row.try_get("proposal_sha256")?,
            base_checksum: row.try_get("base_checksum")?,
        })
    }

    pub async fn reject_agent_proposal(
        &self,
        tenant_id: &str,
        project_id: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<ProposalDecision> {
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT status, decided_by, proposal_sha256 FROM agent_proposals
                WHERE tenant_id=$1 AND project_id=$2 AND proposal_id=$3 FOR UPDATE",
                &[&tenant_id, &project_id, &proposal_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Agent proposal", proposal_id))?;
        ProjectAccess::new(tenant_id, principal_id, project_id)
            .require(&transaction, Permission::Author.as_str(), &[])
            .await?;
        if row.try_get::<_, &str>("proposal_sha256")? != expected_sha256 {
            return Err(conflict("La propuesta cambió después de la revisión."));
        }
        let status: &str = row.try_get("status")?;
        let decided_by: Option<&str> = row.try_get("decided_by")?;
        let decision = ProposalDecision {
            proposal_id: proposal_id.to_owned(),
            status: REJECTED.to_owned(),
        };
        if status == REJECTED && decided_by == Some(principal_id) {
            transaction.commit().await?;
            return Ok(decision);
        }
        if status != PENDING {
            return Err(conflict("La propuesta ya fue decidida."));
        }
        transaction
            .execute(
                "UPDATE agent_proposals SET status='rejected', decided_by=$1, decided_at=now()
                WHERE tenant_id=$2 AND project_id=$3 AND proposal_id=$4",
                &[&principal_id, &tenant_id, &project_id, &proposal_id],
            )
            .await?;
        transaction.commit().await?;
        Ok(decision)
    }

    pub async fn approve_agent_proposal_to_draft(
        &self,
        tenant_id: &str,
        proposal_id: &str,
        approver_id: &str,
        confirm_destructive: bool,
        confirm_high_cost: bool,
    ) -> ServiceResult<Version> {
        if strip(approver_id).is_empty() {
            return Err(conflict("An authenticated approver is required."));
        }
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        let row = transaction
            .query_opt(
                "SELECT * FROM agent_proposals WHERE tenant_id=$1 AND proposal_id=$2 FOR UPDATE",
                &[&tenant_id, &proposal_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Agent proposal", proposal_id))?;
        let proposal = StoredProposal::read(&row)?;
        ProjectAccess::new(tenant_id, approver_id, &proposal.project_id)
            .require(&transaction, Permission::Author.as_str(), &[])
            .await?;
        proposal.validate_identity(approver_id)?;
        if proposal.status == APPROVED {
            let version = approved_replay(&transaction, tenant_id, &proposal, approver_id).await?;
            transaction.commit().await?;
            return Ok(version);
        }
        if proposal.status != PENDING {
            return Err(conflict("The proposal is no longer pending."));
        }
        proposal.validate_confirmations(confirm_destructive, confirm_high_cost)?;
        let version = self
            .approve_to_draft_in(&transaction, tenant_id, proposal, approver_id)
            .await?;
        transaction.commit().await?;
        Ok(version)
    }

    async fn approve_to_draft_in(
        &self,
        client: &Client,
        tenant_id: &str,
        proposal: StoredProposal,
        approver_id: &str,
    ) -> ServiceResult<Version> {
        let project_id = proposal.project_id.clone();
        lock_project(client, tenant_id, &project_id).await?;
        let (head, snapshot_backed) = self
            .lock_authoring_head(client, tenant_id, &project_id)
            .await?
            .filter(|(head, _)| head.version_number == proposal.base_version)
            .ok_or_else(|| conflict("The proposal base version is stale."))?;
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
        let (proposal, candidate, render_plan) = blocking(move || {
            let base = validate_head(&proposal, &ir, &checksum)?;
            let (candidate, render_plan) =
                with_render_plan(&base, stored.as_ref(), proposal.candidate()?)?;
            Ok((proposal, candidate, render_plan))
        })
        .await?;
        let results = self
            .derived_authoring_results(&candidate, &render_plan, datasets.as_ref())
            .await?;
        let draft_id = format!("agent-{}", proposal.proposal_id);
        let version = insert_draft(
            client,
            tenant_id,
            &project_id,
            &DraftVersion {
                id: &draft_id,
                parent_id: &parent_id,
                version_number: version_number + 1,
                created_by: approver_id,
                message: proposal.payload["identity"]["message"]
                    .as_str()
                    .filter(|message| !message.is_empty()),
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
        let decided = client
            .execute(
                "UPDATE agent_proposals
                   SET status='approved', decided_by=$1, decided_at=now(), draft_version_id=$2
                   WHERE tenant_id=$3 AND proposal_id=$4 AND status='pending'",
                &[&approver_id, &draft_id, &tenant_id, &proposal.proposal_id],
            )
            .await?;
        if decided != 1 {
            return Err(conflict("Proposal decision raced with another approver."));
        }
        Ok(version)
    }
}

#[cfg(test)]
mod tests;
