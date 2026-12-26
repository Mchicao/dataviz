use std::collections::VecDeque;
use std::sync::Arc;

use dataviz_custom_visual::CUSTOM_VISUAL_CAPABILITIES_JSON;
use dataviz_pycompat::strip;
use dataviz_semantic_authoring::{
    MODEL_SCHEMA_VERSION, SemanticModel, Target, parse_interaction, parse_presentation,
    validate_coherence,
};
use dataviz_semantic_authoring::{
    interaction::validate_interaction, presentation::validate_presentation,
};
use dataviz_service_core::{Permission, ServiceResult};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::McpSession;
use crate::adapter::{blocking, conflict, domain, invalid, missing, string};

fn float(value: &mut Value) -> ServiceResult<()> {
    let number = value
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(invalid)?;
    *value = json!(number);
    Ok(())
}

fn integer(value: &mut Value) -> ServiceResult<()> {
    if value.is_f64() {
        let number = value
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(invalid)?;
        *value = serde_json::from_str(&format!("{:.0}", number.trunc())).map_err(|_| invalid())?;
    }
    Ok(())
}

fn theme_numbers(theme: &mut Value) -> ServiceResult<()> {
    for key in ["font_size_pt", "border_width_px", "border_radius_px"] {
        float(&mut theme[key])?;
    }
    Ok(())
}

pub(crate) fn visual_numbers(visual: &mut Value) -> ServiceResult<()> {
    theme_numbers(&mut visual["style"])?;
    integer(&mut visual["accessibility"]["tab_index"])?;
    let geometry = &mut visual["geometry"];
    for key in ["x", "y", "width", "height"] {
        float(&mut geometry[key])?;
    }
    integer(&mut geometry["z_index"])?;
    for value in geometry["padding"].as_array_mut().ok_or_else(invalid)? {
        float(value)?;
    }
    Ok(())
}

pub(crate) fn page_numbers(page: &mut Value) -> ServiceResult<()> {
    float(&mut page["width"])?;
    float(&mut page["height"])?;
    theme_numbers(&mut page["theme"])?;
    integer(&mut page["accessibility"]["tab_index"])?;
    for visual in page["visuals"].as_array_mut().ok_or_else(invalid)? {
        visual_numbers(visual)?;
    }
    Ok(())
}

pub(crate) fn interaction_numbers(page: &mut Value) -> ServiceResult<()> {
    for drill in page["drills"].as_array_mut().ok_or_else(invalid)? {
        integer(&mut drill["current_level_index"])?;
    }
    Ok(())
}

pub(crate) fn checksum(
    semantic: &SemanticModel,
    presentation: &Value,
    interaction: &Value,
) -> ServiceResult<String> {
    let result = domain(
        "proposal_canonical_sha256",
        json!({"payload":{"semantic":semantic.to_value(),"presentation":presentation,"interaction":interaction}}),
    )?;
    Ok(string(&result)?.to_owned())
}

pub(crate) struct Head {
    pub project_id: String,
    pub version_id: String,
    pub version_number: i64,
    pub checksum: String,
    pub semantic: SemanticModel,
    pub presentation: Value,
    pub interaction: Value,
}

struct CachedHead {
    tenant: String,
    actor: String,
    head: Arc<Head>,
}

#[derive(Default)]
pub(crate) struct HeadCache(Mutex<VecDeque<CachedHead>>);

impl McpSession {
    pub(crate) async fn load_head(
        &self,
        project: &str,
        permission: Permission,
        charge: bool,
    ) -> ServiceResult<Arc<Head>> {
        let resource = self.authorize(project, permission, charge).await?;
        let tenant = &resource.tenant_id;
        let project_id = resource.project_id;
        let raw = self
            .services
            .store
            .get_authoring_head(tenant, &project_id)
            .await?;
        if !["semantic", "presentation", "interaction"]
            .iter()
            .all(|key| raw[*key].is_object())
        {
            return Err(invalid());
        }
        let digest = string(&raw["checksum"])?;
        let id = string(&raw["id"])?;
        let version_number = raw["version_number"]
            .as_i64()
            .filter(|n| *n >= 1)
            .ok_or_else(invalid)?;
        if digest.chars().count() != 64 || id.is_empty() {
            return Err(invalid());
        }
        let matches = |entry: &CachedHead| {
            entry.tenant == *tenant
                && entry.actor == self.principal.id
                && entry.head.project_id == project_id
        };
        {
            let cache = self.cache.0.lock().await;
            if let Some(cached) = cache.iter().find(|e| matches(e)) {
                let head = &cached.head;
                if head.version_id == id
                    && head.version_number == version_number
                    && head.checksum == digest
                {
                    return Ok(head.clone());
                }
            }
        }
        let project = project_id.clone();
        let head = blocking(move || {
            let semantic = SemanticModel::parse(&raw["semantic"]).map_err(|_| invalid())?;
            let mut presentation =
                parse_presentation(&raw["presentation"]).map_err(|_| invalid())?;
            validate_presentation(&presentation).map_err(|_| invalid())?;
            theme_numbers(&mut presentation["theme"])?;
            for page in presentation["pages"].as_array_mut().ok_or_else(invalid)? {
                page_numbers(page)?;
            }
            let mut interaction = parse_interaction(&raw["interaction"]).map_err(|_| invalid())?;
            validate_interaction(&interaction).map_err(|_| invalid())?;
            for page in interaction["pages"].as_array_mut().ok_or_else(invalid)? {
                interaction_numbers(page)?;
            }
            validate_coherence(&semantic, Some(&presentation), Some(&interaction))
                .map_err(|_| invalid())?;
            let checksum = checksum(&semantic, &presentation, &interaction)?;
            if raw["checksum"] != checksum {
                return Err(conflict());
            }
            Ok(Arc::new(Head {
                project_id: project,
                version_id: string(&raw["id"])?.to_owned(),
                version_number,
                checksum,
                semantic,
                presentation,
                interaction,
            }))
        })
        .await?;
        let mut cache = self.cache.0.lock().await;
        if let Some(entry) = cache.iter_mut().find(|e| matches(e)) {
            entry.head = head.clone();
        } else {
            cache.push_back(CachedHead {
                tenant: tenant.clone(),
                actor: self.principal.id.clone(),
                head: head.clone(),
            });
            if cache.len() > 8 {
                cache.pop_front();
            }
        }
        Ok(head)
    }

    pub async fn authoring_head_context(&self, project: &str) -> ServiceResult<Value> {
        self.active().await?;
        let mut resource = self.authorize(project, Permission::Read, true).await?;
        let head = self.load_head(project, Permission::Author, false).await?;
        resource.version_id = Some(head.version_id.clone());
        self.services
            .authorization
            .authorize(&self.principal, Permission::Read, &resource)
            .await?;
        blocking(move || {
            Ok(json!({
                "id": head.version_id,
                "version_number": head.version_number,
                "checksum": head.checksum,
                "semantic": head.semantic.to_value(),
                "presentation": head.presentation,
                "interaction": head.interaction
            }))
        })
        .await
    }

    pub async fn inspect_project(&self, project: &str) -> ServiceResult<Value> {
        let head = self.load_head(project, Permission::Read, true).await?;
        let counts: Map<String, Value> = Target::ALL
            .into_iter()
            .map(|t| {
                (
                    t.section().to_owned(),
                    json!(head.semantic.section(t).len()),
                )
            })
            .collect();
        let pages: Vec<_> = head.presentation["pages"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|p| {
                json!({
                    "page_id": p["page_id"],
                    "name": p["name"],
                    "visual_count": p["visuals"].as_array().map_or(0, Vec::len)
                })
            })
            .collect();
        let capabilities: Value =
            serde_json::from_str(CUSTOM_VISUAL_CAPABILITIES_JSON).map_err(|_| invalid())?;
        Ok(json!({
            "project_id":head.project_id,"doc_id":head.presentation["doc_id"],"custom_visual_capabilities":capabilities,
            "head":{"id":head.version_id,"version_number":head.version_number,"checksum":head.checksum},
            "semantic":{"name":head.semantic.name,"schema_version":MODEL_SCHEMA_VERSION,"counts":counts},
            "presentation":{"schema_version":head.presentation["schema_version"],"page_count":pages.len(),"pages":pages},
            "interaction":{
                "schema_version": head.interaction["schema_version"],
                "page_count": head.interaction["pages"].as_array().map_or(0, Vec::len),
                "global_filter_count": head.interaction["global_filters"].as_array().map_or(0, Vec::len)
            }
        }))
    }

    pub(crate) async fn inspect_semantic_element(
        &self,
        project: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        let head = self.load_head(project, Permission::Read, true).await?;
        let target = Target::parse(string(&args["target"])?).ok_or_else(invalid)?;
        let name = strip(string(&args["name"])?).to_owned();
        if name.is_empty() {
            return Err(invalid());
        }
        blocking(move || {
            let mut element = head
                .semantic
                .section(target)
                .iter()
                .find(|item| item["name"] == name)
                .ok_or_else(missing)?
                .clone();
            if target == Target::Relationship && element.get("join_key_mode").is_none() {
                element["join_key_mode"] = json!("exact");
            }
            Ok(json!({
                "project_id": head.project_id, "version_number": head.version_number,
                "target": target.label(), "name": name, "data": element
            }))
        })
        .await
    }
}
