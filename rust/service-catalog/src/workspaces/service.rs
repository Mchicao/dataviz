use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult};

use crate::bridges::{
    call_domain_core, call_governance_canonical_sha256, domain_exact_i64, domain_object,
    domain_text, domain_unit, json_str_repr, random_bytes_32,
};
use crate::roles::{ResourceRef, WorkspaceAuthorizer, effective_permissions, top_role};
use crate::workspaces::models::{
    AcceptedInvitation, Capabilities, CreateInvitationRequest, CreateProjectParams, CreatedProject,
    DeliveryOutcome, DraftState, InvitationView, IssuedInvitation, MAX_PENDING_INVITATIONS, Member,
    MemberChange, MemberPage, MembershipScope, NewInvitation, ProjectEntry, ProjectPage,
    ProjectRow, PublishedState, RemoveMemberParams, SetMemberRoleParams, WorkspaceView,
    project_conflict_error, workspace_not_found_error,
};
use crate::workspaces::repository::WorkspaceRepository;

#[async_trait]
pub trait InvitationDelivery: Send + Sync {
    async fn deliver(
        &self,
        invitation: &InvitationView,
        accept_url: Option<&str>,
    ) -> ServiceResult<DeliveryOutcome>;
}

#[derive(Default)]
pub struct ManualInvitationDelivery;

#[async_trait]
impl InvitationDelivery for ManualInvitationDelivery {
    async fn deliver(
        &self,
        _invitation: &InvitationView,
        _accept_url: Option<&str>,
    ) -> ServiceResult<DeliveryOutcome> {
        Ok(DeliveryOutcome {
            status: "not_configured".to_owned(),
        })
    }
}

pub fn blank_project_triple(
    project_id: &str,
    name: &str,
) -> ServiceResult<(Value, Value, Value, String)> {
    let semantic = json!({
        "schema_version": "2.0.0",
        "name": name,
        "entities": [],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": "",
    });
    let theme = json!({
        "font_family": "Segoe UI, sans-serif",
        "font_size_pt": 10.0,
        "primary_color": "#111827",
        "background_color": "#FFFFFF",
        "card_background_color": "#FFFFFF",
        "text_color": "#1F2937",
        "color_palette": ["#2563EB", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6"],
        "border_color": "#E5E7EB",
        "border_width_px": 0.0,
        "border_radius_px": 0.0,
        "shadow_enabled": false,
    });
    let presentation = json!({
        "schema_version": "1.0.0",
        "doc_id": project_id,
        "title": "",
        "theme": theme,
        "pages": [{
            "page_id": "page-1",
            "name": "Page 1",
            "display_name": "",
            "is_hidden": false,
            "width": 1280.0,
            "height": 720.0,
            "theme": theme,
            "accessibility": {
                "alt_text": "",
                "aria_label": "",
                "tab_index": 0,
                "screen_reader_summary": "",
                "high_contrast_aware": true,
            },
            "visuals": [],
            "properties": {},
        }],
        "metadata": {},
    });
    let interaction = json!({
        "schema_version": "1.1.0",
        "doc_id": project_id,
        "global_filters": [],
        "pages": [{
            "page_id": "page-1",
            "selections": [],
            "filters": [],
            "cross_filters": [],
            "drills": [],
            "tooltips": [],
            "navigations": [],
        }],
        "metadata": {},
    });
    let payload = json!({
        "semantic": semantic,
        "presentation": presentation,
        "interaction": interaction,
    });
    let checksum = call_governance_canonical_sha256("publication version", &payload)?;
    Ok((semantic, presentation, interaction, checksum))
}

fn validate_identifier(value: &str, max_length: i64) -> ServiceResult<String> {
    let mut fields = Map::new();
    fields.insert("value".to_owned(), Value::String(value.to_owned()));
    fields.insert("max_length".to_owned(), json!(max_length));
    domain_text(call_domain_core("workspace_identifier", fields)?)
}

fn encode_cursor(value: Value) -> ServiceResult<String> {
    let mut fields = Map::new();
    fields.insert("value".to_owned(), value);
    domain_text(call_domain_core("workspace_encode_cursor", fields)?)
}

fn decode_cursor(cursor: Option<&str>) -> ServiceResult<Value> {
    let mut fields = Map::new();
    fields.insert(
        "cursor".to_owned(),
        cursor.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    call_domain_core("workspace_decode_cursor", fields)
}

fn validate_page_size(limit: i64) -> ServiceResult<i64> {
    let mut fields = Map::new();
    fields.insert("limit".to_owned(), json!(limit));
    domain_exact_i64(&call_domain_core("workspace_page_size", fields)?)
}

fn validate_project_create(
    tenant_id: &str,
    principal_id: &str,
    name: &str,
    description: Option<&str>,
    idempotency_key: &str,
) -> ServiceResult<(String, Option<String>, String)> {
    let mut fields = Map::new();
    fields.insert("tenant_id".to_owned(), Value::String(tenant_id.to_owned()));
    fields.insert(
        "principal_id".to_owned(),
        Value::String(principal_id.to_owned()),
    );
    fields.insert("name".to_owned(), Value::String(name.to_owned()));
    fields.insert(
        "description".to_owned(),
        description.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    fields.insert(
        "idempotency_key".to_owned(),
        Value::String(idempotency_key.to_owned()),
    );
    let obj = domain_object(call_domain_core(
        "workspace_validate_project_create",
        fields,
    )?)?;
    let clean_name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ServiceError::internal("missing validated project name"))?
        .to_owned();
    let clean_description = match obj.get("description") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(ServiceError::internal(
                "invalid validated project description",
            ));
        }
    };
    let project_id = obj
        .get("project_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ServiceError::internal("missing validated project_id"))?
        .to_owned();
    Ok((clean_name, clean_description, project_id))
}

fn validate_membership_change(
    member_id: &str,
    require_role: bool,
    role: Option<&str>,
    expected_role: Option<&str>,
) -> ServiceResult<()> {
    let mut fields = Map::new();
    fields.insert("member_id".to_owned(), Value::String(member_id.to_owned()));
    fields.insert("require_role".to_owned(), Value::Bool(require_role));
    fields.insert(
        "role".to_owned(),
        role.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    fields.insert(
        "role_repr".to_owned(),
        Value::String(role.map_or_else(|| "None".to_owned(), json_str_repr)),
    );
    fields.insert(
        "expected_role".to_owned(),
        expected_role.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    fields.insert(
        "expected_role_repr".to_owned(),
        Value::String(expected_role.map_or_else(|| "None".to_owned(), json_str_repr)),
    );
    domain_unit(call_domain_core(
        "workspace_validate_membership_change",
        fields,
    )?)
}

fn validate_invitation_create(
    role: &str,
    ttl_hours: i64,
    invitee_principal_id: Option<&str>,
    label: Option<&str>,
) -> ServiceResult<Option<String>> {
    let mut fields = Map::new();
    fields.insert("role".to_owned(), Value::String(role.to_owned()));
    fields.insert("ttl_hours".to_owned(), json!(ttl_hours));
    fields.insert(
        "invitee_principal_id".to_owned(),
        invitee_principal_id.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    fields.insert(
        "label".to_owned(),
        label.map_or(Value::Null, |v| Value::String(v.to_owned())),
    );
    let obj = domain_object(call_domain_core(
        "workspace_validate_invitation_create",
        fields,
    )?)?;
    match obj.get("label") {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ServiceError::internal("invalid validated invitation label")),
    }
}

fn validate_invitation_id(invitation_id: &str) -> ServiceResult<()> {
    let mut fields = Map::new();
    fields.insert(
        "invitation_id".to_owned(),
        Value::String(invitation_id.to_owned()),
    );
    domain_unit(call_domain_core(
        "workspace_validate_invitation_id",
        fields,
    )?)
}

fn validate_invitation_token(token: &str) -> ServiceResult<String> {
    let mut fields = Map::new();
    fields.insert("token".to_owned(), Value::String(token.to_owned()));
    domain_text(call_domain_core(
        "workspace_validate_invitation_token",
        fields,
    )?)
}

fn capabilities(granted: &std::collections::BTreeSet<Permission>) -> Capabilities {
    Capabilities {
        view: granted.contains(&Permission::Read),
        edit: granted.contains(&Permission::Author),
        request_publish: granted.contains(&Permission::RequestPublish),
        publish: granted.contains(&Permission::Publish),
        manage: granted.contains(&Permission::Manage),
    }
}

fn validate_accept_url_base(raw: &str) -> ServiceResult<String> {
    let parsed = Url::parse(raw).map_err(|_| {
        ServiceError::bad_request("accept_url_base must be an https URL without a fragment")
    })?;
    let host = parsed.host_str();
    let local = matches!(host, Some("localhost" | "127.0.0.1"));
    let has_netloc = host.is_some_and(|h| !h.is_empty());
    let valid_scheme = parsed.scheme() == "https" || (local && parsed.scheme() == "http");
    if parsed.fragment().is_some() || raw.contains('#') || !has_netloc || !valid_scheme {
        return Err(ServiceError::bad_request(
            "accept_url_base must be an https URL without a fragment",
        ));
    }
    Ok(raw.to_owned())
}

pub type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct WorkspaceService {
    repository: Arc<dyn WorkspaceRepository>,
    authorization: Arc<dyn WorkspaceAuthorizer>,
    delivery: Arc<dyn InvitationDelivery>,
    accept_url_base: Option<String>,
    clock: ClockFn,
    max_pending: i64,
}

fn storable_email(email: &str) -> bool {
    (1..=254).contains(&email.chars().count()) && !email.chars().any(char::is_control)
}

impl WorkspaceService {
    pub fn new(
        repository: Arc<dyn WorkspaceRepository>,
        authorization: Arc<dyn WorkspaceAuthorizer>,
    ) -> Self {
        Self {
            repository,
            authorization,
            delivery: Arc::new(ManualInvitationDelivery),
            accept_url_base: None,
            clock: Arc::new(Utc::now),
            max_pending: MAX_PENDING_INVITATIONS,
        }
    }

    pub fn with_delivery(mut self, delivery: Arc<dyn InvitationDelivery>) -> Self {
        self.delivery = delivery;
        self
    }

    pub fn with_accept_url_base(mut self, base: Option<String>) -> ServiceResult<Self> {
        self.accept_url_base = match base {
            Some(raw) => Some(validate_accept_url_base(&raw)?),
            None => None,
        };
        Ok(self)
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_max_pending_invitations(mut self, max_pending: i64) -> Self {
        self.max_pending = max_pending;
        self
    }

    fn workspace<'a>(
        &self,
        principal: &Principal,
        workspace_id: &'a str,
    ) -> ServiceResult<&'a str> {
        if workspace_id != principal.tenant_id {
            return Err(workspace_not_found_error());
        }
        Ok(workspace_id)
    }

    fn resource(principal: &Principal, project_id: Option<&str>) -> ResourceRef {
        ResourceRef::new(
            &principal.tenant_id,
            &principal.tenant_id,
            project_id.map(str::to_owned),
        )
    }

    async fn manage_target(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
    ) -> ServiceResult<(MembershipScope, String)> {
        let tenant_id = self.workspace(principal, workspace_id)?;
        if let Some(pid) = project_id {
            validate_identifier(pid, 200)?;
        }
        self.authorization
            .authorize(
                principal,
                Permission::Manage,
                &Self::resource(principal, project_id),
            )
            .await?;
        match project_id {
            None => Ok((MembershipScope::Organization, tenant_id.to_owned())),
            Some(pid) => Ok((MembershipScope::Project, pid.to_owned())),
        }
    }

    fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn build_entry(
        row: &ProjectRow,
        org_roles: &[String],
        org_permissions: &[String],
    ) -> Option<ProjectEntry> {
        let all_roles: Vec<&str> = org_roles
            .iter()
            .chain(row.project_roles.iter())
            .map(String::as_str)
            .collect();
        let all_permissions: Vec<&str> = org_permissions
            .iter()
            .chain(row.project_permissions.iter())
            .map(String::as_str)
            .collect();
        let granted = effective_permissions(all_roles.iter().copied(), all_permissions);
        let caps = capabilities(&granted);
        let published = match (row.published_version, row.published_version_id.as_ref()) {
            (Some(number), Some(version_id)) => Some(PublishedState {
                version_number: number,
                version_id: version_id.clone(),
                published_at: row.published_at,
            }),
            _ => None,
        };
        if !caps.view || (published.is_none() && !caps.edit) {
            return None;
        }
        let draft = if caps.edit {
            match (
                row.head_version_id.as_ref(),
                row.head_version_number,
                row.head_created_at,
            ) {
                (Some(version_id), Some(version_number), Some(updated_at)) => Some(DraftState {
                    version_number,
                    version_id: version_id.clone(),
                    updated_at,
                    has_unpublished_changes: Some(version_number) != row.published_version,
                }),
                _ => None,
            }
        } else {
            None
        };
        Some(ProjectEntry {
            id: row.id.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            created_at: row.created_at,
            role: top_role(all_roles),
            capabilities: caps,
            published,
            draft,
        })
    }

    pub async fn list_workspaces(
        &self,
        principal: &Principal,
    ) -> ServiceResult<Vec<WorkspaceView>> {
        let Some(overview) = self
            .repository
            .workspace_overview(&principal.tenant_id, &principal.id)
            .await?
        else {
            return Ok(Vec::new());
        };
        if !overview.has_grant {
            return Ok(Vec::new());
        }
        if let Some(email) = principal.email.as_deref()
            && overview.email.as_deref() != Some(email)
            && storable_email(email)
        {
            self.repository
                .workspace_record_email(&principal.tenant_id, &principal.id, email)
                .await?;
        }
        let granted = effective_permissions(&overview.roles, &overview.permissions);
        let can_create_project = granted.contains(&Permission::Write);
        Ok(vec![WorkspaceView {
            id: overview.id,
            name: overview.name,
            role: top_role(&overview.roles),
            capabilities: capabilities(&granted),
            can_create_project,
        }])
    }

    pub async fn list_projects(
        &self,
        principal: &Principal,
        workspace_id: &str,
        limit: i64,
        cursor: Option<&str>,
    ) -> ServiceResult<ProjectPage> {
        let tenant_id = self.workspace(principal, workspace_id)?;
        let limit = validate_page_size(limit)?;
        let decoded = decode_cursor(cursor)?;
        let after: Option<(String, String)> = match decoded {
            Value::Null => None,
            Value::Array(items) if items.len() == 2 => {
                let first = items[0]
                    .as_str()
                    .ok_or_else(|| ServiceError::bad_request("Invalid cursor"))?;
                let second = items[1]
                    .as_str()
                    .ok_or_else(|| ServiceError::bad_request("Invalid cursor"))?;
                Some((first.to_owned(), second.to_owned()))
            }
            _ => return Err(ServiceError::bad_request("Invalid cursor")),
        };
        let Some(overview) = self
            .repository
            .workspace_overview(tenant_id, &principal.id)
            .await?
        else {
            return Ok(ProjectPage {
                workspace_id: tenant_id.to_owned(),
                items: Vec::new(),
                next_cursor: None,
            });
        };
        if !overview.has_grant {
            return Ok(ProjectPage {
                workspace_id: tenant_id.to_owned(),
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let after_ref = after.as_ref().map(|(n, id)| (n.as_str(), id.as_str()));
        let rows = self
            .repository
            .workspace_list_projects(tenant_id, &principal.id, limit, after_ref, None)
            .await?;
        let items: Vec<ProjectEntry> = rows
            .iter()
            .filter_map(|row| Self::build_entry(row, &overview.roles, &overview.permissions))
            .collect();
        let next_cursor = if rows.len() as i64 == limit {
            rows.last()
                .map(|last| encode_cursor(json!([last.name, last.id])))
                .transpose()?
        } else {
            None
        };
        Ok(ProjectPage {
            workspace_id: tenant_id.to_owned(),
            items,
            next_cursor,
        })
    }

    pub async fn create_project(
        &self,
        principal: &Principal,
        workspace_id: &str,
        name: &str,
        description: Option<&str>,
        idempotency_key: &str,
    ) -> ServiceResult<CreatedProject> {
        let tenant_id = self.workspace(principal, workspace_id)?;
        let (clean_name, clean_description, project_id) =
            validate_project_create(tenant_id, &principal.id, name, description, idempotency_key)?;
        self.authorization
            .authorize(
                principal,
                Permission::Write,
                &Self::resource(principal, None),
            )
            .await?;
        let (semantic, presentation, interaction, checksum) =
            blank_project_triple(&project_id, &clean_name)?;
        let version_id = format!("ver_{}", Uuid::new_v4().simple());
        let row = self
            .repository
            .workspace_create_project(
                tenant_id,
                &principal.id,
                CreateProjectParams {
                    project_id: project_id.clone(),
                    name: clean_name.clone(),
                    description: clean_description.clone(),
                    version_id,
                    semantic,
                    presentation,
                    interaction,
                    checksum,
                    now: self.now(),
                },
            )
            .await?;
        if !row.created && (row.name != clean_name || row.description != clean_description) {
            return Err(project_conflict_error());
        }
        let replayed = !row.created;
        tracing::info!(
            tenant = %tenant_id,
            project = %project_id,
            actor = %principal.id,
            replayed,
            "workspace_project_created"
        );
        let page = self
            .repository
            .workspace_list_projects(tenant_id, &principal.id, 1, None, Some(&project_id))
            .await?;
        let overview = self
            .repository
            .workspace_overview(tenant_id, &principal.id)
            .await?;
        let entry = match (page.first(), overview.as_ref()) {
            (Some(project_row), Some(overview)) => {
                Self::build_entry(project_row, &overview.roles, &overview.permissions)
            }
            _ => None,
        };
        let entry = entry.ok_or_else(ServiceError::access_denied)?;
        Ok(CreatedProject {
            project: entry,
            replayed,
        })
    }

    pub async fn list_members(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        limit: i64,
        cursor: Option<&str>,
    ) -> ServiceResult<MemberPage> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        let limit = validate_page_size(limit)?;
        let decoded = decode_cursor(cursor)?;
        let after: Option<String> = match decoded {
            Value::Null => None,
            Value::String(s) => Some(s),
            _ => return Err(ServiceError::bad_request("Invalid cursor")),
        };
        let rows = self
            .repository
            .workspace_list_members(
                &principal.tenant_id,
                scope.as_str(),
                &resource_id,
                limit,
                after.as_deref(),
            )
            .await?;
        let next_cursor = if rows.len() as i64 == limit {
            rows.last()
                .map(|last| encode_cursor(Value::String(last.principal_id.clone())))
                .transpose()?
        } else {
            None
        };
        let items = rows
            .into_iter()
            .map(|r| Member {
                is_self: r.principal_id == principal.id,
                principal_id: r.principal_id,
                email: r.email,
                role: r.role,
                permissions: r.permissions,
                granted_at: r.granted_at,
            })
            .collect();
        Ok(MemberPage {
            workspace_id: principal.tenant_id.clone(),
            project_id: project_id.map(str::to_owned),
            items,
            next_cursor,
        })
    }

    pub async fn set_member_role(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        member_id: &str,
        role: &str,
        expected_role: Option<&str>,
    ) -> ServiceResult<MemberChange> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        validate_membership_change(member_id, true, Some(role), expected_role)?;
        let result = self
            .repository
            .workspace_set_member_role(
                &principal.tenant_id,
                SetMemberRoleParams {
                    scope: scope.as_str().to_owned(),
                    resource_id: resource_id.clone(),
                    principal_id: member_id.to_owned(),
                    role: role.to_owned(),
                    expected_role: expected_role.map(str::to_owned),
                    actor_id: principal.id.clone(),
                },
            )
            .await?;
        tracing::info!(
            tenant = %principal.tenant_id,
            scope = scope.as_str(),
            resource = %resource_id,
            member = %member_id,
            role = %role,
            actor = %principal.id,
            "workspace_member_role_set"
        );
        Ok(MemberChange {
            principal_id: member_id.to_owned(),
            scope,
            resource_id,
            previous_role: result.previous_role,
            role: Some(role.to_owned()),
            retains_workspace_access: true,
        })
    }

    pub async fn remove_member(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        member_id: &str,
        expected_role: Option<&str>,
    ) -> ServiceResult<MemberChange> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        validate_membership_change(member_id, false, None, expected_role)?;
        let result = self
            .repository
            .workspace_remove_member(
                &principal.tenant_id,
                RemoveMemberParams {
                    scope: scope.as_str().to_owned(),
                    resource_id: resource_id.clone(),
                    principal_id: member_id.to_owned(),
                    expected_role: expected_role.map(str::to_owned),
                    actor_id: principal.id.clone(),
                    now: self.now(),
                },
            )
            .await?;
        tracing::info!(
            tenant = %principal.tenant_id,
            scope = scope.as_str(),
            resource = %resource_id,
            member = %member_id,
            actor = %principal.id,
            "workspace_member_removed"
        );
        Ok(MemberChange {
            principal_id: member_id.to_owned(),
            scope,
            resource_id,
            previous_role: result.previous_role,
            role: None,
            retains_workspace_access: result.retains_workspace_access,
        })
    }

    pub async fn create_invitation(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        request: CreateInvitationRequest,
    ) -> ServiceResult<IssuedInvitation> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        let clean_label = validate_invitation_create(
            &request.role,
            request.ttl_hours,
            request.invitee_principal_id.as_deref(),
            request.label.as_deref(),
        )?;
        let now = self.now();
        let token_bytes = random_bytes_32()?;
        let token = URL_SAFE_NO_PAD.encode(token_bytes);
        let token_sha256 = hex::encode(Sha256::digest(token.as_bytes()));
        let expires_at = now + Duration::hours(request.ttl_hours);
        let view = InvitationView {
            id: format!("inv_{}", Uuid::new_v4().simple()),
            scope,
            resource_id: resource_id.clone(),
            role: request.role.clone(),
            label: clean_label.clone(),
            invitee_principal_id: request.invitee_principal_id.clone(),
            created_by: principal.id.clone(),
            created_at: now,
            expires_at,
        };
        self.repository
            .workspace_create_invitation(
                &principal.tenant_id,
                NewInvitation {
                    id: view.id.clone(),
                    scope: scope.as_str().to_owned(),
                    resource_id: resource_id.clone(),
                    role: request.role.clone(),
                    token_sha256,
                    invitee_principal_id: request.invitee_principal_id,
                    label: clean_label,
                    created_by: principal.id.clone(),
                    created_at: now,
                    expires_at,
                },
                self.max_pending,
                now,
            )
            .await?;
        let accept_url = self
            .accept_url_base
            .as_deref()
            .map(|base| format!("{base}#invite={token}"));
        let delivery = match self.delivery.deliver(&view, accept_url.as_deref()).await {
            Ok(outcome) => outcome,
            Err(_) => {
                tracing::warn!(
                    tenant = %principal.tenant_id,
                    invitation = %view.id,
                    "workspace_invitation_delivery_failed"
                );
                DeliveryOutcome {
                    status: "failed".to_owned(),
                }
            }
        };
        tracing::info!(
            tenant = %principal.tenant_id,
            invitation = %view.id,
            scope = scope.as_str(),
            resource = %resource_id,
            role = %request.role,
            actor = %principal.id,
            delivery = %delivery.status,
            "workspace_invitation_created"
        );
        Ok(IssuedInvitation {
            invitation: view,
            token,
            accept_url,
            delivery,
        })
    }

    pub async fn list_invitations(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        limit: i64,
    ) -> ServiceResult<Vec<InvitationView>> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        let limit = validate_page_size(limit)?;
        self.repository
            .workspace_list_invitations(
                &principal.tenant_id,
                scope.as_str(),
                &resource_id,
                self.now(),
                limit,
            )
            .await
    }

    pub async fn revoke_invitation(
        &self,
        principal: &Principal,
        workspace_id: &str,
        project_id: Option<&str>,
        invitation_id: &str,
    ) -> ServiceResult<()> {
        let (scope, resource_id) = self
            .manage_target(principal, workspace_id, project_id)
            .await?;
        validate_invitation_id(invitation_id)?;
        self.repository
            .workspace_revoke_invitation(
                &principal.tenant_id,
                scope.as_str(),
                &resource_id,
                invitation_id,
                &principal.id,
                self.now(),
            )
            .await?;
        tracing::info!(
            tenant = %principal.tenant_id,
            invitation = %invitation_id,
            actor = %principal.id,
            "workspace_invitation_revoked"
        );
        Ok(())
    }

    pub async fn accept_invitation(
        &self,
        principal: &Principal,
        token: &str,
    ) -> ServiceResult<AcceptedInvitation> {
        let token_sha256 = validate_invitation_token(token)?;
        let result = self
            .repository
            .workspace_accept_invitation(
                &principal.tenant_id,
                &token_sha256,
                &principal.id,
                self.now(),
            )
            .await?;
        let scope = MembershipScope::parse(&result.scope)
            .ok_or_else(|| ServiceError::internal("invalid accepted invitation scope"))?;
        tracing::info!(
            tenant = %principal.tenant_id,
            scope = scope.as_str(),
            resource = %result.resource_id,
            principal = %principal.id,
            role = %result.role,
            "workspace_invitation_accepted"
        );
        Ok(AcceptedInvitation {
            workspace_id: principal.tenant_id.clone(),
            scope,
            project_id: if scope == MembershipScope::Project {
                Some(result.resource_id)
            } else {
                None
            },
            role: result.role,
        })
    }
}
