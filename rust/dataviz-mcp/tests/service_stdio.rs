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
    fn spawn(envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dataviz-mcp"));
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
                vec![("Location", "http://127.0.0.1:9/steal".to_string())],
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
                (200, vec![], authoring.to_string(), 1_500)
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
            ("POST", "/api/projects/telemetry-proj/authoring/drafts") => {
                (500, vec![], json!({"error": "MUST_NOT_BE_CALLED"}).to_string(), 0)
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
                assert_eq!(forwarded["title"], "Owners");
                assert!(forwarded["query"].is_object());
                assert!(forwarded.get("version_id").is_none());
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
    let mut client = McpStdioClient::spawn(&[
        ("DATAVIZ_MCP_SERVICE_URL", &base_url),
        ("DATAVIZ_MCP_OIDC_TOKEN", SECRET_TOKEN),
        ("DATAVIZ_MCP_TIMEOUT_MS", "450"),
        ("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", "131072"),
    ]);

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

    let listed = client.rpc(2, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for (routed, read_only) in [
        ("inspect_project", true),
        ("validate_operations", true),
        ("preview_operations", true),
        ("request_authoring_proposal", false),
        ("analysis_propose_dashboard", false),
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

    let ctx = client.rpc(
        7,
        "tools/call",
        json!({"name": "analysis_context", "arguments": {"project_id": "telemetry-proj"}}),
    );
    assert_eq!(ctx["result"]["structuredContent"]["version_id"], "ver-101");

    let qry = client.rpc(
        8,
        "tools/call",
        json!({
            "name": "analysis_query",
            "arguments": {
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
        json!({"name": "analysis_replay", "arguments": {"project_id": "telemetry-proj", "snapshot_id": "snap-tele-1"}}),
    );
    assert_eq!(
        replay["result"]["structuredContent"]["snapshot_id"],
        "snap-tele-2"
    );

    let ans = client.rpc(
        11,
        "tools/call",
        json!({"name": "analysis_answer", "arguments": {"project_id": "telemetry-proj", "question": "Which tier has highest latency?"}}),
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
    let dashboard_query = json!({
        "from_datasource": "telemetry_events",
        "select": [{"alias": "total_latency", "expression": {
            "kind": "agg", "name": "sum",
            "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}]
        }}]
    });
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
            "MCP_ACCESS_DENIED:",
        ),
        (
            45,
            "request_authoring_proposal",
            "stale-proj",
            "MCP_STATE_CONFLICT:",
        ),
        (
            46,
            "analysis_propose_dashboard",
            "no-analysis-proj",
            "MCP_ANALYSIS_UNAVAILABLE:",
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
        assert!(
            res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with(code),
            "{name}: {res}"
        );
        assert!(res["result"]["structuredContent"].is_null());
    }

    for (id, name, arguments, code) in [
        (
            47,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "approver": "forged"}),
            "MCP_IDENTITY_SPOOF_REJECTED:",
        ),
        (
            48,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "acknowledge_high_cost": true}),
            "MCP_SERVER_DERIVED_REJECTED:",
        ),
        (
            49,
            "preview_operations",
            json!({"project_id": "telemetry-proj", "expected_base_version": 2}),
            "MCP_INVALID_ARGUMENT:",
        ),
        (
            50,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "message": "password=hunter2"}),
            "MCP_INVALID_ARGUMENT:",
        ),
        (
            51,
            "validate_operations",
            json!({"project_id": "telemetry-proj", "semantic_ops": [{"kind": "add", "sql": "SELECT 1"}]}),
            "MCP_INVALID_ARGUMENT:",
        ),
        (
            52,
            "analysis_propose_dashboard",
            json!({"project_id": "telemetry-proj", "query": dashboard_query.clone(), "title": "password=abc"}),
            "MCP_INVALID_ARGUMENT:",
        ),
        (
            153,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "Cost_Report": {}}),
            "MCP_SERVER_DERIVED_REJECTED:",
        ),
        (
            154,
            "request_authoring_proposal",
            json!({"project_id": "telemetry-proj", "presentation_ops": [{"kind": "add_visual", "payload": {"requires_user_confirmation": false}}]}),
            "MCP_SERVER_DERIVED_REJECTED:",
        ),
    ] {
        let res = client.rpc(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        assert!(
            res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with(code),
            "{name}: {res}"
        );
        assert!(res["result"]["structuredContent"].is_null());
    }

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
    assert!(
        redirect["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_SERVICE_UNAVAILABLE:")
    );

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

    let timed_out = client.rpc(
        28,
        "tools/call",
        json!({"name": "inspect_project", "arguments": {"project_id": "slow-proj"}}),
    );
    assert!(
        timed_out["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("MCP_TIMEOUT:")
    );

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
    assert_eq!(forwarded.len(), 7);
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
