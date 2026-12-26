use std::collections::BTreeSet;

use async_trait::async_trait;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;

use dataviz_service_core::{Database, Permission, ServiceError, ServiceResult, TenantTransaction};

use crate::bookmarks::models::{
    BookmarkCreateParams, BookmarkRecord, BookmarkUpdateParams, BookmarkVisibility, Patch,
    bookmark_validation_error, default_bookmark_limit_error, validate_bookmark_limit,
    validate_visibility_and_recipients,
};
use crate::bookmarks::repository::BookmarkRepository;
use crate::roles::{DRAFT_PERMISSIONS, roles_with_permission, roles_with_read};

pub fn bookmark_owner_lock_key(tenant_id: &str, version_id: &str, owner_principal_id: &str) -> i64 {
    let payload = format!(
        "dataviz:bookmarks:{}:{tenant_id}:{}:{version_id}:{}:{owner_principal_id}",
        tenant_id.chars().count(),
        version_id.chars().count(),
        owner_principal_id.chars().count(),
    );
    let digest = Sha256::digest(payload.as_bytes());
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(prefix)
}

fn decode_bookmark_row(row: &Row) -> ServiceResult<BookmarkRecord> {
    let visibility_text: String = row.try_get("visibility")?;
    let visibility = BookmarkVisibility::parse(&visibility_text)
        .ok_or_else(|| ServiceError::internal("invalid stored bookmark visibility"))?;
    let state_value: Value = row.try_get("state")?;
    let state: Map<String, Value> = match state_value {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let shared_with: Option<Vec<String>> = row.try_get("shared_with")?;
    Ok(BookmarkRecord {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        project_id: row.try_get("project_id")?,
        version_id: row.try_get("version_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        visibility,
        shared_with: shared_with.unwrap_or_default(),
        state,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[derive(Clone)]
pub struct PostgresBookmarkRepository {
    db: Database,
}

impl PostgresBookmarkRepository {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    async fn owner_lock(
        tx: &TenantTransaction,
        tenant_id: &str,
        version_id: &str,
        owner_principal_id: &str,
    ) -> ServiceResult<()> {
        let key = bookmark_owner_lock_key(tenant_id, version_id, owner_principal_id);
        tx.execute("SELECT pg_advisory_xact_lock($1::bigint)", &[&key])
            .await?;
        Ok(())
    }

    async fn readable_project_id(
        tx: &TenantTransaction,
        tenant_id: &str,
        principal_id: &str,
        version_id: &str,
    ) -> ServiceResult<Option<String>> {
        let roles = roles_with_read();
        let read_perm = Permission::Read.as_str();
        let draft_permissions = DRAFT_PERMISSIONS.map(Permission::as_str);
        let mut draft_roles: Vec<String> = DRAFT_PERMISSIONS
            .into_iter()
            .flat_map(roles_with_permission)
            .collect();
        draft_roles.sort_unstable();
        draft_roles.dedup();
        let row = tx
            .query_opt(
                "SELECT v.project_id \
                 FROM versions v \
                 JOIN tenants t ON t.id = v.tenant_id \
                 WHERE v.tenant_id = $1::text AND v.id = $2::text AND t.status = 'active' \
                   AND (EXISTS (SELECT 1 FROM role_assignments \
                                WHERE tenant_id = v.tenant_id AND principal_id = $3::text \
                                  AND ((scope = 'organization' AND resource_id = v.tenant_id) \
                                       OR (scope = 'project' AND resource_id = v.project_id) \
                                       OR (scope = 'version' AND resource_id = v.id)) \
                                  AND role = ANY($4::text[])) \
                        OR EXISTS (SELECT 1 FROM permission_assignments \
                                   WHERE tenant_id = v.tenant_id AND principal_id = $3::text \
                                     AND ((scope = 'organization' AND resource_id = v.tenant_id) \
                                          OR (scope = 'project' AND resource_id = v.project_id) \
                                          OR (scope = 'version' AND resource_id = v.id)) \
                                     AND permission = $5::text)) \
                   AND (EXISTS (SELECT 1 FROM publication_records r \
                                WHERE r.tenant_id = v.tenant_id AND r.project_id = v.project_id \
                                  AND r.target_version = v.version_number) \
                        OR EXISTS (SELECT 1 FROM role_assignments \
                                   WHERE tenant_id = v.tenant_id AND principal_id = $3::text \
                                     AND ((scope = 'version' AND resource_id = v.id \
                                           AND role = ANY($4::text[])) \
                                          OR (((scope = 'organization' AND resource_id = v.tenant_id) \
                                               OR (scope = 'project' AND resource_id = v.project_id) \
                                               OR (scope = 'version' AND resource_id = v.id)) \
                                              AND role = ANY($6::text[])))) \
                        OR EXISTS (SELECT 1 FROM permission_assignments \
                                   WHERE tenant_id = v.tenant_id AND principal_id = $3::text \
                                     AND ((scope = 'version' AND resource_id = v.id \
                                           AND permission = $5::text) \
                                          OR (((scope = 'organization' AND resource_id = v.tenant_id) \
                                               OR (scope = 'project' AND resource_id = v.project_id) \
                                               OR (scope = 'version' AND resource_id = v.id)) \
                                              AND permission = ANY($7::text[])))))",
                &[
                    &tenant_id,
                    &version_id,
                    &principal_id,
                    &roles,
                    &read_perm,
                    &draft_roles,
                    &draft_permissions.as_slice(),
                ],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(row.try_get::<_, String>("project_id")?)),
            None => Ok(None),
        }
    }

    async fn require_readable_recipients(
        tx: &TenantTransaction,
        tenant_id: &str,
        project_id: &str,
        version_id: &str,
        recipients: &[String],
    ) -> ServiceResult<()> {
        if recipients.is_empty() {
            return Ok(());
        }
        let roles = roles_with_read();
        let read_perm = Permission::Read.as_str();
        let recipient_vec = recipients.to_vec();
        let rows = tx
            .query(
                "SELECT r.principal_id \
                 FROM unnest($1::text[]) AS r(principal_id) \
                 WHERE EXISTS ( \
                     SELECT 1 FROM role_assignments ra \
                     WHERE ra.tenant_id = $2::text AND ra.principal_id = r.principal_id \
                       AND ((ra.scope = 'organization' AND ra.resource_id = $2::text) \
                            OR (ra.scope = 'project' AND ra.resource_id = $3::text) \
                            OR (ra.scope = 'version' AND ra.resource_id = $4::text)) \
                       AND ra.role = ANY($5::text[]) \
                 ) \
                 OR EXISTS ( \
                     SELECT 1 FROM permission_assignments pa \
                     WHERE pa.tenant_id = $2::text AND pa.principal_id = r.principal_id \
                       AND ((pa.scope = 'organization' AND pa.resource_id = $2::text) \
                            OR (pa.scope = 'project' AND pa.resource_id = $3::text) \
                            OR (pa.scope = 'version' AND pa.resource_id = $4::text)) \
                       AND pa.permission = $6::text \
                 )",
                &[
                    &recipient_vec,
                    &tenant_id,
                    &project_id,
                    &version_id,
                    &roles,
                    &read_perm,
                ],
            )
            .await?;
        let mut authorized = BTreeSet::new();
        for row in rows {
            authorized.insert(row.try_get::<_, String>("principal_id")?);
        }
        let expected: BTreeSet<&str> = recipients.iter().map(String::as_str).collect();
        if authorized.len() != expected.len() {
            return Err(bookmark_validation_error("Invalid shared_with recipient."));
        }
        Ok(())
    }
}

#[async_trait]
impl BookmarkRepository for PostgresBookmarkRepository {
    async fn bookmark_list(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal_id: &str,
        include_shared: bool,
        limit: i64,
    ) -> ServiceResult<Vec<BookmarkRecord>> {
        let clean_limit = validate_bookmark_limit(limit)?;
        let tx = self.db.transaction(tenant_id).await?;
        let Some(project_id) =
            Self::readable_project_id(&tx, tenant_id, principal_id, version_id).await?
        else {
            return Err(ServiceError::access_denied());
        };
        let rows = if include_shared {
            tx.query(
                "SELECT id, tenant_id, project_id, version_id, owner_principal_id, \
                 name, description, visibility, shared_with, state, created_at, updated_at \
                 FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND (owner_principal_id = $4::text \
                        OR visibility = 'version' \
                        OR (visibility = 'shared' AND shared_with @> ARRAY[$4::text]::text[])) \
                 ORDER BY updated_at DESC, id DESC \
                 LIMIT $5::bigint",
                &[
                    &tenant_id,
                    &project_id,
                    &version_id,
                    &principal_id,
                    &clean_limit,
                ],
            )
            .await?
        } else {
            tx.query(
                "SELECT id, tenant_id, project_id, version_id, owner_principal_id, \
                 name, description, visibility, shared_with, state, created_at, updated_at \
                 FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND owner_principal_id = $4::text \
                 ORDER BY updated_at DESC, id DESC \
                 LIMIT $5::bigint",
                &[
                    &tenant_id,
                    &project_id,
                    &version_id,
                    &principal_id,
                    &clean_limit,
                ],
            )
            .await?
        };
        tx.commit().await?;
        rows.iter().map(decode_bookmark_row).collect()
    }

    async fn bookmark_get(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        let tx = self.db.transaction(tenant_id).await?;
        let Some(project_id) =
            Self::readable_project_id(&tx, tenant_id, principal_id, version_id).await?
        else {
            return Err(ServiceError::access_denied());
        };
        let row = tx
            .query_opt(
                "SELECT id, tenant_id, project_id, version_id, owner_principal_id, \
                 name, description, visibility, shared_with, state, created_at, updated_at \
                 FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND id = $4::text \
                   AND (owner_principal_id = $5::text \
                        OR visibility = 'version' \
                        OR (visibility = 'shared' AND shared_with @> ARRAY[$5::text]::text[]))",
                &[
                    &tenant_id,
                    &project_id,
                    &version_id,
                    &bookmark_id,
                    &principal_id,
                ],
            )
            .await?;
        tx.commit().await?;
        row.as_ref().map(decode_bookmark_row).transpose()
    }

    async fn bookmark_create(
        &self,
        tenant_id: &str,
        params: BookmarkCreateParams,
    ) -> ServiceResult<BookmarkRecord> {
        if params.max_per_owner < 1 {
            return Err(default_bookmark_limit_error());
        }
        let (clean_visibility, clean_recipients) = validate_visibility_and_recipients(
            params.visibility,
            &params.shared_with,
            &params.owner_principal_id,
        )?;
        let tx = self.db.transaction(tenant_id).await?;
        let Some(resolved_project_id) = Self::readable_project_id(
            &tx,
            tenant_id,
            &params.owner_principal_id,
            &params.version_id,
        )
        .await?
        else {
            return Err(ServiceError::access_denied());
        };
        if params
            .project_id
            .as_deref()
            .is_some_and(|pid| pid != resolved_project_id)
        {
            return Err(ServiceError::access_denied());
        }
        if clean_visibility == BookmarkVisibility::Shared {
            Self::require_readable_recipients(
                &tx,
                tenant_id,
                &resolved_project_id,
                &params.version_id,
                &clean_recipients,
            )
            .await?;
        }
        Self::owner_lock(
            &tx,
            tenant_id,
            &params.version_id,
            &params.owner_principal_id,
        )
        .await?;
        let count_row = tx
            .query_one(
                "SELECT count(*) AS total FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND owner_principal_id = $4::text",
                &[
                    &tenant_id,
                    &resolved_project_id,
                    &params.version_id,
                    &params.owner_principal_id,
                ],
            )
            .await?;
        if count_row.try_get::<_, i64>("total")? >= params.max_per_owner {
            return Err(default_bookmark_limit_error());
        }
        let state_json = Value::Object(params.state);
        let visibility_str = clean_visibility.as_str();
        let inserted = tx
            .query_one(
                "INSERT INTO version_bookmarks( \
                     tenant_id, id, project_id, version_id, owner_principal_id, \
                     name, description, visibility, shared_with, state, created_at, updated_at \
                 ) \
                 VALUES ($1::text, $2::text, $3::text, $4::text, $5::text, $6::text, \
                         $7::text, $8::text, $9::text[], $10::jsonb, $11::timestamptz, $12::timestamptz) \
                 RETURNING id, tenant_id, project_id, version_id, owner_principal_id, \
                           name, description, visibility, shared_with, state, created_at, updated_at",
                &[
                    &tenant_id,
                    &params.bookmark_id,
                    &resolved_project_id,
                    &params.version_id,
                    &params.owner_principal_id,
                    &params.name,
                    &params.description,
                    &visibility_str,
                    &clean_recipients,
                    &state_json,
                    &params.now,
                    &params.now,
                ],
            )
            .await
            .map_err(|error| {
                if error
                    .as_db_error()
                    .is_some_and(|db_err| *db_err.code() == SqlState::UNIQUE_VIOLATION)
                {
                    bookmark_validation_error("Duplicate bookmark identifier.")
                } else {
                    error.into()
                }
            })?;
        let record = decode_bookmark_row(&inserted)?;
        tx.commit().await?;
        Ok(record)
    }

    async fn bookmark_update(
        &self,
        tenant_id: &str,
        params: BookmarkUpdateParams,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        let tx = self.db.transaction(tenant_id).await?;
        let Some(resolved_project_id) = Self::readable_project_id(
            &tx,
            tenant_id,
            &params.owner_principal_id,
            &params.version_id,
        )
        .await?
        else {
            return Err(ServiceError::access_denied());
        };
        let existing_row = tx
            .query_opt(
                "SELECT id, tenant_id, project_id, version_id, owner_principal_id, \
                 name, description, visibility, shared_with, state, created_at, updated_at \
                 FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND id = $4::text AND owner_principal_id = $5::text \
                 FOR UPDATE",
                &[
                    &tenant_id,
                    &resolved_project_id,
                    &params.version_id,
                    &params.bookmark_id,
                    &params.owner_principal_id,
                ],
            )
            .await?;
        let Some(existing_row) = existing_row else {
            tx.commit().await?;
            return Ok(None);
        };
        let existing = decode_bookmark_row(&existing_row)?;
        let next_name = match params.name {
            Patch::Unset => existing.name,
            Patch::Value(name) => name,
        };
        let next_description = match params.description {
            Patch::Unset => existing.description,
            Patch::Value(description) => description,
        };
        let next_state = match params.state {
            Patch::Unset => existing.state,
            Patch::Value(state) => state,
        };
        let visibility_changed = !params.visibility.is_unset();
        let shared_changed = !params.shared_with.is_unset();
        let next_visibility_raw = match params.visibility {
            Patch::Unset => existing.visibility,
            Patch::Value(v) => v,
        };
        let next_shared_raw = match params.shared_with {
            Patch::Value(list) => list,
            Patch::Unset
                if visibility_changed && next_visibility_raw != BookmarkVisibility::Shared =>
            {
                Vec::new()
            }
            Patch::Unset => existing.shared_with,
        };
        let (next_visibility, next_recipients) = validate_visibility_and_recipients(
            next_visibility_raw,
            &next_shared_raw,
            &params.owner_principal_id,
        )?;
        if (visibility_changed || shared_changed) && next_visibility == BookmarkVisibility::Shared {
            Self::require_readable_recipients(
                &tx,
                tenant_id,
                &resolved_project_id,
                &params.version_id,
                &next_recipients,
            )
            .await?;
        }
        let effective_now = params.now.max(existing.created_at).max(existing.updated_at);
        let state_json = Value::Object(next_state);
        let visibility_str = next_visibility.as_str();
        let updated_row = tx
            .query_opt(
                "UPDATE version_bookmarks \
                 SET name = $1::text, description = $2::text, visibility = $3::text, \
                     shared_with = $4::text[], state = $5::jsonb, updated_at = $6::timestamptz \
                 WHERE tenant_id = $7::text AND project_id = $8::text AND version_id = $9::text \
                   AND id = $10::text AND owner_principal_id = $11::text \
                 RETURNING id, tenant_id, project_id, version_id, owner_principal_id, \
                           name, description, visibility, shared_with, state, created_at, updated_at",
                &[
                    &next_name,
                    &next_description,
                    &visibility_str,
                    &next_recipients,
                    &state_json,
                    &effective_now,
                    &tenant_id,
                    &resolved_project_id,
                    &params.version_id,
                    &params.bookmark_id,
                    &params.owner_principal_id,
                ],
            )
            .await?;
        let record = updated_row.as_ref().map(decode_bookmark_row).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    async fn bookmark_delete(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        owner_principal_id: &str,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let Some(resolved_project_id) =
            Self::readable_project_id(&tx, tenant_id, owner_principal_id, version_id).await?
        else {
            return Err(ServiceError::access_denied());
        };
        let row = tx
            .query_opt(
                "DELETE FROM version_bookmarks \
                 WHERE tenant_id = $1::text AND project_id = $2::text AND version_id = $3::text \
                   AND id = $4::text AND owner_principal_id = $5::text \
                 RETURNING id",
                &[
                    &tenant_id,
                    &resolved_project_id,
                    &version_id,
                    &bookmark_id,
                    &owner_principal_id,
                ],
            )
            .await?;
        tx.commit().await?;
        Ok(row.is_some())
    }
}
