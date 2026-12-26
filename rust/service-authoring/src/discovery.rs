use dataviz_pycompat::{casefold, strip};
use dataviz_semantic_authoring::{Target, value::text};
use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::McpSession;
use crate::adapter::{blocking, bounded, conflict, invalid, missing, number, optional, string};
use crate::head::Head;
use crate::safety::{MAX_DISCOVERY_ITEMS_BYTES, json_len, largest_fit, sdk_result_fits};

struct Search {
    search: String,
    target: Option<String>,
    entity: Option<String>,
    limit: usize,
    offset: usize,
    version_id: Option<String>,
}

impl Search {
    fn parse(args: &Value) -> ServiceResult<Self> {
        let search = args
            .get("search")
            .map(string)
            .transpose()?
            .unwrap_or_default();
        let target = optional(&args["target"])?;
        if search.chars().count() > 200
            || !matches!(target, None | Some("entity" | "field" | "metric"))
        {
            return Err(invalid());
        }
        let entity = if args["entity"].is_null() {
            None
        } else {
            Some(bounded(&args["entity"], 512)?.to_owned())
        };
        let version_id = optional(&args["version_id"])?.map(strip);
        if version_id == Some("") {
            return Err(invalid());
        }
        Ok(Self {
            search: strip(search).to_owned(),
            target: target.map(str::to_owned),
            entity,
            limit: number(args, "limit", 50, 1, 100)?,
            offset: number(args, "offset", 0, 0, usize::MAX)?,
            version_id: version_id.map(str::to_owned),
        })
    }

    fn collect(&self, head: &Head) -> ServiceResult<Value> {
        let entities = head.semantic.section(Target::Entity);
        let candidates = entities
            .iter()
            .map(|e| ("entity", text(e, "name"), e))
            .chain(entities.iter().flat_map(|e| {
                e["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(move |f| ("field", text(e, "name"), f))
            }))
            .chain(
                head.semantic
                    .section(Target::Metric)
                    .iter()
                    .map(|m| ("metric", text(m, "entity"), m)),
            );
        let needle = casefold(&self.search);
        let mut total = 0usize;
        let mut used = 0;
        let mut truncated = false;
        let mut items = Vec::new();
        for (kind, owner, item) in candidates {
            if self.target.as_deref().is_some_and(|t| t != kind)
                || self.entity.as_deref().is_some_and(|e| e != owner)
            {
                continue;
            }
            let name = text(item, "name");
            let description = text(item, "description");
            if !needle.is_empty()
                && ![name, owner, description]
                    .iter()
                    .any(|v| casefold(v).contains(&needle))
            {
                continue;
            }
            total += 1;
            if total <= self.offset || items.len() == self.limit || truncated {
                continue;
            }
            let mut summary = json!({
                "target": kind, "name": name, "entity": owner,
                "hidden": item["hidden"],
                "description": description.chars().take(256).collect::<String>(),
                "description_truncated": description.chars().nth(256).is_some()
            });
            if kind == "entity" {
                summary["field_count"] = json!(item["fields"].as_array().map_or(0, Vec::len));
            } else {
                summary["data_type"] = item["data_type"].clone();
            }
            used += json_len(&summary, false) + 2;
            if used > MAX_DISCOVERY_ITEMS_BYTES {
                if items.is_empty() {
                    return Err(ServiceError::new(
                        "A semantic identity exceeds the discovery response budget.",
                        413,
                        "MCP_DISCOVERY_TOO_LARGE",
                    ));
                }
                truncated = true;
                continue;
            }
            items.push(summary);
        }
        let next = self.offset.saturating_add(items.len());
        Ok(
            json!({"project_id":head.project_id,"version_id":head.version_id,"version_number":head.version_number,"checksum":head.checksum,
            "search":self.search,"target":self.target,"entity":self.entity,"limit":self.limit,"offset":self.offset,"total":total,"items":items,
            "has_more":next < total,"next_offset":(next < total).then_some(next),"truncated_by_budget":truncated}),
        )
    }
}

fn resize(mut result: Value) -> ServiceResult<Value> {
    if sdk_result_fits(&result) {
        return Ok(result);
    }
    let offset = number(&result, "offset", 0, 0, usize::MAX)?;
    let total = number(&result, "total", 0, 0, usize::MAX)?;
    let Value::Array(items) = result["items"].take() else {
        return Err(invalid());
    };
    let page = |count: usize| {
        let mut p = result.clone();
        let next = offset.saturating_add(count);
        p["items"] = Value::Array(items[..count].to_vec());
        p["has_more"] = json!(next < total);
        p["next_offset"] = json!((next < total).then_some(next));
        p["truncated_by_budget"] =
            json!(count < items.len() || result["truncated_by_budget"] == true);
        Ok(p)
    };
    let count = largest_fit(items.len(), page)?;
    if count == 0 {
        return Err(ServiceError::new(
            "Semantic discovery exceeds the response budget.",
            413,
            "MCP_DISCOVERY_TOO_LARGE",
        ));
    }
    page(count)
}

impl McpSession {
    pub(crate) async fn search_semantic_elements(
        &self,
        project: &str,
        args: Value,
    ) -> ServiceResult<Value> {
        let search = Search::parse(&args)?;
        let head = self.load_head(project, Permission::Read, true).await?;
        if let Some(id) = search.version_id.as_deref()
            && id != head.version_id
        {
            if !self.version_belongs(Some(id), &head.project_id).await? {
                return Err(missing());
            }
            return Err(conflict());
        }
        let model = head.clone();
        let result = blocking(move || search.collect(&model)).await?;
        self.active().await?;
        let mut resource = self
            .authorize(&head.project_id, Permission::Read, false)
            .await?;
        resource.version_id = Some(head.version_id.clone());
        self.services
            .authorization
            .authorize(&self.principal, Permission::Read, &resource)
            .await?;
        blocking(move || resize(result)).await
    }

    pub(crate) async fn search_visual_capabilities(
        &self,
        project: &str,
        args: Value,
    ) -> ServiceResult<Value> {
        self.active().await?;
        self.authorize(project, Permission::Read, true).await?;
        let result = blocking(move || {
            dataviz_custom_visual::search_visual_capabilities(
                optional(&args["query"])?,
                optional(&args["category"])?,
                optional(&args["intent"])?,
                number(&args, "limit", 15, 1, usize::MAX)?,
            )
            .map_err(|_| invalid())
        })
        .await?;
        self.active().await?;
        self.authorize(project, Permission::Read, false).await?;
        Ok(result)
    }
}
