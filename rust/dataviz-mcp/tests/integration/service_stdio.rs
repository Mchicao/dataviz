use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const SECRET_TOKEN: &str = "oidc-jwt-secret-should-never-leak-9911";

struct RecordedRequest {
    method: String,
    target: String,
    authorization: Option<String>,
    idempotency_key: Option<String>,
    body: String,
}

type RouteResponder = Arc<
    dyn Fn(&str, &str, Option<&str>, &str) -> (u16, Vec<(&'static str, String)>, String, u64)
        + Send
        + Sync,
>;

fn start_mock_http(
    responder: RouteResponder,
) -> (
    String,
    Arc<Mutex<Vec<RecordedRequest>>>,
    std::thread::JoinHandle<()>,
) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_ref = Arc::clone(&recorded);
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tx.send(format!("http://127.0.0.1:{}", addr.port())).unwrap();
            loop {
                let (mut stream, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                let responder = Arc::clone(&responder);
                let recorded_ref = Arc::clone(&recorded_ref);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = header_text.split("\r\n");
                    let request_line = lines.next().unwrap_or("");
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("").to_string();
                    let mut headers: HashMap<String, String> = HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let content_len = headers
                        .get("content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..buf.len().min(header_end + content_len)],
                    )
                    .to_string();
                    let auth = headers.get("authorization").cloned();
                    recorded_ref.lock().unwrap().push(RecordedRequest {
                        method: method.clone(),
                        target: target.clone(),
                        authorization: auth.clone(),
                        idempotency_key: headers.get("idempotency-key").cloned(),
                        body: body.clone(),
                    });
                    let (status, extra_headers, resp_body, delay_ms) =
                        responder(&method, &target, auth.as_deref(), &body);
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    let reason = match status {
                        200 => "OK",
                        201 => "Created",
                        302 => "Found",
                        400 => "Bad Request",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        409 => "Conflict",
                        413 => "Payload Too Large",
                        503 => "Service Unavailable",
                        _ => "Error",
                    };
                    let mut head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp_body.len()
                    );
                    for (k, v) in extra_headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(resp_body.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
    });
    let base_url = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    (base_url, recorded, handle)
}

struct McpStdioClient {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<String>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl McpStdioClient {
    fn spawn(envs: &[(&str, &str)], args: &[&str]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dataviz-mcp"));
        cmd.args(args);
        cmd.env_remove("DATAVIZ_MCP_SERVICE_URL");
        cmd.env_remove("DATAVIZ_MCP_OIDC_TOKEN");
        cmd.env_remove("DATAVIZ_MCP_OIDC_TOKEN_FILE");
        cmd.env_remove("DATAVIZ_MCP_TIMEOUT_MS");
        cmd.env_remove("DATAVIZ_MCP_MAX_UPSTREAM_BYTES");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(text) => {
                        if sender.send(text).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let stderr_ref = Arc::clone(&stderr_lines);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                match line {
                    Ok(text) => stderr_ref.lock().unwrap().push(text),
                    Err(_) => break,
                }
            }
        });
        Self {
            child,
            input,
            output: receiver,
            stderr_lines,
        }
    }

    fn send(&mut self, value: Value) {
        writeln!(self.input, "{value}").unwrap();
        self.input.flush().unwrap();
    }

    fn recv_response(&mut self) -> Value {
        let line = self
            .output
            .recv_timeout(Duration::from_secs(10))
            .expect("MCP server response deadline");
        assert!(!line.contains(SECRET_TOKEN));
        let value: Value = serde_json::from_str(&line).expect("stdout must contain valid JSON-RPC");
        assert_eq!(value["jsonrpc"], "2.0");
        value
    }

    fn rpc(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let value = self.recv_response();
        assert_eq!(value["id"], id);
        value
    }

    fn initialize(&mut self) -> Value {
        let init = self.rpc(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "rust-service-test", "version": "1"}
            }),
        );
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        init
    }
}

impl Drop for McpStdioClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_failure(result: &Value, code: &str, retryable: bool) {
    assert_eq!(result["isError"], true);
    let content = &result["structuredContent"];
    assert_eq!(
        (&content["code"], &content["retryable"]),
        (&json!(code), &json!(retryable))
    );
    assert_eq!(
        result["content"][0]["text"],
        format!("{code}: {}", content["message"].as_str().unwrap())
    );
    assert!(!result.to_string().contains(SECRET_TOKEN));
}

#[test]
fn tool_protocol_errors_and_retry_hints_follow_the_dispatched_operation() {
    let (url, recorded, _server) =
        start_mock_http(Arc::new(|_, _, _, _| (429, vec![], "{}".into(), 0)));
    let mut service = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &url),
            ("DATAVIZ_MCP_OIDC_TOKEN", "privatecredential"),
        ],
        &["--tools-mode=compact"],
    );
    let mut fixture = McpStdioClient::spawn(&[], &["--fixture"]);
    for (client, hint) in [(&mut service, "tool_search"), (&mut fixture, "tools/list")] {
        client.initialize();
        for (id, arguments) in [
            (2, json!(SECRET_TOKEN)),
            (3, json!([])),
            (4, json!(1)),
            (5, json!(false)),
        ] {
            let response = client.rpc(
                id,
                "tools/call",
                json!({"name":"inspect_project", "arguments":arguments}),
            );
            assert_eq!(response["error"]["code"], -32602);
            assert!(response.get("result").is_none());
        }
        let unknown = client.rpc(6, "tools/call", json!({"name":"nonexistent_tool"}));
        assert_eq!(unknown["error"]["code"], -32601);
        let message = unknown["error"]["message"].as_str().unwrap();
        assert!(message.contains("nonexistent_tool") && message.contains(hint));
        let method = client.rpc(7, "unknown/method", json!({}));
        assert_eq!(method["error"]["code"], -32601);
        let invalid = client.rpc(
            8,
            "tools/call",
            json!({"name":"inspect_project","arguments":{}}),
        );
        assert_failure(&invalid["result"], "MCP_INVALID_ARGUMENT", false);
    }
    let hidden = service.rpc(9, "tools/call", json!({"name":"get_privatecredential"}));
    assert_eq!(hidden["error"]["code"], -32601);
    assert!(!hidden.to_string().contains("privatecredential"));
    assert!(recorded.lock().unwrap().is_empty());
    for (id, name, retryable) in [
        (10, "validate_operations", true),
        (11, "request_authoring_proposal", false),
    ] {
        let response = service.rpc(
            id,
            "tools/call",
            json!({"name":"tool_call","arguments":{"name":name,"arguments":{"project_id":"p"}}}),
        );
        assert_failure(&response["result"], "MCP_RATE_LIMITED", retryable);
    }
    assert_eq!(recorded.lock().unwrap().len(), 2);
}

fn synthetic_telemetry_authoring() -> Value {
    let mut extra_fields = Vec::new();
    for idx in 0..12 {
        extra_fields.push(json!({
            "name": format!("metric_dim_{idx:02}"),
            "data_type": "string",
            "hidden": false,
            "description": format!("Synthetic telemetry attribute {idx:02}")
        }));
    }
    let mut fields = vec![
        json!({"name": "service_tier", "data_type": "string", "hidden": false, "description": "Edge routing tier"}),
        json!({"name": "latency_ms", "data_type": "decimal", "hidden": false, "description": "Observed request latency"}),
    ];
    fields.extend(extra_fields);

    json!({
        "published_version": "ver-100",
        "head": {
            "id": "ver-101",
            "version_number": 2,
            "checksum": "a".repeat(64),
            "semantic": {
                "schema_version": "1.0.0",
                "name": "Telemetry Observability",
                "entities": [{"name": "telemetry_events", "description": "Edge spans", "hidden": false, "fields": fields}],
                "metrics": [{"name": "avg_latency", "entity": "telemetry_events", "data_type": "decimal", "hidden": false, "description": "Average edge latency"}],
                "parameters": [{"name": "window_minutes", "data_type": "integer"}],
                "filters": [{"name": "prod_only"}],
                "relationships": [],
                "rls_intents": [{"name": "tier_rls"}]
            },
            "presentation": {
                "schema_version": "1.0.0",
                "doc_id": "doc-telemetry",
                "pages": [{"page_id": "pg-1", "name": "Service Health", "visuals": [{"visual_id": "v1"}, {"visual_id": "v2"}]}]
            },
            "interaction": {
                "schema_version": "1.0.0",
                "pages": [{"page_id": "pg-1"}],
                "global_filters": []
            }
        },
        "history": [
            {"id": "ver-101", "version_number": 2, "checksum": "a".repeat(64), "parent_version_id": "ver-100", "created_by": "svc", "message": "head", "created_at": "2026-11-12T00:00:00Z"},
            {"id": "ver-100", "version_number": 1, "checksum": "b".repeat(64), "parent_version_id": null, "created_by": "svc", "message": "init", "created_at": "2026-11-11T00:00:00Z"}
        ]
    })
}

#[test]
fn analysis_context_pages_round_trip_wide_schema_over_stdio() {
    let fields: Vec<_> = (0..31)
        .map(|index| {
            json!({
                "name": format!("field_{index:02}"),
                "data_type": "integer",
                "description": "界".repeat(500),
                "hidden": index % 2 == 0
            })
        })
        .collect();
    let mut authoring = synthetic_telemetry_authoring();
    authoring["head"]["semantic"]["entities"][0]["fields"] = json!(&fields);
    let mut oversized = authoring.clone();
    oversized["head"]["semantic"]["entities"][0]["fields"][0]["description"] =
        json!("x".repeat(70_000));
    let responder: RouteResponder = Arc::new(move |method, target, auth, _| {
        assert_eq!(
            auth,
            Some(concat!("Bearer ", "oidc-jwt-secret-should-never-leak-9911"))
        );
        match (method, target) {
            ("GET", "/api/projects/wide/authoring?part=semantic") => {
                (200, vec![], authoring.to_string(), 0)
            }
            ("GET", "/api/projects/oversized/authoring?part=semantic") => {
                (200, vec![], oversized.to_string(), 0)
            }
            _ => (404, vec![], "{}".into(), 0),
        }
    });
    let (base_url, recorded, _server) = start_mock_http(responder);
    let mut client = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ],
        &["--tools-mode", "adaptive"],
    );
    client.initialize();
    let listed = client.rpc(2, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let context = tools
        .iter()
        .find(|tool| tool["name"] == "analysis_context")
        .unwrap();
    let properties = &context["inputSchema"]["properties"];
    assert_eq!(properties["limit"]["maximum"], 100);
    assert_eq!(properties["offset"]["type"], "integer");
    assert!(
        properties["section"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("fields"))
    );

    let mut id = 2;
    let mut call = |arguments| {
        id += 1;
        client.rpc(
            id,
            "tools/call",
            json!({"name": "analysis_context", "arguments": arguments}),
        )["result"]
            .clone()
    };
    let full = call(json!({"project_id": "wide"}));
    assert_failure(&full, "MCP_RESPONSE_TOO_LARGE", false);
    let entities = call(json!({"project_id": "wide", "section": "entities"}));
    let headers = &entities["structuredContent"];
    assert_eq!(
        headers["items"],
        json!([{"name": "telemetry_events", "description": "Edge spans", "hidden": false}])
    );
    assert_eq!(headers["next_offset"], Value::Null);
    let version = &headers["version_id"];
    assert_eq!(version, "ver-101");

    let metadata =
        call(json!({"project_id": "wide", "section": "metadata", "version_id": version}));
    assert_eq!(
        metadata["structuredContent"]["items"],
        json!([{"name": "Telemetry Observability", "schema_version": "1.0.0"}])
    );
    let expected = synthetic_telemetry_authoring();
    for section in [
        "metrics",
        "relationships",
        "parameters",
        "filters",
        "rls_intents",
    ] {
        let result = call(json!({"project_id": "wide", "section": section, "version_id": version}));
        let page = &result["structuredContent"];
        assert_eq!(page["items"], expected["head"]["semantic"][section]);
        assert_eq!(page["next_offset"], Value::Null);
    }

    let limited = call(
        json!({"project_id": "wide", "section": "fields", "entity": "telemetry_events", "limit": 1}),
    );
    assert_eq!(limited["structuredContent"]["items"], json!(&fields[..1]));
    assert_eq!(limited["structuredContent"]["next_offset"], 1);

    let mut offset = 0;
    let mut recovered = Vec::new();
    loop {
        let result = call(json!({
            "project_id": "wide", "section": "fields", "entity": "telemetry_events",
            "version_id": version, "offset": offset, "limit": 100
        }));
        assert_eq!(result["isError"], false, "{result}");
        assert!(serde_json::to_vec(&result).unwrap().len() < 65_536);
        let page = &result["structuredContent"];
        assert_eq!(page["offset"], offset);
        assert_eq!(page["version_id"], *version);
        assert_eq!(page["total"], fields.len());
        let items = page["items"].as_array().unwrap();
        assert!(!items.is_empty());
        recovered.extend_from_slice(items);
        let Some(next) = page["next_offset"].as_u64() else {
            assert_eq!(page["next_offset"], Value::Null);
            break;
        };
        assert_eq!(next as usize, recovered.len());
        offset = next;
        assert!(offset < fields.len() as u64);
    }
    assert!(offset > 0);
    assert_eq!(recovered, fields);

    let before_invalid = recorded.lock().unwrap().len();
    for args in [
        json!({"project_id": "wide", "limit": 1}),
        json!({"project_id": "wide", "section": "unknown"}),
        json!({"project_id": "wide", "section": "fields"}),
        json!({"project_id": "wide", "section": "fields", "entity": ""}),
        json!({"project_id": "wide", "section": null}),
        json!({"project_id": "wide", "section": "metrics", "entity": "telemetry_events"}),
        json!({"project_id": "wide", "section": "entities", "limit": 101}),
        json!({"project_id": "wide", "section": "entities", "limit": 1.5}),
        json!({"project_id": "wide", "section": "entities", "offset": -1}),
        json!({"project_id": "wide", "section": "entities", "offset": 4_294_967_296u64, "version_id": version}),
        json!({"project_id": "wide", "section": "fields", "entity": "telemetry_events", "offset": 1}),
    ] {
        let result = call(args);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("MCP_INVALID_ARGUMENT:")
        );
    }
    assert_eq!(recorded.lock().unwrap().len(), before_invalid);
    let past_end = call(
        json!({"project_id": "wide", "section": "fields", "entity": "telemetry_events", "offset": fields.len() + 1, "version_id": version}),
    );
    assert!(
        past_end["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_INVALID_ARGUMENT:")
    );
    let oversized =
        call(json!({"project_id": "oversized", "section": "fields", "entity": "telemetry_events"}));
    assert_failure(&oversized, "MCP_RESPONSE_TOO_LARGE", false);
}

#[test]
fn compact_discovery_is_stable_bounded_and_preserves_business_schemas() {
    let env = [
        ("DATAVIZ_MCP_SERVICE_URL", "http://127.0.0.1:1"),
        ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
    ];
    let mut compact = McpStdioClient::spawn(&env, &[]);
    let mut full = McpStdioClient::spawn(&env, &["--tools-mode=full"]);
    let init = compact.initialize();
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("tool_search")
    );
    let full_init = full.initialize();
    assert!(
        !full_init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("tool_search")
    );
    let initial = compact.rpc(2, "tools/list", json!({}));
    let complete = full.rpc(2, "tools/list", json!({}));
    let tools = initial["result"]["tools"].as_array().unwrap();
    let all = complete["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert_eq!(all.len(), 38);
    assert!(serde_json::to_vec(tools).unwrap().len() * 2 < serde_json::to_vec(all).unwrap().len());
    for (index, tool) in all.iter().enumerate() {
        let reply = compact.rpc(
            3 + index as u64,
            "tools/call",
            json!({
                "name":"tool_search", "arguments":{"query":tool["name"]}
            }),
        );
        assert_eq!(reply["result"]["structuredContent"]["tools"], json!([tool]));
    }
    let disabled = full.rpc(
        50,
        "tools/call",
        json!({
            "name":"tool_search", "arguments":{"query":"bookmark"}
        }),
    );
    assert!(disabled.get("error").is_some());
    for (index, (arguments, error)) in [
        (
            json!({"name":"tool_call","arguments":{}}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"name":"tool_search","arguments":{}}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"name":"publish","arguments":{}}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"name":"workspaces_list","arguments":[]}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"name":"workspaces_list","arguments":{},"extra":true}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            json!({"name":"workspaces_list","arguments":{"tenant_id":"foreign"}}),
            "MCP_IDENTITY_SPOOF_REJECTED",
        ),
        (
            json!({"name":"preview_operations","arguments":{"confirm_high_cost":true}}),
            "MCP_SERVER_DERIVED_REJECTED",
        ),
        (
            json!({"name":"inspect_project","arguments":{"project_id":"x".repeat(65_536)}}),
            "MCP_INVALID_ARGUMENT",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let result = compact.rpc(
            60 + index as u64,
            "tools/call",
            json!({"name":"tool_call","arguments":arguments}),
        );
        assert_eq!(result["result"]["isError"], true);
        assert!(
            result["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with(error)
        );
    }
    assert_eq!(
        compact.rpc(99, "tools/list", json!({}))["result"],
        initial["result"]
    );
}

#[test]
fn bookmark_actions_preserve_routes_and_reject_mixed_arguments_before_http() {
    let responder: RouteResponder =
        Arc::new(|_, _, _, _| (200, vec![], r#"{"ok":true}"#.into(), 0));
    let (base_url, recorded, _server) = start_mock_http(responder);
    let mut client = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ],
        &[],
    );
    client.initialize();
    let search = client.rpc(
        2,
        "tools/call",
        json!({"name":"tool_search","arguments":{"query":"marcadores"}}),
    );
    let tools = search["result"]["structuredContent"]["tools"]
        .as_array()
        .unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "manage_bookmarks");
    assert_eq!(tools[0]["annotations"]["destructiveHint"], true);
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["action"]["enum"],
        json!(["list", "get", "create", "update", "share", "delete"])
    );
    let mut id = 2;
    let mut call = |mut args: Value| {
        id += 1;
        args["version_id"] = json!("v1");
        client.rpc(
            id,
            "tools/call",
            json!({"name":"tool_call", "arguments":{
                "name":"manage_bookmarks","arguments":args
            }}),
        )
    };
    for args in [
        json!({}),
        json!({"action":"remove","bookmark_id":"b1"}),
        json!({"action":"delete"}),
        json!({"action":"delete","bookmark_id":"b1","shared_with":["bob"]}),
        json!({"action":"get","bookmark_id":"../b1"}),
        json!({"action":"list","limit":101}),
        json!({"action":"list","include_shared":"false"}),
        json!({"action":"create","name":"Missing page","state":{}}),
        json!({"action":"update","bookmark_id":"b1"}),
        json!({"action":"update","bookmark_id":"b1","state":{"target_page_id":"page","raw_sql":"x"}}),
        json!({"action":"share","bookmark_id":"b1","visibility":"shared"}),
        json!({"action":"share","bookmark_id":"b1","visibility":"private","shared_with":["bob"]}),
        json!({"action":"list","tenant_id":"foreign"}),
    ] {
        assert_eq!(call(args)["result"]["isError"], true);
    }
    assert!(recorded.lock().unwrap().is_empty());
    for (args, method, suffix, expected_body) in [
        (
            json!({"action":"list","include_shared":false,"limit":3}),
            "GET",
            "?include_shared=false&limit=3",
            Value::Null,
        ),
        (
            json!({"action":"create","name":"West","state":{"target_page_id":"page"}}),
            "POST",
            "",
            json!({"name":"West","state":{"target_page_id":"page"}}),
        ),
        (
            json!({"action":"get","bookmark_id":"b1"}),
            "GET",
            "/b1",
            Value::Null,
        ),
        (
            json!({"action":"update","bookmark_id":"b1","description":null}),
            "PATCH",
            "/b1",
            json!({"description":null}),
        ),
        (
            json!({"action":"share","bookmark_id":"b1","visibility":"shared","shared_with":["bob"]}),
            "POST",
            "/b1/share",
            json!({"visibility":"shared","shared_with":["bob"]}),
        ),
        (
            json!({"action":"delete","bookmark_id":"b1"}),
            "DELETE",
            "/b1",
            Value::Null,
        ),
    ] {
        assert_eq!(
            call(args)["result"]["structuredContent"],
            json!({"ok":true})
        );
        let request = recorded.lock().unwrap().pop().unwrap();
        assert_eq!(request.method, method);
        assert_eq!(
            request.target,
            format!("/api/versions/v1/bookmarks{suffix}")
        );
        assert_eq!(
            request.authorization.unwrap(),
            format!("Bearer {SECRET_TOKEN}")
        );
        if expected_body.is_null() {
            assert!(request.body.is_empty());
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&request.body).unwrap(),
                expected_body
            );
        }
    }
    assert!(recorded.lock().unwrap().is_empty());
}

#[test]
fn grouped_tasks_enforce_action_boundaries_and_forward_only_authorized_fields() {
    use sha2::{Digest, Sha256};
    let responder: RouteResponder = Arc::new(|_, path, _, _| {
        let payload = if let Some(id) = path.strip_prefix("/api/projects/p/authoring/versions/") {
            json!({"project_id":"p","version":{"id":id,"checksum":"a".repeat(64),
                "semantic":{"entities":[id]},"presentation":{"pages":[],"title":"Región 📈"},"interaction":{}}})
        } else if let Some(id) = path.strip_prefix("/api/jobs/") {
            json!({"id":id, "project_id":"p", "version_id":"v1", "job_type":"TABLEAU_IMPORT",
                   "status": if id == "ready" {"COMPLETED"} else {"RUNNING"}})
        } else if path == "/api/projects/p/tabular-sources" {
            json!({"base_version":2,"base_checksum":"b".repeat(64),"postgres_profiles":[
                {"id":"db","source_id":"orders","name":"Orders","schema":[{"name":"id"},{"name":"total"}]},
                {"id":"other","name":"Hidden in this response","schema":[]}
            ]})
        } else if path.contains("/denied/") {
            return (403, vec![], r#"{"error":"ACCESS_DENIED"}"#.into(), 0);
        } else {
            json!({"ok":true})
        };
        (200, vec![], payload.to_string(), 0)
    });
    let (base_url, recorded, _server) = start_mock_http(responder);
    let mut client = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ],
        &[],
    );
    client.initialize();
    let mut id = 1;
    let mut call = |name: &str, args: Value| {
        id += 1;
        client.rpc(
            id,
            "tools/call",
            json!({"name":"tool_call","arguments":{"name":name,"arguments":args}}),
        )["result"]
            .clone()
    };
    for (name, args) in [
        (
            "versions",
            json!({"action":"list","project_id":"p","version_id":"v"}),
        ),
        (
            "versions",
            json!({"action":"compare","project_id":"p","version_id":"v"}),
        ),
        (
            "manage_projects",
            json!({"action":"create","workspace_id":"w","name":"demo","idempotency_key":"bad key"}),
        ),
        (
            "manage_knowledge",
            json!({"action":"update","project_id":"p","document_id":"d","title":"title","text":"doc","source_url":"https://example.test"}),
        ),
        (
            "manage_knowledge",
            json!({"action":"create","project_id":"p","document_id":"d","title":"title","text":SECRET_TOKEN,"source_url":"https://example.test"}),
        ),
        (
            "manage_refresh",
            json!({"action":"cancel","project_id":"p","schedule_id":"../x"}),
        ),
        (
            "manage_refresh",
            json!({"action":"schedule","project_id":"p","profile_id":"db","interval_seconds":1}),
        ),
        (
            "import_dashboard",
            json!({"action":"validate","project_id":"p","source_kind":"tableau","source_name":"x.twb","source_key":"t/uploads/other/key"}),
        ),
        (
            "inspect_permissions",
            json!({"action":"members","workspace_id":"w","tenant_id":"other"}),
        ),
    ] {
        assert_eq!(call(name, args)["isError"], true, "{name}");
    }
    let mut upload = json!({"action":"validate","project_id":"p","source_kind":"power_bi","source_name":"x.pbix","source_key":"t/uploads/p/key"});
    assert_eq!(
        call("import_dashboard", upload.clone())["structuredContent"]["file_contents_checked"],
        false
    );
    assert!(recorded.lock().unwrap().is_empty());
    upload["action"] = json!("submit");
    upload["version_id"] = json!("v");
    upload["idempotency_key"] = json!("submit1");
    for (name, args, target, key) in [
        (
            "manage_projects",
            json!({"action":"create","workspace_id":"w","name":"demo","idempotency_key":"project1"}),
            "/api/workspaces/w/projects",
            Some("project1"),
        ),
        (
            "import_dashboard",
            upload,
            "/api/projects/p/versions/v/jobs",
            Some("submit1"),
        ),
        (
            "manage_data_sources",
            json!({"action":"import","project_id":"p","profile_id":"db","base_version":1,"base_checksum":"a".repeat(64),"idempotency_key":"import1"}),
            "/api/projects/p/tabular-sources/postgres",
            Some("import1"),
        ),
        (
            "manage_refresh",
            json!({"action":"run","project_id":"p","profile_id":"db","base_version":2,"base_checksum":"b".repeat(64),"idempotency_key":"refresh1"}),
            "/api/projects/p/tabular-sources/postgres",
            Some("refresh1"),
        ),
        (
            "manage_refresh",
            json!({"action":"schedule","project_id":"p","profile_id":"db","interval_seconds":3600}),
            "/api/projects/p/dataset-refresh-schedules",
            None,
        ),
        (
            "manage_refresh",
            json!({"action":"cancel","project_id":"p","schedule_id":"s"}),
            "/api/projects/p/dataset-refresh-schedules/s/cancel",
            None,
        ),
        (
            "manage_knowledge",
            json!({"action":"create","project_id":"p","document_id":"d","title":"Title","text":"Description","source_url":"https://example.test"}),
            "/api/projects/p/knowledge/private-documents",
            None,
        ),
        (
            "inspect_permissions",
            json!({"action":"members","workspace_id":"w","project_id":"p"}),
            "/api/workspaces/w/projects/p/members?limit=10",
            None,
        ),
        (
            "export_dashboard",
            json!({"action":"power_bi","project_id":"p","version_id":"v"}),
            "/api/projects/p/versions/v/power-bi",
            None,
        ),
    ] {
        let result = call(name, args.clone());
        assert_eq!(result["structuredContent"]["ok"], true, "{name} {result}");
        let requests = recorded.lock().unwrap();
        let req = requests.last().unwrap();
        assert_eq!(req.target, target);
        assert_eq!(req.idempotency_key.as_deref(), key);
        assert_eq!(
            req.authorization.as_deref(),
            Some(format!("Bearer {SECRET_TOKEN}").as_str())
        );
        if matches!(name, "inspect_permissions" | "export_dashboard") {
            assert_eq!(req.method, "GET");
            continue;
        }
        assert_eq!(req.method, "POST");
        let actual: Value = serde_json::from_str(&req.body).unwrap();
        let mut expected = args.as_object().unwrap().clone();
        for field in [
            "action",
            "idempotency_key",
            "project_id",
            "workspace_id",
            "version_id",
            "schedule_id",
        ] {
            expected.remove(field);
        }
        if target.ends_with("/postgres") {
            expected.insert(
                "mode".into(),
                json!(if name == "manage_refresh" {
                    "refresh"
                } else {
                    "import"
                }),
            );
        }
        assert_eq!(actual, Value::Object(expected));
    }
    for (project, job) in [("p", "running"), ("other", "ready")] {
        let before = recorded.lock().unwrap().len();
        let result = call(
            "import_dashboard",
            json!({"action":"validate_result","project_id":project,"job_id":job}),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(recorded.lock().unwrap().len(), before + 1);
    }
    let verified = call(
        "import_dashboard",
        json!({"action":"validate_result","project_id":"p","job_id":"ready"}),
    );
    let summary = &verified["structuredContent"];
    assert_eq!(summary["canonical_version_readable"], true);
    assert_eq!(summary["numerical_fidelity_checked"], false);
    assert_eq!(summary["entity_count"], 1);
    assert_eq!(summary["version_id"], "v1");
    let profile = call(
        "manage_data_sources",
        json!({"action":"inspect","project_id":"p","profile_id":"db","limit":1}),
    );
    let page = &profile["structuredContent"];
    assert_eq!(page["schema"], json!([{"name":"id"}]));
    assert_eq!(page["next_offset"], 1);
    assert_eq!(page["base_version"], 2);
    assert!(!page.to_string().contains("Hidden in this response"));
    let compared = call(
        "versions",
        json!({"action":"compare","project_id":"p","version_id":"v1","other_version_id":"v2"}),
    );
    assert_eq!(
        compared["structuredContent"]["changes"],
        json!({"semantic":{"count":1,"fields":["entities"]}})
    );
    let mut assembled = String::new();
    let mut offset = 0;
    let hash = loop {
        let response = call(
            "export_dashboard",
            json!({"action":"json","project_id":"p","version_id":"v1","section":"presentation","limit":7,"offset":offset}),
        );
        let page = &response["structuredContent"];
        assembled.push_str(page["text"].as_str().unwrap());
        if let Some(next) = page["next_offset"].as_u64() {
            assert!(next > offset && next < 100);
            offset = next;
        } else {
            break page["sha256"].clone();
        }
    };
    assert_eq!(hash, format!("{:x}", Sha256::digest(assembled.as_bytes())));
    assert_eq!(
        serde_json::from_str::<Value>(&assembled).unwrap(),
        json!({"pages":[],"title":"Región 📈"})
    );
    assert_eq!(
        call(
            "export_dashboard",
            json!({"action":"json","project_id":"denied","version_id":"v1"})
        )["isError"],
        true
    );
}

#[test]
fn chained_reads_pass_references_and_skip_steps_after_a_failure() {
    let authoring = synthetic_telemetry_authoring();
    let (base_url, recorded, _server) = start_mock_http(Arc::new(move |_, target, _, _| {
        let reply = match target {
            "/api/workspaces" => json!({"items": [{"id": "w"}]}),
            "/api/workspaces/w/projects?limit=10" => json!({"items": [{"id": "p"}]}),
            "/api/projects/p/authoring?part=semantic" => authoring.clone(),
            _ => return (404, vec![], "{}".into(), 0),
        };
        (200, vec![], reply.to_string(), 0)
    }));
    let mut client = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ],
        &[],
    );
    client.initialize();
    let chained = client.rpc(
        2,
        "tools/call",
        json!({"name": "tool_chain", "arguments": {"steps": [
            {"name": "workspace_explorer", "arguments": {"action": "list"}},
            {"name": "workspace_explorer", "arguments": {"action": "projects", "workspace_id": "@0/items/0/id"}},
            {"name": "semantic_explorer", "arguments": {
                "action": "inspect", "project_id": "@1/items/0/id", "target": "metric", "name": "avg_latency"
            }},
            {"name": "job_status_get", "arguments": {"job_id": "gone"}},
            {"name": "runtime_state_get", "arguments": {"version_id": "@3/version_id"}}
        ]}}),
    );
    assert_eq!(chained["result"]["isError"], false, "{chained}");
    let results = &chained["result"]["structuredContent"]["results"];
    assert_eq!(results[2]["data"]["name"], "avg_latency");
    assert_eq!(results[3]["error"]["code"], "MCP_RESOURCE_UNAVAILABLE");
    assert_eq!(results[4]["error"]["code"], "MCP_DEPENDENCY_FAILED");
    let requests = recorded.lock().unwrap();
    let targets: Vec<_> = requests.iter().map(|call| call.target.as_str()).collect();
    assert_eq!(
        targets,
        [
            "/api/workspaces",
            "/api/workspaces/w/projects?limit=10",
            "/api/projects/p/authoring?part=semantic",
            "/api/jobs/gone"
        ]
    );
}

#[test]
fn service_mode_fails_closed_when_unconfigured() {
    let out = Command::new(env!("CARGO_BIN_EXE_dataviz-mcp"))
        .env_remove("DATAVIZ_MCP_SERVICE_URL")
        .env_remove("DATAVIZ_MCP_OIDC_TOKEN")
        .env_remove("DATAVIZ_MCP_OIDC_TOKEN_FILE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("DATAVIZ_MCP_CONFIGURATION_ERROR"));
}

#[test]
fn service_stdio_supports_general_tools_governance_and_security() {
    let authoring = synthetic_telemetry_authoring();
    let dashboard_query = json!({
        "from_datasource": "telemetry_events",
        "select": [{"alias": "total_latency", "expression": {
            "kind": "agg", "name": "sum",
            "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}]
        }}]
    });
    let forwarded_query = dashboard_query.clone();
    let responder: RouteResponder = Arc::new(move |method, target, auth, body| {
        assert_eq!(auth, Some("Bearer oidc-jwt-secret-should-never-leak-9911"));
        let path = target.split('?').next().unwrap_or(target);
        match (method, path) {
            ("GET", "/api/projects/telemetry-proj/authoring") => {
                (200, vec![], authoring.to_string(), 0)
            }
            ("GET", "/api/projects/unicode-proj/authoring") => {
                let mut uni = authoring.clone();
                let mut fields = Vec::new();
                for idx in 0..30 {
                    fields.push(json!({
                        "name": format!("dim_{idx:02}_{}", "\u{754c}".repeat(300)),
                        "data_type": "string",
                        "hidden": false,
                        "description": "Unicode attribute"
                    }));
                }
                uni["head"]["semantic"]["entities"][0]["fields"] = Value::Array(fields);
                (200, vec![], uni.to_string(), 0)
            }
            ("GET", "/api/projects/denied-proj/authoring") => {
                (403, vec![], json!({"error": "ACCESS_DENIED"}).to_string(), 0)
            }
            ("GET", "/api/projects/expired-proj/authoring") => {
                (401, vec![], json!({"error": "OIDC_TOKEN_INVALID"}).to_string(), 0)
            }
            ("GET", "/api/projects/redirect-proj/authoring") => (
                302,
                vec![("Location", "/steal".to_string())],
                String::new(),
                0,
            ),
            ("GET", "/api/projects/leak-proj/authoring") => {
                let mut poisoned = authoring.clone();
                poisoned["head"]["semantic"]["name"] = json!(SECRET_TOKEN);
                (200, vec![], poisoned.to_string(), 0)
            }
            ("GET", "/api/projects/huge-proj/authoring") => {
                let big = "x".repeat(140_000);
                (200, vec![], json!({"pad": big}).to_string(), 0)
            }
            ("GET", "/api/projects/slow-proj/authoring") => {
                (200, vec![], authoring.to_string(), 60_000)
            }
            ("GET", "/api/projects/telemetry-proj/authoring/versions/ver-999") => {
                (404, vec![], json!({"error": "RESOURCE_NOT_FOUND"}).to_string(), 0)
            }
            ("GET", "/api/projects/telemetry-proj/authoring/versions/ver-100") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0",
                    "project_id": "telemetry-proj",
                    "version": {"id": "ver-100", "version_number": 1, "checksum": "b".repeat(64)}
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/telemetry-proj/authoring/versions") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0",
                    "project_id": "telemetry-proj",
                    "anchor": {"id": "ver-101", "version_number": 2},
                    "versions": [{"id": "ver-101", "version_number": 2}],
                    "has_more": false,
                    "next_cursor": null
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/shrink-proj/authoring/versions") => {
                let req_limit = target
                    .split("limit=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(50);
                let mut rows = Vec::new();
                for idx in 0..req_limit {
                    rows.push(json!({
                        "id": format!("v-{idx}"),
                        "version_number": 100 - idx,
                        "message": "m".repeat(6000)
                    }));
                }
                (
                    200,
                    vec![],
                    json!({
                        "schema_version": "1.0",
                        "project_id": "shrink-proj",
                        "anchor": {"id": "v-0", "version_number": 100},
                        "versions": rows,
                        "has_more": true,
                        "next_cursor": "v1.next"
                    })
                    .to_string(),
                    0,
                )
            }
            ("GET", "/api/projects/telemetry-proj/access") => (
                200,
                vec![],
                json!({"schema_version": "1.0", "project_id": "telemetry-proj", "permissions": ["read"]}).to_string(),
                0,
            ),
            ("GET", "/api/projects/denied-proj/access") => (
                403,
                vec![],
                json!({"error": "ACCESS_DENIED"}).to_string(),
                0,
            ),
            ("GET", "/api/connectors") => (
                200,
                vec![],
                json!({"schema_version": "1.0", "sources": {"csv": {"implementation": "supported"}}}).to_string(),
                0,
            ),
            ("GET", "/api/projects/telemetry-proj/knowledge/assets") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0.0",
                    "as_of": "2026-11-12T00:00:00Z",
                    "tenant_id": "internal-tenant",
                    "asset_kind": "metric",
                    "limit": 50,
                    "offset": 0,
                    "has_more": false,
                    "items": [{"asset_id": "asset-1", "kind": "metric", "name": "avg_latency"}]
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/telemetry-proj/knowledge/assets/asset-1") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0.0",
                    "as_of": "2026-11-12T00:00:00Z",
                    "tenant_id": "internal-tenant",
                    "asset": {"asset_id": "asset-1", "name": "avg_latency"}
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/telemetry-proj/knowledge/metrics/m-1") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0.0",
                    "as_of": "2026-11-12T00:00:00Z",
                    "tenant_id": "internal-tenant",
                    "metric": {"id": "m-1", "name": "avg_latency"},
                    "used_by": [],
                    "business_rules": [{"id": "br-1"}],
                    "insights": [],
                    "lineage_depth": 1,
                    "lineage_truncated": false
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/telemetry-proj/knowledge/search") => {
                assert!(target.contains("q=slo") && target.contains("limit=5"));
                (
                    200,
                    vec![],
                    json!({"project_id": "telemetry-proj", "items": [{"asset_id": "doc-1", "title": "SLO policy"}]}).to_string(),
                    0,
                )
            }
            ("GET", "/api/projects/rag-proj/knowledge/search") => {
                if target.contains("q=filtered") {
                    assert!(target.contains("source_ids=runbook"));
                    assert!(target.contains("kinds=document"));
                    assert!(target.contains("top_k=4"));
                    assert!(target.contains("include_context=true"));
                    (
                        200,
                        vec![],
                        json!({
                            "schema_version": "2.0.0",
                            "project_id": "rag-proj",
                            "as_of": "2026-11-12T00:00:00Z",
                            "query": "filtered",
                            "retrieval_version": "rag-v1",
                            "truncated": false,
                            "items": [
                                {"id": "DOC-1", "document_id": "DOC-1", "chunk_id": "c-0", "source_id": "runbook", "title": "Safe policy", "snippet": "Latency SLO is 50ms.", "context_before": "Intro", "context_after": "Details"},
                                {"id": "DOC-2", "document_id": "DOC-2", "chunk_id": "c-1", "source_id": "runbook", "title": "Unsafe", "snippet": "password=supersecret-do-not-leak"}
                            ]
                        })
                        .to_string(),
                        0,
                    )
                } else {
                    let mut big_items = Vec::new();
                    for idx in 0..10 {
                        big_items.push(json!({
                            "id": format!("DOC-{idx}"),
                            "document_id": format!("DOC-{idx}"),
                            "chunk_id": format!("c-{idx}"),
                            "source_id": "runbook",
                            "title": format!("Guía {idx}"),
                            "snippet": "ñ".repeat(1500)
                        }));
                    }
                    (
                        200,
                        vec![],
                        json!({
                            "schema_version": "2.0.0",
                            "project_id": "rag-proj",
                            "as_of": "2026-11-12T00:00:00Z",
                            "query": "budget",
                            "retrieval_version": "rag-v1",
                            "truncated": false,
                            "items": big_items
                        })
                        .to_string(),
                        0,
                    )
                }
            }
            ("GET", "/api/projects/rag-proj/knowledge/documents/runbook/DOC-1") => {
                assert!(target.contains("chunk_id=c-0"));
                assert!(target.contains("neighbor_chunks=2"));
                (
                    200,
                    vec![],
                    json!({
                        "schema_version": "1.0.0",
                        "project_id": "rag-proj",
                        "source_id": "runbook",
                        "document_id": "DOC-1",
                        "title": "Safe policy",
                        "total_chars": 200,
                        "char_start": 0,
                        "char_end": 20,
                        "chunk_ids": ["c-0", "c-1"],
                        "text": "Latency SLO is 50ms.",
                        "has_more": true,
                        "next_char_start": 20
                    })
                    .to_string(),
                    0,
                )
            }
            ("GET", "/api/projects/rag-proj/knowledge/documents/runbook/DOC-UNICODE") => (
                200,
                vec![],
                json!({
                    "schema_version": "1.0.0",
                    "project_id": "rag-proj",
                    "source_id": "runbook",
                    "document_id": "DOC-UNICODE",
                    "title": "Documento en español",
                    "total_chars": 12000,
                    "char_start": 100,
                    "char_end": 12100,
                    "chunk_ids": ["c-0"],
                    "text": "ñ".repeat(12000),
                    "has_more": false,
                    "next_char_start": null
                })
                .to_string(),
                0,
            ),
            ("GET", "/api/projects/rag-proj/knowledge/documents/runbook/MISSING") => (
                404,
                vec![],
                json!({"error": "RESOURCE_NOT_FOUND"}).to_string(),
                0,
            ),
            ("GET", "/api/projects/denied-proj/knowledge/documents/runbook/DOC-1") => (
                403,
                vec![],
                json!({"error": "ACCESS_DENIED"}).to_string(),
                0,
            ),
            ("POST", "/api/projects/telemetry-proj/analysis") => {
                let parsed: Value = serde_json::from_str(body).unwrap();
                assert_eq!(parsed["query"]["from_datasource"], "telemetry_events");
                (
                    200,
                    vec![],
                    json!({
                        "schema_version": "1.0.0",
                        "snapshot_id": "snap-tele-1",
                        "project_id": "telemetry-proj",
                        "columns": ["service_tier", "p50_ms"],
                        "rows": [{"service_tier": "edge", "p50_ms": 14.5}],
                        "evidence": [{"evidence_id": "ev-1"}]
                    })
                    .to_string(),
                    0,
                )
            }
            ("GET", "/api/projects/telemetry-proj/analysis/snap-tele-1") => (
                200,
                vec![],
                json!({"snapshot_id": "snap-tele-1", "project_id": "telemetry-proj", "rows": [{"service_tier": "edge", "p50_ms": 14.5}]}).to_string(),
                0,
            ),
            ("POST", "/api/projects/telemetry-proj/analysis/snap-tele-1/replay") => {
                assert!(body.is_empty());
                (
                    200,
                    vec![],
                    json!({"snapshot_id": "snap-tele-2", "project_id": "telemetry-proj", "rows": [{"service_tier": "edge", "p50_ms": 14.2}]}).to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/telemetry-proj/agent/analysis") => {
                let parsed: Value = serde_json::from_str(body).unwrap();
                assert_eq!(parsed["question"], "Which tier has highest latency?");
                (
                    200,
                    vec![],
                    json!({"answer": "Edge tier averaged 14.5ms.", "citations": ["snap-tele-1"]}).to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/telemetry-proj/authoring/operations/validate") => {
                let forwarded: Value = serde_json::from_str(body).unwrap();
                assert_eq!(
                    forwarded,
                    json!({"semantic_ops": [
                        {"kind": "remove", "name": "avg_latency", "payload": null, "target": "metric"}
                    ]})
                );
                (
                    200,
                    vec![],
                    json!({
                        "ok": true,
                        "project_id": "telemetry-proj",
                        "base_version": 2,
                        "operation_counts": {"semantic": 1, "presentation": 0, "interaction": 0},
                        "cost_report": {"requires_user_confirmation": false}
                    })
                    .to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/telemetry-proj/authoring/operations/preview") => {
                let forwarded: Value = serde_json::from_str(body).unwrap();
                assert_eq!(
                    forwarded,
                    json!({"semantic_ops": [
                        {"kind": "remove", "name": "avg_latency", "payload": null, "target": "metric"}
                    ]})
                );
                (
                    200,
                    vec![],
                    json!({
                        "project_id": "telemetry-proj",
                        "base_version": 2,
                        "base_checksum": "a".repeat(64),
                        "semantic_diff": {
                            "is_empty": false,
                            "removed": [{"name": "avg_latency", "target": "metric"}]
                        }
                    })
                    .to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/telemetry-proj/agent/proposals") => {
                let forwarded: Value = serde_json::from_str(body).unwrap();
                assert_eq!(
                    forwarded,
                    json!({
                        "message": "remove avg_latency",
                        "semantic_ops": [
                            {"kind": "remove", "name": "avg_latency", "payload": null, "target": "metric"}
                        ]
                    })
                );
                (
                    201,
                    vec![],
                    json!({
                        "persisted": true,
                        "proposal_id": "prop-1",
                        "project_id": "telemetry-proj",
                        "status": "pending",
                        "author": "svc"
                    })
                    .to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/telemetry-proj/agent/dashboard-proposals") => {
                let forwarded: Value = serde_json::from_str(body).unwrap();
                assert_eq!(
                    forwarded,
                    json!({"query": forwarded_query, "title": "Owners"})
                );
                (
                    201,
                    vec![],
                    json!({
                        "snapshot": {"rows": [{"service_tier": "edge", "total_latency": 40}]},
                        "preview": {"base_checksum": "a".repeat(64)},
                        "proposal": {"proposal_id": "prop-2", "status": "pending"}
                    })
                    .to_string(),
                    0,
                )
            }
            ("POST", "/api/projects/leak-proj/agent/proposals") => (
                201,
                vec![],
                json!({"proposal_id": format!("leaked {SECRET_TOKEN}")}).to_string(),
                0,
            ),
            ("POST", "/api/projects/denied-proj/agent/proposals") => {
                (403, vec![], json!({"error": "ACCESS_DENIED"}).to_string(), 0)
            }
            ("POST", "/api/projects/stale-proj/agent/proposals") => {
                (409, vec![], json!({"error": "AUTHORING_CONFLICT"}).to_string(), 0)
            }
            ("POST", "/api/projects/no-analysis-proj/agent/dashboard-proposals") => {
                (503, vec![], json!({"error": "ANALYSIS_UNAVAILABLE"}).to_string(), 0)
            }
            _ => (404, vec![], json!({"error": "NOT_FOUND"}).to_string(), 0),
        }
    });

    let (base_url, recorded, _server) = start_mock_http(responder);
    let mut client = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
            ("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", "131072"),
        ],
        &["--tools-mode", "full"],
    );

    let init = client.initialize();
    assert_eq!(init["result"]["serverInfo"]["name"], "dataviz");
    assert_eq!(init["result"]["serverInfo"]["title"], "DataVIZ");
    assert!(init["result"]["capabilities"].get("prompts").is_none());
    assert!(init["result"]["capabilities"].get("resources").is_none());
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    let instructions = init["result"]["instructions"]
        .as_str()
        .unwrap()
        .to_lowercase();
    assert!(instructions.contains("closed set of typed query asts"));
    assert!(instructions.contains("free-form sql"));
    assert!(instructions.contains("pending proposals awaiting human approval"));
    assert!(instructions.contains("custom_visual_capabilities"));
    assert!(instructions.contains("theta_role"));
    assert!(instructions.contains("search_visual_capabilities"));
    assert!(instructions.contains("knowledge_get_document"));

    let listed = client.rpc(2, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 38);
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for (routed, read_only) in [
        ("inspect_project", true),
        ("validate_operations", true),
        ("preview_operations", true),
        ("request_authoring_proposal", false),
        ("analysis_propose_dashboard", false),
        ("manage_bookmarks", false),
    ] {
        let tool = &tools[names.iter().position(|name| *name == routed).unwrap()];
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{routed}");
        assert_eq!(tool["annotations"]["idempotentHint"], read_only, "{routed}");
        assert_eq!(
            tool["inputSchema"]["additionalProperties"], false,
            "{routed}"
        );
    }

    let proj = client.rpc(
        3,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "telemetry-proj"}}),
    );
    assert_eq!(proj["result"]["isError"], false);
    let capabilities = &proj["result"]["structuredContent"]["custom_visual_capabilities"];
    assert_eq!(capabilities["schema_versions"], json!(["1.0.0", "2.0.0"]));
    assert_eq!(capabilities["polar_marks"], json!(["arc"]));
    assert_eq!(capabilities["approval_policy"], "high_cost_always_pending");
    assert_eq!(
        capabilities["budgets"],
        json!({
            "max_data_points": 50000,
            "max_layers": 6,
            "render_unit_budget": 5000,
            "query_cell_budget": 20000
        })
    );
    assert_eq!(
        proj["result"]["structuredContent"]["semantic"]["counts"]["entities"],
        1
    );
    assert_eq!(
        proj["result"]["structuredContent"]["presentation"]["pages"][0]["visual_count"],
        2
    );

    let elem = client.rpc(
        4,
        "tools/call",
        json!({"name": "inspect_semantic_element", "arguments": {"project_id": "telemetry-proj", "target": "metric", "name": "avg_latency"}}),
    );
    assert_eq!(elem["result"]["isError"], false);
    assert_eq!(
        elem["result"]["structuredContent"]["data"]["name"],
        "avg_latency"
    );

    let mut compact = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ],
        &[],
    );
    compact.initialize();
    let wrapped = compact.rpc(
        2,
        "tools/call",
        json!({
            "name": "tool_call",
            "arguments": {
                "name": "inspect_semantic_element",
                "arguments": {"project_id":"telemetry-proj","target":"metric","name":"avg_latency"}
            }
        }),
    );
    assert_eq!(wrapped["result"], elem["result"]);

    let disc = client.rpc(
        5,
        "tools/call",
        json!({"name": "search_semantic_elements", "arguments": {"project_id": "telemetry-proj", "target": "field", "search": "metric_dim", "limit": 5, "offset": 2}}),
    );
    assert_eq!(disc["result"]["isError"], false);
    assert_eq!(disc["result"]["structuredContent"]["total"], 12);
    assert_eq!(disc["result"]["structuredContent"]["next_offset"], 7);

    let conflict = client.rpc(
        6,
        "tools/call",
        json!({"name": "search_semantic_elements", "arguments": {"project_id": "telemetry-proj", "version_id": "ver-100"}}),
    );
    assert_eq!(conflict["result"]["isError"], true);
    assert!(
        conflict["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_STATE_CONFLICT:")
    );

    let missing_version = client.rpc(
        71,
        "tools/call",
        json!({"name": "search_semantic_elements", "arguments": {"project_id": "telemetry-proj", "version_id": "ver-999"}}),
    );
    assert_failure(
        &missing_version["result"],
        "MCP_RESOURCE_UNAVAILABLE",
        false,
    );

    let ctx = client.rpc(
        7,
        "tools/call",
        json!({"name": "analysis_context", "arguments": {"project_id": "telemetry-proj"}}),
    );
    assert_eq!(ctx["result"]["structuredContent"]["version_id"], "ver-101");
    assert_eq!(
        ctx["result"]["structuredContent"]["semantic_model"],
        synthetic_telemetry_authoring()["head"]["semantic"]
    );

    let qry = client.rpc(
        8,
        "tools/call",
        json!({
            "name": "analysis_query",
            "arguments": {
                "idempotency_key": "snapshot-request-1",
                "project_id": "telemetry-proj",
                "query": {
                    "from_datasource": "telemetry_events",
                    "select": [{"alias": "p50_ms", "expression": {"kind": "agg", "name": "avg", "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}]}}]
                }
            }
        }),
    );
    assert_eq!(qry["result"]["isError"], false);
    assert_eq!(
        qry["result"]["structuredContent"]["snapshot_id"],
        "snap-tele-1"
    );

    let snap = client.rpc(
        9,
        "tools/call",
        json!({"name": "analysis_get_snapshot", "arguments": {"project_id": "telemetry-proj", "snapshot_id": "snap-tele-1"}}),
    );
    assert_eq!(
        snap["result"]["structuredContent"]["snapshot_id"],
        "snap-tele-1"
    );

    let replay = client.rpc(
        10,
        "tools/call",
        json!({"name": "analysis_replay", "arguments": {"project_id": "telemetry-proj", "snapshot_id": "snap-tele-1","idempotency_key":"replay-1"}}),
    );
    assert_eq!(
        replay["result"]["structuredContent"]["snapshot_id"],
        "snap-tele-2"
    );

    let ans = client.rpc(
        11,
        "tools/call",
        json!({"name": "analysis_answer", "arguments": {"project_id": "telemetry-proj", "question": "Which tier has highest latency?","idempotency_key":"question-1"}}),
    );
    assert_eq!(
        ans["result"]["structuredContent"]["citations"],
        json!(["snap-tele-1"])
    );

    let conn = client.rpc(
        12,
        "tools/call",
        json!({"name": "connector_capabilities", "arguments": {"project_id": "telemetry-proj"}}),
    );
    assert_eq!(
        conn["result"]["structuredContent"]["sources"]["csv"]["implementation"],
        "supported"
    );

    let kl = client.rpc(
        13,
        "tools/call",
        json!({"name": "knowledge_list_assets", "arguments": {"project_id": "telemetry-proj", "asset_kind": "metric"}}),
    );
    assert_eq!(
        kl["result"]["structuredContent"]["project_id"],
        "telemetry-proj"
    );
    assert!(kl["result"]["structuredContent"].get("tenant_id").is_none());

    let kg = client.rpc(
        14,
        "tools/call",
        json!({"name": "knowledge_get_asset", "arguments": {"project_id": "telemetry-proj", "asset_id": "asset-1"}}),
    );
    assert!(kg["result"]["structuredContent"].get("tenant_id").is_none());

    let km = client.rpc(
        15,
        "tools/call",
        json!({"name": "knowledge_get_metric", "arguments": {"project_id": "telemetry-proj", "metric_id": "m-1"}}),
    );
    assert!(km["result"]["structuredContent"].get("tenant_id").is_none());

    let ks = client.rpc(
        16,
        "tools/call",
        json!({"name": "knowledge_search", "arguments": {"project_id": "telemetry-proj", "search": "slo", "limit": 5}}),
    );
    assert_eq!(
        ks["result"]["structuredContent"]["items"][0]["asset_id"],
        "doc-1"
    );

    let vis_search = client.rpc(
        60,
        "tools/call",
        json!({"name": "search_visual_capabilities", "arguments": {"project_id": "telemetry-proj", "query": "bar", "category": "comparison", "limit": 5}}),
    );
    assert_eq!(vis_search["result"]["isError"], false);
    assert_eq!(vis_search["result"]["structuredContent"]["mode"], "search");
    assert!(
        vis_search["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["intent"] == "bar")
    );

    let vis_detail = client.rpc(
        61,
        "tools/call",
        json!({"name": "search_visual_capabilities", "arguments": {"project_id": "telemetry-proj", "intent": "bar"}}),
    );
    assert_eq!(vis_detail["result"]["isError"], false);
    assert_eq!(vis_detail["result"]["structuredContent"]["mode"], "detail");
    assert_eq!(
        vis_detail["result"]["structuredContent"]["visual"]["intent"],
        "bar"
    );

    let vis_alias = client.rpc(
        62,
        "tools/call",
        json!({"name": "search_visual_capabilities", "arguments": {"project_id": "telemetry-proj", "intent": "horizontal_bar"}}),
    );
    assert_eq!(vis_alias["result"]["isError"], false);
    assert_eq!(vis_alias["result"]["structuredContent"]["mode"], "detail");
    assert_eq!(
        vis_alias["result"]["structuredContent"]["visual"]["intent"],
        "bar"
    );

    let vis_missing = client.rpc(
        63,
        "tools/call",
        json!({"name": "search_visual_capabilities", "arguments": {"project_id": "telemetry-proj", "intent": "nonexistent_chart_xyz"}}),
    );
    assert_eq!(vis_missing["result"]["isError"], false);
    assert_eq!(
        vis_missing["result"]["structuredContent"]["mode"],
        "not_found"
    );
    assert!(
        !vis_missing["result"]["structuredContent"]["suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let vis_denied = client.rpc(
        64,
        "tools/call",
        json!({"name": "search_visual_capabilities", "arguments": {"project_id": "denied-proj", "query": "bar"}}),
    );
    assert_eq!(vis_denied["result"]["isError"], true);
    assert!(
        vis_denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_ACCESS_DENIED:")
    );

    let rag_filtered = client.rpc(
        65,
        "tools/call",
        json!({
            "name": "knowledge_search",
            "arguments": {
                "project_id": "rag-proj",
                "search": "filtered",
                "source_ids": ["runbook"],
                "kinds": ["document"],
                "top_k": 4,
                "include_context": true
            }
        }),
    );
    assert_eq!(rag_filtered["result"]["isError"], false);
    assert_eq!(
        rag_filtered["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        rag_filtered["result"]["structuredContent"]["items"][0]["id"],
        "DOC-1"
    );
    assert_eq!(
        rag_filtered["result"]["structuredContent"]["redacted_count"],
        1
    );
    assert!(!rag_filtered.to_string().contains("supersecret"));

    let rag_budget = client.rpc(
        66,
        "tools/call",
        json!({"name": "knowledge_search", "arguments": {"project_id": "rag-proj", "search": "budget", "limit": 10}}),
    );
    assert_eq!(rag_budget["result"]["isError"], false);
    assert_eq!(
        rag_budget["result"]["structuredContent"]["truncated_by_budget"],
        true
    );
    assert!(
        rag_budget["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len()
            < 10
    );

    let doc_window = client.rpc(
        67,
        "tools/call",
        json!({
            "name": "knowledge_get_document",
            "arguments": {
                "project_id": "rag-proj",
                "source_id": "runbook",
                "document_id": "DOC-1",
                "chunk_id": "c-0",
                "neighbor_chunks": 2,
                "char_start": 0,
                "max_chars": 8000
            }
        }),
    );
    assert_eq!(doc_window["result"]["isError"], false);
    assert_eq!(
        doc_window["result"]["structuredContent"]["text"],
        "Latency SLO is 50ms."
    );

    let doc_unicode = client.rpc(
        68,
        "tools/call",
        json!({
            "name": "knowledge_get_document",
            "arguments": {
                "project_id": "rag-proj",
                "source_id": "runbook",
                "document_id": "DOC-UNICODE",
                "char_start": 100,
                "max_chars": 16000
            }
        }),
    );
    assert_eq!(doc_unicode["result"]["isError"], false);
    let doc_sc = &doc_unicode["result"]["structuredContent"];
    assert_eq!(doc_sc["truncated_by_budget"], true);
    let trimmed_len = doc_sc["text"].as_str().unwrap().chars().count() as i64;
    assert!(trimmed_len > 0 && trimmed_len < 12000);
    assert_eq!(doc_sc["char_end"], 100 + trimmed_len);
    assert_eq!(doc_sc["next_char_start"], 100 + trimmed_len);

    let doc_missing = client.rpc(
        69,
        "tools/call",
        json!({
            "name": "knowledge_get_document",
            "arguments": {"project_id": "rag-proj", "source_id": "runbook", "document_id": "MISSING"}
        }),
    );
    assert_eq!(doc_missing["result"]["isError"], true);
    assert!(
        doc_missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_NOT_FOUND:")
    );

    let doc_denied = client.rpc(
        70,
        "tools/call",
        json!({
            "name": "knowledge_get_document",
            "arguments": {"project_id": "denied-proj", "source_id": "runbook", "document_id": "DOC-1"}
        }),
    );
    assert_eq!(doc_denied["result"]["isError"], true);
    assert!(
        doc_denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_ACCESS_DENIED:")
    );

    let lv = client.rpc(
        17,
        "tools/call",
        json!({"name": "list_versions", "arguments": {"project_id": "telemetry-proj"}}),
    );
    assert_eq!(
        lv["result"]["structuredContent"]["versions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let lvp = client.rpc(
        18,
        "tools/call",
        json!({"name": "list_versions_page", "arguments": {"project_id": "telemetry-proj", "limit": 5}}),
    );
    assert_eq!(
        lvp["result"]["structuredContent"]["anchor"]["id"],
        "ver-101"
    );

    let gav = client.rpc(
        19,
        "tools/call",
        json!({"name": "get_authoring_version", "arguments": {"project_id": "telemetry-proj", "version_id": "ver-100"}}),
    );
    assert_eq!(
        gav["result"]["structuredContent"]["version"]["id"],
        "ver-100"
    );

    let removal =
        json!({"kind": "remove", "name": "avg_latency", "payload": null, "target": "metric"});
    let validated = client.rpc(
        40,
        "tools/call",
        json!({"name": "validate_operations", "arguments": {"project_id": "telemetry-proj", "semantic_ops": [removal.clone()]}}),
    );
    assert_eq!(validated["result"]["isError"], false);
    assert_eq!(validated["result"]["structuredContent"]["ok"], true);
    assert_eq!(
        validated["result"]["structuredContent"]["cost_report"]["requires_user_confirmation"],
        false
    );

    let previewed = client.rpc(
        41,
        "tools/call",
        json!({"name": "preview_operations", "arguments": {"project_id": "telemetry-proj", "semantic_ops": [removal.clone()]}}),
    );
    assert_eq!(previewed["result"]["isError"], false);
    assert_eq!(
        previewed["result"]["structuredContent"]["semantic_diff"]["removed"][0]["name"],
        "avg_latency"
    );

    let proposed = client.rpc(
        42,
        "tools/call",
        json!({"name": "request_authoring_proposal", "arguments": {
            "project_id": "telemetry-proj", "message": "remove avg_latency", "semantic_ops": [removal.clone()]
        }}),
    );
    assert_eq!(proposed["result"]["isError"], false);
    assert_eq!(proposed["result"]["structuredContent"]["status"], "pending");
    assert_eq!(proposed["result"]["structuredContent"]["author"], "svc");

    let dashboard = client.rpc(
        43,
        "tools/call",
        json!({"name": "analysis_propose_dashboard", "arguments": {
            "project_id": "telemetry-proj", "query": dashboard_query, "title": " Owners "
        }}),
    );
    assert_eq!(dashboard["result"]["isError"], false);
    assert_eq!(
        dashboard["result"]["structuredContent"]["snapshot"]["rows"],
        json!([{"service_tier": "edge", "total_latency": 40}])
    );
    assert_eq!(
        dashboard["result"]["structuredContent"]["proposal"]["status"],
        "pending"
    );

    for (id, name, project_id, code) in [
        (
            44,
            "request_authoring_proposal",
            "denied-proj",
            "MCP_ACCESS_DENIED",
        ),
        (
            45,
            "request_authoring_proposal",
            "stale-proj",
            "MCP_STATE_CONFLICT",
        ),
        (
            46,
            "analysis_propose_dashboard",
            "no-analysis-proj",
            "MCP_ANALYSIS_UNAVAILABLE",
        ),
    ] {
        let mut arguments = json!({"project_id": project_id});
        if name == "analysis_propose_dashboard" {
            arguments["query"] = dashboard_query.clone();
            arguments["title"] = "Owners".into();
        } else {
            arguments["semantic_ops"] = json!([removal.clone()]);
        }
        let res = client.rpc(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        assert_failure(&res["result"], code, false);
    }

    for (id, name, arguments, code) in [
        (
            47,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "approver": "forged"}),
            "MCP_IDENTITY_SPOOF_REJECTED",
        ),
        (
            48,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "acknowledge_high_cost": true}),
            "MCP_SERVER_DERIVED_REJECTED",
        ),
        (
            49,
            "preview_operations",
            json!({"project_id": "telemetry-proj", "expected_base_version": 2}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            50,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "message": "password=hunter2"}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            51,
            "validate_operations",
            json!({"project_id": "telemetry-proj", "semantic_ops": [{"kind": "add", "sql": "SELECT 1"}]}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            52,
            "analysis_propose_dashboard",
            json!({"project_id": "telemetry-proj", "query": dashboard_query.clone(), "title": "password=abc"}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            53,
            "analysis_propose_dashboard",
            json!({"project_id": "telemetry-proj", "query": {"raw_sql": "SELECT 1"}, "title": "t"}),
            "MCP_INVALID_ARGUMENT",
        ),
        (
            153,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "Cost_Report": {}}),
            "MCP_SERVER_DERIVED_REJECTED",
        ),
        (
            154,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "presentation_ops": [{"kind": "add_visual", "payload": {"requires_user_confirmation": false}}]}),
            "MCP_SERVER_DERIVED_REJECTED",
        ),
    ] {
        let res = client.rpc(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        assert_failure(&res["result"], code, false);
    }

    let leaked_proposal = client.rpc(
        54,
        "tools/call",
        json!({"name": "request_authoring_proposal", "arguments": {"project_id": "leak-proj", "message": "leak probe"}}),
    );
    assert_failure(&leaked_proposal["result"], "MCP_OUTPUT_BLOCKED", false);
    assert_eq!(
        leaked_proposal["result"]["structuredContent"]["message"],
        "The tool result was blocked by the output safety policy."
    );

    let unicode_budget = client.rpc(
        30,
        "tools/call",
        json!({"name": "search_semantic_elements", "arguments": {"project_id": "unicode-proj", "target": "field", "limit": 30}}),
    );
    assert_eq!(unicode_budget["result"]["isError"], false);
    assert_eq!(
        unicode_budget["result"]["structuredContent"]["has_more"],
        true
    );
    assert_eq!(
        unicode_budget["result"]["structuredContent"]["truncated_by_budget"],
        true
    );

    let shrink = client.rpc(
        31,
        "tools/call",
        json!({"name": "list_versions_page", "arguments": {"project_id": "shrink-proj", "limit": 6}}),
    );
    assert_eq!(shrink["result"]["isError"], false);
    assert!(
        shrink["result"]["structuredContent"]["versions"]
            .as_array()
            .unwrap()
            .len()
            < 6
    );

    let spoof = client.rpc(
        20,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "telemetry-proj", "tenant_id": "forged"}}),
    );
    assert!(
        spoof["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_IDENTITY_SPOOF_REJECTED:")
    );

    let derived = client.rpc(
        21,
        "tools/call",
        json!({"name": "analysis_query", "arguments": {"project_id": "telemetry-proj", "acknowledge_high_cost": true, "query": {"from_datasource": "telemetry_events", "select": []}}}),
    );
    assert!(
        derived["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_SERVER_DERIVED_REJECTED:")
    );

    let raw_sql = client.rpc(
        22,
        "tools/call",
        json!({"name": "analysis_query", "arguments": {"project_id": "telemetry-proj", "query": {"raw_sql": "select 1"}}}),
    );
    assert!(
        raw_sql["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_INVALID_ARGUMENT:")
    );

    let traversal = client.rpc(
        23,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "../escape"}}),
    );
    assert!(
        traversal["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_INVALID_ARGUMENT:")
    );

    let denied = client.rpc(
        24,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "denied-proj"}}),
    );
    assert!(
        denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_ACCESS_DENIED:")
    );

    let expired = client.rpc(
        32,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "expired-proj"}}),
    );
    assert!(
        expired["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_AUTH_EXPIRED:")
    );

    let redirect = client.rpc(
        25,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "redirect-proj"}}),
    );
    assert_failure(&redirect["result"], "MCP_SERVICE_UNAVAILABLE", true);
    let leaked = client.rpc(
        26,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "leak-proj"}}),
    );
    let leaked_text = leaked["result"]["content"][0]["text"].as_str().unwrap();
    assert!(leaked_text.starts_with("MCP_OUTPUT_BLOCKED:"));
    assert!(!leaked_text.contains(SECRET_TOKEN));

    let oversized = client.rpc(
        27,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "huge-proj"}}),
    );
    assert!(
        oversized["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_RESPONSE_TOO_LARGE:")
    );

    let mut impatient = McpStdioClient::spawn(
        &[
            ("DATAVIZ_MCP_SERVICE_URL", &base_url),
            ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
            ("DATAVIZ_MCP_TIMEOUT_MS", "200"),
        ],
        &["--tools-mode", "full"],
    );
    impatient.initialize();
    let timed_out = impatient.rpc(
        28,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "slow-proj"}}),
    );
    assert_failure(&timed_out["result"], "MCP_TIMEOUT", true);
    let unknown = client.rpc(
        29,
        "tools/call",
        json!({"name": "execute_sql", "arguments": {}}),
    );
    assert_eq!(unknown["error"]["code"], -32601);

    let reqs = recorded.lock().unwrap();
    assert!(reqs.iter().all(|r| !r.target.contains("/authoring/drafts")));
    let forwarded: Vec<_> = reqs
        .iter()
        .filter(|r| {
            r.method == "POST"
                && (r.target.contains("/authoring/operations/")
                    || r.target.contains("/agent/proposals")
                    || r.target.contains("/agent/dashboard-proposals"))
        })
        .collect();
    assert_eq!(forwarded.len(), 8);
    assert!(
        forwarded
            .iter()
            .any(|r| r.target == "/api/projects/telemetry-proj/agent/proposals")
    );
    assert!(
        forwarded
            .iter()
            .any(|r| r.target == "/api/projects/telemetry-proj/agent/dashboard-proposals")
    );
    assert!(reqs.iter().all(|r| !r.target.contains("steal")));
    assert!(reqs.iter().all(
        |r| r.authorization.as_deref() == Some("Bearer oidc-jwt-secret-should-never-leak-9911")
    ));
    assert!(reqs.iter().any(|r| r.method == "POST"
        && r.target == "/api/projects/telemetry-proj/analysis"
        && r.body.contains("telemetry_events")));
    let access_pos = reqs
        .iter()
        .position(|r| r.target == "/api/projects/telemetry-proj/access")
        .unwrap();
    let conn_pos = reqs
        .iter()
        .position(|r| r.target == "/api/connectors")
        .unwrap();
    assert!(access_pos < conn_pos);

    let stderr = client.stderr_lines.lock().unwrap().join("\n");
    assert!(!stderr.contains(SECRET_TOKEN));
}
