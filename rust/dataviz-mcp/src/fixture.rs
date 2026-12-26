use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

use crate::ToolsMode;
use crate::safety::ToolFailure;
use crate::service::{custom_request_error, failure_result, unknown_tool};

type Checked<T> = Result<T, String>;

#[derive(Clone)]
pub struct FixtureServer {
    document: Value,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectArgs {
    project_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisArgs {
    project_id: String,
    query: Query,
    #[serde(default)]
    version_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    from_datasource: String,
    select: Vec<Select>,
    #[serde(default)]
    filters: Vec<Filter>,
    #[serde(default)]
    group_by: Vec<Expr>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Select {
    alias: String,
    expression: Expr,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Expr {
    #[serde(rename = "field_ref")]
    Field { entity: String, name: String },
    #[serde(rename = "agg")]
    Aggregate { name: String, children: Vec<Expr> },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    op: String,
    expression: Expr,
    values: Vec<Value>,
}

impl Expr {
    fn field(&self) -> Checked<&str> {
        match self {
            Self::Field { entity, name }
                if entity == "orders" && ["region", "amount"].contains(&name.as_str()) =>
            {
                Ok(name)
            }
            _ => Err("Expected a known orders field_ref".into()),
        }
    }
    fn validate(&self) -> Checked<()> {
        match self {
            Self::Aggregate { name, children }
                if ["sum", "avg", "count", "min", "max"].contains(&name.as_str())
                    && children.len() == 1 =>
            {
                let field = children[0].field()?;
                if name != "count" && field != "amount" {
                    return Err("Numeric aggregate requires amount".into());
                }
                Ok(())
            }
            Self::Field { .. } => self.field().map(|_| ()),
            _ => Err("Unsupported expression".into()),
        }
    }
}

fn compare(a: &Value, b: &Value) -> Checked<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a
            .as_f64()
            .and_then(|x| b.as_f64().and_then(|y| x.partial_cmp(&y)))
            .ok_or("Invalid number".into()),
        (Value::String(a), Value::String(b)) => Ok(a.cmp(b)),
        _ => Err("Comparison requires matching numbers or strings".into()),
    }
}

impl Filter {
    fn validate(&self) -> Checked<()> {
        let field = self.expression.field()?;
        let count = if self.op == "between" { 2 } else { 1 };
        if !["eq", "ne", "gt", "lt", "between"].contains(&self.op.as_str())
            || self.values.len() != count
        {
            return Err("Unsupported filter or invalid values count".into());
        }
        for value in &self.values {
            if !(value.is_null()
                || (field == "amount" && value.is_number())
                || (field == "region" && value.is_string()))
            {
                return Err("Filter value type mismatch".into());
            }
            if value.is_null() && !["eq", "ne"].contains(&self.op.as_str()) {
                return Err("Ordered filter cannot compare null".into());
            }
        }
        Ok(())
    }
    fn matches(&self, row: &Value) -> Checked<bool> {
        let value = &row[self.expression.field()?];
        let first = &self.values[0];
        if value.is_null() {
            return Ok(false);
        }
        Ok(match self.op.as_str() {
            "eq" => value == first || compare(value, first).is_ok_and(|c| c.is_eq()),
            "ne" => value != first && !compare(value, first).is_ok_and(|c| c.is_eq()),
            "gt" => compare(value, first)?.is_gt(),
            "lt" => compare(value, first)?.is_lt(),
            "between" => {
                !compare(value, first)?.is_lt() && !compare(value, &self.values[1])?.is_gt()
            }
            _ => return Err("Unsupported filter".into()),
        })
    }
}

impl FixtureServer {
    pub fn load() -> Result<Self, serde_json::Error> {
        Ok(Self {
            document: serde_json::from_str(include_str!("../fixtures/project.json"))?,
        })
    }
    pub fn tools() -> Vec<Tool> {
        [("inspect_project", "Inspect project", "Inspect the canonical embedded synthetic project head and versions. Read-only fixture experiment; no authorization or RLS is implemented."),
         ("analysis_query", "Run typed analysis", "Run a closed typed QuerySpec over embedded synthetic rows; no SQL, secrets or caller identity accepted. Returns rows and evidence provenance (project, version, source). Supports field_ref, sum/avg/count/min/max, eq/ne/gt/lt/between, one group_by field, and a maximum result limit of 100. No production authorization, RLS or durable snapshots.")]
        .into_iter().map(|(name, title, description)| {
            let mut properties = json!({"project_id":{"type":"string"}});
            let mut required = vec!["project_id"];
            if name == "analysis_query" {
                properties["query"] = json!({"type":"object","additionalProperties":true});
                properties["version_id"] = json!({"anyOf":[{"type":"string"},{"type":"null"}],"default":null});
                required.push("query");
            }
            let mut tool = Tool::new(name, description, json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}).as_object().expect("schema object").clone());
            tool.title = Some(title.into());
            tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false).open_world(false));
            tool
        }).collect()
    }
    pub fn invoke(&self, name: &str, arguments: Value) -> Result<CallToolResult, ErrorData> {
        if !["inspect_project", "analysis_query"].contains(&name) {
            return Err(unknown_tool(name, "", ToolsMode::Full));
        }
        let result = self.execute(name, arguments);
        Ok(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(message) => failure_result(ToolFailure::invalid_argument(message)),
        })
    }
    fn execute(&self, name: &str, arguments: Value) -> Checked<Value> {
        if arguments.to_string().len() > 16_384 {
            return Err("Arguments exceed fixture budget".into());
        }
        if name == "inspect_project" {
            let args: InspectArgs = serde_json::from_value(arguments)
                .map_err(|_| "Invalid or unknown tool arguments")?;
            self.project(&args.project_id)?;
            let d = &self.document;
            let pages: Vec<_> = d["presentation"]["pages"].as_array().ok_or("Invalid fixture pages")?.iter().map(|p| json!({"page_id":p["page_id"],"name":p["name"],"visual_count":p["visuals"].as_array().map_or(0, Vec::len)})).collect();
            let counts: BTreeMap<_, _> = [
                "entities",
                "metrics",
                "parameters",
                "filters",
                "relationships",
            ]
            .into_iter()
            .map(|key| (key, d["semantic"][key].as_array().map_or(0, Vec::len)))
            .collect();
            return Ok(
                json!({"project_id":d["project_id"],"doc_id":d["doc_id"],"head":d["head"],"versions":d["versions"],"semantic":{"name":d["semantic"]["name"],"schema_version":d["semantic"]["schema_version"],"counts":counts},"presentation":{"schema_version":d["presentation"]["schema_version"],"page_count":pages.len(),"pages":pages},"interaction":{"schema_version":"1.0.0","page_count":0,"global_filter_count":0}}),
            );
        }
        let args: AnalysisArgs =
            serde_json::from_value(arguments).map_err(|_| "Invalid or unknown tool arguments")?;
        self.project(&args.project_id)?;
        if args
            .version_id
            .as_deref()
            .is_some_and(|v| v != "fixture-v1")
        {
            return Err("Unknown fixture version".into());
        }
        self.query(args.query)
    }
    fn project(&self, project: &str) -> Checked<()> {
        if self.document["project_id"] == project {
            Ok(())
        } else {
            Err("Unknown fixture project".into())
        }
    }
    fn query(&self, query: Query) -> Checked<Value> {
        if query.from_datasource != "orders"
            || query.select.is_empty()
            || query.select.len() > 8
            || query.filters.len() > 16
            || query.group_by.len() > 1
            || query.limit.is_some_and(|n| n > 100)
        {
            return Err("Unsupported query or exceeded fixture budget".into());
        }
        let group = query.group_by.first().map(Expr::field).transpose()?;
        let aggregated = query
            .select
            .iter()
            .any(|s| matches!(s.expression, Expr::Aggregate { .. }));
        let mut aliases = BTreeSet::new();
        for select in &query.select {
            select.expression.validate()?;
            if select.alias.is_empty() || select.alias.len() > 256 || !aliases.insert(&select.alias)
            {
                return Err("Aliases must be unique and nonempty (max 256 bytes)".into());
            }
            if let Expr::Field { .. } = &select.expression
                && (aggregated || group.is_some())
                && Some(select.expression.field()?) != group
            {
                return Err("Selected field must be grouped".into());
            }
        }
        for filter in &query.filters {
            filter.validate()?;
        }
        let source = self.document["rows"]
            .as_array()
            .ok_or("Invalid fixture rows")?;
        if source.len() > 1000 {
            return Err("Fixture scan budget exceeded".into());
        }
        let mut filtered = Vec::new();
        for row in source {
            let mut keep = true;
            for filter in &query.filters {
                keep &= filter.matches(row)?;
            }
            if keep {
                filtered.push(row);
            }
        }
        let groups: Vec<Vec<&Value>> = if let Some(field) = group {
            let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
            for row in filtered {
                groups.entry(row[field].to_string()).or_default().push(row);
            }
            groups.into_values().collect()
        } else if aggregated {
            vec![filtered]
        } else {
            filtered.into_iter().map(|row| vec![row]).collect()
        };
        let mut rows = Vec::new();
        for members in groups.into_iter().take(query.limit.unwrap_or(100)) {
            let mut row = serde_json::Map::new();
            for select in &query.select {
                let value = evaluate(&select.expression, &members)?;
                row.insert(select.alias.clone(), value);
            }
            rows.push(Value::Object(row));
        }
        let columns: Vec<_> = query.select.iter().map(|s| &s.alias).collect();
        let query_hash = hash(&serde_json::to_value(&query).map_err(|_| "Cannot encode query")?);
        let content_hash = hash(&json!({"columns":columns,"rows":rows}));
        let source_ref = "version:fixture-v1/datasource:orders";
        let time = "2026-10-30T00:00:00Z";
        Ok(
            json!({"schema_version":"1.0.0","snapshot_id":format!("fixture-{}", &query_hash[..16]),"tenant_id":"synthetic-fixture","project_id":"fixture-project","query_hash":query_hash,"version_ref":"fixture-v1","created_at":time,"expires_at":"2026-10-31T00:00:00Z","source_refs":[source_ref],"policy_ref":"fixture-only-no-authorization","columns":columns,"rows":rows,"evidence":[{"evidence_id":format!("query:{}:{}", &query_hash[..16], &content_hash[..16]),"source_ref":source_ref,"observed_at":time,"content_hash":content_hash,"query_ref":query_hash}],"freshness":"unknown","source_checked_at":null,"source_valid_until":null,"lineage_refs":["version:fixture-v1",source_ref],"policy_decisions":["embedded-fixture-only"]}),
        )
    }
}

fn hash(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn evaluate(expression: &Expr, rows: &[&Value]) -> Checked<Value> {
    match expression {
        Expr::Field { .. } => {
            let field = expression.field()?;
            Ok(rows.first().map_or(Value::Null, |r| r[field].clone()))
        }
        Expr::Aggregate { name, children } => {
            let field = children[0].field()?;
            let values: Vec<_> = rows
                .iter()
                .map(|r| &r[field])
                .filter(|v| !v.is_null())
                .collect();
            if name == "count" {
                return Ok(json!(values.len()));
            }
            let numbers: Vec<f64> = values
                .iter()
                .map(|v| v.as_f64().ok_or("Expected numeric field"))
                .collect::<Result<_, _>>()?;
            if numbers.is_empty() {
                return Ok(Value::Null);
            }
            let result = match name.as_str() {
                "sum" => numbers.iter().sum(),
                "avg" => numbers.iter().sum::<f64>() / numbers.len() as f64,
                "min" => numbers.into_iter().fold(f64::INFINITY, f64::min),
                "max" => numbers.into_iter().fold(f64::NEG_INFINITY, f64::max),
                _ => return Err("Unsupported aggregate".into()),
            };
            if !result.is_finite() {
                return Err("Non-finite aggregate".into());
            }
            Ok(json!(result))
        }
    }
}

impl ServerHandler for FixtureServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("dataviz-mcp-experiment", env!("CARGO_PKG_VERSION")))
            .with_instructions("Experimental embedded fixture only. Closed typed queries; no SQL. No Postgres, RLS, authentication, authorization or persistence.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(Self::tools()))
    }
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Err(custom_request_error(request))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.invoke(
            &request.name,
            Value::Object(request.arguments.unwrap_or_default()),
        )
        .map(Into::into)
    }
}
