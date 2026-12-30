use dataviz_pycompat::strip;
use dataviz_semantic_authoring::interaction::withhold_saved_filters;
use dataviz_service_core::{Permission, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::McpSession;
use crate::adapter::{blocking, domain, invalid, number, string};
use crate::safety::{assert_output_safe, largest_fit, sdk_result_fits};

fn identifier(value: &str) -> ServiceResult<&str> {
    let clean = strip(value);
    if clean.is_empty() || clean.contains('\0') {
        return Err(invalid());
    }
    Ok(clean)
}

fn resize(page: &Value, tenant: &str, count: usize) -> ServiceResult<Value> {
    let all = page["versions"].as_array().ok_or_else(invalid)?;
    let rows = all.get(..count).ok_or_else(invalid)?;
    let more = page["has_more"] == true || count < all.len();
    let cursor = if more && let Some(last) = rows.last() {
        domain(
            "authoring_encode_cursor",
            json!({
                "tenant_id": tenant,
                "project_id": page["project_id"],
                "anchor_id": page["anchor"]["id"],
                "anchor_number": page["anchor"]["version_number"],
                "before_number": last["version_number"]
            }),
        )?
    } else {
        Value::Null
    };
    let mut result = page.clone();
    result["versions"] = Value::Array(rows.to_vec());
    result["has_more"] = json!(more);
    result["next_cursor"] = cursor;
    Ok(result)
}

impl McpSession {
    pub async fn authorize_read_delivery(
        &self,
        project: &str,
        version: Option<&str>,
    ) -> ServiceResult<()> {
        self.active()
            .await
            .map_err(|_| ServiceError::access_denied())?;
        self.principal
            .authorize(&[Scope::Read], &self.principal.tenant_id)?;
        let mut resource = self.resource(identifier(project)?)?;
        resource.version_id = version.map(identifier).transpose()?.map(str::to_owned);
        self.services
            .authorization
            .authorize(&self.principal, Permission::Read, &resource)
            .await?;
        self.active()
            .await
            .map_err(|_| ServiceError::access_denied())
    }

    pub(crate) async fn list_versions(&self, project: &str) -> ServiceResult<Value> {
        let resource = self.authorize(project, Permission::Read, true).await?;
        let state = self
            .services
            .store
            .get_authoring_history_summaries(
                &resource.tenant_id,
                &self.principal.id,
                &resource.project_id,
            )
            .await?;
        let versions: Vec<_> = state["history"].as_array().ok_or_else(invalid)?.iter().filter(|row| row.is_object()).map(|row| json!({
            "id":row["id"],"version_number":row["version_number"],"checksum":row["checksum"],"parent_version_id":row["parent_version_id"],
            "created_by":row["created_by"],"message":row["message"],"created_at":row["created_at"]
        })).collect();
        let result = json!({"project_id":resource.project_id,"published_version":state["published_version"],"versions":versions});
        self.authorize_read_delivery(&resource.project_id, None)
            .await?;
        Ok(result)
    }

    pub(crate) async fn list_versions_page(
        &self,
        project: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        let project = identifier(project)?;
        let limit = number(args, "limit", 50, 1, 100)?;
        let tenant = &self.principal.tenant_id;
        let selector = if args["cursor"].is_null() {
            Value::Null
        } else {
            let token = string(&args["cursor"])?;
            if token.len() > 4096 {
                return Err(invalid());
            }
            domain(
                "authoring_decode_cursor",
                json!({"tenant_id":tenant,"project_id":project,"value":token}),
            )?
        };
        self.authorize_read_delivery(project, None).await?;
        let store = &self.services.store;
        store
            .consume_api_request(tenant, &self.principal.id)
            .await?;
        let context = store
            .get_authoring_history_context(
                tenant,
                project,
                selector["anchor_id"].as_str(),
                selector["anchor_number"].as_i64(),
            )
            .await?;
        let anchor = context.get("anchor").ok_or_else(invalid)?;
        let mut rows = if anchor.is_null() {
            vec![]
        } else {
            store
                .list_authoring_version_metadata(
                    tenant,
                    project,
                    anchor["version_number"].as_i64().ok_or_else(invalid)?,
                    selector["before_number"].as_i64(),
                    limit,
                )
                .await?
        };
        let Value::Object(context) = context else {
            return Err(invalid());
        };
        let mut page = json!({"schema_version":"1.0","project_id":project});
        let fields = page.as_object_mut().ok_or_else(invalid)?;
        for (key, value) in context {
            if fields.insert(key, value).is_some() {
                return Err(invalid());
            }
        }
        let more = rows.len() > limit;
        rows.truncate(limit);
        let n = rows.len();
        page["versions"] = Value::Array(rows);
        page["has_more"] = json!(more);
        let page = resize(&page, tenant, n)?;
        self.authorize_read_delivery(project, None).await?;
        let tenant = tenant.clone();
        let result = blocking(move || {
            assert_output_safe(&page)?;
            if sdk_result_fits(&page) {
                return Ok(page);
            }
            let count = largest_fit(n, |count| resize(&page, &tenant, count))?;
            if count == 0 {
                return Err(ServiceError::new(
                    "A history identity exceeds the response budget.",
                    413,
                    "MCP_HISTORY_TOO_LARGE",
                ));
            }
            resize(&page, &tenant, count)
        })
        .await?;
        self.authorize_read_delivery(project, None).await?;
        Ok(result)
    }

    pub(crate) async fn get_authoring_version(
        &self,
        project: &str,
        version: &str,
    ) -> ServiceResult<Value> {
        let project = identifier(project)?;
        let version = identifier(version)?;
        self.authorize_read_delivery(project, Some(version)).await?;
        let tenant = &self.principal.tenant_id;
        self.services
            .store
            .consume_api_request(tenant, &self.principal.id)
            .await?;
        let detail = self
            .services
            .store
            .get_authoring_version_detail(tenant, project, version)
            .await
            .map_err(|e| match e.code.as_str() {
                "PUBLICATION_CONFLICT" | "IDEMPOTENCY_CONFLICT" => ServiceError::new(
                    "The requested version has no valid canonical snapshot.",
                    409,
                    "AUTHORING_VERSION_INVALID",
                ),
                _ => e,
            })?;
        let mut result = json!({"schema_version":"1.0","project_id":project});
        result["version"] = detail;
        withhold_saved_filters(&mut result);
        self.authorize_read_delivery(project, Some(version)).await?;
        let result = blocking(move || {
            assert_output_safe(&result)?;
            if !sdk_result_fits(&result) {
                return Err(ServiceError::new(
                    "The complete version exceeds the response budget.",
                    413,
                    "MCP_VERSION_TOO_LARGE",
                ));
            }
            Ok(result)
        })
        .await?;
        self.authorize_read_delivery(project, Some(string(&result["version"]["id"])?))
            .await?;
        Ok(result)
    }
}
