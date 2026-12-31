use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};

use dataviz_service_core::{Database, Permission, ServiceError, ServiceResult, TenantTransaction};

use crate::bridges::call_governance_canonical_sha256;
use crate::roles::{Role, roles_with_permission};
use crate::workspaces::models::{
    AcceptedInvitationRow, CreateProjectParams, CreateProjectRow, InvitationView,
    MemberRemoveResult, MemberRoleResult, MemberRow, MembershipScope, NewInvitation, ProjectRow,
    RemoveMemberParams, SetMemberRoleParams, WorkspaceOverview, invitation_expired_error,
    invitation_invalid_error, invitation_limit_error, invitation_used_error,
    member_not_found_error, membership_conflict_error,
};
use crate::workspaces::repository::{WorkspaceRepository, check_owner_transition};

pub fn workspace_lock_key(tenant_id: &str) -> i64 {
    let payload = format!("dataviz:workspace-membership:{tenant_id}");
    let digest = Sha256::digest(payload.as_bytes());
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(prefix)
}

#[derive(Clone)]
pub struct PostgresWorkspaceRepository {
    db: Database,
}

impl PostgresWorkspaceRepository {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    async fn lock(tx: &TenantTransaction, tenant_id: &str) -> ServiceResult<()> {
        let key = workspace_lock_key(tenant_id);
        tx.execute("SELECT pg_advisory_xact_lock($1::bigint)", &[&key])
            .await?;
        Ok(())
    }

    async fn require_resource(
        tx: &TenantTransaction,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> ServiceResult<()> {
        if scope == "organization" {
            if resource_id != tenant_id {
                return Err(ServiceError::not_found("Workspace", resource_id));
            }
            return Ok(());
        }
        let found = tx
            .query_opt(
                "SELECT 1 FROM projects WHERE tenant_id = $1::text AND id = $2::text",
                &[&tenant_id, &resource_id],
            )
            .await?;
        if found.is_none() {
            return Err(ServiceError::not_found("Project", resource_id));
        }
        Ok(())
    }

    async fn require_permission(
        tx: &TenantTransaction,
        tenant_id: &str,
        actor_id: &str,
        scope: &str,
        resource_id: &str,
        permission: Permission,
    ) -> ServiceResult<()> {
        let roles = roles_with_permission(permission);
        let permissions = vec![permission.as_str().to_owned()];
        let row = tx
            .query_opt(
                "SELECT (EXISTS (SELECT 1 FROM role_assignments WHERE role = ANY($6::text[]) \
                 AND tenant_id = $1::text AND principal_id = $2::text \
                 AND ((scope = 'organization' AND resource_id = $5::text) \
                      OR ($3::text = 'project' AND scope = 'project' AND resource_id = $4::text))) \
                 OR EXISTS (SELECT 1 FROM permission_assignments WHERE permission = ANY($7::text[]) \
                 AND tenant_id = $1::text AND principal_id = $2::text \
                 AND ((scope = 'organization' AND resource_id = $5::text) \
                      OR ($3::text = 'project' AND scope = 'project' AND resource_id = $4::text)))) AS allowed",
                &[
                    &tenant_id,
                    &actor_id,
                    &scope,
                    &resource_id,
                    &tenant_id,
                    &roles,
                    &permissions,
                ],
            )
            .await?;
        let allowed = match row {
            Some(row) => row.try_get::<_, bool>("allowed")?,
            None => false,
        };
        if !allowed {
            return Err(ServiceError::new(
                format!(
                    "Access denied: workspace operation requires {}.",
                    permission.as_str()
                ),
                403,
                "ACCESS_DENIED",
            ));
        }
        Ok(())
    }

    async fn require_manager(
        tx: &TenantTransaction,
        tenant_id: &str,
        actor_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> ServiceResult<()> {
        Self::require_permission(
            tx,
            tenant_id,
            actor_id,
            scope,
            resource_id,
            Permission::Manage,
        )
        .await
    }

    async fn current_role(
        tx: &TenantTransaction,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> ServiceResult<Option<String>> {
        let row = tx
            .query_opt(
                "SELECT role FROM role_assignments \
                 WHERE tenant_id = $1::text AND principal_id = $2::text \
                 AND scope = $3::text AND resource_id = $4::text",
                &[&tenant_id, &principal_id, &scope, &resource_id],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(row.try_get::<_, String>("role")?)),
            None => Ok(None),
        }
    }

    async fn owner_count(tx: &TenantTransaction, tenant_id: &str) -> ServiceResult<i64> {
        let row = tx
            .query_one(
                "SELECT count(*) AS owners FROM role_assignments \
                 WHERE tenant_id = $1::text AND scope = 'organization' \
                 AND resource_id = $2::text AND role = 'owner'",
                &[&tenant_id, &tenant_id],
            )
            .await?;
        Ok(row.try_get::<_, i64>("owners")?)
    }
}

#[async_trait]
impl WorkspaceRepository for PostgresWorkspaceRepository {
    async fn workspace_overview(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<WorkspaceOverview>> {
        let row = self
            .db
            .tenant_row(
                tenant_id,
                "SELECT t.id, t.name, \
                 ARRAY(SELECT role FROM role_assignments \
                       WHERE tenant_id = t.id AND principal_id = $2::text \
                         AND scope = 'organization' AND resource_id = t.id) AS roles, \
                 ARRAY(SELECT permission FROM permission_assignments \
                       WHERE tenant_id = t.id AND principal_id = $2::text \
                         AND scope = 'organization' AND resource_id = t.id \
                       ORDER BY permission) AS permissions, \
                 (EXISTS (SELECT 1 FROM role_assignments \
                          WHERE tenant_id = t.id AND principal_id = $2::text) \
                  OR EXISTS (SELECT 1 FROM permission_assignments \
                             WHERE tenant_id = t.id AND principal_id = $2::text)) AS has_grant, \
                 (SELECT email FROM principal_emails \
                  WHERE tenant_id = t.id AND principal_id = $2::text) AS email \
                 FROM tenants t WHERE t.id = $1::text",
                &[&tenant_id, &principal_id],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(WorkspaceOverview {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            roles: row.try_get("roles")?,
            permissions: row.try_get("permissions")?,
            has_grant: row.try_get("has_grant")?,
            email: row.try_get("email")?,
        }))
    }

    async fn workspace_record_email(
        &self,
        tenant_id: &str,
        principal_id: &str,
        email: &str,
    ) -> ServiceResult<()> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        tx.execute(
            "INSERT INTO principal_emails(tenant_id, principal_id, email) \
             SELECT $1::text, $2::text, $3::text \
             WHERE EXISTS (SELECT 1 FROM role_assignments WHERE tenant_id=$1 AND principal_id=$2) \
                OR EXISTS (SELECT 1 FROM permission_assignments WHERE tenant_id=$1 AND principal_id=$2) \
             ON CONFLICT (tenant_id, principal_id) \
             DO UPDATE SET email = EXCLUDED.email, updated_at = now()",
            &[&tenant_id, &principal_id, &email],
        )
        .await?;
        tx.commit().await
    }

    async fn workspace_list_projects(
        &self,
        tenant_id: &str,
        principal_id: &str,
        limit: i64,
        after: Option<(&str, &str)>,
        project_id: Option<&str>,
    ) -> ServiceResult<Vec<ProjectRow>> {
        let after_name = after.map(|(n, _)| n);
        let after_id = after.map(|(_, id)| id);
        let rows = self
            .db
            .tenant_rows(
                tenant_id,
                "SELECT p.id, p.name, p.description, p.created_at, p.published_version, \
                 pv.id AS published_version_id, pr.published_at, \
                 ARRAY(SELECT ra.role FROM role_assignments ra \
                       WHERE ra.tenant_id = p.tenant_id AND ra.principal_id = $2::text \
                         AND ra.scope = 'project' AND ra.resource_id = p.id) AS project_roles, \
                 ARRAY(SELECT pa.permission FROM permission_assignments pa \
                       WHERE pa.tenant_id = p.tenant_id AND pa.principal_id = $2::text \
                         AND pa.scope = 'project' AND pa.resource_id = p.id \
                       ORDER BY pa.permission) AS project_permissions, \
                 head.id AS head_version_id, head.version_number AS head_version_number, \
                 head.created_at AS head_created_at \
                 FROM projects p \
                 LEFT JOIN publication_records pr \
                        ON pr.tenant_id = p.tenant_id AND pr.id = p.published_record_id \
                 LEFT JOIN versions pv \
                        ON pv.tenant_id = p.tenant_id AND pv.project_id = p.id \
                       AND pv.version_number = p.published_version \
                 LEFT JOIN LATERAL ( \
                        SELECT v.id, v.version_number, v.created_at FROM versions v \
                        WHERE v.tenant_id = p.tenant_id AND v.project_id = p.id \
                        ORDER BY v.version_number DESC LIMIT 1) head ON true \
                 WHERE p.tenant_id = $1::text \
                   AND ($3::text IS NULL OR p.id = $3::text) \
                   AND ($4::text IS NULL \
                        OR (p.name, p.id) > ($4::text, $5::text)) \
                   AND (EXISTS (SELECT 1 FROM role_assignments ra \
                                WHERE ra.tenant_id = p.tenant_id AND ra.principal_id = $2::text \
                                  AND ((ra.scope = 'organization' AND ra.resource_id = p.tenant_id) \
                                       OR (ra.scope = 'project' AND ra.resource_id = p.id))) \
                        OR EXISTS (SELECT 1 FROM permission_assignments pa \
                                   WHERE pa.tenant_id = p.tenant_id AND pa.principal_id = $2::text \
                                     AND pa.permission = 'read' \
                                     AND ((pa.scope = 'organization' AND pa.resource_id = p.tenant_id) \
                                          OR (pa.scope = 'project' AND pa.resource_id = p.id)))) \
                   AND (p.published_version IS NOT NULL \
                        OR EXISTS (SELECT 1 FROM role_assignments ra \
                                   WHERE ra.tenant_id = p.tenant_id AND ra.principal_id = $2::text \
                                     AND ra.role IN ('editor', 'owner') \
                                     AND ((ra.scope = 'organization' AND ra.resource_id = p.tenant_id) \
                                          OR (ra.scope = 'project' AND ra.resource_id = p.id))) \
                        OR EXISTS (SELECT 1 FROM permission_assignments pa \
                                   WHERE pa.tenant_id = p.tenant_id AND pa.principal_id = $2::text \
                                     AND pa.permission = 'author' \
                                     AND ((pa.scope = 'organization' AND pa.resource_id = p.tenant_id) \
                                          OR (pa.scope = 'project' AND pa.resource_id = p.id)))) \
                 ORDER BY p.name, p.id \
                 LIMIT $6::bigint",
                &[
                    &tenant_id,
                    &principal_id,
                    &project_id,
                    &after_name,
                    &after_id,
                    &limit,
                ],
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(ProjectRow {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                description: row.try_get("description")?,
                created_at: row.try_get("created_at")?,
                published_version: row
                    .try_get::<_, Option<i32>>("published_version")?
                    .map(i64::from),
                published_version_id: row.try_get("published_version_id")?,
                published_at: row.try_get("published_at")?,
                project_roles: row.try_get("project_roles")?,
                project_permissions: row.try_get("project_permissions")?,
                head_version_id: row.try_get("head_version_id")?,
                head_version_number: row
                    .try_get::<_, Option<i32>>("head_version_number")?
                    .map(i64::from),
                head_created_at: row.try_get("head_created_at")?,
            });
        }
        Ok(out)
    }

    async fn workspace_create_project(
        &self,
        tenant_id: &str,
        principal_id: &str,
        params: CreateProjectParams,
    ) -> ServiceResult<CreateProjectRow> {
        let payload = json!({
            "semantic": params.semantic,
            "presentation": params.presentation,
            "interaction": params.interaction,
        });
        let verified = call_governance_canonical_sha256("publication version", &payload)?;
        if verified != params.checksum {
            return Err(ServiceError::bad_request(
                "Blank project snapshot checksum mismatch",
            ));
        }

        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        Self::require_permission(
            &tx,
            tenant_id,
            principal_id,
            "organization",
            tenant_id,
            Permission::Write,
        )
        .await?;
        let inserted = tx
            .query_opt(
                "INSERT INTO projects(tenant_id, id, name, description, created_at) \
                 VALUES ($1::text, $2::text, $3::text, $4::text, $5::timestamptz) \
                 ON CONFLICT (tenant_id, id) DO NOTHING RETURNING id",
                &[
                    &tenant_id,
                    &params.project_id,
                    &params.name,
                    &params.description,
                    &params.now,
                ],
            )
            .await?;
        if inserted.is_none() {
            let row = tx
                .query_one(
                    "SELECT id, name, description, created_at FROM projects \
                     WHERE tenant_id = $1::text AND id = $2::text",
                    &[&tenant_id, &params.project_id],
                )
                .await?;
            tx.commit().await?;
            return Ok(CreateProjectRow {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                description: row.try_get("description")?,
                created_at: row.try_get("created_at")?,
                created: false,
            });
        }
        tx.execute(
            "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active, \
             semantic_model, presentation_ir, interaction_ir, created_by, message, created_at) \
             VALUES ($1::text, $2::text, $3::text, 1, $4::text, true, $5::jsonb, $6::jsonb, \
             $7::jsonb, $8::text, $9::text, $10::timestamptz)",
            &[
                &tenant_id,
                &params.project_id,
                &params.version_id,
                &params.checksum,
                &payload["semantic"],
                &payload["presentation"],
                &payload["interaction"],
                &principal_id,
                &"Project created",
                &params.now,
            ],
        )
        .await?;
        tx.execute(
            "INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role) \
             VALUES ($1::text, $2::text, 'project', $3::text, 'owner') \
             ON CONFLICT (tenant_id, principal_id, scope, resource_id) DO NOTHING",
            &[&tenant_id, &principal_id, &params.project_id],
        )
        .await?;
        tx.commit().await?;
        Ok(CreateProjectRow {
            id: params.project_id,
            name: params.name,
            description: params.description,
            created_at: params.now,
            created: true,
        })
    }

    async fn workspace_list_members(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        limit: i64,
        after: Option<&str>,
    ) -> ServiceResult<Vec<MemberRow>> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::require_resource(&tx, tenant_id, scope, resource_id).await?;
        let rows = tx
            .query(
                "SELECT principal_id, e.email, r.role, COALESCE(r.created_at, pa.granted_at) AS granted_at, \
                 COALESCE(pa.permissions, ARRAY[]::text[]) AS permissions \
                 FROM (SELECT principal_id, role, created_at FROM role_assignments \
                       WHERE tenant_id = $1::text AND scope = $2::text AND resource_id = $3::text) r \
                 FULL JOIN (SELECT principal_id, array_agg(permission ORDER BY permission) AS permissions, \
                                   min(created_at) AS granted_at \
                            FROM permission_assignments \
                            WHERE tenant_id = $1::text AND scope = $2::text AND resource_id = $3::text \
                            GROUP BY principal_id) pa USING (principal_id) \
                 LEFT JOIN (SELECT principal_id, email FROM principal_emails \
                            WHERE tenant_id = $1::text) e USING (principal_id) \
                 WHERE ($4::text IS NULL OR principal_id > $4::text) \
                 ORDER BY principal_id LIMIT $5::bigint",
                &[&tenant_id, &scope, &resource_id, &after, &limit],
            )
            .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(MemberRow {
                principal_id: row.try_get("principal_id")?,
                email: row.try_get("email")?,
                role: row.try_get("role")?,
                permissions: row.try_get("permissions")?,
                granted_at: row.try_get("granted_at")?,
            });
        }
        Ok(out)
    }

    async fn workspace_set_member_role(
        &self,
        tenant_id: &str,
        params: SetMemberRoleParams,
    ) -> ServiceResult<MemberRoleResult> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        Self::require_resource(&tx, tenant_id, &params.scope, &params.resource_id).await?;
        Self::require_manager(
            &tx,
            tenant_id,
            &params.actor_id,
            &params.scope,
            &params.resource_id,
        )
        .await?;
        let known_row = tx
            .query_one(
                "SELECT (EXISTS (SELECT 1 FROM role_assignments WHERE tenant_id = $1::text AND principal_id = $2::text) \
                 OR EXISTS (SELECT 1 FROM permission_assignments WHERE tenant_id = $1::text AND principal_id = $2::text)) AS known",
                &[&tenant_id, &params.principal_id],
            )
            .await?;
        if !known_row.try_get::<_, bool>("known")? {
            return Err(member_not_found_error());
        }
        let current = Self::current_role(
            &tx,
            tenant_id,
            &params.principal_id,
            &params.scope,
            &params.resource_id,
        )
        .await?;
        if current != params.expected_role {
            return Err(membership_conflict_error());
        }
        if params.scope == "organization" {
            let owners = Self::owner_count(&tx, tenant_id).await?;
            check_owner_transition(owners, current.as_deref(), Some(&params.role))?;
        }
        tx.execute(
            "INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role) \
             VALUES ($1::text, $2::text, $3::text, $4::text, $5::text) \
             ON CONFLICT (tenant_id, principal_id, scope, resource_id) DO UPDATE SET role = EXCLUDED.role",
            &[
                &tenant_id,
                &params.principal_id,
                &params.scope,
                &params.resource_id,
                &params.role,
            ],
        )
        .await?;
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(MemberRoleResult {
            previous_role: current,
            role: params.role,
        })
    }

    async fn workspace_remove_member(
        &self,
        tenant_id: &str,
        params: RemoveMemberParams,
    ) -> ServiceResult<MemberRemoveResult> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        Self::require_resource(&tx, tenant_id, &params.scope, &params.resource_id).await?;
        Self::require_manager(
            &tx,
            tenant_id,
            &params.actor_id,
            &params.scope,
            &params.resource_id,
        )
        .await?;
        let current = Self::current_role(
            &tx,
            tenant_id,
            &params.principal_id,
            &params.scope,
            &params.resource_id,
        )
        .await?;
        let has_permissions_row = tx
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM permission_assignments \
                 WHERE tenant_id = $1::text AND principal_id = $2::text \
                   AND scope = $3::text AND resource_id = $4::text) AS has_permissions",
                &[
                    &tenant_id,
                    &params.principal_id,
                    &params.scope,
                    &params.resource_id,
                ],
            )
            .await?;
        if current.is_none() && !has_permissions_row.try_get::<_, bool>("has_permissions")? {
            return Err(member_not_found_error());
        }
        if current != params.expected_role {
            return Err(membership_conflict_error());
        }
        if params.scope == "organization" {
            let owners = Self::owner_count(&tx, tenant_id).await?;
            check_owner_transition(owners, current.as_deref(), None)?;
            tx.execute(
                "DELETE FROM role_assignments WHERE tenant_id = $1::text AND principal_id = $2::text",
                &[&tenant_id, &params.principal_id],
            )
            .await?;
            tx.execute(
                "DELETE FROM permission_assignments WHERE tenant_id = $1::text AND principal_id = $2::text",
                &[&tenant_id, &params.principal_id],
            )
            .await?;
            tx.execute(
                "DELETE FROM data_role_members WHERE tenant_id = $1::text AND principal_id = $2::text",
                &[&tenant_id, &params.principal_id],
            )
            .await?;
            tx.execute(
                "UPDATE workspace_invitations SET revoked_by = $3::text, revoked_at = $4::timestamptz \
                 WHERE tenant_id = $1::text AND created_by = $2::text \
                   AND accepted_at IS NULL AND revoked_at IS NULL",
                &[&tenant_id, &params.principal_id, &params.actor_id, &params.now],
            )
            .await?;
        } else {
            tx.execute(
                "DELETE FROM role_assignments WHERE tenant_id = $1::text AND principal_id = $2::text \
                 AND ((scope = 'project' AND resource_id = $3::text) \
                      OR (scope = 'version' AND resource_id IN ( \
                          SELECT id FROM versions WHERE tenant_id = $1::text AND project_id = $3::text)))",
                &[&tenant_id, &params.principal_id, &params.resource_id],
            )
            .await?;
            tx.execute(
                "DELETE FROM permission_assignments WHERE tenant_id = $1::text AND principal_id = $2::text \
                 AND ((scope = 'project' AND resource_id = $3::text) \
                      OR (scope = 'version' AND resource_id IN ( \
                          SELECT id FROM versions WHERE tenant_id = $1::text AND project_id = $3::text)))",
                &[&tenant_id, &params.principal_id, &params.resource_id],
            )
            .await?;
            tx.execute(
                "DELETE FROM data_role_members WHERE tenant_id = $1::text AND principal_id = $2::text \
                 AND project_id = $3::text",
                &[&tenant_id, &params.principal_id, &params.resource_id],
            )
            .await?;
            tx.execute(
                "UPDATE workspace_invitations SET revoked_by = $4::text, revoked_at = $5::timestamptz \
                 WHERE tenant_id = $1::text AND created_by = $2::text AND scope = 'project' \
                   AND resource_id = $3::text AND accepted_at IS NULL AND revoked_at IS NULL",
                &[
                    &tenant_id,
                    &params.principal_id,
                    &params.resource_id,
                    &params.actor_id,
                    &params.now,
                ],
            )
            .await?;
        }
        tx.execute(
            "DELETE FROM principal_emails WHERE tenant_id = $1::text AND principal_id = $2::text \
             AND NOT EXISTS (SELECT 1 FROM role_assignments \
                             WHERE tenant_id = $1::text AND principal_id = $2::text) \
             AND NOT EXISTS (SELECT 1 FROM permission_assignments \
                             WHERE tenant_id = $1::text AND principal_id = $2::text)",
            &[&tenant_id, &params.principal_id],
        )
        .await?;
        let retains_row = tx
            .query_one(
                "SELECT (EXISTS (SELECT 1 FROM role_assignments \
                                 WHERE tenant_id = $1::text AND principal_id = $2::text \
                                   AND scope = 'organization' AND resource_id = $1::text) \
                         OR EXISTS (SELECT 1 FROM permission_assignments \
                                    WHERE tenant_id = $1::text AND principal_id = $2::text \
                                      AND permission = 'read' \
                                      AND scope = 'organization' AND resource_id = $1::text)) AS retains",
                &[&tenant_id, &params.principal_id],
            )
            .await?;
        let retains = retains_row.try_get::<_, bool>("retains")?;
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(MemberRemoveResult {
            previous_role: current,
            retains_workspace_access: retains,
        })
    }

    async fn workspace_create_invitation(
        &self,
        tenant_id: &str,
        invitation: NewInvitation,
        max_pending: i64,
        now: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        Self::require_resource(&tx, tenant_id, &invitation.scope, &invitation.resource_id).await?;
        Self::require_manager(
            &tx,
            tenant_id,
            &invitation.created_by,
            &invitation.scope,
            &invitation.resource_id,
        )
        .await?;
        let pending_row = tx
            .query_one(
                "SELECT count(*) AS pending FROM workspace_invitations \
                 WHERE tenant_id = $1::text AND accepted_at IS NULL \
                   AND revoked_at IS NULL AND expires_at > $2::timestamptz",
                &[&tenant_id, &now],
            )
            .await?;
        if pending_row.try_get::<_, i64>("pending")? >= max_pending {
            return Err(invitation_limit_error());
        }
        tx.execute(
            "INSERT INTO workspace_invitations(tenant_id, id, scope, resource_id, role, token_sha256, \
             invitee_principal_id, label, created_by, created_at, expires_at) \
             VALUES ($1::text, $2::text, $3::text, $4::text, $5::text, $6::text, $7::text, \
             $8::text, $9::text, $10::timestamptz, $11::timestamptz)",
            &[
                &tenant_id,
                &invitation.id,
                &invitation.scope,
                &invitation.resource_id,
                &invitation.role,
                &invitation.token_sha256,
                &invitation.invitee_principal_id,
                &invitation.label,
                &invitation.created_by,
                &invitation.created_at,
                &invitation.expires_at,
            ],
        )
        .await?;
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn workspace_list_invitations(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> ServiceResult<Vec<InvitationView>> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::require_resource(&tx, tenant_id, scope, resource_id).await?;
        let rows = tx
            .query(
                "SELECT id, scope, resource_id, role, label, invitee_principal_id, created_by, \
                 created_at, expires_at \
                 FROM workspace_invitations \
                 WHERE tenant_id = $1::text AND scope = $2::text AND resource_id = $3::text \
                   AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > $4::timestamptz \
                 ORDER BY created_at DESC, id DESC LIMIT $5::bigint",
                &[&tenant_id, &scope, &resource_id, &now, &limit],
            )
            .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let scope_text: String = row.try_get("scope")?;
            let parsed_scope = MembershipScope::parse(&scope_text)
                .ok_or_else(|| ServiceError::internal("invalid stored invitation scope"))?;
            out.push(InvitationView {
                id: row.try_get("id")?,
                scope: parsed_scope,
                resource_id: row.try_get("resource_id")?,
                role: row.try_get("role")?,
                label: row.try_get("label")?,
                invitee_principal_id: row.try_get("invitee_principal_id")?,
                created_by: row.try_get("created_by")?,
                created_at: row.try_get("created_at")?,
                expires_at: row.try_get("expires_at")?,
            });
        }
        Ok(out)
    }

    async fn workspace_revoke_invitation(
        &self,
        tenant_id: &str,
        scope: &str,
        resource_id: &str,
        invitation_id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        Self::require_manager(&tx, tenant_id, actor_id, scope, resource_id).await?;
        let row = tx
            .query_opt(
                "UPDATE workspace_invitations SET revoked_by = $1::text, revoked_at = $2::timestamptz \
                 WHERE tenant_id = $3::text AND id = $4::text AND scope = $5::text \
                   AND resource_id = $6::text AND accepted_at IS NULL AND revoked_at IS NULL \
                 RETURNING id",
                &[
                    &actor_id,
                    &now,
                    &tenant_id,
                    &invitation_id,
                    &scope,
                    &resource_id,
                ],
            )
            .await?;
        if row.is_none() {
            return Err(invitation_invalid_error());
        }
        dataviz_service_core::write_receipt::record_write(&tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn workspace_accept_invitation(
        &self,
        tenant_id: &str,
        token_sha256: &str,
        principal_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<AcceptedInvitationRow> {
        let tx = self.db.transaction(tenant_id).await?;
        Self::lock(&tx, tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT id, scope, resource_id, role, invitee_principal_id, expires_at, \
                 accepted_at, revoked_at \
                 FROM workspace_invitations \
                 WHERE tenant_id = $1::text AND token_sha256 = $2::text FOR UPDATE",
                &[&tenant_id, &token_sha256],
            )
            .await?;
        let Some(item) = row else {
            return Err(invitation_invalid_error());
        };
        let invitation_id: String = item.try_get("id")?;
        let scope: String = item.try_get("scope")?;
        let resource_id: String = item.try_get("resource_id")?;
        let invited_role: String = item.try_get("role")?;
        let invitee: Option<String> = item.try_get("invitee_principal_id")?;
        let expires_at: DateTime<Utc> = item.try_get("expires_at")?;
        let accepted_at: Option<DateTime<Utc>> = item.try_get("accepted_at")?;
        let revoked_at: Option<DateTime<Utc>> = item.try_get("revoked_at")?;

        if invitee.as_deref().is_some_and(|id| id != principal_id) {
            return Err(invitation_invalid_error());
        }
        if accepted_at.is_some() || revoked_at.is_some() {
            return Err(invitation_used_error());
        }
        let now = now.max(
            tx.query_one("SELECT clock_timestamp()", &[])
                .await?
                .try_get(0)?,
        );
        if expires_at <= now {
            return Err(invitation_expired_error());
        }
        Self::require_resource(&tx, tenant_id, &scope, &resource_id).await?;
        let current =
            Self::current_role(&tx, tenant_id, principal_id, &scope, &resource_id).await?;
        let mut role = invited_role;
        if let Some(existing) = current.as_deref() {
            let existing_rank = Role::parse(existing).map(Role::rank).unwrap_or(0);
            let invited_rank = Role::parse(&role).map(Role::rank).unwrap_or(0);
            if existing_rank >= invited_rank {
                role = existing.to_owned();
            } else {
                tx.execute(
                    "INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role) \
                     VALUES ($1::text, $2::text, $3::text, $4::text, $5::text) \
                     ON CONFLICT (tenant_id, principal_id, scope, resource_id) \
                     DO UPDATE SET role = EXCLUDED.role",
                    &[&tenant_id, &principal_id, &scope, &resource_id, &role],
                )
                .await?;
            }
        } else {
            tx.execute(
                "INSERT INTO role_assignments(tenant_id, principal_id, scope, resource_id, role) \
                 VALUES ($1::text, $2::text, $3::text, $4::text, $5::text) \
                 ON CONFLICT (tenant_id, principal_id, scope, resource_id) \
                 DO UPDATE SET role = EXCLUDED.role",
                &[&tenant_id, &principal_id, &scope, &resource_id, &role],
            )
            .await?;
        }
        tx.execute(
            "UPDATE workspace_invitations SET accepted_by = $1::text, accepted_at = $2::timestamptz \
             WHERE tenant_id = $3::text AND id = $4::text",
            &[&principal_id, &now, &tenant_id, &invitation_id],
        )
        .await?;
        tx.commit().await?;
        Ok(AcceptedInvitationRow {
            scope,
            resource_id,
            role,
        })
    }
}
