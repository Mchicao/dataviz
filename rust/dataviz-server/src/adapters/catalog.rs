use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_catalog::{
    BookmarkCreateRequest, BookmarkService as CatalogBookmarkService, BookmarkUpdateRequest,
    BookmarkVisibility, ConnectorCredentialSecret,
    ConnectorCredentialService as CatalogConnectorCredentialService, CreateInvitationRequest,
    Patch, WorkspaceService as CatalogWorkspaceService,
};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use dataviz_service_http::{
    BookmarkService as HttpBookmarkService,
    ConnectorCredentialService as HttpConnectorCredentialService,
    WorkspaceService as HttpWorkspaceService,
};
use serde::Serialize;
use serde_json::{Map, Value};

const INVALID_BOOKMARK: &str = "INVALID_BOOKMARK_REQUEST";
const INVALID_WORKSPACE: &str = "INVALID_WORKSPACE_REQUEST";
const INVALID_CREDENTIAL: &str = "INVALID_CONNECTOR_CREDENTIAL";
const DEFAULT_INVITATION_TTL_HOURS: i64 = 72;

fn bad_request(code: &str, message: &str) -> ServiceError {
    ServiceError::new(message, 400, code)
}

fn to_json<T: Serialize>(value: T) -> ServiceResult<Value> {
    serde_json::to_value(value).map_err(ServiceError::internal)
}

fn to_json_vec<T: Serialize>(items: Vec<T>) -> ServiceResult<Vec<Value>> {
    items.into_iter().map(to_json).collect()
}

fn as_object(payload: &Value, code: &str) -> ServiceResult<Map<String, Value>> {
    payload
        .as_object()
        .cloned()
        .ok_or_else(|| bad_request(code, "Expected a JSON object."))
}

fn parse_limit(limit: usize, code: &str) -> ServiceResult<i64> {
    i64::try_from(limit).map_err(|_| bad_request(code, "Invalid limit."))
}

fn parse_visibility(value: &Value) -> ServiceResult<BookmarkVisibility> {
    let raw = value
        .as_str()
        .ok_or_else(|| bad_request(INVALID_BOOKMARK, "Invalid visibility."))?;
    BookmarkVisibility::parse(raw)
        .ok_or_else(|| bad_request(INVALID_BOOKMARK, "Invalid visibility."))
}

fn parse_string_list(value: &Value, field: &str) -> ServiceResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| bad_request(INVALID_BOOKMARK, &format!("Invalid {field}.")))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let entry = item
            .as_str()
            .ok_or_else(|| bad_request(INVALID_BOOKMARK, &format!("Invalid {field}.")))?;
        out.push(entry.to_owned());
    }
    Ok(out)
}

fn parse_optional_string(
    value: Option<&Value>,
    field: &str,
    code: &str,
) -> ServiceResult<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(bad_request(code, &format!("Invalid {field}."))),
    }
}

fn parse_required_string(
    obj: &Map<String, Value>,
    field: &str,
    code: &str,
) -> ServiceResult<String> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| bad_request(code, &format!("Invalid {field}.")))
}

fn expected_bookmark_time(
    payload: &Map<String, Value>,
) -> ServiceResult<Option<chrono::DateTime<chrono::Utc>>> {
    payload
        .get("expected_updated_at")
        .map(|value| {
            value
                .as_str()
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                .map(|time| time.to_utc())
                .ok_or_else(|| bad_request(INVALID_BOOKMARK, "Invalid expected_updated_at."))
        })
        .transpose()
}

fn parse_bookmark_update(payload: &Map<String, Value>) -> ServiceResult<BookmarkUpdateRequest> {
    let name = match payload.get("name") {
        None => Patch::Unset,
        Some(Value::String(text)) => Patch::Value(text.clone()),
        Some(_) => return Err(bad_request(INVALID_BOOKMARK, "Invalid name.")),
    };
    let description = match payload.get("description") {
        None => Patch::Unset,
        Some(Value::Null) => Patch::Value(None),
        Some(Value::String(text)) => Patch::Value(Some(text.clone())),
        Some(_) => return Err(bad_request(INVALID_BOOKMARK, "Invalid description.")),
    };
    let visibility = match payload.get("visibility") {
        None => Patch::Unset,
        Some(val) => Patch::Value(parse_visibility(val)?),
    };
    let shared_with = match payload.get("shared_with") {
        None => Patch::Unset,
        Some(val) => Patch::Value(parse_string_list(val, "shared_with")?),
    };
    let state = match payload.get("state") {
        None => Patch::Unset,
        Some(Value::Object(map)) => Patch::Value(map.clone()),
        Some(_) => return Err(bad_request(INVALID_BOOKMARK, "Invalid state.")),
    };
    Ok(BookmarkUpdateRequest {
        expected_updated_at: expected_bookmark_time(payload)?,
        name,
        description,
        state,
        visibility,
        shared_with,
    })
}

pub struct BookmarkServiceAdapter {
    service: Arc<CatalogBookmarkService>,
}

impl BookmarkServiceAdapter {
    pub fn new(service: Arc<CatalogBookmarkService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpBookmarkService for BookmarkServiceAdapter {
    async fn list_bookmarks(
        &self,
        p: &Principal,
        version: &str,
        include_shared: bool,
        limit: usize,
    ) -> ServiceResult<Vec<Value>> {
        let items = self
            .service
            .list_bookmarks(
                p,
                version,
                include_shared,
                parse_limit(limit, INVALID_BOOKMARK)?,
            )
            .await?;
        to_json_vec(items)
    }

    async fn get_bookmark(&self, p: &Principal, version: &str, id: &str) -> ServiceResult<Value> {
        let item = self.service.get_bookmark(p, version, id).await?;
        to_json(item)
    }

    async fn create_bookmark(
        &self,
        p: &Principal,
        version: &str,
        payload: Value,
    ) -> ServiceResult<Value> {
        let obj = as_object(&payload, INVALID_BOOKMARK)?;
        let name = parse_required_string(&obj, "name", INVALID_BOOKMARK)?;
        let description =
            parse_optional_string(obj.get("description"), "description", INVALID_BOOKMARK)?;
        let visibility = match obj.get("visibility") {
            None => BookmarkVisibility::Private,
            Some(val) => parse_visibility(val)?,
        };
        let shared_with = match obj.get("shared_with") {
            None => Vec::new(),
            Some(val) => parse_string_list(val, "shared_with")?,
        };
        let state = obj
            .get("state")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| bad_request(INVALID_BOOKMARK, "Invalid state."))?;
        let created = self
            .service
            .create_bookmark(
                p,
                version,
                BookmarkCreateRequest {
                    name,
                    state,
                    description,
                    visibility,
                    shared_with,
                },
            )
            .await?;
        to_json(created)
    }

    async fn update_bookmark(
        &self,
        p: &Principal,
        version: &str,
        id: &str,
        payload: Value,
    ) -> ServiceResult<Value> {
        let obj = as_object(&payload, INVALID_BOOKMARK)?;
        let request = parse_bookmark_update(&obj)?;
        let updated = self
            .service
            .update_bookmark(p, version, id, request)
            .await?;
        to_json(updated)
    }

    async fn share_bookmark(
        &self,
        p: &Principal,
        version: &str,
        id: &str,
        payload: Value,
    ) -> ServiceResult<Value> {
        let obj = as_object(&payload, INVALID_BOOKMARK)?;
        let visibility = obj
            .get("visibility")
            .ok_or_else(|| bad_request(INVALID_BOOKMARK, "Invalid visibility."))?;
        let visibility = parse_visibility(visibility)?;
        let shared_with = match obj.get("shared_with") {
            None => Vec::new(),
            Some(val) => parse_string_list(val, "shared_with")?,
        };
        let updated = self
            .service
            .update_bookmark(
                p,
                version,
                id,
                BookmarkUpdateRequest {
                    expected_updated_at: expected_bookmark_time(&obj)?,
                    visibility: Patch::Value(visibility),
                    shared_with: Patch::Value(shared_with),
                    ..Default::default()
                },
            )
            .await?;
        to_json(updated)
    }

    async fn delete_bookmark(&self, p: &Principal, version: &str, id: &str) -> ServiceResult<()> {
        self.service.delete_bookmark(p, version, id).await
    }
}

pub struct WorkspaceServiceAdapter {
    service: Arc<CatalogWorkspaceService>,
}

impl WorkspaceServiceAdapter {
    pub fn new(service: Arc<CatalogWorkspaceService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpWorkspaceService for WorkspaceServiceAdapter {
    async fn list_workspaces(&self, p: &Principal) -> ServiceResult<Vec<Value>> {
        let items = self.service.list_workspaces(p).await?;
        to_json_vec(items)
    }

    async fn list_projects(
        &self,
        p: &Principal,
        workspace: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> ServiceResult<Value> {
        let page = self
            .service
            .list_projects(p, workspace, parse_limit(limit, INVALID_WORKSPACE)?, cursor)
            .await?;
        to_json(page)
    }

    async fn create_project(
        &self,
        p: &Principal,
        workspace: &str,
        name: &str,
        description: Option<&str>,
        idempotency_key: &str,
    ) -> ServiceResult<Value> {
        let created = self
            .service
            .create_project(p, workspace, name, description, idempotency_key)
            .await?;
        to_json(created)
    }

    async fn list_members(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> ServiceResult<Value> {
        let page = self
            .service
            .list_members(
                p,
                workspace,
                project,
                parse_limit(limit, INVALID_WORKSPACE)?,
                cursor,
            )
            .await?;
        to_json(page)
    }

    async fn set_member_role(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        member: &str,
        role: &str,
        expected: Option<&str>,
    ) -> ServiceResult<Value> {
        let change = self
            .service
            .set_member_role(p, workspace, project, member, role, expected)
            .await?;
        to_json(change)
    }

    async fn remove_member(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        member: &str,
        expected: Option<&str>,
    ) -> ServiceResult<Value> {
        let change = self
            .service
            .remove_member(p, workspace, project, member, expected)
            .await?;
        to_json(change)
    }

    async fn list_invitations(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<Value>> {
        let items = self
            .service
            .list_invitations(
                p,
                workspace,
                project,
                parse_limit(limit, INVALID_WORKSPACE)?,
            )
            .await?;
        to_json_vec(items)
    }

    async fn create_invitation(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        payload: Value,
    ) -> ServiceResult<Value> {
        let obj = as_object(&payload, INVALID_WORKSPACE)?;
        let role = parse_required_string(&obj, "role", INVALID_WORKSPACE)?;
        let ttl_hours = match obj.get("ttl_hours") {
            None => DEFAULT_INVITATION_TTL_HOURS,
            Some(val) => val
                .as_u64()
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| bad_request(INVALID_WORKSPACE, "Invalid ttl_hours."))?,
        };
        let invitee_principal_id = parse_optional_string(
            obj.get("invitee_principal_id"),
            "invitee_principal_id",
            INVALID_WORKSPACE,
        )?;
        let label = parse_optional_string(obj.get("label"), "label", INVALID_WORKSPACE)?;
        let issued = self
            .service
            .create_invitation(
                p,
                workspace,
                project,
                CreateInvitationRequest {
                    role,
                    ttl_hours,
                    invitee_principal_id,
                    label,
                },
            )
            .await?;
        to_json(issued)
    }

    async fn revoke_invitation(
        &self,
        p: &Principal,
        workspace: &str,
        project: Option<&str>,
        id: &str,
    ) -> ServiceResult<()> {
        self.service
            .revoke_invitation(p, workspace, project, id)
            .await
    }

    async fn accept_invitation(&self, p: &Principal, token: &str) -> ServiceResult<Value> {
        let accepted = self.service.accept_invitation(p, token).await?;
        to_json(accepted)
    }
}

pub struct ConnectorCredentialServiceAdapter {
    service: Arc<CatalogConnectorCredentialService>,
}

impl ConnectorCredentialServiceAdapter {
    pub fn new(service: Arc<CatalogConnectorCredentialService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpConnectorCredentialService for ConnectorCredentialServiceAdapter {
    async fn delete_if_generation(
        &self,
        tenant: &str,
        project: &str,
        source: &str,
        expected: Option<i64>,
    ) -> ServiceResult<bool> {
        self.service
            .delete_if_generation(tenant, project, source, expected)
            .await
    }
    async fn save(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
        source: &str,
        payload: Value,
    ) -> ServiceResult<Value> {
        self.save_if_generation(tenant, principal, project, source, payload, None)
            .await
    }

    async fn save_if_generation(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
        source: &str,
        payload: Value,
        expected: Option<i64>,
    ) -> ServiceResult<Value> {
        let secret = ConnectorCredentialSecret::validate(&payload)
            .map_err(|_| bad_request(INVALID_CREDENTIAL, "Invalid connector credential."))?;
        let record = self
            .service
            .save_if_generation(tenant, principal, project, source, &secret, expected)
            .await?;
        to_json(record)
    }

    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        let records = self.service.list(tenant, project).await?;
        to_json_vec(records)
    }

    async fn get(&self, tenant: &str, project: &str, source: &str) -> ServiceResult<Option<Value>> {
        let record = self.service.get(tenant, project, source).await?;
        record.map(to_json).transpose()
    }

    async fn delete(&self, tenant: &str, project: &str, source: &str) -> ServiceResult<bool> {
        self.service.delete(tenant, project, source).await
    }
}
