use std::collections::{BTreeMap, BTreeSet};

use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::Value;

use crate::grants::{ProjectAccess, workspace_lock};
use crate::store::PostgresStore;

pub const DATA_ROLE_PREFIX: &str = "data_role:";
const ASSIGNED_ROLE_PREFIX: &str = "data_role_assigned:";
const MAX_ROLE_MEMBERS: i64 = 1_000;

pub(crate) fn uses_data_roles(policy: &Value) -> bool {
    fn mentions(expression: &Value) -> bool {
        expression["kind"] == "principal"
            && expression["name"].as_str().is_some_and(|name| {
                name.starts_with(DATA_ROLE_PREFIX) || name.starts_with(ASSIGNED_ROLE_PREFIX)
            })
            || expression["children"]
                .as_array()
                .is_some_and(|children| children.iter().any(mentions))
    }
    mentions(&policy["expression"])
}

fn valid_name(value: &str) -> bool {
    (1..=200).contains(&value.chars().count())
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

impl PostgresStore {
    pub async fn data_roles(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<BTreeSet<String>> {
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                "SELECT role_name, bool_or(principal_id=$3) FROM data_role_members
                   WHERE tenant_id=$1 AND project_id=$2 GROUP BY role_name",
                &[&tenant_id, &project_id, &principal_id],
            )
            .await?;
        let mut roles = BTreeSet::new();
        for row in rows {
            let name: &str = row.try_get(0)?;
            roles.insert(format!("{ASSIGNED_ROLE_PREFIX}{name}"));
            if row.try_get(1)? {
                roles.insert(format!("{DATA_ROLE_PREFIX}{name}"));
            }
        }
        Ok(roles)
    }

    pub async fn data_role_members(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
    ) -> ServiceResult<BTreeMap<String, Vec<String>>> {
        let transaction = self.transaction(tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageRls.as_str(), &[])
            .await?;
        let declared = transaction
            .query(
                "SELECT DISTINCT substr(name #>> '{}', length($3::text) + 1)
                   FROM ((SELECT semantic_model FROM versions
                         WHERE tenant_id=$1 AND project_id=$2
                         ORDER BY version_number DESC LIMIT 20)
                         UNION ALL
                         SELECT v.semantic_model FROM versions v JOIN projects p
                           ON p.tenant_id=v.tenant_id AND p.id=v.project_id AND p.published_version=v.version_number
                         WHERE v.tenant_id=$1 AND v.project_id=$2) recent,
                        jsonb_path_query(
                            semantic_model -> 'rls_intents',
                            'strict $.**.name ? (@ starts with \"data_role:\")',
                            '{}', true
                        ) AS name",
                &[&tenant_id, &project_id, &DATA_ROLE_PREFIX],
            )
            .await?;
        let rows = transaction
            .query(
                "SELECT role_name,principal_id FROM data_role_members
                   WHERE tenant_id=$1 AND project_id=$2 ORDER BY role_name,principal_id",
                &[&tenant_id, &project_id],
            )
            .await?;
        transaction.commit().await?;
        let mut members: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in declared {
            members.entry(row.try_get(0)?).or_default();
        }
        for row in rows {
            members
                .entry(row.try_get(0)?)
                .or_default()
                .push(row.try_get(1)?);
        }
        Ok(members)
    }

    pub async fn change_data_role_members(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
        role_name: &str,
        add: &BTreeSet<String>,
        remove: &BTreeSet<String>,
    ) -> ServiceResult<()> {
        self.change_data_role_members_if_current(
            tenant_id,
            actor_id,
            project_id,
            role_name,
            (add, remove),
            None,
        )
        .await
    }

    pub async fn change_data_role_members_if_current(
        &self,
        tenant_id: &str,
        actor_id: &str,
        project_id: &str,
        role_name: &str,
        (add, remove): (&BTreeSet<String>, &BTreeSet<String>),
        expected_members: Option<&BTreeSet<String>>,
    ) -> ServiceResult<()> {
        if !valid_name(role_name)
            || expected_members.is_some_and(|members| members.len() > MAX_ROLE_MEMBERS as usize)
            || add
                .iter()
                .chain(remove)
                .chain(expected_members.into_iter().flatten())
                .any(|member| !valid_name(member))
        {
            return Err(ServiceError::bad_request("Invalid role members."));
        }
        let list = |members: &BTreeSet<String>| members.iter().cloned().collect::<Vec<String>>();
        let transaction = self.transaction(tenant_id).await?;
        workspace_lock(&transaction, tenant_id).await?;
        ProjectAccess::new(tenant_id, actor_id, project_id)
            .require(&transaction, Permission::ManageRls.as_str(), &[])
            .await?;
        if let Some(expected) = expected_members {
            let current = transaction.query(
                "SELECT principal_id FROM data_role_members WHERE tenant_id=$1 AND project_id=$2 AND role_name=$3",
                &[&tenant_id, &project_id, &role_name],
            ).await?.into_iter().map(|row| row.try_get(0)).collect::<Result<BTreeSet<String>, _>>()?;
            if &current != expected {
                return Err(ServiceError::new(
                    "Role members changed.",
                    409,
                    "DATA_ROLE_STALE",
                ));
            }
        }
        transaction
            .execute(
                "DELETE FROM data_role_members
                   WHERE tenant_id=$1 AND project_id=$2 AND role_name=$3
                     AND principal_id=ANY($4::text[])",
                &[&tenant_id, &project_id, &role_name, &list(remove)],
            )
            .await?;
        transaction
            .execute(
                "INSERT INTO data_role_members(tenant_id,project_id,role_name,principal_id,created_by)
                   SELECT $1,$2,$3,principal,$5 FROM unnest($4::text[]) AS principal
                   ON CONFLICT DO NOTHING",
                &[&tenant_id, &project_id, &role_name, &list(add), &actor_id],
            )
            .await?;
        let members: i64 = transaction
            .query_one(
                "SELECT count(*) FROM data_role_members
                   WHERE tenant_id=$1 AND project_id=$2 AND role_name=$3",
                &[&tenant_id, &project_id, &role_name],
            )
            .await?
            .try_get(0)?;
        if members > MAX_ROLE_MEMBERS {
            return Err(ServiceError::bad_request("Too many role members."));
        }
        dataviz_service_core::write_receipt::record_write(&transaction).await?;
        transaction.commit().await
    }
}
