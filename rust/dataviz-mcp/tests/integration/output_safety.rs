use dataviz_mcp::safety::{
    REDACTED_DESCRIPTION, assert_output_safe, contains_sensitive_text, redact_secret_descriptions,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

const TOKEN: &str = "synthetic-output-safety-token-0123456789";
const BENIGN: &str = "Password: reset flag indicating a pending reset";

const ASSIGNMENTS: &[(&str, &str)] = &[
    (BENIGN, "reset flag"),
    ("password=hunter2", "hunter2"),
    ("token: abc123xyz", "abc123xyz"),
    ("api_key: sk_live_123", "sk_live_123"),
    ("Password: s3cr3t", "s3cr3t"),
    (
        "Password: reset flag. Service login uses password=hunter2",
        "hunter2",
    ),
];

const ALWAYS_BLOCKED: &[(&str, &str)] = &[
    ("postgres://u:hunter2pw@host/db", "hunter2pw"),
    ("password: see postgres://u:hunter2pw@host/db", "hunter2pw"),
    ("-----BEGIN RSA PRIVATE KEY-----", "PRIVATE KEY"),
    ("password: -----BEGIN RSA PRIVATE KEY-----", "PRIVATE KEY"),
    (TOKEN, TOKEN),
    ("token: synthetic-output-safety-token-0123456789", TOKEN),
];

fn authoring(entity: &str, field: &str, metric: &str) -> Value {
    json!({
        "head": {
            "id": "v1",
            "semantic": {
                "name": "synthetic",
                "schema_version": "1.0.0",
                "entities": [{
                    "name": "accounts",
                    "description": entity,
                    "fields": [
                        {"name": "reset_pending", "data_type": "boolean", "description": field},
                        {"name": "region", "data_type": "string", "description": "Sales region"}
                    ]
                }],
                "metrics": [{"name": "resets", "description": metric}]
            }
        }
    })
}

fn guard(mut payload: Value) -> Result<Value, &'static str> {
    redact_secret_descriptions(&mut payload, Some(TOKEN));
    assert_output_safe(&payload, Some(TOKEN)).map_err(|failure| failure.code)?;
    Ok(payload)
}

#[test]
fn secret_shaped_descriptions_are_redacted_and_the_model_is_preserved() {
    for (text, _) in ASSIGNMENTS {
        assert!(contains_sensitive_text(text), "{text}");
        assert!(assert_output_safe(&authoring("a", text, "m"), Some(TOKEN)).is_err());
        assert_eq!(
            guard(authoring(text, text, text)),
            Ok(authoring(
                REDACTED_DESCRIPTION,
                REDACTED_DESCRIPTION,
                REDACTED_DESCRIPTION
            )),
            "{text}"
        );
    }
    let clean = authoring("Account holders", "Reset pending flag", "Count of resets");
    assert_eq!(guard(clean.clone()), Ok(clean));
}

#[test]
fn credentials_keys_and_token_echoes_in_descriptions_stay_blocked() {
    for (text, _) in ALWAYS_BLOCKED {
        for payload in [
            authoring(text, "f", "m"),
            authoring("e", text, "m"),
            authoring("e", "f", text),
        ] {
            assert_eq!(guard(payload), Err("MCP_OUTPUT_BLOCKED"), "{text}");
        }
    }
}

#[test]
fn everything_outside_canonical_descriptions_stays_strict() {
    let secret = "password=hunter2";
    for pointer in [
        "/head/semantic/name",
        "/head/semantic/entities/0/name",
        "/head/semantic/entities/0/fields/0/name",
        "/head/semantic/entities/0/fields/0/data_type",
        "/head/semantic/metrics/0/name",
    ] {
        let mut payload = authoring("e", "f", "m");
        *payload.pointer_mut(pointer).unwrap() = json!(secret);
        assert_eq!(guard(payload), Err("MCP_OUTPUT_BLOCKED"), "{pointer}");
    }
    for payload in [
        json!({"description": secret}),
        json!({"entities": [{"description": secret}]}),
        json!({"semantic": {"description": secret}}),
        json!({"semantic": {"parameters": [{"description": secret}]}}),
        json!({"semantic": {"metrics": [{"description": [secret]}]}}),
        json!({"semantic": {"entities": [{"password": "x"}]}}),
        json!({"semantic": {"entities": [{"fields": [{"description": "f", "api_key": "x"}]}]}}),
    ] {
        assert_eq!(
            guard(payload.clone()),
            Err("MCP_OUTPUT_BLOCKED"),
            "{payload}"
        );
    }
}

fn start_backend(responses: Vec<(String, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let request = String::from_utf8_lossy(&request);
            let target = request.split_whitespace().nth(1).unwrap_or_default();
            let (status, body) = responses
                .iter()
                .find(|(project, _)| {
                    target == format!("/api/projects/{project}/authoring?part=semantic")
                })
                .map_or(("404 Not Found", "{}"), |(_, body)| {
                    ("200 OK", body.as_str())
                });
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base_url
}

struct Server {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<String>,
    next_id: u64,
}

impl Server {
    fn start(base_url: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dataviz-mcp"))
            .env_remove("DATAVIZ_MCP_OIDC_TOKEN_FILE")
            .env_remove("DATAVIZ_MCP_TIMEOUT_MS")
            .env_remove("DATAVIZ_MCP_MAX_UPSTREAM_BYTES")
            .env("DATAVIZ_MCP_SERVICE_URL", base_url)
            .env("DATAVIZ_MCP_OIDC_TOKEN", TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            input,
            output,
            next_id: 0,
        };
        server.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "output-safety-test", "version": "1"}
            }),
        );
        server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
        self.input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> String {
        self.next_id += 1;
        self.send(
            json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}),
        );
        self.output
            .recv_timeout(Duration::from_secs(10))
            .expect("MCP server response deadline")
    }

    fn analysis_context(&mut self, arguments: Value) -> (String, Value) {
        let line = self.request(
            "tools/call",
            json!({"name": "analysis_context", "arguments": arguments}),
        );
        let response: Value = serde_json::from_str(&line).unwrap();
        (line, response["result"].clone())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn analysis_context_never_echoes_secrets_from_descriptions() {
    let projects = ASSIGNMENTS
        .iter()
        .enumerate()
        .map(|(index, (text, _))| (format!("redacted-{index}"), text))
        .chain(
            ALWAYS_BLOCKED
                .iter()
                .enumerate()
                .map(|(index, (text, _))| (format!("blocked-{index}"), text)),
        )
        .map(|(project, text)| (project, authoring("e", text, "m").to_string()))
        .collect();
    let mut server = Server::start(&start_backend(projects));

    for (index, (_, secret)) in ASSIGNMENTS.iter().enumerate() {
        let project = format!("redacted-{index}");
        let expected = authoring("e", REDACTED_DESCRIPTION, "m");
        let semantic = &expected["head"]["semantic"];

        let (line, full) = server.analysis_context(json!({"project_id": project}));
        assert_eq!(full["isError"], false, "{line}");
        assert_eq!(&full["structuredContent"]["semantic_model"], semantic);
        assert!(!line.contains(secret), "{line}");

        let (line, page) = server.analysis_context(
            json!({"project_id": project, "section": "fields", "entity": "accounts"}),
        );
        assert_eq!(
            page["structuredContent"]["items"],
            semantic["entities"][0]["fields"]
        );
        assert!(!line.contains(secret), "{line}");
    }

    for (index, (_, secret)) in ALWAYS_BLOCKED.iter().enumerate() {
        let (line, result) =
            server.analysis_context(json!({"project_id": format!("blocked-{index}")}));
        assert_eq!(result["isError"], true, "{line}");
        assert!(line.contains("MCP_OUTPUT_BLOCKED"), "{line}");
        assert!(!line.contains(secret), "{line}");
    }
}
