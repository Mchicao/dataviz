use super::{BUSINESS_TOOLS, DataVizMcpService, ToolsMode, make_tool, usage};
use crate::safety::{
    MAX_TOOL_ARGUMENT_BYTES, ToolFailure, assert_output_safe, reject_reserved_top_level_keys,
    sdk_result_fits,
};
use rmcp::model::Tool;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_STEPS: usize = 6;
const READS: &[&str] = &[
    "workspace_explorer",
    "inspect_permissions",
    "tabular_sources_list",
    "refresh_monitor",
    "job_status_get",
    "runtime_state_get",
    "inspect_project",
    "analysis_context",
    "semantic_explorer",
    "search_visual_capabilities",
    "versions",
    "knowledge_search",
    "knowledge_assets",
];

pub(crate) fn tool() -> Tool {
    make_tool(
        "tool_chain",
        "Chain governed reads",
        r#"Batch 1-6 reads. Omit return for all results. Reuse earlier scalar via @0/items/0/id or @alias/path (as names a step). pick selects top-level keys ([] hides). A failed step returns {error:{code,message}}, steps that reference it are skipped and the rest still run. continue_on_error=false stops at the first error instead. Ready without search: workspace_explorer action=list -> items, action=projects workspace_id; inspect_permissions action=access project_id (effective rights); tabular_sources_list project_id; refresh_monitor action=list project_id -> items, action=runs project_id schedule_id limit; job_status_get job_id -> version_id; runtime_state_get version_id first_page=true -> page_id,results (visible values). Example: {"steps":[{"name":"job_status_get","arguments":{"job_id":"J"}},{"name":"runtime_state_get","arguments":{"version_id":"@0/version_id","first_page":true}}]}"#,
        json!({"steps":{"type":"array","minItems":1,"maxItems":MAX_STEPS,"items":{
            "type":"object","additionalProperties":false,"required":["name","arguments"],
            "properties":{"as":{"type":"string","pattern":"^[A-Za-z][A-Za-z0-9_]{0,31}$"},"name":{"type":"string","enum":READS},"arguments":{"type":"object","maxProperties":16},
            "pick":{"type":"array","maxItems":16,"items":{"type":"string"}}}
        }},"return":{"type":"object","description":"Optional instead of pick. Map labels to raw outputs, e.g. {\"job\":\"@0\",\"page\":\"@1/page_id\"}.","minProperties":1,"maxProperties":16,"additionalProperties":{"type":"string"}},
        "parallel":{"type":"boolean","description":"Run independent adjacent reads in pairs. Both may run on error."},
        "continue_on_error":{"type":"boolean","default":true}}),
        &["steps"],
        true,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    #[serde(rename = "as")]
    alias: Option<String>,
    name: String,
    arguments: Map<String, Value>,
    pick: Option<Vec<String>>,
}

impl Step {
    fn parse(value: &Value) -> Result<Self, ToolFailure> {
        let invalid = ToolFailure::invalid_argument;
        if !value.is_object() || value.get("as").is_some_and(Value::is_null) {
            return Err(invalid("Expected a step object."));
        }
        let step = Self::deserialize(value)
            .map_err(|_| invalid("Expected name, arguments and optional pick."))?;
        if !READS.contains(&step.name.as_str())
            || !BUSINESS_TOOLS.iter().any(|tool| {
                tool.name == step.name
                    && tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)
            })
        {
            return Err(ToolFailure::invalid_argument(format!(
                "Only these read tools can be chained: {}.",
                READS.join(", ")
            )));
        }
        if step.pick.as_ref().is_some_and(|keys| keys.len() > 16)
            || value.get("pick").is_some_and(Value::is_null)
        {
            return Err(invalid("pick must list up to 16 output keys."));
        }
        if step.arguments.len() > 16 {
            return Err(invalid("At most 16 arguments per step."));
        }
        reject_reserved_top_level_keys(&step.arguments)?;
        Ok(step)
    }

    fn resolve(&mut self, results: &[Value], aliases: &Aliases) -> Result<(), ToolFailure> {
        for value in self.arguments.values_mut() {
            if let Some(path) = value.as_str().filter(|s| s.starts_with('@')) {
                let missing = || {
                    ToolFailure::invalid_argument(
                        "Expected @step/path to a previous scalar result.",
                    )
                };
                let scalar = lookup(path, results, aliases)
                    .filter(|v| v.is_string() || v.is_number() || v.is_boolean())
                    .ok_or_else(missing)?;
                if scalar.as_str().is_some_and(|s| s.len() > 4096) {
                    return Err(missing());
                }
                *value = scalar.clone();
            }
        }
        if serde_json::to_vec(&self.arguments).map_or(true, |b| b.len() > MAX_TOOL_ARGUMENT_BYTES) {
            return Err(ToolFailure::invalid_argument(
                "Resolved arguments too large.",
            ));
        }
        Ok(())
    }
}

type Aliases = BTreeMap<String, usize>;

fn identifier(s: &str) -> bool {
    s.len() <= 32
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn reference<'a>(path: &'a str, aliases: &Aliases) -> Option<(usize, &'a str)> {
    let raw = path.strip_prefix('@')?;
    let key = raw.split_once('/').map_or(raw, |(key, _)| key);
    let index = aliases.get(key).copied().or_else(|| key.parse().ok())?;
    Some((index, &raw[key.len()..]))
}

fn lookup<'a>(path: &str, results: &'a [Value], aliases: &Aliases) -> Option<&'a Value> {
    let (index, pointer) = reference(path, aliases)?;
    results.get(index)?.pointer(pointer)
}

fn summarize(step: &Step, result: &mut Value) {
    let keys: &[&str] = match (
        step.name.as_str(),
        step.arguments.get("action").and_then(Value::as_str),
    ) {
        ("workspace_explorer", Some("list")) => &["id", "name", "role", "can_create_project"],
        ("workspace_explorer", Some("projects")) => &["id", "name", "role", "draft", "published"],
        ("refresh_monitor", Some("list")) => &[
            "id",
            "profile_id",
            "enabled",
            "interval_seconds",
            "next_due_at",
            "last_success_at",
            "last_failure_at",
        ],
        ("refresh_monitor", Some("runs")) => &[
            "id",
            "status",
            "scheduled_for",
            "finished_at",
            "source_rows",
            "draft_version_id",
            "error_code",
        ],
        ("runtime_state_get", _) => {
            if let Some(fields) = result.as_object_mut() {
                fields.remove("plan");
                fields.remove("materialization_token");
                fields.insert("version_id".into(), step.arguments["version_id"].clone());
            }
            return;
        }
        _ => return,
    };
    if let Some(items) = result.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(fields) = item.as_object_mut() {
                fields.retain(|key, _| keys.contains(&key.as_str()));
            }
        }
    }
}

fn at(index: usize, failure: ToolFailure) -> ToolFailure {
    ToolFailure::new(failure.code, format!("Step {index}: {}", failure.message))
}

fn failure_value(failure: &ToolFailure) -> Value {
    json!({"error": {"code": failure.code, "message": failure.message}})
}

impl DataVizMcpService {
    async fn read_step(
        &self,
        i: usize,
        step: &Step,
        token: &str,
        keep_going: bool,
    ) -> Result<(Value, bool), ToolFailure> {
        let outcome = self.dispatch_tool(&step.name, &step.arguments, token).await;
        match outcome.map_err(|failure| failure.with_usage(usage(&step.name))) {
            Ok(result) => self
                .checked_step(i, step, result, token)
                .map(|v| (v, false)),
            Err(failure) if keep_going => Ok((failure_value(&at(i, failure)), true)),
            Err(failure) => Err(at(i, failure)),
        }
    }

    fn checked_step(
        &self,
        i: usize,
        step: &Step,
        result: Value,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        assert_output_safe(&result, Some(token))?;
        if !sdk_result_fits(&result)? {
            return Err(at(
                i,
                ToolFailure::new("MCP_RESPONSE_TOO_LARGE", "Reduce the requested page size."),
            ));
        }
        if let Some(keys) = &step.pick
            && keys.iter().any(|key| result.get(key).is_none())
        {
            return Err(at(
                i,
                ToolFailure::invalid_argument(
                    "Unknown pick key. Omit pick to see available fields.",
                ),
            ));
        }
        Ok(result)
    }

    pub(super) async fn chain(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let inputs = args
            .get("steps")
            .and_then(Value::as_array)
            .filter(|s| {
                args.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "steps" | "return" | "parallel" | "continue_on_error"
                    )
                }) && (1..=MAX_STEPS).contains(&s.len())
            })
            .ok_or_else(|| {
                ToolFailure::invalid_argument(
                    "Expected steps (1-6 reads), optional return and parallel.",
                )
            })?;
        let mut steps = inputs
            .iter()
            .enumerate()
            .map(|(i, v)| Step::parse(v).map_err(|e| at(i, e)))
            .collect::<Result<Vec<_>, _>>()?;
        let parallel = match args.get("parallel") {
            Some(Value::Bool(b)) => *b,
            None => false,
            _ => return Err(ToolFailure::invalid_argument("parallel must be boolean.")),
        };
        let keep_going = match args.get("continue_on_error") {
            Some(Value::Bool(b)) => *b,
            None => true,
            _ => {
                return Err(ToolFailure::invalid_argument(
                    "continue_on_error must be boolean.",
                ));
            }
        };
        let mut aliases = Aliases::new();
        let mut dependent = Vec::new();
        let mut referenced = Vec::new();
        for (i, step) in steps.iter().enumerate() {
            let mut needs_previous = false;
            let mut sources = Vec::new();
            for path in step
                .arguments
                .values()
                .filter_map(Value::as_str)
                .filter(|s| s.starts_with('@'))
            {
                let (index, _) = reference(path, &aliases)
                    .filter(|(n, _)| *n < i)
                    .ok_or_else(|| {
                        at(
                            i,
                            ToolFailure::invalid_argument("Reference a previous step."),
                        )
                    })?;
                if !path.contains('/') {
                    return Err(at(
                        i,
                        ToolFailure::invalid_argument("Arguments require @step/path to a scalar."),
                    ));
                }
                needs_previous |= index + 1 == i;
                sources.push(index);
            }
            dependent.push(needs_previous);
            referenced.push(sources);
            if let Some(alias) = &step.alias
                && (!identifier(alias) || aliases.insert(alias.clone(), i).is_some())
            {
                return Err(at(
                    i,
                    ToolFailure::invalid_argument("Expected a unique step alias."),
                ));
            }
        }
        let projection = match args.get("return") {
            None => None,
            Some(Value::Object(fields))
                if (1..=16).contains(&fields.len())
                    && steps.iter().all(|s| s.pick.is_none())
                    && fields.iter().all(|(key, path)| {
                        identifier(key)
                            && path
                                .as_str()
                                .and_then(|p| reference(p, &aliases))
                                .is_some_and(|(i, _)| i < steps.len())
                    }) =>
            {
                Some(fields)
            }
            _ => {
                return Err(ToolFailure::invalid_argument(
                    "Use return with 1-16 labels mapped to @step/path, without pick.",
                ));
            }
        };
        let mut results = Vec::new();
        let mut failed = Vec::new();
        let blocker =
            |i: usize, failed: &[bool]| referenced[i].iter().copied().find(|&j| failed[j]);
        while results.len() < steps.len() {
            let i = results.len();
            if let Some(j) = blocker(i, &failed) {
                results.push(failure_value(&ToolFailure::new(
                    "MCP_DEPENDENCY_FAILED",
                    format!("Step {i}: depends on failed step {j}."),
                )));
                failed.push(true);
                continue;
            }
            steps[i].resolve(&results, &aliases).map_err(|e| at(i, e))?;
            if parallel && dependent.get(i + 1) == Some(&false) && blocker(i + 1, &failed).is_none()
            {
                steps[i + 1]
                    .resolve(&results, &aliases)
                    .map_err(|e| at(i + 1, e))?;
                let (first, second) = tokio::try_join!(
                    self.read_step(i, &steps[i], token, keep_going),
                    self.read_step(i + 1, &steps[i + 1], token, keep_going)
                )?;
                for (value, failure) in [first, second] {
                    results.push(value);
                    failed.push(failure);
                }
            } else {
                let (value, failure) = self.read_step(i, &steps[i], token, keep_going).await?;
                results.push(value);
                failed.push(failure);
            }
        }
        if let Some(fields) = projection {
            let mut output = Map::new();
            for (key, path) in fields {
                let path = path.as_str().unwrap_or_default();
                let value = match reference(path, &aliases) {
                    Some((index, _)) if failed[index] => Some(&results[index]),
                    _ => lookup(path, &results, &aliases),
                }
                .ok_or_else(|| {
                    ToolFailure::invalid_argument(
                        "Missing return path. Omit return to inspect results.",
                    )
                })?;
                output.insert(key.clone(), value.clone());
            }
            return Ok(Value::Object(output));
        }
        for ((step, result), _) in steps
            .iter()
            .zip(&mut results)
            .zip(&failed)
            .filter(|(_, failure)| !**failure)
        {
            if let (Some(keys), Some(fields)) = (&step.pick, result.as_object_mut()) {
                fields.retain(|key, _| keys.contains(key));
            } else if matches!(self.tools_mode, ToolsMode::Adaptive | ToolsMode::Code) {
                summarize(step, result);
            }
        }
        Ok(json!({"results":results}))
    }
}
