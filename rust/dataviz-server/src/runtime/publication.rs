use super::*;
use api::{AuthoringAction, ResourceRef};
use chrono::Utc;
use dataviz_service_core::Permission;
use dataviz_service_governance_publication as governance;
use dataviz_service_insight::PostgresKnowledgeRegistry;
use st::{PublicationCandidate as Candidate, PublicationKind as Kind};
use uuid::Uuid;

const MAX_LOGGED_OMISSIONS: usize = 20;

fn decide(mut request: Value) -> ServiceResult<Value> {
    request["protocol"] = json!(governance::PROTOCOL);
    let response = governance::run(&serde_json::to_vec(&request).map_err(ServiceError::internal)?);
    let mut response: Value = serde_json::from_slice(&response).map_err(ServiceError::internal)?;
    let message = response["message"]
        .as_str()
        .unwrap_or("Invalid publication request.");
    match (response["status"].as_str(), response["class"].as_str()) {
        (Some("ok"), _) => Ok(response["result"].take()),
        (_, Some("PublicationApprovalError")) => Err(st::publication_approval(message)),
        (_, Some("PublicationConflictError")) => Err(st::publication_conflict(message)),
        (_, Some("ValueError")) => Err(ServiceError::bad_request(message)),
        _ => Err(ServiceError::internal("Invalid publication decision")),
    }
}

fn resource(c: &Candidate) -> ResourceRef {
    ResourceRef {
        tenant_id: c.tenant_id.clone(),
        organization_id: c.organization_id.clone(),
        project_id: Some(c.project_id.clone()),
        version_id: None,
    }
}

fn activation(operation: &str, kind: Kind) -> ServiceResult<Value> {
    decide(json!({"op":"activation_plan","operation":operation,"kind":kind}))
}
async fn may_review(
    runtime: &Runtime,
    p: &Principal,
    r: &ResourceRef,
    kind: Kind,
) -> ServiceResult<bool> {
    let auth = runtime.authorization();
    let plan = activation("review", kind)?;
    for a in plan["actions"].as_array().into_iter().flatten() {
        let permission = Permission::parse(action(a)?.permission().as_str())
            .ok_or_else(ServiceError::access_denied)?;
        if auth.is_authorized(p, permission, r).await? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn action(v: &Value) -> ServiceResult<AuthoringAction> {
    v.as_str()
        .and_then(AuthoringAction::parse)
        .ok_or_else(ServiceError::access_denied)
}
fn replay(c: &Candidate, p: &Principal, id: Option<&str>, saved: Value) -> ServiceResult<Value> {
    decide(
        json!({"op":"replay_fence","stage":if id.is_some(){"activate"}else{"approve"},"actor_id":p.id,
        "candidate":{"id":c.id,"target_version":c.target_version,"kind":c.kind,"target_checksum":c.target_checksum,"diff_sha256":c.diff_sha256,"requested_by":c.requested_by,"approval_id":id},
        "record":{"candidate_id":saved["candidate_id"],"target_version":saved["target_version"],"kind":saved["kind"],"target_checksum":saved["target_checksum"],"diff_sha256":saved["diff_sha256"],"approved_by":saved["approved_by"],"approval_id":saved["approval_id"],"published_by":saved["published_by"]}}),
    )?;
    Ok(saved)
}
async fn snapshot(
    runtime: &Runtime,
    r: &ResourceRef,
    target: i64,
    base: Option<i64>,
    details: Value,
) -> ServiceResult<(Value, Value)> {
    let snapshot = runtime
        .store
        .resolve_publication_snapshot(
            &r.tenant_id,
            &r.organization_id,
            r.project_id.as_deref(),
            target,
            base,
        )
        .await?;
    let mut request = json!({"op":"resolve_snapshot","resource":{"tenant_id":r.tenant_id,"organization_id":r.organization_id,"project_id":r.project_id},
        "target_version":target,"snapshot":{"tenant_id":snapshot.tenant_id,"organization_id":snapshot.organization_id,"project_id":snapshot.project_id,"target_version":snapshot.target_version}});
    let (purpose, key) = if details.get("requested_by").is_some() {
        ("create", "candidate")
    } else {
        ("verify", "expected")
    };
    request["purpose"] = json!(purpose);
    request[key] = details;
    request[key]["snapshot_checksum"] = Value::String(snapshot.checksum);
    blocking(move || {
        request["diff_payload"] = snapshot.diff_payload.clone();
        Ok((decide(request)?, snapshot.diff_payload))
    })
    .await
}

impl Runtime {
    fn authorization(&self) -> api::AuthorizationService {
        api::AuthorizationService::new(Arc::new(self.clone()), false)
    }
    async fn project_knowledge(&self, record: &st::PublicationRecord) {
        let projected = PostgresKnowledgeRegistry::new(self.store.database().clone())
            .project_published_version(&record.tenant_id, &record.project_id, record.target_version)
            .await;
        match projected {
            Ok(version) if !version.omitted.is_empty() => {
                let shown = version.omitted.len().min(MAX_LOGGED_OMISSIONS);
                tracing::warn!(
                    publication = %record.id,
                    omitted = version.omitted.len(),
                    nodes = %version.omitted[..shown].join(","),
                    "knowledge_projection_incomplete"
                );
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(
                publication = %record.id,
                error_code = %error.code,
                "knowledge_projection_failed"
            ),
        }
    }
    async fn check_snapshot(&self, c: &Candidate) -> ServiceResult<Value> {
        let (_, diff) = snapshot(
            self,
            &resource(c),
            c.target_version,
            c.expected_published_version,
            json!({"target_checksum":c.target_checksum,"diff_sha256":c.diff_sha256}),
        )
        .await?;
        Ok(diff)
    }
    async fn candidate(
        &self,
        p: &Principal,
        r: &ResourceRef,
        target: i64,
        kind: Kind,
    ) -> ServiceResult<Value> {
        let auth = self.authorization();
        let request = match kind {
            Kind::Publish => AuthoringAction::RequestPublish,
            Kind::Rollback => AuthoringAction::Revert,
        };
        auth.authorize_action(p, request, r).await?;
        let project = r.project_id.as_deref().ok_or_else(|| {
            ServiceError::bad_request("publication resource must identify a project")
        })?;
        let current = self
            .store
            .get_published_version(&r.tenant_id, project)
            .await?;
        if kind == Kind::Rollback || current != Some(target) {
            let history = self
                .store
                .get_publication_history(&r.tenant_id, project)
                .await?
                .into_iter()
                .map(|record| record.target_version)
                .collect::<Vec<_>>();
            if kind == Kind::Rollback {
                decide(
                    json!({"op":"rollback_eligibility","current_version":current,"target_version":target,"published_targets":history}),
                )?;
            } else if history.contains(&target) {
                return Err(st::publication_conflict(
                    "Previously published versions can only be restored through rollback.",
                ));
            }
        }
        let (mut decision, _) = snapshot(
            self,
            r,
            target,
            current,
            json!({"expected_published_version":current,"kind":kind,"requested_by":p.id}),
        )
        .await?;
        let mut draft = decision["candidate"].take();
        draft["id"] = json!(Uuid::new_v4().to_string());
        draft["requested_at"] = json!(Utc::now());
        auth.authorize_action(p, request, r).await?;
        let draft: st::PublicationCandidate = from_value(draft)?;
        let open = self
            .store
            .open_publication_requests(&r.tenant_id, project)
            .await?
            .into_iter()
            .map(|(candidate, _)| candidate)
            .find(|open| {
                open.kind == draft.kind
                    && open.target_version == draft.target_version
                    && open.target_checksum == draft.target_checksum
                    && open.diff_sha256 == draft.diff_sha256
            });
        value(match open {
            Some(open) => open,
            None => self.store.save_publication_candidate(draft).await?,
        })
    }
}

#[async_trait]
impl api::PublicationService for Runtime {
    async fn request_publication(
        &self,
        p: &Principal,
        r: &ResourceRef,
        target: i64,
    ) -> ServiceResult<Value> {
        self.candidate(p, r, target, Kind::Publish).await
    }
    async fn request_rollback(
        &self,
        p: &Principal,
        r: &ResourceRef,
        target: i64,
    ) -> ServiceResult<Value> {
        self.candidate(p, r, target, Kind::Rollback).await
    }
    async fn open_requests(&self, p: &Principal, r: &ResourceRef) -> ServiceResult<Value> {
        self.authorization()
            .authorize(p, Permission::Read, r)
            .await?;
        let publish = may_review(self, p, r, Kind::Publish).await?;
        let rollback = may_review(self, p, r, Kind::Rollback).await?;
        if !publish && !rollback {
            return Err(ServiceError::access_denied());
        }
        let project = r.project_id.as_deref().unwrap_or_default();
        let items: Vec<Value> = self
            .store
            .open_publication_requests(&p.tenant_id, project)
            .await?
            .into_iter()
            .filter(|(c, _)| match c.kind {
                Kind::Publish => publish,
                Kind::Rollback => rollback,
            })
            .map(|(c, approval)| {
                json!({
                    "candidate_id": c.id,
                    "target_version": c.target_version,
                    "kind": c.kind,
                    "requested_by": c.requested_by,
                    "requested_at": c.requested_at,
                    "status": if approval.is_some() { "approved" } else { "pending" },
                    "approved": approval.is_some(),
                    "approval_id": approval,
                })
            })
            .collect();
        Ok(json!({"items": items}))
    }
    async fn approve(&self, p: &Principal, id: &str) -> ServiceResult<Value> {
        let c = self
            .store
            .get_publication_candidate(&p.tenant_id, id)
            .await?;
        let auth = self.authorization();
        let r = resource(&c);
        let action = action(&activation("approve", c.kind)?["action"])?;
        auth.authorize_action(p, action, &r).await?;
        let mut draft = decide(json!({"op":"approval_request","approver_id":p.id,
            "candidate":{"id":c.id,"tenant_id":c.tenant_id,"organization_id":c.organization_id,"project_id":c.project_id,"target_version":c.target_version,"kind":c.kind,"target_checksum":c.target_checksum,"diff_sha256":c.diff_sha256,"requested_by":c.requested_by}}))?;
        if self
            .store
            .get_published_version(&c.tenant_id, &c.project_id)
            .await?
            != c.expected_published_version
        {
            return Err(st::publication_conflict(
                "Publication candidate is stale because the published version changed after review.",
            ));
        }
        self.check_snapshot(&c).await?;
        auth.authorize_action(p, action, &r).await?;
        draft["id"] = json!(Uuid::new_v4().to_string());
        draft["approved_at"] = json!(Utc::now());
        let saved = self
            .store
            .save_publication_approval(&from_value(draft)?)
            .await?;
        let result = replay(&c, p, None, value(saved)?)?;
        auth.authorize_action(p, action, &r).await?;
        Ok(result)
    }
    async fn activate(&self, p: &Principal, id: &str, approval: &str) -> ServiceResult<Value> {
        let c = self
            .store
            .get_publication_candidate(&p.tenant_id, id)
            .await?;
        let auth = self.authorization();
        let r = resource(&c);
        let action = action(&activation("activate", c.kind)?["action"])?;
        auth.authorize_action(p, action, &r).await?;
        let a = self
            .store
            .get_publication_approval(&p.tenant_id, approval)
            .await
            .map_err(|e| {
                if e.status == 404 {
                    st::publication_approval("Publication approval does not exist.")
                } else {
                    e
                }
            })?;
        decide(
            json!({"op":"approval_validation","candidate":{"id":c.id,"target_checksum":c.target_checksum,"diff_sha256":c.diff_sha256},"approval":{"candidate_id":a.candidate_id,"target_checksum":a.target_checksum,"diff_sha256":a.diff_sha256}}),
        )?;
        auth.authorize_action(p, action, &r).await?;
        let saved = self
            .store
            .activate_publication(&p.tenant_id, id, &a.id, &p.id)
            .await?;
        self.project_knowledge(&saved).await;
        let result = replay(&c, p, Some(&a.id), value(saved)?)?;
        auth.authorize_action(p, action, &r).await?;
        Ok(result)
    }
    async fn review_candidate(&self, p: &Principal, id: &str) -> ServiceResult<Value> {
        let c = self
            .store
            .get_publication_candidate(&p.tenant_id, id)
            .await?;
        let auth = self.authorization();
        let r = resource(&c);
        auth.authorize(p, Permission::Read, &r).await?;
        if !may_review(self, p, &r, c.kind).await? {
            return Err(ServiceError::access_denied());
        }
        let diff = self.check_snapshot(&c).await?;
        let published = self
            .store
            .get_published_version(&p.tenant_id, &c.project_id)
            .await?;
        let mut result =
            json!({"candidate":c,"published_version":published,"diff_sha256":c.diff_sha256});
        result["diff"] = diff;
        Ok(result)
    }
}
