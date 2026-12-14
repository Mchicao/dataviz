use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

struct Client {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<String>,
}
impl Client {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dataviz-mcp"))
            .arg("--fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output: receiver,
        }
    }
    fn send(&mut self, value: Value) {
        writeln!(self.input, "{value}").unwrap();
        self.input.flush().unwrap();
    }
    fn rpc(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let line = self
            .output
            .recv_timeout(Duration::from_secs(15))
            .expect("Server response deadline");
        let value: Value = serde_json::from_str(&line).expect("stdout must contain only JSON-RPC");
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id);
        value
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn stdio_wire_contract() {
    let mut client = Client::spawn();
    let initialized = client.rpc(1,"initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"parity-test","version":"1"}}));
    assert!(initialized.get("error").is_none(), "{initialized}");
    assert_eq!(initialized["result"]["protocolVersion"], "2025-03-26");
    let capabilities = &initialized["result"]["capabilities"];
    assert!(capabilities.get("tools").is_some());
    assert!(capabilities.get("prompts").is_none());
    assert!(capabilities.get("resources").is_none());
    assert_ne!(capabilities["tools"]["listChanged"], true);
    client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let listed = client.rpc(2, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    for tool in tools {
        assert!(tool["description"].is_string());
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        let properties = tool["inputSchema"]["properties"].as_object().unwrap();
        let expected = if tool["name"] == "analysis_query" {
            vec!["project_id", "query", "version_id"]
        } else {
            assert_eq!(tool["name"], "inspect_project");
            vec!["project_id"]
        };
        assert_eq!(properties.len(), expected.len());
        for key in expected {
            assert!(properties.contains_key(key));
        }
        assert_eq!(
            tool["inputSchema"]["required"],
            if tool["name"] == "analysis_query" {
                json!(["project_id", "query"])
            } else {
                json!(["project_id"])
            }
        );
    }
    let inspection = client.rpc(
        3,
        "tools/call",
        json!({"name":"inspect_project","arguments":{"project_id":"fixture-project"}}),
    );
    assert_eq!(inspection["result"]["isError"], false);
    assert_eq!(
        inspection["result"]["structuredContent"]["head"]["version_number"],
        1
    );
    let analysis = client.rpc(4,"tools/call",json!({"name":"analysis_query","arguments":{"project_id":"fixture-project","version_id":"fixture-v1","query":{"from_datasource":"orders","select":[{"alias":"total","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"orders","name":"amount"}]}}],"limit":1}}}));
    assert_eq!(analysis["result"]["isError"], false);
    assert_eq!(
        analysis["result"]["structuredContent"]["rows"],
        json!([{"total":60.0}])
    );
    let text: Value =
        serde_json::from_str(analysis["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, analysis["result"]["structuredContent"]);
    assert_eq!(analysis["result"]["content"][0]["type"], "text");
    for (id, name, args) in [
        (
            5,
            "inspect_project",
            json!({"project_id":"fixture-project","tenant_id":"forged"}),
        ),
        (
            6,
            "analysis_query",
            json!({"project_id":"fixture-project","query":{"raw_sql":"select 1"}}),
        ),
    ] {
        let rejected = client.rpc(id, "tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(rejected["result"]["isError"], true);
        assert!(rejected.get("error").is_none());
        assert!(
            rejected["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("MCP_INVALID_ARGUMENT:")
        );
    }
    let unknown = client.rpc(7, "tools/call", json!({"name":"unknown","arguments":{}}));
    assert_eq!(unknown["error"]["code"], -32601);
    assert!(unknown.get("result").is_none());
    let extra_analysis = client.rpc(8, "tools/call", json!({
        "name":"analysis_query", "arguments":{
            "project_id":"fixture-project", "tenant_id":"forged", "query":{
                "from_datasource":"orders", "select":[{
                    "alias":"amount", "expression":{"kind":"field_ref","entity":"orders","name":"amount"}
                }]
            }
        }
    }));
    assert_eq!(extra_analysis["result"]["isError"], true);
    assert!(extra_analysis.get("error").is_none());
    println!(
        "INITIALIZE={initialized}\nTOOLS_LIST={listed}\nANALYSIS_QUERY={analysis}\nUNKNOWN_TOOL={unknown}"
    );
}
