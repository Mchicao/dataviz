use crate::{AuthoringWrite, Endpoint::*, Operations, ResourceRef, http::*, router::Context};
use axum::{body::Body, http::Method, response::Response};
use dataviz_semantic_authoring::interaction::withhold_saved_filters;
use dataviz_semantic_authoring::{InteractionOperation, Operation, PresentationOperation};
use dataviz_service_core::{Permission, Scope, ServiceError, ServiceResult};
use dataviz_service_domain_core as domain;
use serde_json::{Value, json};

const HISTORY_ERROR: &str = "INVALID_AUTHORING_READ";
const INVALID: &str = "INVALID_AUTHORING_REQUEST";
const OPS: [&str; 3] = ["semantic_ops", "presentation_ops", "interaction_ops"];

fn cursor(mut fields: Value, op: &str) -> ServiceResult<Value> {
    fields["protocol"] = json!(domain::PROTOCOL);
    fields["op"] = json!(op);
    let input = serde_json::to_vec(&fields).map_err(ServiceError::internal)?;
    let mut result = parse(&domain::run(&input), HISTORY_ERROR)?;
    if result["status"] != "ok" {
        return Err(invalid(HISTORY_ERROR));
    }
    Ok(result["result"].take())
}

fn positive(v: &Value, code: &str) -> ServiceResult<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(code))
}

fn ops<T>(
    input: &Value,
    key: &str,
    decode: fn(&Value) -> Result<T, String>,
) -> ServiceResult<Vec<T>> {
    let Some(raw) = input.get(key) else {
        return Ok(Vec::new());
    };
    let values = raw
        .as_array()
        .filter(|v| v.len() <= 200)
        .ok_or_else(|| invalid(INVALID))?;
    values
        .iter()
        .enumerate()
        .map(|(i, v)| decode(v).map_err(|e| explained(400, INVALID, format!("{key}[{i}]: {e}"))))
        .collect()
}

fn write_error(e: ServiceError, code: &str) -> ServiceError {
    let mut mapped = match e.code.as_str() {
        "IDEMPOTENCY_CONFLICT" => {
            let msg = e.message.to_ascii_lowercase();
            if msg.contains("security capability") || msg.contains("rls") {
                error(403, "SEMANTIC_RLS_FORBIDDEN")
            } else {
                error(409, "AUTHORING_CONFLICT")
            }
        }
        "BAD_REQUEST" => invalid(code),
        _ => return hide_missing(e),
    };
    mapped.message = e.message;
    mapped
}

fn tool_error(e: ServiceError) -> ServiceError {
    match e.code.as_str() {
        "MCP_AUTH_EXPIRED" => error(401, "OIDC_TOKEN_INVALID"),
        "MCP_ACCESS_DENIED" | "ACCESS_DENIED" => denied(),
        "MCP_INVALID_ARGUMENT" | "MCP_REQUEST_REJECTED" => invalid(INVALID),
        "MCP_OPERATION_REJECTED" => explained(400, INVALID, e.message),
        "MCP_RESOURCE_UNAVAILABLE" => error(404, "RESOURCE_NOT_FOUND"),
        "MCP_STATE_CONFLICT" => error(409, "AUTHORING_CONFLICT"),
        "MCP_RATE_LIMITED" => error(429, "QUOTA_EXCEEDED"),
        "MCP_ANALYSIS_UNAVAILABLE" => unavailable("ANALYSIS_UNAVAILABLE"),
        s if s.starts_with("MCP_") => error(e.status, "AUTHORING_TOOL_FAILED"),
        _ => e,
    }
}

async fn deliver(status: u16, mut body: Value) -> ServiceResult<Response> {
    let body = blocking(move || {
        withhold_saved_filters(&mut body);
        Ok(body)
    })
    .await?;
    reply(status, body).await
}

impl Context {
    pub(crate) async fn authoring(&self, body: Body) -> ServiceResult<Response> {
        if matches!(self.endpoint, History | Detail) {
            return self.history().await;
        }
        self.scope(&[
            if matches!(self.endpoint, State | Review | ProposalDetail)
                || matches!(self.endpoint, Publish | Propose) && self.method != Method::POST
            {
                Scope::Read
            } else {
                Scope::Write
            },
        ])?;
        if matches!(
            self.endpoint,
            State | Validate | Preview | Propose | DashboardProposal
        ) && (self.project().trim() != self.project() || self.project().contains('\0'))
        {
            return Err(invalid("INVALID_PROJECT_ID"));
        }
        match self.endpoint {
            State => {
                let r = self.resource();
                self.authorize_delivery(&r).await.map_err(hide_missing)?;
                let part = self.param("part");
                if let Some(part) = part {
                    self.query_keys(&["part"], HISTORY_ERROR)?;
                    if part != "semantic" {
                        return Err(invalid(HISTORY_ERROR));
                    }
                }
                let published_only = self.published_only().await?;
                let mut state = self
                    .app
                    .store
                    .get_authoring_state_summary(&self.p.tenant_id, self.project(), published_only)
                    .await
                    .map_err(hide_missing)?;
                if part.is_some() {
                    let mut head = state.get_mut("head").map(Value::take).unwrap_or_default();
                    if let Some(fields) = head.as_object_mut() {
                        fields.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "id" | "version_number" | "checksum" | "semantic"
                            )
                        });
                    }
                    state = Value::Object([("head".to_owned(), head)].into_iter().collect());
                }
                let res = deliver(200, state).await?;
                self.authorize_delivery(&r).await.map_err(hide_missing)?;
                Ok(res)
            }
            Draft | Rollback => self.write_draft(body).await,
            Propose if self.method != Method::POST => self.proposals().await,
            ProposalDetail => self.proposals().await,
            Validate | Preview | Propose | DashboardProposal => self.tool(body).await,
            Decision => self.decision(body).await,
            _ => self.publication(body).await,
        }
    }
    async fn authorize_delivery(&self, r: &ResourceRef) -> ServiceResult<()> {
        self.unexpired()?;
        self.scope(&[Scope::Read])?;
        self.app
            .authorization
            .authorize(&self.p, Permission::Read, r)
            .await?;
        self.unexpired()
    }
    async fn published_only(&self) -> ServiceResult<bool> {
        let project = self.project().trim();
        Ok(!self
            .app
            .store
            .can_read_drafts(&self.p.tenant_id, &self.p.id, project)
            .await?)
    }
    async fn history(&self) -> ServiceResult<Response> {
        let bad = || invalid(HISTORY_ERROR);
        let tenant = self.p.tenant_id.as_str();
        let project = self.project().trim();
        let mut r = ResourceRef::project(&self.p, project);
        if project.is_empty() || project.contains('\0') {
            return Err(bad());
        }
        let mut limit = 50;
        let mut selector = Value::Null;
        if self.endpoint == Detail {
            self.query_keys(&[], HISTORY_ERROR)?;
            let version = self.version().trim();
            if version.is_empty() || version.contains('\0') {
                return Err(bad());
            }
            r.version_id = Some(version.to_owned());
        } else {
            self.query_keys(&["limit", "cursor"], HISTORY_ERROR)?;
            limit = decimal(self.param("limit").unwrap_or("50"), 3)
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(bad)? as usize;
            if let Some(value) = self.param("cursor") {
                selector = cursor(
                    json!({"tenant_id":tenant,"project_id":project,"value":value}),
                    "authoring_decode_cursor",
                )?;
            }
        }
        self.authorize_delivery(&r).await?;
        self.consume(1).await?;
        let store = self
            .app
            .history
            .as_ref()
            .ok_or_else(|| unavailable("AUTHORING_READ_UNAVAILABLE"))?;
        let mut data = json!({"schema_version":"1.0","project_id":project});
        if let Some(version) = r.version_id.as_deref() {
            if !self
                .app
                .store
                .can_read_version(tenant, &self.p.id, version)
                .await?
            {
                return Err(error(404, "RESOURCE_NOT_FOUND"));
            }
            data["version"] = store
                .get_authoring_version_detail(tenant, project, version)
                .await
                .map_err(|e| match e.code.as_str() {
                    "PUBLICATION_CONFLICT" | "IDEMPOTENCY_CONFLICT" => {
                        error(409, "AUTHORING_VERSION_INVALID")
                    }
                    _ => e,
                })?;
        } else {
            let published_only = self.published_only().await?;
            let context = store
                .get_authoring_history_context(
                    tenant,
                    project,
                    selector["anchor_id"].as_str(),
                    selector["anchor_number"].as_i64(),
                    published_only,
                )
                .await?;
            let anchor = &context["anchor"];
            let mut rows = if anchor.is_null() {
                Vec::new()
            } else {
                store
                    .list_authoring_version_metadata(
                        tenant,
                        project,
                        anchor["version_number"].as_i64().ok_or_else(bad)?,
                        selector["before_number"].as_i64(),
                        limit,
                        published_only,
                    )
                    .await?
            };
            let more = rows.len() > limit;
            rows.truncate(limit);
            let next = if more {
                cursor(
                    json!({"tenant_id":tenant,"project_id":project,"anchor_id":anchor["id"],"anchor_number":anchor["version_number"],"before_number":rows.last().ok_or_else(bad)?["version_number"]}),
                    "authoring_encode_cursor",
                )?
            } else {
                Value::Null
            };
            let Value::Object(context) = context else {
                return Err(error(500, "AUTHORING_READ_FAILED"));
            };
            data.as_object_mut().ok_or_else(bad)?.extend(context);
            data["versions"] = Value::Array(rows);
            data["has_more"] = json!(more);
            data["next_cursor"] = next;
        }
        self.authorize_delivery(&r).await?;
        let res = deliver(200, data).await?;
        self.authorize_delivery(&r).await?;
        Ok(res)
    }
    async fn write_draft(&self, body: Body) -> ServiceResult<Response> {
        let key = checked_key(&self.headers, "INVALID_IDEMPOTENCY_KEY")?;
        let rollback = self.endpoint == Rollback;
        let code = if rollback {
            "INVALID_AUTHORING_ROLLBACK"
        } else {
            INVALID
        };
        let input = self.json(body, code).await?;
        let allowed: &[&str] = if rollback {
            &["base_version", "base_checksum", "target_version", "message"]
        } else {
            &[
                "base_version",
                "base_checksum",
                "message",
                "semantic_ops",
                "presentation_ops",
                "interaction_ops",
            ]
        };
        if !fields(&input, allowed)
            || input.get("message").is_some_and(|v| !text(v, 0, 500))
            || !input["base_checksum"].as_str().is_some_and(checksum)
        {
            return Err(invalid(code));
        }
        let base_version = positive(&input["base_version"], code)?;
        let target = if rollback {
            Some(positive(&input["target_version"], code)?)
        } else {
            None
        };
        let base_checksum = input["base_checksum"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let message = input["message"].as_str().unwrap_or_default().to_owned();
        let batch = blocking(move || {
            Ok(Operations {
                semantic_ops: ops(&input, OPS[0], Operation::parse)?,
                presentation_ops: ops(&input, OPS[1], PresentationOperation::parse)?,
                interaction_ops: ops(&input, OPS[2], InteractionOperation::parse)?,
            })
        })
        .await?;
        if !rollback
            && batch.semantic_ops.is_empty()
            && batch.presentation_ops.is_empty()
            && batch.interaction_ops.is_empty()
        {
            return Err(invalid("EMPTY_AUTHORING_REQUEST"));
        }
        let required = if rollback {
            Permission::Revert
        } else {
            Permission::Author
        };
        let permissions = self
            .app
            .authorization
            .effective_permissions(&self.p, &self.resource())
            .await?;
        if !permissions.contains(&required) {
            return Err(ServiceError::access_denied());
        }
        let security = permissions.contains(&Permission::ManageSecurity)
            || permissions.contains(&Permission::ManageRls);
        let write = AuthoringWrite {
            principal: &self.p,
            project_id: self.project(),
            idempotency_key: key,
            base_version,
            base_checksum,
            message,
            can_manage_rls: security,
        };
        let version = match target {
            Some(target) => {
                self.app
                    .store
                    .rollback_authoring_to_draft(write, target)
                    .await
            }
            None => {
                self.app
                    .store
                    .apply_authoring_operations_to_draft(write, batch)
                    .await
            }
        }
        .map_err(|e| write_error(e, code))?;
        deliver(201, version).await
    }
    async fn publication(&self, body: Body) -> ServiceResult<Response> {
        let svc = || {
            self.app
                .publication
                .as_deref()
                .ok_or_else(|| unavailable("PUBLICATION_UNAVAILABLE"))
        };
        let candidate = self.id("candidate_id");
        let p = &self.p;
        match self.endpoint {
            Review => {
                self.query_keys(&[], "INVALID_PUBLICATION_REVIEW")?;
                deliver(
                    200,
                    svc()?
                        .review_candidate(p, candidate)
                        .await
                        .map_err(hide_missing)?,
                )
                .await
            }
            Publish if self.method != Method::POST => {
                self.query_keys(&[], "INVALID_PUBLICATION_REVIEW")?;
                deliver(
                    200,
                    svc()?
                        .open_requests(p, &self.resource())
                        .await
                        .map_err(hide_missing)?,
                )
                .await
            }
            Activate => {
                let code = "INVALID_PUBLICATION_ACTIVATION";
                let input = self.json(body, code).await?;
                if !fields(&input, &["approval_id"]) || !text(&input["approval_id"], 1, 200) {
                    return Err(invalid(code));
                }
                deliver(
                    200,
                    svc()?
                        .activate(
                            p,
                            candidate,
                            input["approval_id"].as_str().ok_or_else(|| invalid(code))?,
                        )
                        .await?,
                )
                .await
            }
            Approve => deliver(201, svc()?.approve(p, candidate).await?).await,
            _ => {
                let code = "INVALID_PUBLICATION_REQUEST";
                let input = self.json(body, code).await?;
                if !fields(&input, &["target_version"]) {
                    return Err(invalid(code));
                }
                let target = positive(&input["target_version"], code)?;
                let r = self.resource();
                let result = if self.endpoint == PublishRollback {
                    svc()?.request_rollback(p, &r, target).await?
                } else {
                    svc()?.request_publication(p, &r, target).await?
                };
                deliver(201, result).await
            }
        }
    }
    async fn proposals(&self) -> ServiceResult<Response> {
        self.query_keys(&[], INVALID)?;
        self.authorize(Permission::Author)
            .await
            .map_err(hide_missing)?;
        let repository = self
            .app
            .proposals
            .as_deref()
            .ok_or_else(|| unavailable("PROPOSALS_UNAVAILABLE"))?;
        let (tenant, project) = (&self.p.tenant_id, self.project());
        if self.endpoint == ProposalDetail {
            let id = self.id("proposal_id");
            return deliver(
                200,
                repository
                    .agent_proposal_detail(tenant, project, id)
                    .await?,
            )
            .await;
        }
        let items = repository.list_agent_proposals(tenant, project).await?;
        deliver(200, json!({"items": items})).await
    }
    async fn decision(&self, body: Body) -> ServiceResult<Response> {
        self.authorize(Permission::Author).await?;
        let code = "INVALID_PROPOSAL_DECISION";
        let mut input = self.json(body, code).await?;
        if !fields(
            &input,
            &[
                "proposal_sha256",
                "base_checksum",
                "confirm_destructive",
                "confirm_high_cost",
            ],
        ) || !input["base_checksum"].as_str().is_some_and(checksum)
        {
            return Err(invalid(code));
        }
        for flag in ["confirm_destructive", "confirm_high_cost"] {
            if input.get(flag).is_none() {
                input[flag] = json!(false);
            }
            if !input[flag].is_boolean() {
                return Err(invalid(code));
            }
        }
        let sha = input["proposal_sha256"]
            .as_str()
            .filter(|s| checksum(s))
            .ok_or_else(|| invalid(code))?;
        let id = self.id("proposal_id");
        let repo = self
            .app
            .proposals
            .as_deref()
            .ok_or_else(|| unavailable("PROPOSALS_UNAVAILABLE"))?;
        let reviewed = repo
            .review_agent_proposal(&self.p.tenant_id, self.project(), id)
            .await?;
        if reviewed["proposal_sha256"] != sha || reviewed["base_checksum"] != input["base_checksum"]
        {
            return Err(error(409, "PROPOSAL_REVIEW_CHANGED"));
        }
        let result = match self.id("decision") {
            "reject" => {
                repo.reject_agent_proposal(&self.p.tenant_id, self.project(), id, &self.p.id, sha)
                    .await?
            }
            "approve" => {
                repo.approve_proposal(&self.p, self.project(), id, input)
                    .await?
            }
            _ => return Err(error(404, "UNKNOWN_PROPOSAL_DECISION")),
        };
        deliver(200, result).await
    }
    async fn tool(&self, body: Body) -> ServiceResult<Response> {
        let mut args = self.json(body, INVALID).await?;
        let name = match self.endpoint {
            Validate => "validate_operations",
            Preview => "preview_operations",
            Propose => "request_authoring_proposal",
            _ => "analysis_propose_dashboard",
        };
        if self.endpoint == DashboardProposal {
            if !fields(&args, &["query", "title", "version_id"])
                || !args["query"].is_object()
                || !args["title"].is_string()
                || !(args["version_id"].is_null() || args["version_id"].is_string())
            {
                return Err(invalid(INVALID));
            }
            if args.get("version_id").is_none() {
                args["version_id"] = Value::Null;
            }
        } else {
            let mut keys = OPS.to_vec();
            if self.endpoint == Propose {
                keys.extend(["message", "expected_base_checksum"]);
            }
            if !fields(&args, &keys)
                || args.get("message").is_some_and(|v| !v.is_string())
                || !(args["expected_base_checksum"].is_null()
                    || args["expected_base_checksum"].is_string())
            {
                return Err(invalid(INVALID));
            }
            for key in keys {
                if args.get(key).is_none() {
                    args[key] = if key == "message" {
                        json!("")
                    } else {
                        Value::Null
                    };
                }
                if OPS.contains(&key)
                    && !args[key].is_null()
                    && !args[key]
                        .as_array()
                        .is_some_and(|a| a.iter().all(Value::is_object))
                {
                    return Err(invalid(INVALID));
                }
            }
        }
        let adapter = self
            .app
            .mcp
            .as_deref()
            .ok_or_else(|| unavailable("AUTHORING_TOOL_FAILED"))?;
        let result = adapter
            .call(&self.p, self.project(), name, args)
            .await
            .map_err(tool_error)?;
        if matches!(self.endpoint, Preview | Validate) {
            adapter
                .authorize_authoring_delivery(&self.p, self.project())
                .await
                .map_err(tool_error)?;
            ok(result).await
        } else {
            reply(201, result).await
        }
    }
}
