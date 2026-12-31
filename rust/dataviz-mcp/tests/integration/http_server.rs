use dataviz_mcp::{HttpServerConfig, ToolsMode, start_http_server};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::TcpListener as StdTcpListener,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
struct RecordedUpstream {
    method: String,
    target: String,
    authorization: Option<String>,
    body: String,
}

type UpstreamResponder = Arc<
    dyn Fn(&str, &str, Option<&str>, &str) -> (u16, Vec<(&'static str, String)>, String, u64)
        + Send
        + Sync,
>;

async fn start_mock_upstream(
    responder: UpstreamResponder,
) -> (String, Arc<Mutex<Vec<RecordedUpstream>>>, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_ref = Arc::clone(&recorded);
    let ct = CancellationToken::new();
    let ct_loop = ct.clone();

    tokio::spawn(async move {
        loop {
            let (mut stream, _) = tokio::select! {
                _ = ct_loop.cancelled() => break,
                res = listener.accept() => match res {
                    Ok(pair) => pair,
                    Err(_) => break,
                }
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
                recorded_ref.lock().unwrap().push(RecordedUpstream {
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
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let mut head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nConnection: close\r\n"
                );
                if !target.contains("unsized") {
                    head.push_str(&format!("Content-Length: {}\r\n", resp_body.len()));
                }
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

    (format!("http://127.0.0.1:{}", addr.port()), recorded, ct)
}

async fn wait_for_upstream(
    recorded: &Mutex<Vec<RecordedUpstream>>,
    matches: impl Fn(&RecordedUpstream) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !recorded.lock().unwrap().iter().any(&matches) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the request did not reach the backend");
}

fn synthetic_authoring_state(tenant_tag: &str) -> Value {
    json!({
        "head": {
            "id": format!("ver-{tenant_tag}-1"),
            "version_number": 1,
            "checksum": format!("sha256:{tenant_tag}"),
            "semantic": {
                "name": format!("Model {tenant_tag}"),
                "schema_version": "1.0",
                "entities": [
                    {
                        "name": "events",
                        "description": format!("Events for {tenant_tag}"),
                        "fields": [
                            {"name": "latency", "data_type": "integer", "hidden": false, "description": "Latency"}
                        ]
                    }
                ],
                "metrics": [],
                "parameters": [],
                "filters": [],
                "relationships": [],
                "rls_intents": []
            },
            "presentation": {
                "doc_id": format!("doc-{tenant_tag}"),
                "schema_version": "1.0",
                "pages": [{"page_id": "p1", "name": "Overview", "visuals": []}]
            },
            "interaction": {
                "schema_version": "1.0",
                "pages": [{"page_id": "p1"}],
                "global_filters": []
            }
        },
        "history": [],
        "published_version": null
    })
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn rpc_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Accept",
        "application/json, text/event-stream".parse().unwrap(),
    );
    headers.insert("Content-Type", "application/json".parse().unwrap());
    headers.insert("MCP-Protocol-Version", "2025-06-18".parse().unwrap());
    headers
}

async fn call_tool(
    client: &reqwest::Client,
    endpoint: &str,
    id: u64,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    client
        .post(endpoint)
        .headers(rpc_headers())
        .header("Authorization", token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn failure_text(result: &Value) -> &str {
    assert_eq!(result["result"]["isError"], true);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    let (code, message) = text.split_once(": ").unwrap();
    assert_eq!(
        result["result"]["structuredContent"],
        json!({"code": code, "message": message, "retryable": false})
    );
    assert!(!result.to_string().contains("tok-alpha-111"));
    text
}

#[test]
fn cli_http_mode_fails_closed_on_forbidden_or_invalid_env() {
    let bin = env!("CARGO_BIN_EXE_dataviz-mcp");

    let service = ("DATAVIZ_MCP_SERVICE_URL", "http://127.0.0.1:8080");
    let hosts = ("DATAVIZ_MCP_ALLOWED_HOSTS", "127.0.0.1");
    for (arg, envs, reason) in [
        (
            "--http",
            vec![
                service,
                hosts,
                ("DATAVIZ_MCP_OIDC_TOKEN", "forbidden-static-token"),
            ],
            "DATAVIZ_MCP_CONFIGURATION_ERROR: Static OIDC token environment variables are forbidden",
        ),
        (
            "--http",
            vec![service],
            "DATAVIZ_MCP_CONFIGURATION_ERROR: DATAVIZ_MCP_ALLOWED_HOSTS is required",
        ),
        (
            "--http",
            vec![service, hosts, ("DATAVIZ_MCP_HTTP_BIND", "0.0.0.0:0")],
            "DATAVIZ_MCP_CONFIGURATION_ERROR: DATAVIZ_MCP_HTTP_BIND must use a loopback IP",
        ),
        (
            "--unknown",
            vec![],
            "DATAVIZ_MCP_MAX_HTTP_BODY_BYTES\n  DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS",
        ),
    ] {
        let mut command = Command::new(bin);
        for name in [
            "SERVICE_URL",
            "ALLOWED_HOSTS",
            "OIDC_TOKEN",
            "OIDC_TOKEN_FILE",
            "HTTP_BIND",
            "HTTP_ALLOW_NON_LOOPBACK",
        ] {
            command.env_remove(format!("DATAVIZ_MCP_{name}"));
        }
        let output = command.arg(arg).envs(envs).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(output.stdout.is_empty());
        assert!(stderr.contains(reason), "{stderr}");
        assert!(!stderr.contains("forbidden-static-token"));
    }
}

#[tokio::test]
async fn analysis_context_continuations_recheck_head_authorization_and_output_safety() {
    use std::sync::atomic::{AtomicU8, Ordering};

    let head_revision = Arc::new(AtomicU8::new(1));
    let revision = Arc::clone(&head_revision);
    let responder: UpstreamResponder =
        Arc::new(
            move |method, target, auth, _| match (method, target, auth) {
                (
                    "GET",
                    "/api/connectors",
                    Some("Bearer tok-alpha-111" | "Bearer tok-denied-222"),
                ) => (200, vec![], "{}".into(), 0),
                (
                    "GET",
                    "/api/projects/proj-1/authoring?part=semantic",
                    Some("Bearer tok-alpha-111"),
                ) => {
                    let mut state = synthetic_authoring_state("alpha");
                    state["head"]["semantic"]["entities"][0]["fields"] =
                        json!([{"name": "first"}, {"name": "second"}]);
                    let revision = revision.load(Ordering::SeqCst);
                    state["head"]["id"] = json!(format!("ver-alpha-{revision}"));
                    if revision == 3 {
                        state["head"]["semantic"]["name"] = json!("tok-alpha-111");
                    }
                    (200, vec![], state.to_string(), 0)
                }
                (
                    "GET",
                    "/api/projects/proj-1/authoring?part=semantic",
                    Some("Bearer tok-denied-222"),
                ) => (403, vec![], "{}".into(), 0),
                _ => (404, vec![], "{}".into(), 0),
            },
        );
    let (upstream_url, _, upstream_ct) = start_mock_upstream(responder).await;
    let mut config = HttpServerConfig::from_values(
        &upstream_url,
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        5_000,
        256_000,
        1_048_576,
        32,
    )
    .unwrap();
    config.tools_mode = ToolsMode::Adaptive;
    let handle = start_http_server(config, CancellationToken::new())
        .await
        .unwrap();
    let endpoint = format!("http://{}/mcp", handle.local_addr());
    let client = build_http_client();
    let alpha = "Bearer tok-alpha-111";
    let first_args =
        json!({"project_id": "proj-1", "section": "fields", "entity": "events", "limit": 1});
    let first = call_tool(
        &client,
        &endpoint,
        1,
        alpha,
        "analysis_context",
        first_args.clone(),
    )
    .await;
    let page = &first["result"]["structuredContent"];
    assert_eq!(page["items"], json!([{"name": "first"}]));
    assert_eq!(page["version_id"], "ver-alpha-1");
    assert_eq!(page["next_offset"], 1);

    let mut continuation = first_args.clone();
    continuation["version_id"] = page["version_id"].clone();
    continuation["offset"] = page["next_offset"].clone();
    let denied = call_tool(
        &client,
        &endpoint,
        2,
        "Bearer tok-denied-222",
        "analysis_context",
        continuation.clone(),
    )
    .await;
    assert!(failure_text(&denied).starts_with("MCP_ACCESS_DENIED:"));

    let last = call_tool(
        &client,
        &endpoint,
        3,
        alpha,
        "analysis_context",
        continuation.clone(),
    )
    .await;
    let last_page = &last["result"]["structuredContent"];
    assert_eq!(last_page["items"], json!([{"name": "second"}]));
    assert_eq!(last_page["next_offset"], Value::Null);

    head_revision.store(2, Ordering::SeqCst);
    let stale = call_tool(
        &client,
        &endpoint,
        4,
        alpha,
        "analysis_context",
        continuation,
    )
    .await;
    assert!(failure_text(&stale).starts_with("MCP_STATE_CONFLICT:"));

    head_revision.store(3, Ordering::SeqCst);
    let blocked = call_tool(&client, &endpoint, 5, alpha, "analysis_context", first_args).await;
    assert!(failure_text(&blocked).starts_with("MCP_OUTPUT_BLOCKED:"));
    assert!(!blocked.to_string().contains("tok-alpha-111"));

    handle.shutdown().await;
    upstream_ct.cancel();
}

#[tokio::test]
async fn http_transport_enforces_per_request_auth_isolation_and_precision() {
    let responder: UpstreamResponder = Arc::new(|method, target, auth, body| {
        if target == "/api/connectors" && method == "GET" {
            return match auth {
                Some("Bearer tok-alpha-111")
                | Some("Bearer tok-beta-222")
                | Some("Bearer tok-leak-333")
                | Some("Bearer tok-readonly-444") => (
                    200,
                    vec![],
                    json!({"connectors": ["postgres"]}).to_string(),
                    0,
                ),
                Some("Bearer tok-noscope") => (
                    403,
                    vec![],
                    json!({"error": "ACCESS_DENIED"}).to_string(),
                    0,
                ),
                Some("Bearer tok-ratelimit") => (
                    429,
                    vec![("Retry-After", "7".into())],
                    json!({"error": "RATE_LIMITED"}).to_string(),
                    0,
                ),
                Some("Bearer tok-redirect") => {
                    (302, vec![("Location", "/evil".into())], String::new(), 0)
                }
                Some("Bearer tok-huge") => (200, vec![], "x".repeat(65_537), 0),
                _ => (
                    401,
                    vec![],
                    json!({"error": "OIDC_TOKEN_INVALID"}).to_string(),
                    0,
                ),
            };
        }
        let tenant = match auth {
            Some("Bearer tok-alpha-111") => "alpha",
            Some("Bearer tok-beta-222") => "beta",
            Some("Bearer tok-leak-333") => "leak",
            Some("Bearer tok-readonly-444") => "readonly",
            _ => {
                return (
                    401,
                    vec![],
                    json!({"error": "OIDC_TOKEN_INVALID"}).to_string(),
                    0,
                );
            }
        };
        if target == "/api/projects/proj-1/authoring" && method == "GET" {
            if tenant == "leak" {
                let mut leaked = synthetic_authoring_state("leak");
                leaked["head"]["semantic"]["name"] = json!("leaked tok-leak-333");
                return (200, vec![], leaked.to_string(), 0);
            }
            return (
                200,
                vec![],
                synthetic_authoring_state(tenant).to_string(),
                0,
            );
        }
        if target == "/api/projects/unsized/authoring" {
            let mut state = synthetic_authoring_state(tenant);
            state["pad"] = json!("x".repeat(256_000));
            return (200, vec![], state.to_string(), 0);
        }
        if target == "/api/projects/proj-1/analysis" && method == "POST" {
            assert!(body.contains("telemetry_events"));
            return (
                200,
                vec![],
                r#"{"snapshot_id":"snap-u64","rows":[{"big_sum":18446744073709551617,"tenant":"alpha"}]}"#.to_string(),
                0,
            );
        }
        if target == "/api/projects/proj-big/authoring/versions/ver-big" && method == "GET" {
            let padding = "x".repeat(70_000);
            let huge = json!({
                "head": {
                    "id": "ver-big",
                    "version_number": 1,
                    "checksum": "sha",
                    "semantic": {"name": padding, "schema_version": "1.0", "entities": [], "metrics": [], "parameters": [], "filters": [], "relationships": [], "rls_intents": []},
                    "presentation": {"doc_id": "d", "schema_version": "1.0", "pages": []},
                    "interaction": {"schema_version": "1.0", "pages": [], "global_filters": []}
                },
                "history": [],
                "published_version": null
            });
            return (200, vec![], huge.to_string(), 0);
        }
        if method == "POST" && target == "/api/projects/proj-1/agent/proposals" {
            if auth != Some("Bearer tok-alpha-111") {
                return (
                    403,
                    vec![],
                    json!({"error": "ACCESS_DENIED"}).to_string(),
                    0,
                );
            }
            let forwarded: Value = serde_json::from_str(body).unwrap();
            if forwarded["expected_base_checksum"] == json!("stale") {
                return (
                    409,
                    vec![],
                    json!({"error": "AUTHORING_CONFLICT"}).to_string(),
                    0,
                );
            }
            return (
                201,
                vec![],
                json!({
                    "persisted": true,
                    "proposal_id": "prop-1",
                    "project_id": "proj-1",
                    "status": "pending",
                    "author": "alpha-author",
                    "base_checksum": "sha256:alpha"
                })
                .to_string(),
                0,
            );
        }
        (404, vec![], json!({"error": "NOT_FOUND"}).to_string(), 0)
    });

    let (upstream_url, recorded, upstream_ct) = start_mock_upstream(responder).await;
    let mut config = HttpServerConfig::from_values(
        &upstream_url,
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec!["http://127.0.0.1:3000".into()],
        5_000,
        256_000,
        1_048_576,
        32,
    )
    .unwrap();
    config.tools_mode = ToolsMode::Full;
    let shutdown = CancellationToken::new();
    let handle = start_http_server(config, shutdown).await.unwrap();
    let endpoint = format!("http://{}/mcp", handle.local_addr());
    let wrong_path = format!("http://{}/other", handle.local_addr());
    let client = build_http_client();

    let not_found = client
        .post(&wrong_path)
        .headers(rpc_headers())
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

    let anon = client
        .post(&endpoint)
        .headers(rpc_headers())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(anon.headers().get("www-authenticate").unwrap(), "Bearer");
    assert_eq!(
        anon.headers().get("cache-control").unwrap(),
        "private, no-store"
    );
    assert_eq!(anon.headers().get("vary").unwrap(), "Authorization");
    assert_eq!(
        anon.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert!(anon.headers().get("mcp-session-id").is_none());
    assert_eq!(
        anon.json::<Value>().await.unwrap(),
        json!({"error": "OIDC_TOKEN_INVALID"})
    );
    assert_eq!(recorded.lock().unwrap().len(), 0);

    for bad_auth in [
        "Basic dXNlcjpwYXNz",
        "Bearer ",
        "Bearer a b",
        "Bearer tok\tbar",
    ] {
        let resp = client
            .post(&endpoint)
            .headers(rpc_headers())
            .header("Authorization", bad_auth)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(recorded.lock().unwrap().len(), 0);

    let mut raw_del = TcpStream::connect(handle.local_addr()).await.unwrap();
    let raw_del_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer tok\x7fbar\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        handle.local_addr()
    );
    raw_del.write_all(raw_del_req.as_bytes()).await.unwrap();
    let mut raw_del_resp = String::new();
    raw_del.read_to_string(&mut raw_del_resp).await.unwrap();
    assert!(raw_del_resp.starts_with("HTTP/1.1 401") || raw_del_resp.starts_with("HTTP/1.1 400"));

    let mut raw_stream = TcpStream::connect(handle.local_addr()).await.unwrap();
    let raw_dup_auth = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer tok-alpha-111\r\nAuthorization: Bearer tok-beta-222\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        handle.local_addr()
    );
    raw_stream.write_all(raw_dup_auth.as_bytes()).await.unwrap();
    let mut raw_resp = String::new();
    raw_stream.read_to_string(&mut raw_resp).await.unwrap();
    assert!(raw_resp.starts_with("HTTP/1.1 401"));

    let mut raw_dup_host = TcpStream::connect(handle.local_addr()).await.unwrap();
    let dup_host_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nHost: evil.example\r\nAuthorization: Bearer tok-alpha-111\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        handle.local_addr()
    );
    raw_dup_host
        .write_all(dup_host_req.as_bytes())
        .await
        .unwrap();
    let mut dup_host_resp = String::new();
    raw_dup_host
        .read_to_string(&mut dup_host_resp)
        .await
        .unwrap();
    assert!(dup_host_resp.starts_with("HTTP/1.1 400"));

    let bad_origin = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .header("Origin", "https://evil.example")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bad_origin.json::<Value>().await.unwrap(),
        json!({"error": "ORIGIN_NOT_ALLOWED"})
    );
    assert_eq!(recorded.lock().unwrap().len(), 0);

    let expired = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-expired")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);

    let noscope = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-noscope")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(noscope.status(), StatusCode::FORBIDDEN);

    let ratelimited = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-ratelimit")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(ratelimited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(ratelimited.headers().get("retry-after").unwrap(), "7");

    let redirected = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-redirect")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(redirected.status(), StatusCode::SERVICE_UNAVAILABLE);

    let huge_probe = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-huge")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(huge_probe.status(), StatusCode::SERVICE_UNAVAILABLE);

    let method_get = client
        .get(&endpoint)
        .header("Authorization", "Bearer tok-alpha-111")
        .header("Accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(method_get.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(method_get.headers().get("allow").unwrap(), "POST");

    let init = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .header("Origin", "http://127.0.0.1:3000")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "rust-http-test", "version": "1.0"}
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init.status(), StatusCode::OK);
    assert!(init.headers().get("mcp-session-id").is_none());

    let listed = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed_json: Value = listed.json().await.unwrap();
    let tool_names: Vec<&str> = listed_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(tool_names.len(), 38);
    assert!(tool_names.contains(&"manage_bookmarks"));
    let listed_tools: HashMap<&str, &Value> = listed_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t))
        .collect();
    for (name, keys) in [
        (
            "search_visual_capabilities",
            &["category", "intent", "limit", "project_id", "query"][..],
        ),
        (
            "knowledge_get_document",
            &[
                "char_start",
                "chunk_id",
                "document_id",
                "max_chars",
                "neighbor_chunks",
                "project_id",
                "source_id",
            ][..],
        ),
    ] {
        let tool = listed_tools[name];
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{name}");
        assert_eq!(tool["annotations"]["idempotentHint"], true, "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        let mut properties: Vec<&str> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        properties.sort_unstable();
        assert_eq!(properties, keys, "{name}");
    }
    let batch_keys = [
        "interaction_ops",
        "presentation_ops",
        "project_id",
        "semantic_ops",
    ];
    for (name, read_only, idempotent, keys) in [
        ("validate_operations", true, true, &batch_keys[..]),
        ("preview_operations", true, true, &batch_keys[..]),
        (
            "request_authoring_proposal",
            false,
            false,
            &[
                "expected_base_checksum",
                "interaction_ops",
                "message",
                "presentation_ops",
                "project_id",
                "semantic_ops",
            ][..],
        ),
        (
            "analysis_propose_dashboard",
            false,
            false,
            &["project_id", "query", "title", "version_id"][..],
        ),
    ] {
        let tool = listed_tools[name];
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        assert_eq!(tool["annotations"]["idempotentHint"], idempotent, "{name}");
        assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        let mut properties: Vec<&str> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        properties.sort_unstable();
        assert_eq!(properties, keys, "{name}");
    }

    let (res_alpha, res_beta) = tokio::join!(
        client
            .post(&endpoint)
            .headers(rpc_headers())
            .header("Authorization", "Bearer tok-alpha-111")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "inspect_project", "arguments": {"project_id": "proj-1"}}
            }))
            .send(),
        client
            .post(&endpoint)
            .headers(rpc_headers())
            .header("Authorization", "Bearer tok-beta-222")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "inspect_project", "arguments": {"project_id": "proj-1"}}
            }))
            .send(),
    );
    let alpha_body: Value = res_alpha.unwrap().json().await.unwrap();
    let beta_body: Value = res_beta.unwrap().json().await.unwrap();
    assert_eq!(
        alpha_body["result"]["structuredContent"]["semantic"]["name"],
        "Model alpha"
    );
    assert_eq!(
        beta_body["result"]["structuredContent"]["semantic"]["name"],
        "Model beta"
    );

    let unauth_followup = client
        .post(&endpoint)
        .headers(rpc_headers())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {"name": "inspect_project", "arguments": {"project_id": "proj-1"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_followup.status(), StatusCode::UNAUTHORIZED);

    let precision_resp = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "analysis_query",
                "arguments": {
                    "idempotency_key": "precision-1",
                    "project_id": "proj-1",
                    "query": {"from_datasource": "telemetry_events", "select": [{"alias": "c", "expression": {"kind": "literal", "value": 18446744073709551617u128}}]}
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(precision_resp.status(), StatusCode::OK);
    let precision_text = precision_resp.text().await.unwrap();
    assert!(precision_text.contains("18446744073709551617"));

    let leaked_resp = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-leak-333")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "inspect_project", "arguments": {"project_id": "proj-1"}}
        }))
        .send()
        .await
        .unwrap();
    let leaked_text = leaked_resp.text().await.unwrap();
    assert!(!leaked_text.contains("tok-leak-333"));
    assert!(leaked_text.contains("MCP_OUTPUT_BLOCKED"));

    let too_big_result = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {"name": "get_authoring_version", "arguments": {"project_id": "proj-big", "version_id": "ver-big"}}
        }))
        .send()
        .await
        .unwrap();
    let too_big_json: Value = too_big_result.json().await.unwrap();
    assert_eq!(too_big_json["result"]["isError"], true);
    assert!(
        too_big_json["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("MCP_VERSION_TOO_LARGE")
    );

    let unsized_result = call_tool(
        &client,
        &endpoint,
        9,
        "Bearer tok-alpha-111",
        "inspect_project",
        json!({"project_id": "unsized"}),
    )
    .await;
    assert_eq!(
        failure_text(&unsized_result),
        "MCP_RESPONSE_TOO_LARGE: Backend response exceeded byte budget."
    );

    let removal = json!({"kind": "remove", "name": "total", "payload": null, "target": "metric"});
    let proposed = call_tool(
        &client,
        &endpoint,
        13,
        "Bearer tok-alpha-111",
        "request_authoring_proposal",
        json!({
            "project_id": "proj-1",
            "message": "Remove total",
            "semantic_ops": [removal.clone()],
            "expected_base_checksum": "sha256:alpha"
        }),
    )
    .await;
    assert_eq!(proposed["result"]["isError"], false);
    assert_eq!(proposed["result"]["structuredContent"]["status"], "pending");
    assert_eq!(
        proposed["result"]["structuredContent"]["author"],
        "alpha-author"
    );

    let denied = call_tool(
        &client,
        &endpoint,
        15,
        "Bearer tok-readonly-444",
        "request_authoring_proposal",
        json!({"project_id": "proj-1", "semantic_ops": [removal.clone()]}),
    )
    .await;
    assert_eq!(
        failure_text(&denied),
        "MCP_ACCESS_DENIED: Access denied, or the resource does not exist. Final for this identity: report it, do not retry or work around it. request_authoring_proposal needs the author permission on the project; someone who manages it can grant you editor access."
    );

    let conflict = call_tool(
        &client,
        &endpoint,
        16,
        "Bearer tok-alpha-111",
        "request_authoring_proposal",
        json!({"project_id": "proj-1", "expected_base_checksum": "stale"}),
    )
    .await;
    assert_eq!(
        failure_text(&conflict),
        "MCP_STATE_CONFLICT: The request conflicts with the current durable state. Backend code: AUTHORING_CONFLICT."
    );

    let unknown = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-alpha-111")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "nonexistent_tool", "arguments": {}}
        }))
        .send()
        .await
        .unwrap();
    let unknown_json: Value = unknown.json().await.unwrap();
    assert_eq!(unknown_json["error"]["code"], -32601);
    let message = unknown_json["error"]["message"].as_str().unwrap();
    assert!(message.contains("nonexistent_tool") && message.contains("tools/list"));

    {
        let log = recorded.lock().unwrap();
        assert!(log.iter().all(|r| r.authorization.is_some()));
        assert!(log.iter().any(|r| {
            r.method == "POST"
                && r.target == "/api/projects/proj-1/analysis"
                && r.authorization.as_deref() == Some("Bearer tok-alpha-111")
                && r.body.contains("18446744073709551617")
        }));
        assert!(log.iter().any(|r| {
            r.method == "GET"
                && r.target == "/api/projects/proj-1/authoring"
                && r.authorization.as_deref() == Some("Bearer tok-beta-222")
        }));
        assert!(log.iter().all(|r| !r.target.contains("/authoring/drafts")));
        assert!(log.iter().all(|r| r.target != "/evil"));
        let forwarded: Vec<_> = log
            .iter()
            .filter(|r| r.method == "POST" && r.target == "/api/projects/proj-1/agent/proposals")
            .collect();
        assert_eq!(forwarded.len(), 3);
        assert!(forwarded.iter().any(|r| {
            r.body
                .contains("\"expected_base_checksum\":\"sha256:alpha\"")
                && r.body.contains("\"message\":\"Remove total\"")
        }));
        assert_eq!(
            forwarded
                .iter()
                .filter(|r| r.authorization.as_deref() == Some("Bearer tok-readonly-444"))
                .count(),
            1
        );
    }

    handle.shutdown().await;
    upstream_ct.cancel();
}

#[tokio::test]
async fn http_transport_enforces_empty_origin_policy_body_cap_and_unreachable_auth() {
    let responder: UpstreamResponder = Arc::new(move |_method, target, _auth, _body| {
        if target == "/api/connectors" {
            return (200, vec![], json!({"connectors": []}).to_string(), 0);
        }
        (200, vec![], json!({}).to_string(), 0)
    });

    let (upstream_url, recorded, upstream_ct) = start_mock_upstream(responder).await;
    let config = HttpServerConfig::from_values(
        &upstream_url,
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        2_000,
        65_536,
        2_048,
        8,
    )
    .unwrap();
    let shutdown = CancellationToken::new();
    let handle = start_http_server(config, shutdown).await.unwrap();
    let endpoint = format!("http://{}/mcp", handle.local_addr());
    let client = build_http_client();

    let origin_rejected = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-a")
        .header("Origin", "http://127.0.0.1:3000")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(origin_rejected.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        origin_rejected.json::<Value>().await.unwrap(),
        json!({"error": "ORIGIN_NOT_ALLOWED"})
    );

    let bad_host = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Host", "evil.internal")
        .header("Authorization", "Bearer tok-a")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bad_host.json::<Value>().await.unwrap(),
        json!({"error": "HOST_NOT_ALLOWED"})
    );
    assert!(recorded.lock().unwrap().is_empty());

    let huge_body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"pad":"{}"}}}}"#,
        "a".repeat(3000)
    );
    let oversized = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-a")
        .body(huge_body)
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let mut chunked = TcpStream::connect(handle.local_addr()).await.unwrap();
    let chunked_request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer tok-chunked\r\nTransfer-Encoding: chunked\r\n\r\n801\r\n{}",
        handle.local_addr(),
        "a".repeat(2_049)
    );
    chunked.write_all(chunked_request.as_bytes()).await.unwrap();
    let mut response = [0u8; 512];
    let count = tokio::time::timeout(Duration::from_secs(10), chunked.read(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response[..count]).starts_with("HTTP/1.1 413"));
    drop(chunked);

    handle.shutdown().await;
    upstream_ct.cancel();

    let silent_backend = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let silent_port = silent_backend.local_addr().unwrap().port();

    let down_cfg = HttpServerConfig::from_values(
        &format!("http://127.0.0.1:{silent_port}"),
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        500,
        65_536,
        1_048_576,
        8,
    )
    .unwrap();
    let down_handle = start_http_server(down_cfg, CancellationToken::new())
        .await
        .unwrap();
    let down_endpoint = format!("http://{}/mcp", down_handle.local_addr());
    let down_resp = client
        .post(&down_endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-a")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(down_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        down_resp.json::<Value>().await.unwrap(),
        json!({"error": "AUTH_SERVICE_UNAVAILABLE"})
    );
    down_handle.shutdown().await;
}

#[tokio::test]
async fn http_transport_rejects_requests_over_the_concurrency_limit() {
    let responder: UpstreamResponder =
        Arc::new(|_, _, _, _| (200, vec![], json!({"connectors": []}).to_string(), 0));
    let (upstream_url, recorded, upstream_ct) = start_mock_upstream(responder).await;
    let config = HttpServerConfig::from_values(
        &upstream_url,
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        30_000,
        65_536,
        2_048,
        1,
    )
    .unwrap();
    let handle = start_http_server(config, CancellationToken::new())
        .await
        .unwrap();
    let endpoint = format!("http://{}/mcp", handle.local_addr());
    let client = build_http_client();

    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string();
    let mut held = TcpStream::connect(handle.local_addr()).await.unwrap();
    let held_head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer tok-held\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        handle.local_addr(),
        body.len()
    );
    held.write_all(held_head.as_bytes()).await.unwrap();
    wait_for_upstream(&recorded, |call| {
        call.authorization.as_deref() == Some("Bearer tok-held")
    })
    .await;
    let limited = client
        .post(&endpoint)
        .headers(rpc_headers())
        .header("Authorization", "Bearer tok-a")
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    held.write_all(body.as_bytes()).await.unwrap();
    let mut held_response = String::new();
    held.read_to_string(&mut held_response).await.unwrap();
    assert!(held_response.starts_with("HTTP/1.1 200"));

    handle.shutdown().await;
    upstream_ct.cancel();
}

#[tokio::test]
async fn http_transport_bounds_idle_connections_before_reading_headers() {
    let mut config = HttpServerConfig::from_values(
        "http://127.0.0.1:1",
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        2_000,
        65_536,
        2_048,
        1,
    )
    .unwrap();
    config.header_timeout = Duration::from_secs(60);
    let handle = start_http_server(config, CancellationToken::new())
        .await
        .unwrap();
    let mut idle = Vec::new();
    for _ in 0..2 {
        let mut stream = TcpStream::connect(handle.local_addr()).await.unwrap();
        stream
            .write_all(b"GET /mcp HTTP/1.1\r\nHost: ")
            .await
            .unwrap();
        idle.push(stream);
    }
    let mut excess = TcpStream::connect(handle.local_addr()).await.unwrap();
    let mut byte = [0u8; 1];
    let closed = tokio::time::timeout(Duration::from_secs(10), excess.read(&mut byte)).await;
    assert!(
        matches!(closed, Ok(Ok(0))),
        "excess connection was not closed: {closed:?}"
    );

    idle[0].write_all(b"127.0.0.1\r\n\r\n").await.unwrap();
    let mut response = [0u8; 512];
    let count = tokio::time::timeout(Duration::from_secs(10), idle[0].read(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response[..count]).starts_with("HTTP/1.1 401"));
    drop(idle);
    drop(excess);
    handle.shutdown().await;
}

#[tokio::test]
async fn http_transport_closes_connections_that_never_send_a_request() {
    let mut config = HttpServerConfig::from_values(
        "http://127.0.0.1:1",
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        100,
        65_536,
        2_048,
        8,
    )
    .unwrap();
    config.header_timeout = Duration::from_millis(50);
    let handle = start_http_server(config, CancellationToken::new())
        .await
        .unwrap();
    let openings: [(&str, &[u8]); 4] = [
        ("silent", b""),
        ("partial HTTP/2 preface", b"PRI * HTTP/2.0\r\n"),
        ("partial HTTP/1 head", b"GET /mcp HTTP/1.1\r\nHost: "),
        (
            "idle HTTP/2",
            b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0",
        ),
    ];
    let mut streams = Vec::new();
    for (name, opening) in openings {
        let mut stream = TcpStream::connect(handle.local_addr()).await.unwrap();
        stream.write_all(opening).await.unwrap();
        streams.push((name, stream));
    }
    for (name, mut stream) in streams {
        let mut received = Vec::new();
        let closed =
            tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut received)).await;
        assert!(closed.is_ok(), "{name} connection stayed open");
    }
    handle.shutdown().await;
}

#[tokio::test]
async fn a_running_request_finishes_during_shutdown() {
    let responder: UpstreamResponder = Arc::new(|_, target, _, _| {
        if target.contains("proj-1") {
            let state = synthetic_authoring_state("alpha");
            return (200, vec![], state.to_string(), 600);
        }
        (200, vec![], json!({"connectors": []}).to_string(), 0)
    });
    let (upstream_url, recorded, upstream_ct) = start_mock_upstream(responder).await;
    let mut config = HttpServerConfig::from_values(
        &upstream_url,
        "127.0.0.1:0",
        false,
        "/mcp",
        vec!["127.0.0.1".into()],
        vec![],
        5_000,
        65_536,
        1_048_576,
        8,
    )
    .unwrap();
    config.tools_mode = ToolsMode::Full;
    let handle = start_http_server(config, CancellationToken::new())
        .await
        .unwrap();
    let endpoint = format!("http://{}/mcp", handle.local_addr());
    let running = tokio::spawn(async move {
        call_tool(
            &build_http_client(),
            &endpoint,
            1,
            "Bearer tok-a",
            "inspect_project",
            json!({"project_id": "proj-1"}),
        )
        .await
    });
    wait_for_upstream(&recorded, |call| call.target.contains("proj-1")).await;
    handle.shutdown().await;
    let finished = running.await.unwrap();
    assert_eq!(finished["result"]["isError"], false, "{finished}");
    assert_eq!(
        finished["result"]["structuredContent"]["semantic"]["name"],
        "Model alpha"
    );
    upstream_ct.cancel();
}
