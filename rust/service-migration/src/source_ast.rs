use std::collections::HashSet;

use dataviz_pycompat::{scalar_text, truthy};
use dataviz_service_core::ServiceResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::paths::stem;
use crate::pyjson::{CONTRACT_JSON, sorted_json};

pub const SCHEMA_VERSION: &str = "2.0.0";
pub const PROVENANCE_VERSION: &str = "1.0";
pub const TABLEAU: &str = "tableau";
pub const POWER_BI: &str = "power_bi";

const NODE_KINDS: [&str; 12] = [
    "document",
    "datasource",
    "field",
    "calculation",
    "parameter",
    "filter",
    "page",
    "visual",
    "layout_zone",
    "relationship",
    "forecast",
    "unknown",
];
const NODE_KEYS: [&str; 8] = [
    "node_id",
    "kind",
    "origin_kind",
    "origin_tag",
    "name",
    "attributes",
    "raw_payload",
    "children",
];

pub type AstResult<T> = Result<T, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub schema_version: String,
    pub artifact_path: String,
    pub artifact_hash: String,
    pub hash_algorithm: String,
    pub origin: String,
}

impl Provenance {
    pub fn new(artifact_path: String, artifact_hash: String, origin: &str) -> Self {
        Self {
            schema_version: PROVENANCE_VERSION.into(),
            artifact_path,
            artifact_hash,
            hash_algorithm: "sha256".into(),
            origin: origin.into(),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "schema_version": self.schema_version,
            "artifact_path": self.artifact_path,
            "artifact_hash": self.artifact_hash,
            "hash_algorithm": self.hash_algorithm,
            "origin": self.origin,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceNode {
    pub node_id: String,
    pub kind: String,
    pub origin_kind: String,
    pub origin_tag: String,
    pub name: String,
    pub attributes: Map<String, Value>,
    pub raw_payload: Option<Map<String, Value>>,
    pub children: Vec<SourceNode>,
}

impl SourceNode {
    pub fn power_bi(
        node_id: String,
        kind: &str,
        origin_tag: &str,
        name: impl Into<String>,
    ) -> Self {
        Self {
            node_id,
            kind: kind.into(),
            origin_kind: POWER_BI.into(),
            origin_tag: origin_tag.into(),
            name: name.into(),
            attributes: Map::new(),
            raw_payload: None,
            children: Vec::new(),
        }
    }

    pub fn attribute(&self, key: &str) -> Option<&Value> {
        self.attributes.get(key)
    }

    pub fn has_truthy(&self, key: &str) -> bool {
        self.attributes.get(key).is_some_and(truthy)
    }

    pub fn from_value(value: Value) -> AstResult<Self> {
        let Value::Object(mut fields) = value else {
            return Err("SourceNode must be a mapping".into());
        };
        if let Some(extra) = fields.keys().find(|key| !NODE_KEYS.contains(&key.as_str())) {
            return Err(format!("Unexpected SourceNode keys: {extra}"));
        }
        let mut take = |key: &str| fields.shift_remove(key);
        let node_id = take("node_id")
            .and_then(text)
            .filter(|id| !id.is_empty())
            .ok_or("node_id must be a non-empty string")?;
        let kind = take("kind").and_then(text).unwrap_or_default();
        if !NODE_KINDS.contains(&kind.as_str()) {
            return Err("kind must be a NodeKind".into());
        }
        let origin_kind = origin(take("origin_kind"))?;
        let origin_tag = take("origin_tag").and_then(text).unwrap_or_default();
        let name = take("name").and_then(text).unwrap_or_default();
        let attributes = match take("attributes") {
            None => Map::new(),
            Some(Value::Object(attributes)) => attributes,
            Some(_) => return Err("attributes must be a mapping".into()),
        };
        let raw_payload = match take("raw_payload") {
            None | Some(Value::Null) => None,
            Some(Value::Object(payload)) => Some(payload),
            Some(_) => return Err("raw_payload must be a mapping".into()),
        };
        let children = match take("children") {
            None => Vec::new(),
            Some(Value::Array(children)) => children
                .into_iter()
                .map(Self::from_value)
                .collect::<AstResult<_>>()?,
            Some(_) => return Err("children must be a list".into()),
        };
        Ok(Self {
            node_id,
            kind,
            origin_kind,
            origin_tag,
            name,
            attributes,
            raw_payload,
            children,
        })
    }

    pub fn to_value(&self) -> Value {
        json!({
            "node_id": self.node_id,
            "kind": self.kind,
            "origin_kind": self.origin_kind,
            "origin_tag": self.origin_tag,
            "name": self.name,
            "attributes": self.attributes,
            "raw_payload": self.raw_payload,
            "children": self.children.iter().map(Self::to_value).collect::<Vec<_>>(),
        })
    }

    pub fn walk(&self) -> Vec<&Self> {
        let mut ordered = Vec::new();
        let mut pending = vec![self];
        while let Some(node) = pending.pop() {
            ordered.push(node);
            pending.extend(node.children.iter().rev());
        }
        ordered
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceAst {
    pub origin_kind: String,
    pub root: SourceNode,
    pub provenance: Option<Provenance>,
    pub metadata: Map<String, Value>,
}

impl SourceAst {
    pub fn from_value(value: Value) -> AstResult<Self> {
        let Value::Object(mut fields) = value else {
            return Err("SourceAST must be a mapping".into());
        };
        if fields.get("schema_version").and_then(Value::as_str) != Some(SCHEMA_VERSION) {
            return Err("Incompatible schema_version".into());
        }
        let origin_kind = origin(fields.shift_remove("origin_kind"))?;
        let root = SourceNode::from_value(
            fields
                .shift_remove("root")
                .ok_or("SourceAST.root must be a mapping")?,
        )?;
        let provenance = match fields.shift_remove("provenance") {
            None | Some(Value::Null) => None,
            Some(value) => {
                Some(serde_json::from_value(value).map_err(|_| "SourceAST.provenance is invalid")?)
            }
        };
        let metadata = match fields.shift_remove("metadata") {
            None => Map::new(),
            Some(Value::Object(metadata)) => metadata,
            Some(_) => return Err("SourceAST.metadata must be a mapping".into()),
        };
        let document = Self {
            origin_kind,
            root,
            provenance,
            metadata,
        };
        document.validate()?;
        Ok(document)
    }

    pub fn name_after(&mut self, file: &str) {
        let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
        self.root.name = stem(file).to_owned();
        let source_name = match self.origin_kind.as_str() {
            TABLEAU => file,
            _ => stem(file),
        };
        self.metadata
            .insert("source_name".into(), source_name.into());
        if let Some(provenance) = &mut self.provenance {
            provenance.artifact_path = file.to_owned();
        }
    }

    pub fn validate(&self) -> AstResult<()> {
        let mut seen = HashSet::new();
        for node in self.root.walk() {
            if !seen.insert(node.node_id.as_str()) {
                return Err(format!("Duplicate node_id detected: {}", node.node_id));
            }
        }
        Ok(())
    }

    pub fn to_value(&self) -> Value {
        json!({
            "schema_version": SCHEMA_VERSION,
            "origin_kind": self.origin_kind,
            "root": self.root.to_value(),
            "provenance": self.provenance.as_ref().map(Provenance::to_value),
            "metadata": self.metadata,
        })
    }

    pub fn to_json(&self) -> ServiceResult<String> {
        sorted_json(&self.to_value(), CONTRACT_JSON)
    }

    pub fn has_untranslated_security(&self) -> bool {
        self.root
            .walk()
            .into_iter()
            .any(|node| node.origin_tag == "security_role" || node.has_truthy("security_policy"))
    }
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text),
        other => scalar_text(&other),
    }
}

fn origin(value: Option<Value>) -> AstResult<String> {
    match value {
        None => Ok("unknown".into()),
        Some(Value::String(kind)) if matches!(kind.as_str(), TABLEAU | POWER_BI | "unknown") => {
            Ok(kind)
        }
        Some(_) => Err("origin_kind must be an OriginKind".into()),
    }
}

pub fn stable_node_id(origin: &str, path: &[&str]) -> AstResult<String> {
    if path.is_empty() {
        return Err("stable_node_id requires at least one path segment".into());
    }
    if let Some(index) = path.iter().position(|segment| segment.is_empty()) {
        return Err(format!("path segment #{index} must be a non-empty string"));
    }
    let mut digest = Sha256::new();
    digest.update(origin.as_bytes());
    for segment in path {
        digest.update([0x1f]);
        digest.update(segment.as_bytes());
    }
    let digest = hex::encode(digest.finalize());
    Ok(format!("sn_{}", &digest[..16]))
}
