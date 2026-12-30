use std::sync::Arc;

use chrono::DateTime;
use dataviz_custom_visual::{
    CUSTOM_VISUAL_SPEC_PROPERTY, DEFAULT_QUERY_CELL_BUDGET, DEFAULT_RENDER_UNIT_BUDGET,
    Error as CustomVisualError, parse_spec,
};
use dataviz_pycompat::{strip, truthy};
use dataviz_semantic_authoring::batch::materialize_agent_batch;
use dataviz_semantic_authoring::interaction::InteractionTarget;
use dataviz_semantic_authoring::presentation::PresentationTarget;
use dataviz_semantic_authoring::{
    BatchRequest, Change, CostBudgets, DEFAULT_BUDGET, InteractionOperation, Operation,
    PresentationOperation, SemanticModel, Target, diff, estimate_presentation_operations,
};
use dataviz_service_core::time::isoformat;
use dataviz_service_core::{Permission, ServiceError, ServiceResult, Version};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::McpSession;
use crate::adapter::{OP_KEYS, blocking, conflict, domain, invalid, rejected, string};
use crate::head::{Head, checksum, interaction_numbers, page_numbers, visual_numbers};
use crate::safety::scan_forbidden_carriers;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProposalOrigin {
    #[default]
    ExternalAgent,
    NativeAgent,
}

impl ProposalOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalAgent => "external_agent",
            Self::NativeAgent => "native_agent",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Operations {
    pub semantic_ops: Vec<Operation>,
    pub presentation_ops: Vec<PresentationOperation>,
    pub interaction_ops: Vec<InteractionOperation>,
}

fn validate_visual(visual: &Value) -> ServiceResult<()> {
    let spec = &visual["properties"][CUSTOM_VISUAL_SPEC_PROPERTY];
    if visual["intent"] != "custom_visual" {
        return if spec.is_null() {
            Ok(())
        } else {
            Err(rejected(format!(
                "{CUSTOM_VISUAL_SPEC_PROPERTY} requires intent custom_visual"
            )))
        };
    }
    let parsed = parse_spec(spec).map_err(|e| {
        let (CustomVisualError::Value(reason) | CustomVisualError::Type(reason)) = e;
        rejected(reason)
    })?;
    let bindings = visual["bindings"].as_array().ok_or_else(invalid)?;
    if parsed
        .roles
        .iter()
        .any(|role| !bindings.iter().any(|b| b["role"] == role.as_str()))
    {
        return Err(rejected(
            "every role used by the custom visual needs a binding".to_owned(),
        ));
    }
    Ok(())
}

fn parse<T>(
    key: &str,
    group: &[Value],
    parser: fn(&Value) -> Result<T, String>,
) -> ServiceResult<Vec<T>> {
    group
        .iter()
        .enumerate()
        .map(|(i, v)| parser(v).map_err(|e| rejected(format!("{key}[{i}]: {e}"))))
        .collect()
}

impl Operations {
    pub fn decode(args: &Value) -> ServiceResult<Self> {
        let mut groups: [&[Value]; 3] = [&[]; 3];
        for (group, key) in groups.iter_mut().zip(OP_KEYS) {
            if truthy(&args[key]) {
                *group = args[key].as_array().ok_or_else(invalid)?;
            }
        }
        for key in OP_KEYS {
            scan_forbidden_carriers(&args[key])?;
        }
        let count: usize = groups.iter().map(|g| g.len()).sum();
        if !(1..=200).contains(&count) {
            return Err(rejected("Send between 1 and 200 operations.".to_owned()));
        }
        let semantic_ops = parse(OP_KEYS[0], groups[0], Operation::parse)?;
        let mut presentation_ops = parse(OP_KEYS[1], groups[1], PresentationOperation::parse)?;
        for op in &mut presentation_ops {
            let Some(payload) = &mut op.payload else {
                continue;
            };
            match op.target {
                PresentationTarget::Visual { .. } => {
                    visual_numbers(payload)?;
                    validate_visual(payload)?;
                }
                PresentationTarget::Page => {
                    page_numbers(payload)?;
                    for visual in payload["visuals"].as_array().ok_or_else(invalid)? {
                        validate_visual(visual)?;
                    }
                }
            }
        }
        let mut interaction_ops = parse(OP_KEYS[2], groups[2], InteractionOperation::parse)?;
        for op in &mut interaction_ops {
            if op.target == InteractionTarget::Page
                && let Some(payload) = &mut op.payload
            {
                interaction_numbers(payload)?;
            }
        }
        if semantic_ops.iter().any(|op| op.target == Target::RlsIntent) {
            return Err(ServiceError::access_denied());
        }
        Ok(Self {
            semantic_ops,
            presentation_ops,
            interaction_ops,
        })
    }

    pub fn cost_report(&self) -> ServiceResult<Value> {
        estimate_presentation_operations(
            &self.presentation_ops,
            CostBudgets {
                render_unit_budget: DEFAULT_RENDER_UNIT_BUDGET,
                query_cell_budget: DEFAULT_QUERY_CELL_BUDGET,
            },
        )
        .map_err(|_| invalid())
    }

    pub fn semantic_values(&self) -> Vec<Value> {
        self.semantic_ops.iter().map(|op| {
            let mut payload = op.payload.clone();
            if op.target == Target::Relationship && let Some(Value::Object(fields)) = &mut payload {
                fields.entry("join_key_mode").or_insert(json!("exact"));
            }
            json!({"kind":op.kind.label(),"target":op.target.label(),"name":op.name,"payload":payload})
        }).collect()
    }

    pub fn presentation_values(&self) -> Vec<Value> {
        self.presentation_ops.iter().map(|op| {
            let (target,page_id) = match &op.target {
                PresentationTarget::Page => ("page",None),
                PresentationTarget::Visual { page_id } => ("visual",Some(page_id)),
            };
            json!({"kind":op.kind.label(),"target":target,"name":op.name,"page_id":page_id,"payload":op.payload})
        }).collect()
    }

    pub fn interaction_values(&self) -> Vec<Value> {
        self.interaction_ops
            .iter()
            .map(|op| {
                let target = match op.target {
                    InteractionTarget::Page => "page",
                    InteractionTarget::GlobalFilter => "global_filter",
                };
                json!({"kind":op.kind.label(),"target":target,"name":op.name,"payload":op.payload})
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub semantic: SemanticModel,
    pub presentation: Value,
    pub interaction: Value,
    pub checksum: String,
}

const ORPHAN_PAGE_HINT: &str = ". When removing a page, also send interaction_ops {\"kind\":\"remove\",\"target\":\"page\",\"name\":\"<page_id>\",\"payload\":null} in the same call.";

struct Prepared {
    head: Arc<Head>,
    operations: Operations,
    candidate: Candidate,
}

fn diff_view(changes: &[Change], preview: bool) -> ServiceResult<Value> {
    let mut view = if preview {
        json!({"is_empty":changes.is_empty(),"added":[],"removed":[],"changed":[]})
    } else {
        json!({"added":[],"removed":[],"changed":[]})
    };
    for change in changes {
        let target = change.target.label();
        let item = if preview {
            json!({"target":target,"name":change.name})
        } else {
            json!([target, change.name])
        };
        view[change.kind.label()]
            .as_array_mut()
            .ok_or_else(invalid)?
            .push(item);
    }
    Ok(view)
}

impl Prepared {
    fn new(head: Arc<Head>, args: Value) -> ServiceResult<Self> {
        let mut operations = Operations::decode(&args)?;
        if (!args["expected_base_version_id"].is_null()
            && args["expected_base_version_id"] != head.version_id)
            || (!args["expected_base_version"].is_null()
                && args["expected_base_version"].as_i64() != Some(head.version_number))
            || (!args["expected_base_checksum"].is_null()
                && args["expected_base_checksum"] != head.checksum)
        {
            return Err(conflict());
        }
        let batch = materialize_agent_batch(
            BatchRequest {
                semantic: head.semantic.clone(),
                presentation: Some(head.presentation.clone()),
                interaction: Some(head.interaction.clone()),
                semantic_ops: operations.semantic_ops.clone(),
                presentation_ops: std::mem::take(&mut operations.presentation_ops),
                interaction_ops: operations.interaction_ops.clone(),
            },
            &DEFAULT_BUDGET,
        )
        .map_err(|e| {
            let mut reason = e.to_string();
            if reason.contains("InteractionIR references nonexistent presentation page") {
                reason.push_str(ORPHAN_PAGE_HINT);
            }
            rejected(reason)
        })?;
        operations.presentation_ops = batch.presentation_ops;
        let semantic = batch.semantic;
        let presentation = batch.presentation.ok_or_else(invalid)?;
        let interaction = batch.interaction.ok_or_else(invalid)?;
        let checksum = checksum(&semantic, &presentation, &interaction)?;
        Ok(Self {
            head,
            operations,
            candidate: Candidate {
                semantic,
                presentation,
                interaction,
                checksum,
            },
        })
    }

    fn changes(&self) -> Vec<Change> {
        diff(&self.head.semantic, &self.candidate.semantic)
    }

    fn view(self, preview: bool) -> ServiceResult<Value> {
        let ops = &self.operations;
        let cost = ops.cost_report()?;
        if preview {
            Ok(json!({
                "project_id": self.head.project_id,
                "base_version": self.head.version_number,
                "base_checksum": self.head.checksum,
                "candidate_checksum": self.candidate.checksum,
                "semantic_diff": diff_view(&self.changes(), true)?,
                "presentation_operations": ops.presentation_values(),
                "interaction_operations": ops.interaction_values(),
                "cost_report": cost
            }))
        } else {
            Ok(json!({
                "ok": true,
                "project_id": self.head.project_id,
                "base_version": self.head.version_number,
                "base_checksum": self.head.checksum,
                "candidate_checksum": self.candidate.checksum,
                "operation_counts": {
                    "semantic": ops.semantic_ops.len(),
                    "presentation": ops.presentation_ops.len(),
                    "interaction": ops.interaction_ops.len()
                },
                "cost_report": cost
            }))
        }
    }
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
    pub operations: Operations,
    pub changes: Vec<Change>,
    pub candidate: Candidate,
}

impl Proposal {
    pub fn identity_payload(&self) -> ServiceResult<Value> {
        let ops = &self.operations;
        domain(
            "proposal_identity_payload",
            json!({
                "proposal_id": self.proposal_id,
                "proposal_type": "authoring",
                "tenant_id": self.tenant_id,
                "project_id": self.project_id,
                "doc_id": self.doc_id,
                "base_version": self.base_version,
                "base_checksum": self.base_checksum,
                "head_checksum": self.head_checksum,
                "author": self.author,
                "origin": self.origin.as_str(),
                "message": self.message,
                "semantic_ops": ops.semantic_values(),
                "presentation_ops": ops.presentation_values(),
                "interaction_ops": ops.interaction_values(),
                "candidate_semantic": self.candidate.semantic.to_value(),
                "candidate_presentation": self.candidate.presentation,
                "candidate_interaction": self.candidate.interaction
            }),
        )
    }

    pub fn summary(&self) -> ServiceResult<Value> {
        let ops = &self.operations;
        let identity = self.identity_payload()?;
        let sha = domain("proposal_canonical_sha256", json!({"payload":identity}))?;
        Ok(json!({
            "proposal_id": self.proposal_id,
            "doc_id": self.doc_id,
            "tenant_id": self.tenant_id,
            "project_id": self.project_id,
            "proposal_type": "authoring",
            "origin": self.origin.as_str(),
            "base_version": self.base_version,
            "base_checksum": self.base_checksum,
            "head_checksum": self.head_checksum,
            "message": self.message,
            "author": self.author,
            "created_at": self.created_at,
            "status": self.status,
            "op_count": ops.semantic_ops.len(),
            "presentation_op_count": ops.presentation_ops.len(),
            "interaction_op_count": ops.interaction_ops.len(),
            "proposal_sha256": sha,
            "diff": diff_view(&self.changes, false)?
        }))
    }
}

#[derive(Debug, Clone)]
pub struct ApplyRequest {
    pub principal_id: String,
    pub idempotency_key: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub operations: Operations,
    pub message: String,
    pub can_manage_rls: bool,
    pub applied_proposal_id: String,
}

impl McpSession {
    async fn operations_view(
        &self,
        project: &str,
        args: Value,
        preview: bool,
    ) -> ServiceResult<Value> {
        let head = self.load_head(project, Permission::Author, true).await?;
        let prepared = blocking(move || Prepared::new(head, args)).await?;
        self.reject_broken_visuals(&prepared).await?;
        blocking(move || prepared.view(preview)).await
    }

    async fn reject_broken_visuals(&self, prepared: &Prepared) -> ServiceResult<()> {
        let head = &prepared.head;
        let candidate = &prepared.candidate;
        let broken = self
            .services
            .store
            .broken_visuals(
                (
                    head.semantic.clone(),
                    head.presentation.clone(),
                    head.interaction.clone(),
                ),
                (
                    candidate.semantic.clone(),
                    candidate.presentation.clone(),
                    candidate.interaction.clone(),
                ),
            )
            .await?;
        if broken.is_empty() {
            Ok(())
        } else {
            Err(rejected(broken.join("; ")))
        }
    }

    pub async fn validate_operations(&self, project: &str, args: Value) -> ServiceResult<Value> {
        self.operations_view(project, args, false).await
    }

    pub async fn preview_operations(&self, project: &str, args: Value) -> ServiceResult<Value> {
        self.operations_view(project, args, true).await
    }

    pub async fn request_authoring_proposal(
        &self,
        project: &str,
        args: Value,
        snapshot: Option<&Value>,
    ) -> ServiceResult<Value> {
        let message = args
            .get("message")
            .map(string)
            .transpose()?
            .unwrap_or_default()
            .to_owned();
        if message.chars().count() > 500 {
            return Err(invalid());
        }
        scan_forbidden_carriers(&args["message"])?;
        let head = self.load_head(project, Permission::Author, true).await?;
        let (prepared, changes) = blocking(move || {
            let prepared = Prepared::new(head, args)?;
            let changes = prepared.changes();
            Ok((prepared, changes))
        })
        .await?;
        self.reject_broken_visuals(&prepared).await?;
        let head = prepared.head;
        let doc_id = string(&head.presentation["doc_id"])?;
        let tenant = strip(&self.principal.tenant_id);
        if doc_id.is_empty() || tenant.is_empty() {
            return Err(invalid());
        }
        let now = self.services.clock.now().await;
        let proposal_id = Uuid::new_v4().simple().to_string();
        let proposal = Proposal {
            proposal_id: proposal_id.clone(),
            doc_id: doc_id.to_owned(),
            tenant_id: tenant.to_owned(),
            project_id: head.project_id.clone(),
            base_version: head.version_number,
            base_checksum: head.checksum.clone(),
            head_checksum: head.checksum.clone(),
            message: message.clone(),
            author: self.principal.id.clone(),
            origin: self.origin,
            status: "pending".into(),
            created_at: isoformat(now),
            operations: prepared.operations.clone(),
            changes,
            candidate: prepared.candidate,
        };
        self.validate_evidence(snapshot, &head.project_id, false)
            .await?;
        let persisted = self.services.store.save_agent_proposal(proposal).await?;
        let mut result = blocking(move || {
            let Value::Object(summary) = persisted.summary()? else {
                return Err(invalid());
            };
            let mut result =
                json!({"persisted":true,"cost_report":persisted.operations.cost_report()?});
            result.as_object_mut().ok_or_else(invalid)?.extend(summary);
            Ok(result)
        })
        .await?;
        if result["cost_report"]["requires_user_confirmation"] != false
            || !self
                .services
                .authorization
                .is_apply_authoring_authorized(&self.principal, &self.resource(&head.project_id)?)
                .await?
        {
            result["required_permission"] = json!("apply_authoring");
            return Ok(result);
        }
        let applied = self
            .apply_validated_operations_to_head(
                &head,
                prepared.operations,
                proposal_id,
                message,
                snapshot,
            )
            .await?;
        result["status"] = json!("applied");
        result["applied_version_id"] = json!(applied.id);
        result["applied_version_number"] = json!(applied.version_number);
        result["applied_checksum"] = json!(applied.checksum);
        Ok(result)
    }

    async fn validate_evidence(
        &self,
        snapshot: Option<&Value>,
        project: &str,
        applying: bool,
    ) -> ServiceResult<()> {
        if let Some(snapshot) = snapshot {
            self.analysis()?
                .validate_snapshot(&self.principal, snapshot)
                .await?;
        }
        let resource = self.resource(project)?;
        self.services
            .authorization
            .authorize(&self.principal, Permission::Author, &resource)
            .await?;
        if applying {
            self.services
                .authorization
                .authorize_apply_authoring(&self.principal, &resource)
                .await?;
        }
        if let Some(snapshot) = snapshot {
            let expiry = DateTime::parse_from_rfc3339(string(&snapshot["expires_at"])?)
                .map_err(|_| invalid())?;
            if expiry <= self.services.clock.now().await {
                return Err(ServiceError::access_denied());
            }
        }
        self.active().await
    }

    async fn apply_validated_operations_to_head(
        &self,
        head: &Head,
        operations: Operations,
        proposal_id: String,
        message: String,
        snapshot: Option<&Value>,
    ) -> ServiceResult<Version> {
        self.services
            .authorization
            .authorize_apply_authoring(&self.principal, &self.resource(&head.project_id)?)
            .await?;
        self.validate_evidence(snapshot, &head.project_id, true)
            .await?;
        self.services
            .store
            .apply_authoring_operations_to_draft(
                &self.principal.tenant_id,
                &head.project_id,
                ApplyRequest {
                    principal_id: self.principal.id.clone(),
                    idempotency_key: format!("apply_authoring-proposal-{proposal_id}"),
                    base_version: head.version_number,
                    base_checksum: head.checksum.clone(),
                    operations,
                    message,
                    can_manage_rls: false,
                    applied_proposal_id: proposal_id,
                },
            )
            .await
    }
}
