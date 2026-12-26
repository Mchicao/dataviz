use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const SOURCE_AST_SCHEMA_VERSION: &str = "2.0.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Document,
    Datasource,
    Field,
    Calculation,
    Parameter,
    Filter,
    Page,
    Visual,
    LayoutZone,
    Relationship,
    Forecast,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceNode {
    pub node_id: String,
    pub kind: NodeKind,
    #[serde(default)]
    pub origin_kind: String,
    #[serde(default)]
    pub origin_tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub attributes: Map<String, Value>,
    #[serde(default)]
    pub raw_payload: Option<Value>,
    #[serde(default)]
    pub children: Vec<SourceNode>,
}

impl SourceNode {
    pub fn validate(&self) -> Result<(), String> {
        if self.node_id.is_empty() {
            return Err("node_id must be a non-empty string".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceAst {
    pub schema_version: String,
    #[serde(default)]
    pub origin_kind: String,
    pub root: SourceNode,
    #[serde(default)]
    pub provenance: Option<Value>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

impl SourceAst {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let ast: Self =
            serde_json::from_str(text).map_err(|err| format!("Invalid SourceAST JSON: {err}"))?;
        ast.validate()?;
        Ok(ast)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SOURCE_AST_SCHEMA_VERSION {
            return Err(format!(
                "Incompatible schema_version: expected '{}', got '{}'",
                SOURCE_AST_SCHEMA_VERSION, self.schema_version
            ));
        }
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![&self.root];
        while let Some(node) = stack.pop() {
            node.validate()?;
            if !seen.insert(node.node_id.as_str()) {
                return Err(format!("Duplicate node_id detected: '{}'", node.node_id));
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct TableauPackage {
    pub source_path: PathBuf,
    pub workbook_path: PathBuf,
    pub data_root: PathBuf,
    pub artifact_hash: String,
}
