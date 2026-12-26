use std::collections::BTreeSet;
use std::sync::LazyLock;

use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row};

use crate::canonical::advisory_key;
use crate::errors::{access_denied, quota_exceeded};
use crate::store::PostgresStore;

pub const APPLY_AUTHORING_PERMISSION: &str = "apply_authoring";

const ROLES: [&str; 3] = ["viewer", "editor", "owner"];
const VIEWER: [Permission; 2] = [Permission::Read, Permission::Consume];
const EDITOR: [Permission; 5] = [
    Permission::Read,
    Permission::Write,
    Permission::Consume,
    Permission::Author,
    Permission::RequestPublish,
];

const COVERING_PROJECT: &str = "tenant_id=$1 AND principal_id=$2
            AND ((scope='organization' AND resource_id=$3)
                 OR ($4::text='project' AND scope='project' AND resource_id=$5))";
const COVERING_VERSION: &str = "tenant_id=v.tenant_id AND principal_id=$3 AND (
            (scope='organization' AND resource_id=v.tenant_id) OR
            (scope='project' AND resource_id=v.project_id) OR
            (scope='version' AND resource_id=v.id))";

const COVERING_EXACT_VERSION: &str =
    "tenant_id=v.tenant_id AND principal_id=$3 AND scope='version' AND resource_id=v.id";
const DRAFT_PERMISSIONS: [Permission; 5] = [
    Permission::Write,
    Permission::Author,
    Permission::RequestPublish,
    Permission::Publish,
    Permission::Revert,
];

pub type Grants = (BTreeSet<String>, BTreeSet<String>);

fn role_permissions(role: &str) -> Option<&'static [Permission]> {
    match role {
        "viewer" => Some(&VIEWER),
        "editor" => Some(&EDITOR),
        "owner" => Some(&Permission::ALL),
        _ => None,
    }
}

fn roles_granting(permitted: &[&str]) -> Vec<&'static str> {
    ROLES
        .into_iter()
        .filter(|role| {
            role_permissions(role).is_some_and(|granted| {
                granted
                    .iter()
                    .any(|permission| permitted.contains(&permission.as_str()))
            })
        })
        .collect()
}

fn principal_share(tenant_limit: i64) -> i64 {
    tenant_limit - tenant_limit / 4
}

pub(crate) struct ProjectAccess<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub project_id: &'a str,
    pub organization_id: &'a str,
}

impl<'a> ProjectAccess<'a> {
    pub fn new(tenant_id: &'a str, actor_id: &'a str, project_id: &'a str) -> Self {
        Self {
            tenant_id,
            actor_id,
            project_id,
            organization_id: tenant_id,
        }
    }

    fn params<'b>(
        &'b self,
        roles: &'b Vec<&'static str>,
        permitted: &'b Vec<String>,
    ) -> [&'b (dyn ToSql + Sync); 7] {
        [
            &self.tenant_id,
            &self.actor_id,
            &self.organization_id,
            &"project",
            &self.project_id,
            roles,
            permitted,
        ]
    }

    pub async fn require(
        &self,
        client: &Client,
        permission: &str,
        alternatives: &[Permission],
    ) -> ServiceResult<()> {
        let mut permitted: Vec<&str> = std::iter::once(permission)
            .chain(alternatives.iter().map(|alternative| alternative.as_str()))
            .collect();
        permitted.sort_unstable();
        permitted.dedup();
        let roles = roles_granting(&permitted);
        let permitted: Vec<String> = permitted.into_iter().map(str::to_owned).collect();
        let allowed: bool = client
            .query_one(
                PROJECT_ACCESS_SQL.as_str(),
                &self.params(&roles, &permitted),
            )
            .await?
            .try_get(0)?;
        if allowed {
            Ok(())
        } else {
            Err(access_denied(format!(
                "Access denied: workspace operation requires {permission}."
            )))
        }
    }
}

pub(crate) async fn workspace_lock(client: &Client, tenant_id: &str) -> ServiceResult<()> {
    let key = advisory_key(&format!("dataviz:workspace-membership:{tenant_id}"));
    client
        .execute("SELECT pg_advisory_xact_lock($1::bigint)", &[&key])
        .await?;
    Ok(())
}

static PROJECT_ACCESS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT (EXISTS (SELECT 1 FROM role_assignments WHERE role=ANY($6::text[]) AND {COVERING_PROJECT})
             OR EXISTS (SELECT 1 FROM permission_assignments WHERE permission=ANY($7::text[]) AND {COVERING_PROJECT})) AS allowed"
    )
});

pub(crate) static VERSION_ACCESS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT 1 FROM versions v JOIN tenants t ON t.id=v.tenant_id
                    WHERE v.tenant_id=$1 AND v.id=$2 AND t.status='active'
                      AND (EXISTS (SELECT 1 FROM role_assignments WHERE {COVERING_VERSION} AND role=ANY($4::text[]))
                        OR EXISTS (SELECT 1 FROM permission_assignments WHERE {COVERING_VERSION} AND permission=$5))
                      AND (EXISTS (SELECT 1 FROM publication_records r WHERE r.tenant_id=v.tenant_id
                                   AND r.project_id=v.project_id AND r.target_version=v.version_number)
                        OR EXISTS (SELECT 1 FROM role_assignments WHERE {COVERING_EXACT_VERSION} AND role=ANY($4::text[]))
                        OR EXISTS (SELECT 1 FROM permission_assignments WHERE {COVERING_EXACT_VERSION} AND permission=$5)
                        OR EXISTS (SELECT 1 FROM role_assignments WHERE {COVERING_VERSION} AND role=ANY($6::text[]))
                        OR EXISTS (SELECT 1 FROM permission_assignments WHERE {COVERING_VERSION} AND permission=ANY($7::text[])))"
    )
});

static VERSION_STATE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT v.xmin::text || ':' || v.ctid::text AS runtime_revision,
                EXISTS ({}) AS readable
         FROM versions v WHERE v.tenant_id=$1 AND v.id=$2",
        VERSION_ACCESS_SQL.as_str()
    )
});

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionState {
    pub revision: Option<String>,
    pub readable: bool,
}

pub(crate) struct VersionAccess<'a> {
    tenant_id: &'a str,
    principal_id: &'a str,
    version_id: &'a str,
    read: &'static str,
    roles: Vec<&'static str>,
    draft_roles: Vec<&'static str>,
    draft_permissions: Vec<&'static str>,
}

impl<'a> VersionAccess<'a> {
    pub(crate) fn new(tenant_id: &'a str, principal_id: &'a str, version_id: &'a str) -> Self {
        let read = Permission::Read.as_str();
        let draft_permissions = DRAFT_PERMISSIONS.map(Permission::as_str).to_vec();
        Self {
            tenant_id,
            principal_id,
            version_id,
            read,
            roles: roles_granting(&[read]),
            draft_roles: roles_granting(&draft_permissions),
            draft_permissions,
        }
    }

    pub(crate) fn params(&self) -> [&(dyn ToSql + Sync); 7] {
        [
            &self.tenant_id,
            &self.version_id,
            &self.principal_id,
            &self.roles,
            &self.read,
            &self.draft_roles,
            &self.draft_permissions,
        ]
    }
}

fn grants(rows: Vec<Row>) -> ServiceResult<Grants> {
    let (mut roles, mut permissions) = Grants::default();
    for row in rows {
        let target = if row.try_get(0)? {
            &mut roles
        } else {
            &mut permissions
        };
        target.insert(row.try_get(1)?);
    }
    Ok((roles, permissions))
}

impl PostgresStore {
    pub async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<Grants> {
        let rows = self
            .database
            .tenant_rows(
 tenant_id,
                "WITH covering(scope, resource_id) AS (
                     VALUES ('organization', $3::text), ('project', $4::text), ('version', $5::text))
                 SELECT true, role FROM role_assignments JOIN covering USING (scope, resource_id)
                   WHERE tenant_id=$1 AND principal_id=$2
                 UNION ALL
                 SELECT false, permission FROM permission_assignments
                   JOIN covering USING (scope, resource_id)
                   WHERE tenant_id=$1 AND principal_id=$2",
                &[
                    &tenant_id,
                    &principal_id,
                    &organization_id,
                    &project_id,
                    &version_id,
                ],
            )
            .await?;
        grants(rows)
    }

    pub async fn principal_identity_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Grants> {
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                "SELECT true, role FROM role_assignments WHERE tenant_id=$1 AND principal_id=$2
                 UNION ALL
                 SELECT false, permission FROM permission_assignments
                   WHERE tenant_id=$1 AND principal_id=$2",
                &[&tenant_id, &principal_id],
            )
            .await?;
        grants(rows)
    }

    pub async fn can_run_version_jobs(
        &self,
        tenant_id: &str,
        principal_id: &str,
        project_id: &str,
        version_id: &str,
    ) -> ServiceResult<bool> {
        let version = match self.get_version(tenant_id, version_id).await {
            Ok(version) => version,
            Err(error) if error.code == "RESOURCE_NOT_FOUND" => return Ok(false),
            Err(error) => return Err(error),
        };
        if version.project_id != project_id {
            return Ok(false);
        }
        let (roles, permissions) = self
            .authorization_grants(
                tenant_id,
                principal_id,
                tenant_id,
                Some(&version.project_id),
                Some(version_id),
            )
            .await?;
        if permissions.contains(Permission::Write.as_str()) {
            return Ok(true);
        }
        let mut allowed = false;
        for role in &roles {
            let granted = role_permissions(role)
                .ok_or_else(|| ServiceError::internal("unknown stored role"))?;
            allowed |= granted.contains(&Permission::Write);
        }
        Ok(allowed)
    }

    pub async fn can_read_version(
        &self,
        tenant_id: &str,
        principal_id: &str,
        version_id: &str,
    ) -> ServiceResult<bool> {
        let access = VersionAccess::new(tenant_id, principal_id, version_id);
        let row = self
            .database
            .tenant_row(tenant_id, &VERSION_ACCESS_SQL, &access.params())
            .await?;
        Ok(row.is_some())
    }

    pub async fn version_state(
        &self,
        tenant_id: &str,
        principal_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionState> {
        let access = VersionAccess::new(tenant_id, principal_id, version_id);
        let row = self
            .database
            .tenant_row(tenant_id, &VERSION_STATE_SQL, &access.params())
            .await?;
        let Some(row) = row else {
            return Ok(VersionState::default());
        };
        Ok(VersionState {
            revision: Some(row.try_get("runtime_revision")?),
            readable: row.try_get("readable")?,
        })
    }

    pub async fn can_read_drafts(
        &self,
        tenant_id: &str,
        principal_id: &str,
        project_id: &str,
    ) -> ServiceResult<bool> {
        let permitted = DRAFT_PERMISSIONS.map(Permission::as_str);
        let roles = roles_granting(&permitted);
        let permitted = permitted.map(str::to_owned).to_vec();
        let row = self
            .database
            .tenant_row(
                tenant_id,
                &PROJECT_ACCESS_SQL,
                &ProjectAccess::new(tenant_id, principal_id, project_id).params(&roles, &permitted),
            )
            .await?;
        match row {
            Some(row) => Ok(row.try_get(0)?),
            None => Ok(false),
        }
    }

    async fn change_assignment(
        &self,
        tenant_id: &str,
        statement: &str,
        parameters: &[&(dyn ToSql + Sync)],
    ) -> ServiceResult<()> {
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        transaction.execute(statement, parameters).await?;
        transaction.commit().await
    }

    pub async fn upsert_role_assignment(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
        role: &str,
    ) -> ServiceResult<()> {
        self.change_assignment(
            tenant_id,
            "INSERT INTO role_assignments(tenant_id,principal_id,scope,resource_id,role)
                   VALUES ($1,$2,$3,$4,$5)
                   ON CONFLICT (tenant_id,principal_id,scope,resource_id)
                   DO UPDATE SET role=EXCLUDED.role",
            &[&tenant_id, &principal_id, &scope, &resource_id, &role],
        )
        .await
    }

    pub async fn delete_role_assignment(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
    ) -> ServiceResult<()> {
        self.change_assignment(
            tenant_id,
            "DELETE FROM role_assignments
                   WHERE tenant_id=$1 AND principal_id=$2 AND scope=$3 AND resource_id=$4",
            &[&tenant_id, &principal_id, &scope, &resource_id],
        )
        .await
    }

    pub async fn upsert_permission_assignment(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
        permission: &str,
    ) -> ServiceResult<()> {
        self.change_assignment(
            tenant_id,
            "INSERT INTO permission_assignments(
                       tenant_id,principal_id,scope,resource_id,permission)
                   VALUES ($1,$2,$3,$4,$5)
                   ON CONFLICT DO NOTHING",
            &[&tenant_id, &principal_id, &scope, &resource_id, &permission],
        )
        .await
    }

    pub async fn delete_permission_assignment(
        &self,
        tenant_id: &str,
        principal_id: &str,
        scope: &str,
        resource_id: &str,
        permission: &str,
    ) -> ServiceResult<()> {
        self.change_assignment(
            tenant_id,
            "DELETE FROM permission_assignments
                   WHERE tenant_id=$1 AND principal_id=$2 AND scope=$3
                     AND resource_id=$4 AND permission=$5",
            &[&tenant_id, &principal_id, &scope, &resource_id, &permission],
        )
        .await
    }

    pub async fn consume_api_request(
        &self,
        tenant_id: &str,
        principal_id: &str,
        units: i64,
    ) -> ServiceResult<()> {
        if units < 1 {
            return Err(ServiceError::bad_request(
                "API request units must be a positive integer",
            ));
        }
        let transaction = self.transaction(tenant_id).await?;
        let quota = transaction
            .query_opt(
                "SELECT COALESCE(q.requests_per_minute, 120)::bigint AS minute_limit,
                          COALESCE(q.requests_per_day, 10000)::bigint AS day_limit,
                          q.principal_requests_per_minute::bigint AS principal_minute_limit,
                          q.principal_requests_per_day::bigint AS principal_day_limit, t.status
                   FROM tenants t LEFT JOIN api_quotas q ON q.tenant_id = t.id
                   WHERE t.id = $1 FOR SHARE OF t",
                &[&tenant_id],
            )
            .await?
            .ok_or_else(|| ServiceError::not_found("Tenant", tenant_id))?;
        if quota.try_get::<_, &str>("status")? != "active" {
            return Err(access_denied("Access denied. Tenant is suspended."));
        }
        let minute_limit: i64 = quota.try_get("minute_limit")?;
        let day_limit: i64 = quota.try_get("day_limit")?;
        let own_minute_limit = quota
            .try_get::<_, Option<i64>>("principal_minute_limit")?
            .unwrap_or_else(|| principal_share(minute_limit));
        let own_day_limit = quota
            .try_get::<_, Option<i64>>("principal_day_limit")?
            .unwrap_or_else(|| principal_share(day_limit));
        let count = async |kind: &str, limit: i64| {
            transaction
                .query_opt(
                    "INSERT INTO api_usage(tenant_id,bucket_kind,bucket_start,request_count)
                       VALUES ($1,$2,date_trunc($3::text,now()),$4::bigint)
                       ON CONFLICT (tenant_id,bucket_kind,bucket_start)
                       DO UPDATE SET request_count=api_usage.request_count+EXCLUDED.request_count
                       WHERE $5::bigint = 0 OR api_usage.request_count + EXCLUDED.request_count <= $5::bigint
                       RETURNING request_count",
                    &[&tenant_id, &kind, &kind, &units, &limit],
                )
                .await
        };
        let count_own = async |kind: &str, limit: i64| {
            transaction
                .query_opt(
                    "INSERT INTO api_principal_usage(
                           tenant_id,principal_id,bucket_kind,bucket_start,request_count)
                       VALUES ($1,$2,$3,date_trunc($4::text,now()),$5::bigint)
                       ON CONFLICT (tenant_id,principal_id,bucket_kind,bucket_start)
                       DO UPDATE SET
                           request_count=api_principal_usage.request_count+EXCLUDED.request_count
                       WHERE $6::bigint = 0
                          OR api_principal_usage.request_count + EXCLUDED.request_count
                             <= $6::bigint
                       RETURNING request_count",
                    &[&tenant_id, &principal_id, &kind, &kind, &units, &limit],
                )
                .await
        };
        let fits = |limit: i64| limit == 0 || units <= limit;
        let limits = [
            ("minute", minute_limit),
            ("day", day_limit),
            ("minute", own_minute_limit),
            ("day", own_day_limit),
        ];
        let too_large = limits.iter().position(|(_, limit)| !fits(*limit));
        let exceeded = match too_large {
            Some(position) => Some(position),
            None => {
                let (own_minute, own_day, minute, day) = tokio::try_join!(
                    biased;
                    count_own("minute", own_minute_limit),
                    count_own("day", own_day_limit),
                    count("minute", minute_limit),
                    count("day", day_limit),
                )?;
                [minute, day, own_minute, own_day]
                    .iter()
                    .position(Option::is_none)
            }
        };
        match exceeded {
            None => transaction.commit().await,
            Some(position) => {
                transaction.rollback().await?;
                let (kind, _) = limits[position];
                Err(quota_exceeded(if position < 2 {
                    format!("The {kind} request quota was exceeded.")
                } else {
                    format!("The {kind} request quota for one user was exceeded.")
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_grant_only_their_declared_permissions() {
        assert_eq!(roles_granting(&["read"]), ["viewer", "editor", "owner"]);
        assert_eq!(roles_granting(&["author"]), ["editor", "owner"]);
        for owner_only in ["publish", "revert", "manage_rls", "manage"] {
            assert_eq!(roles_granting(&[owner_only]), ["owner"]);
        }
        assert!(roles_granting(&[APPLY_AUTHORING_PERMISSION]).is_empty());
    }

    #[test]
    fn one_user_never_gets_the_whole_quota_and_no_limit_stays_no_limit() {
        for (tenant, principal) in [(120, 90), (10_000, 7_500), (5, 4), (1, 1), (0, 0)] {
            assert_eq!(principal_share(tenant), principal);
        }
    }
}
