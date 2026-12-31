use crate::{Endpoint::*, JobInput, http::*, router::Context};
use axum::{body::Body, http::Method, response::Response};
use dataviz_service_core::{Job, JobStatus, Permission, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

const BOOKMARK: &str = "INVALID_BOOKMARK_REQUEST";
const WORKSPACE: &str = "INVALID_WORKSPACE_REQUEST";
const JOB: &str = "INVALID_JOB_REQUEST";
const DATA_ROLE: &str = "INVALID_DATA_ROLE_REQUEST";

fn source_key(tenant: &str, project: &str, principal: &str, key: &str) -> ServiceResult<bool> {
    if key.chars().any(|c| c < ' ' || c == '\\')
        || key.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(invalid(JOB));
    }
    let parts: Vec<_> = key.split('/').collect();
    if parts.get(..2) != Some(&[tenant, "uploads"][..]) {
        return Err(invalid(JOB));
    }
    let owner = hex::encode(Sha256::digest(principal.as_bytes()));
    match parts.get(2..) {
        Some([proj, _]) if *proj == project => Ok(false),
        Some([proj, actor, _]) if *proj == project && *actor == owner => Ok(true),
        Some(["_workspace", workspace, actor, _]) if *workspace == tenant && *actor == owner => {
            Ok(true)
        }
        _ => Err(invalid(JOB)),
    }
}

impl Context {
    pub(crate) async fn authorize_job_submission(&self) -> ServiceResult<()> {
        if !self
            .app
            .store
            .can_run_version_jobs(
                &self.p.tenant_id,
                &self.p.id,
                self.project(),
                self.version(),
            )
            .await?
        {
            return Err(denied());
        }
        self.unexpired()
    }

    pub(crate) async fn jobs(&self, body: Body) -> ServiceResult<Response> {
        let store = &self.app.store;
        let p = &self.p;
        if self.endpoint == SubmitJob {
            self.scope(&[Scope::Run])?;
            let key = checked_key(&self.headers, "INVALID_IDEMPOTENCY_KEY")?;
            let input = self.json(body, JOB).await?;
            let bad = || invalid(JOB);
            if !fields(
                &input,
                &["source_key", "source_name", "source_kind", "display_name"],
            ) || !text(&input["source_key"], 1, 512)
                || !text(&input["source_name"], 1, 255)
                || (!input["display_name"].is_null() && !text(&input["display_name"], 0, 200))
            {
                return Err(bad());
            }
            let source = input["source_key"].as_str().ok_or_else(bad)?.trim();
            let name = input["source_name"].as_str().ok_or_else(bad)?.trim();
            if source.is_empty() || name.is_empty() {
                return Err(bad());
            }
            let kind = match input.get("source_kind") {
                None => "TABLEAU_IMPORT",
                Some(k) if k == "tableau" => "TABLEAU_IMPORT",
                Some(k) if k == "power_bi" => "POWER_BI_IMPORT",
                _ => return Err(bad()),
            };
            if !self.worker_admission_required() {
                self.authorize_job_submission().await?;
            }
            let display = input["display_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut payload =
                json!({"source_key":source,"source_name":name,"display_name":display});
            let own_upload = source_key(&p.tenant_id, self.project(), &p.id, source)?;
            if own_upload {
                payload["source_actor_id"] = json!(p.id);
            }
            let (job, created) = store
                .enqueue_job(JobInput {
                    tenant_id: &p.tenant_id,
                    job_id: Uuid::new_v4().to_string(),
                    project_id: self.project(),
                    version_id: self.version(),
                    job_type: kind,
                    input_payload: payload,
                    idempotency_key: key,
                })
                .await?;
            if job.tenant_id != p.tenant_id
                || job.project_id != self.project()
                || (job.version_id != self.version() && (created || !own_upload))
            {
                return Err(denied());
            }
            return reply(if created { 201 } else { 200 }, self.queued(&job).await?).await;
        }
        if self.endpoint == CancelJob {
            self.scope(&[Scope::Run])?;
        } else {
            self.scope(&[Scope::Read, Scope::Run])?;
        }
        let id = self.id("job_id");
        let mut job = store
            .get_job(&p.tenant_id, id)
            .await
            .map_err(hide_missing)?;
        if job.tenant_id != p.tenant_id || job.id != id {
            return Err(denied());
        }
        if self.endpoint == CancelJob {
            if !store
                .can_run_version_jobs(&p.tenant_id, &p.id, &job.project_id, &job.version_id)
                .await?
            {
                return Err(denied());
            }
            if job.status != JobStatus::Cancelled {
                if !store.cancel_job(&p.tenant_id, id).await? {
                    return Err(error(409, "JOB_NOT_CANCELABLE"));
                }
                let updated = store
                    .get_job(&p.tenant_id, id)
                    .await
                    .map_err(hide_missing)?;
                if updated.tenant_id != p.tenant_id
                    || updated.id != id
                    || updated.project_id != job.project_id
                    || updated.version_id != job.version_id
                {
                    return Err(denied());
                }
                job = updated;
            }
        } else if !store
            .can_read_version(&p.tenant_id, &p.id, &job.version_id)
            .await?
        {
            return Err(denied());
        }
        ok(self.queued(&job).await?).await
    }

    async fn queued(&self, job: &Job) -> ServiceResult<Value> {
        let mut output = serde_json::to_value(job).map_err(ServiceError::internal)?;
        if job.status == JobStatus::Pending
            && let Some(ahead) = self.app.store.jobs_ahead(&job.tenant_id, &job.id).await?
        {
            output["jobs_ahead"] = json!(ahead);
        }
        Ok(output)
    }

    pub(crate) async fn bookmark(&self, body: Body) -> ServiceResult<Response> {
        self.scope(&[Scope::Read, Scope::Write])?;
        let svc = self.app.bookmarks.as_deref().ok_or_else(denied)?;
        let p = &self.p;
        let v = self.version();
        let id = self.id("bookmark_id");
        let bad = || invalid(BOOKMARK);
        if self.endpoint == Bookmarks && self.method != Method::POST {
            self.query_keys(&["include_shared", "limit"], BOOKMARK)?;
            let include = match self.param("include_shared") {
                Some("true") | None => true,
                Some("false") => false,
                _ => return Err(bad()),
            };
            let limit = decimal(self.param("limit").unwrap_or("100"), 3).ok_or_else(bad)?;
            let items = svc.list_bookmarks(p, v, include, limit as usize).await?;
            return ok(json!({"items":items})).await;
        }
        self.query_keys(&[], BOOKMARK)?;
        if self.method == Method::DELETE {
            self.write_effect(svc.delete_bookmark(p, v, id)).await?;
            return ok(json!({"deleted":true,"id":id})).await;
        }
        if self.method == Method::GET || self.method == Method::HEAD {
            return ok(svc.get_bookmark(p, v, id).await?).await;
        }
        let mut input = read_json(&self.headers, body, 32_768, BOOKMARK).await?;
        let allowed: &[&str] = if self.endpoint == Share {
            &["visibility", "shared_with", "expected_updated_at"]
        } else {
            &[
                "name",
                "description",
                "visibility",
                "shared_with",
                "state",
                "expected_updated_at",
            ]
        };
        if !fields(&input, allowed)
            || input.get("expected_updated_at").is_some_and(|value| {
                self.endpoint == Bookmarks
                    || !value
                        .as_str()
                        .is_some_and(|text| chrono::DateTime::parse_from_rfc3339(text).is_ok())
            })
            || input.as_object().is_none_or(|m| m.is_empty())
            || input.get("name").is_some_and(|v| !text(v, 1, 120))
            || (!input["description"].is_null() && !text(&input["description"], 0, 500))
            || input.get("state").is_some_and(|s| !s.is_object())
            || input
                .get("visibility")
                .is_some_and(|s| !matches!(s.as_str(), Some("private" | "shared" | "version")))
            || input.get("shared_with").is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|a| a.len() <= 50 && a.iter().all(Value::is_string))
            })
        {
            return Err(bad());
        }
        if self.endpoint != Bookmarks && input.get("expected_updated_at").is_none() {
            return Err(error(428, "EXPECTED_UPDATED_AT_REQUIRED"));
        }
        if self.endpoint != Bookmark && input.get("shared_with").is_none() {
            input["shared_with"] = json!([]);
        }
        match self.endpoint {
            Bookmarks => {
                if !input["name"].is_string() || !input["state"].is_object() {
                    return Err(bad());
                }
                if input.get("visibility").is_none() {
                    input["visibility"] = json!("private");
                }
                if input.get("description").is_none() {
                    input["description"] = Value::Null;
                }
                reply(
                    201,
                    self.write_effect(svc.create_bookmark(p, v, input)).await?,
                )
                .await
            }
            Share => {
                if input.get("visibility").is_none() {
                    return Err(bad());
                }
                ok(self
                    .write_effect(svc.share_bookmark(p, v, id, input))
                    .await?)
                .await
            }
            _ => {
                ok(self
                    .write_effect(svc.update_bookmark(p, v, id, input))
                    .await?)
                .await
            }
        }
    }

    pub(crate) async fn data_roles(&self, body: Body) -> ServiceResult<Response> {
        let write = self.method == Method::POST;
        self.scope(&[if write { Scope::Write } else { Scope::Read }])?;
        self.query_keys(&[], DATA_ROLE)?;
        self.authorize(Permission::ManageRls).await?;
        let store = &self.app.store;
        if write {
            let bad = || invalid(DATA_ROLE);
            let input = read_json(&self.headers, body, 262_144, DATA_ROLE).await?;
            if !fields(&input, &["role", "add", "remove", "expected_members"])
                || !text(&input["role"], 1, 200)
            {
                return Err(bad());
            }
            let members = |key: &str| -> ServiceResult<BTreeSet<String>> {
                let Some(value) = input.get(key) else {
                    return Ok(BTreeSet::new());
                };
                value
                    .as_array()
                    .filter(|members| members.len() <= 1_000)
                    .ok_or_else(bad)?
                    .iter()
                    .map(|member| {
                        member
                            .as_str()
                            .filter(|_| text(member, 1, 200))
                            .map(str::to_owned)
                            .ok_or_else(bad)
                    })
                    .collect()
            };
            let (add, remove) = (members("add")?, members("remove")?);
            if add.is_empty() && remove.is_empty() || !add.is_disjoint(&remove) {
                return Err(bad());
            }
            let role = input["role"].as_str().ok_or_else(bad)?;
            if input.get("expected_members").is_none() {
                return Err(error(428, "EXPECTED_MEMBERS_REQUIRED"));
            }
            let expected = Some(members("expected_members")?);
            self.write_effect(store.change_data_role_members(
                &self.p,
                self.project(),
                role,
                &add,
                &remove,
                expected.as_ref(),
            ))
            .await?;
        }
        let items = store
            .data_role_members(&self.p, self.project())
            .await?
            .into_iter()
            .map(|(role, members)| json!({"role": role, "members": members}))
            .collect::<Vec<_>>();
        ok(json!({"items": items})).await
    }

    pub(crate) async fn workspace(&self, body: Body) -> ServiceResult<Response> {
        let write = self.method == Method::POST;
        if write && self.endpoint != Accept {
            self.scope(&[Scope::Write])?;
        } else {
            self.scope(&[Scope::Read, Scope::Write])?;
        }
        let svc = self.app.workspaces.as_deref().ok_or_else(denied)?;
        let p = &self.p;
        let ws = self.id("workspace_id");
        let project = self.path.get("project_id").map(String::as_str);
        let bad = || invalid(WORKSPACE);
        if !write {
            let allowed: &[&str] = match self.endpoint {
                Workspaces => &[],
                Invitations => &["limit"],
                _ => &["limit", "cursor"],
            };
            self.query_keys(allowed, WORKSPACE)?;
            let limit = decimal(self.param("limit").unwrap_or("50"), 3).ok_or_else(bad)? as usize;
            let cursor = self.param("cursor");
            let payload = match self.endpoint {
                Workspaces => {
                    let oidc = self.app.verifier.oidc();
                    let items = svc.list_workspaces(p).await.map_err(|e| {
                        if oidc && e.code == "INTERNAL_ERROR" {
                            ServiceError::database_busy()
                        } else {
                            e
                        }
                    })?;
                    if oidc
                        && items.is_empty()
                        && p.roles.is_empty()
                        && !p.scopes.contains(&Scope::Admin)
                    {
                        return Err(crate::identity::onboarding_error("OIDC_ROLE_REQUIRED"));
                    }
                    json!({"items":items})
                }
                Projects => svc.list_projects(p, ws, limit, cursor).await?,
                Members => svc.list_members(p, ws, project, limit, cursor).await?,
                Invitations => json!({"items":svc.list_invitations(p,ws,project,limit).await?}),
                _ => return Err(bad()),
            };
            return ok(payload).await;
        }
        self.query_keys(&[], WORKSPACE)?;
        if self.endpoint == Revoke {
            self.write_effect(svc.revoke_invitation(p, ws, project, self.id("invitation_id")))
                .await?;
            return ok(json!({"revoked":true})).await;
        }
        let key = header_value(&self.headers, "idempotency-key");
        if self.endpoint == Projects && (key.trim().is_empty() || key.len() > 255) {
            return Err(invalid("INVALID_IDEMPOTENCY_KEY"));
        }
        let mut data = read_json(&self.headers, body, 16_384, WORKSPACE).await?;
        match self.endpoint {
            Accept => {
                if !fields(&data, &["token"]) || !text(&data["token"], 32, 128) {
                    return Err(bad());
                }
                ok(svc
                    .accept_invitation(p, data["token"].as_str().ok_or_else(bad)?)
                    .await?)
                .await
            }
            Projects => {
                if !fields(&data, &["name", "description"])
                    || !text(&data["name"], 1, 100)
                    || (!data["description"].is_null() && !text(&data["description"], 0, 500))
                {
                    return Err(bad());
                }
                let result = svc
                    .create_project(
                        p,
                        ws,
                        data["name"].as_str().ok_or_else(bad)?,
                        data["description"].as_str(),
                        key.trim(),
                    )
                    .await?;
                reply(if result["replayed"] == true { 200 } else { 201 }, result).await
            }
            Role | Remove => {
                let valid_role =
                    |v: &Value| matches!(v.as_str(), Some("viewer" | "editor" | "owner"));
                if !fields(&data, &["principal_id", "role", "expected_role"])
                    || !text(&data["principal_id"], 1, 200)
                    || data
                        .get("expected_role")
                        .is_none_or(|v| !v.is_null() && !valid_role(v))
                {
                    return Err(bad());
                }
                let member = data["principal_id"].as_str().ok_or_else(bad)?;
                let expected = data["expected_role"].as_str();
                let result = if self.endpoint == Remove {
                    if data.get("role").is_some() {
                        return Err(bad());
                    }
                    self.write_effect(svc.remove_member(p, ws, project, member, expected))
                        .await?
                } else {
                    if !valid_role(&data["role"]) {
                        return Err(bad());
                    }
                    self.write_effect(svc.set_member_role(
                        p,
                        ws,
                        project,
                        member,
                        data["role"].as_str().ok_or_else(bad)?,
                        expected,
                    ))
                    .await?
                };
                ok(result).await
            }
            Invitations => {
                if !fields(
                    &data,
                    &["role", "ttl_hours", "invitee_principal_id", "label"],
                ) || !matches!(data["role"].as_str(), Some("viewer" | "editor"))
                    || data
                        .get("ttl_hours")
                        .is_some_and(|v| !matches!(v.as_u64(), Some(1..=168)))
                    || (!data["invitee_principal_id"].is_null()
                        && !text(&data["invitee_principal_id"], 1, 200))
                    || (!data["label"].is_null() && !text(&data["label"], 0, 120))
                {
                    return Err(bad());
                }
                if data.get("ttl_hours").is_none() {
                    data["ttl_hours"] = json!(72);
                }
                reply(
                    201,
                    self.write_effect(svc.create_invitation(p, ws, project, data))
                        .await?,
                )
                .await
            }
            _ => Err(bad()),
        }
    }
}
