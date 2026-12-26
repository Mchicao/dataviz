mod demo;

use dataviz_mcp::DataVizMcpService;
use demo::{Adapter, Options};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::process::ExitCode;
use std::sync::Arc;

const COMMON: &[&str] = &[
    "analysis_context",
    "analysis_query",
    "analysis_get_snapshot",
    "analysis_replay",
    "knowledge_search",
    "knowledge_get_document",
];
const HEALTHCARE: &[&str] = &[
    "inspect_project",
    "inspect_semantic_element",
    "search_semantic_elements",
    "analysis_propose_dashboard",
];

fn tools(healthcare: bool) -> Vec<Tool> {
    let mut catalog: Vec<_> = DataVizMcpService::tools()
        .into_iter()
        .filter(|t| {
            COMMON.contains(&t.name.as_ref())
                || (healthcare && HEALTHCARE.contains(&t.name.as_ref()))
        })
        .collect();
    for (name, required, extra) in [
        (
            "analysis_get_snapshot",
            "snapshot_id",
            json!({"snapshot_id":{"type":"string"}}),
        ),
        (
            "analysis_replay",
            "snapshot_id",
            json!({"snapshot_id":{"type":"string"}}),
        ),
        (
            "inspect_semantic_element",
            "target",
            json!({"target":{"type":"string"},"name":{"type":"string"},"entity":{"type":"string"}}),
        ),
        (
            "search_semantic_elements",
            "target",
            json!({"target":{"type":"string"},"query":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}}),
        ),
    ] {
        if !healthcare && !COMMON.contains(&name) {
            continue;
        }
        let mut properties = json!({"project_id":{"type":"string"},"version_id":{"type":"string"}});
        properties
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let schema = json!({"type":"object","properties":properties,"required":["project_id",required],"additionalProperties":false});
        catalog.push(Tool::new(
            name,
            format!("Synthetic demo {}", name.replace('_', " ")),
            schema.as_object().unwrap().clone(),
        ));
    }
    for item in &mut catalog {
        if item.name == "analysis_query" {
            item.input_schema = Arc::new(json!({"type":"object","properties":{"project_id":{"type":"string"},"version_id":{"type":"string"},"query":{"type":"object"}},"required":["project_id","query"],"additionalProperties":false}).as_object().unwrap().clone());
        }
    }
    catalog
}

fn failure(code: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(code.to_owned())])
}

struct Demo {
    catalog: Vec<Tool>,
    adapter: Adapter,
}

impl ServerHandler for Demo {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "dataviz-synthetic-demo",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Use only the synthetic project. Dashboard proposals require approval.",
            )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.catalog.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(tool) = self.catalog.iter().find(|tool| tool.name == request.name) else {
            return Err(ErrorData::method_not_found::<CallToolRequestMethod>());
        };
        let arguments = request.arguments.unwrap_or_default();
        if !tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|fields| arguments.keys().all(|key| fields.contains_key(key)))
        {
            return Ok(failure("MCP_INVALID_ARGUMENT").into());
        }
        let result = match self.adapter.invoke(&request.name, arguments).await {
            Ok(data) => CallToolResult::structured(data),
            Err(code) => failure(&code),
        };
        Ok(result.into())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some(options) = Options::parse(std::env::args_os().skip(1)) else {
        return ExitCode::FAILURE;
    };
    let catalog = tools(options.healthcare);
    let Ok(adapter) = Adapter::start(options).await else {
        return ExitCode::FAILURE;
    };
    let server = Demo { catalog, adapter };
    let Ok(running) = server.serve(rmcp::transport::stdio()).await else {
        return ExitCode::FAILURE;
    };
    if running.waiting().await.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[test]
fn synthetic_catalogs_are_closed_and_do_not_expose_publication() {
    for healthcare in [true, false] {
        let catalog = tools(healthcare);
        assert_eq!(catalog.len(), if healthcare { 10 } else { 6 });
        let mut expected = COMMON.to_vec();
        if healthcare {
            expected.extend_from_slice(HEALTHCARE);
        }
        expected.sort_unstable();
        let mut listed: Vec<&str> = catalog.iter().map(|t| t.name.as_ref()).collect();
        listed.sort_unstable();
        assert_eq!(listed, expected);
        assert!(
            catalog
                .iter()
                .all(|t| t.input_schema["additionalProperties"] == false)
        );
    }
}
