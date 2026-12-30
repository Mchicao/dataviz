use rmcp::model::Tool;
use serde_json::{Map, Value, json};

use super::{
    DataVizMcpService, make_tool, opt_int, opt_nullable_str, opt_str, req_id, require_head,
    sdk_result_fits, validate_path_id,
};
use crate::safety::ToolFailure;

const COLLECTIONS: &[&str] = &[
    "entities",
    "relationships",
    "metrics",
    "parameters",
    "filters",
    "rls_intents",
];
const DEFAULT_LIMIT: i64 = 10;
const MAX_LIMIT: i64 = 100;

pub(super) fn tool() -> Tool {
    let sections: Vec<_> = COLLECTIONS
        .iter()
        .copied()
        .chain(["metadata", "fields"])
        .collect();
    make_tool(
        "analysis_context",
        "Inspect analysis schema",
        "Read the authorized canonical semantic schema before planning a typed query. Omit section for the full model, or select a section to read ordered items. Follow next_offset until null, using the same project_id, section, entity and returned version_id. An item that cannot fit on its own yields an error.",
        json!({
            "project_id": {"type": "string", "description": "Project ID."},
            "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Current canonical head version. Required for positive offsets. Start from offset zero if the head changes."},
            "section": {"type": "string", "enum": sections, "description": "entities returns entity properties without fields. Use fields for the full field definitions of one entity. metadata returns the model properties outside the named collections."},
            "entity": {"type": "string", "minLength": 1, "description": "Exact canonical entity name, required only for fields."},
            "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Page item limit, default 10. The wire budget may yield fewer complete items. Requires section."},
            "offset": {"type": "integer", "minimum": 0, "maximum": u32::MAX, "description": "Zero-based section offset, default 0. Requires section."}
        }),
        &["project_id"],
        true,
    )
}

enum Section<'a> {
    Metadata,
    Fields(&'a str),
    Collection(&'static str),
}

impl<'a> Section<'a> {
    fn parse(section: &str, entity: Option<&'a str>) -> Result<Self, ToolFailure> {
        match (section, entity) {
            ("fields", Some(name)) if !name.is_empty() => Ok(Self::Fields(name)),
            ("fields", _) => Err(ToolFailure::invalid_argument(
                "fields requires an entity name.",
            )),
            (_, Some(_)) => Err(ToolFailure::invalid_argument(
                "entity is only allowed for fields.",
            )),
            ("metadata", None) => Ok(Self::Metadata),
            (name, None) => COLLECTIONS
                .iter()
                .copied()
                .find(|&key| key == name)
                .map(Self::Collection)
                .ok_or_else(|| {
                    ToolFailure::invalid_argument(format!(
                        "Unknown analysis context section. Use metadata, fields, {}.",
                        COLLECTIONS.join(", ")
                    ))
                }),
        }
    }

    fn selectors(&self) -> (&str, Option<&str>) {
        match self {
            Self::Metadata => ("metadata", None),
            Self::Fields(name) => ("fields", Some(name)),
            Self::Collection(key) => (key, None),
        }
    }
}

struct Page<'a> {
    section: Section<'a>,
    offset: usize,
    limit: usize,
}

impl<'a> Page<'a> {
    fn parse(
        args: &Map<String, Value>,
        section: &str,
        entity: Option<&'a str>,
        version_id: Option<&str>,
    ) -> Result<Self, ToolFailure> {
        let section = Section::parse(section, entity)?;
        let offset = u32::try_from(opt_int(args, "offset", 0)?).map_err(|_| {
            ToolFailure::invalid_argument("offset must be between 0 and 4294967295.")
        })? as usize;
        if offset > 0 && version_id.is_none() {
            return Err(ToolFailure::invalid_argument(
                "A positive offset requires version_id.",
            ));
        }
        let limit = opt_int(args, "limit", DEFAULT_LIMIT)?;
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(ToolFailure::invalid_argument(format!(
                "limit must be between 1 and {MAX_LIMIT}."
            )));
        }
        Ok(Self {
            section,
            offset,
            limit: limit as usize,
        })
    }

    fn render(&self, head_id: &str, semantic: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let metadata;
        let (section, entity_name) = self.section.selectors();
        let items = match self.section {
            Section::Metadata => {
                metadata = [Value::Object(
                    semantic
                        .iter()
                        .filter(|(key, _)| !COLLECTIONS.contains(&key.as_str()))
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                )];
                &metadata[..]
            }
            Section::Fields(name) => {
                let entity = collection(semantic, "entities")?
                    .iter()
                    .find(|item| item.get("name").and_then(Value::as_str) == Some(name))
                    .and_then(Value::as_object)
                    .ok_or_else(|| ToolFailure::new("MCP_NOT_FOUND", "Entity is not available."))?;
                collection(entity, "fields")?
            }
            Section::Collection(key) => collection(semantic, key)?,
        };
        let remaining = items.get(self.offset..).ok_or_else(|| {
            ToolFailure::invalid_argument("offset exceeds the number of items in the section.")
        })?;
        let page_items: Vec<Value> = remaining
            .iter()
            .take(self.limit)
            .map(|item| {
                if section != "entities" {
                    return Ok(item.clone());
                }
                let entity = item.as_object().ok_or_else(|| {
                    ToolFailure::new("MCP_INTERNAL_ERROR", "Malformed canonical entity.")
                })?;
                Ok(Value::Object(
                    entity
                        .iter()
                        .filter(|(key, _)| key.as_str() != "fields")
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                ))
            })
            .collect::<Result<_, ToolFailure>>()?;
        let payload = |count: usize| {
            let end = self.offset + count;
            json!({
                "version_id": head_id,
                "section": section,
                "entity": entity_name,
                "offset": self.offset,
                "total": items.len(),
                "next_offset": (end < items.len()).then_some(end),
                "items": &page_items[..count],
            })
        };
        let candidate = payload(page_items.len());
        if sdk_result_fits(&candidate)? {
            return Ok(candidate);
        }
        if !page_items.is_empty() {
            let (mut low, mut high) = (0, page_items.len());
            while low + 1 < high {
                let middle = low + (high - low) / 2;
                if sdk_result_fits(&payload(middle))? {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            if low > 0 {
                return Ok(payload(low));
            }
            if let Some(summary) = without_expression(&page_items[0]) {
                let mut reduced = payload(1);
                reduced["items"] = json!([summary]);
                if sdk_result_fits(&reduced)? {
                    return Ok(reduced);
                }
            }
        }
        Err(ToolFailure::new(
            "MCP_RESPONSE_TOO_LARGE",
            "The analysis context page cannot fit its next complete item within the 64 KiB response budget.",
        ))
    }
}

fn without_expression(item: &Value) -> Option<Value> {
    let mut summary = item.as_object()?.clone();
    summary.remove("expression")?;
    summary.insert("omitted".into(), json!(["expression"]));
    Some(Value::Object(summary))
}

fn collection<'a>(
    object: &'a Map<String, Value>,
    section: &str,
) -> Result<&'a [Value], ToolFailure> {
    match object.get(section) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(ToolFailure::new(
            "MCP_INTERNAL_ERROR",
            "Malformed canonical collection.",
        )),
    }
}

impl DataVizMcpService {
    pub(super) async fn analysis_context(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let version_id = opt_nullable_str(args, "version_id")?
            .map(|raw| validate_path_id(&raw, "version_id"))
            .transpose()?;
        let section = opt_str(args, "section")?;
        let entity = opt_str(args, "entity")?;
        let page = if let Some(section) = section.as_deref() {
            Some(Page::parse(
                args,
                section,
                entity.as_deref(),
                version_id.as_deref(),
            )?)
        } else if entity.is_some() || args.contains_key("limit") || args.contains_key("offset") {
            return Err(ToolFailure::invalid_argument(
                "entity, limit and offset require section.",
            ));
        } else {
            None
        };
        let state = self
            .fetch_authoring_state(&project_id, token, &[("part", "semantic")])
            .await?;
        let head = require_head(&state)?;
        let head_id = head
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head version id."))?;
        if version_id
            .as_deref()
            .is_some_and(|expected| expected != head_id)
        {
            return Err(if page.is_some() {
                ToolFailure::new(
                    "MCP_STATE_CONFLICT",
                    format!(
                        "version_id is not the current head, which is {head_id}. Restart at offset zero with that version."
                    ),
                )
            } else {
                ToolFailure::invalid_argument(
                    "Analysis context requires the current canonical head version.",
                )
            });
        }
        let semantic = head
            .get("semantic")
            .and_then(Value::as_object)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing semantic model."))?;
        if let Some(page) = page {
            return page.render(head_id, semantic);
        }
        let payload = json!({"version_id": head_id, "semantic_model": semantic});
        if !sdk_result_fits(&payload)? {
            return Err(ToolFailure::new(
                "MCP_RESPONSE_TOO_LARGE",
                format!(
                    "The model exceeds the 64 KiB response budget. Select a section in analysis_context (metadata, fields, {}), then follow next_offset with the returned version_id.",
                    COLLECTIONS.join(", ")
                ),
            ));
        }
        Ok(payload)
    }
}
