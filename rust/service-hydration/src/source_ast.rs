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

#[derive(Debug, Clone)]
pub struct TableauPackage {
    pub source_path: PathBuf,
    pub workbook_path: PathBuf,
    pub data_root: PathBuf,
    pub artifact_hash: String,
}
