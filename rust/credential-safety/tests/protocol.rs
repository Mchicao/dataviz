use dataviz_credential_safety::{
    MAX_DEPTH, PROTOCOL, REDACTED, execute_bytes, hash_safe_text, sanitize_text, scan_files,
};
use serde_json::{Value, json};

fn call(request: Value) -> Value {
    let mut full = json!({"protocol": PROTOCOL});
    full.as_object_mut()
        .unwrap()
        .extend(request.as_object().unwrap().clone());
    serde_json::from_slice(&execute_bytes(&serde_json::to_vec(&full).unwrap())).unwrap()
}

fn error_code(response: &Value) -> &str {
    assert_eq!(response["status"], "error");
    response["code"].as_str().unwrap()
}

#[test]
fn redacts_quoted_unquoted_connection_and_bearer_values() {
    let text = "password=\"hunter2\" token=abc123 Server=db;Pwd=s3cret;User Id=bob\nAuthorization: Bearer abcdefgh12345";
    let (safe, report) = sanitize_text(text, "src");
    assert!(!safe.contains("hunter2"));
    assert!(!safe.contains("abc123"));
    assert!(!safe.contains("s3cret"));
    assert!(!safe.contains("bob"));
    assert!(!safe.contains("abcdefgh12345"));
    assert_eq!(report.redactions, safe.matches(REDACTED).count());
    assert!(report.findings.iter().any(|f| f.kind == "bearer_token"));
    assert!(report.findings.iter().all(|f| f.severity == "high"));
}

#[test]
fn redacts_url_userinfo_headers_private_keys_and_prefixed_tokens() {
    let (safe, report) = sanitize_text(
        concat!(
            "postgresql://example-user:sample-password@example.test/db\n",
            "secret_access_key: sample-access\n",
            "signing_key: sample-signing\n",
            "private_key: sample-private\n",
            "Authorization: Basic ZXhhbXBsZQ==\n",
            "Authorization: Digest username=\"example\", response=\"sample-response\"\n",
            "-----BEGIN PRIVATE KEY-----\nsample-body\n-----END PRIVATE KEY-----\n",
            "-----BEGIN RSA PRIVATE KEY-----\nsample-rsa-body\n-----END RSA PRIVATE KEY-----\n",
            "AKIAEXAMPLE000000 ghp_example123456 sk_example123456",
        ),
        "synthetic",
    );
    assert_eq!(
        safe,
        concat!(
            "postgresql://[REDACTED]@example.test/db\n",
            "secret_access_key: [REDACTED]\n",
            "signing_key: [REDACTED]\n",
            "private_key: [REDACTED]\n",
            "Authorization: Basic [REDACTED]\n",
            "Authorization: Digest [REDACTED]\n",
            "[REDACTED]\n[REDACTED]\n",
            "[REDACTED] [REDACTED] [REDACTED]",
        )
    );
    assert_eq!(report.redactions, 11);
}

#[test]
fn placeholders_and_empty_values_are_not_redacted() {
    for text in [
        "password=\"\"",
        "password=\"change me\"",
        "pwd=your_password",
        "pwd=none",
        "pwd=TRUE",
        "secret=****",
        "token=environment.api_token",
    ] {
        let (safe, report) = sanitize_text(text, "src");
        assert_eq!(safe, text, "{text}");
        assert!(report.findings.is_empty(), "{text}");
    }
}

#[test]
fn redaction_is_idempotent_without_allowing_secrets_around_the_placeholder() {
    for (raw, expected) in [
        (
            "https://example.invalid/?token=fake-query-value&keep=1",
            "https://example.invalid/?token=[REDACTED]&keep=1",
        ),
        ("[token=fake-query-value]", "[token=[REDACTED]]"),
        ("password=\"hunter2\"", "password=[REDACTED]"),
        ("token=\"secret123\"", "token=\"[REDACTED]\""),
        (
            "Server=db;Password=s3cret;User Id=bob",
            "Server=db;Password=[REDACTED];User Id=[REDACTED]",
        ),
        (
            "Authorization: Bearer abcdefgh12345",
            "Authorization: Bearer [REDACTED]",
        ),
        (
            "Authorization: Basic ZXhhbXBsZQ==",
            "Authorization: Basic [REDACTED]",
        ),
        (
            "Authorization: Digest username=\"example\", response=\"sample\"",
            "Authorization: Digest [REDACTED]",
        ),
        (
            "https://user:pass@example.invalid/data",
            "https://[REDACTED]@example.invalid/data",
        ),
    ] {
        let (first, first_report) = sanitize_text(raw, "src");
        assert_eq!(first, expected, "{raw}");
        assert!(first_report.redactions > 0, "{raw}");
        let (second, second_report) = sanitize_text(&first, "src");
        assert_eq!(second, first, "{raw}");
        assert_eq!(second_report.redactions, 0, "{raw}");
        assert!(second_report.findings.is_empty(), "{raw}");
    }
    for (input, expected) in [
        ("token=[REDACTED]real", "token=[REDACTED]"),
        ("token=pre[REDACTED]", "token=[REDACTED]"),
        ("token=pre[REDACTED]post", "token=[REDACTED]"),
        ("[token=[REDACTED]real]", "[token=[REDACTED]]"),
        ("token=[redacted]", "token=[REDACTED]]"),
        ("token=[REDACTED", "token=[REDACTED]"),
        ("token=\"[REDACTED]real\"", "token=\"[REDACTED]\""),
        ("token=\"pre[REDACTED]\"", "token=\"[REDACTED]\""),
        ("password=\"[REDACTED]real\"", "password=[REDACTED]"),
        ("Server=db;Pwd=[REDACTED]real", "Server=db;Pwd=[REDACTED]"),
        (
            "Authorization: Digest [REDACTED]real",
            "Authorization: Digest [REDACTED]",
        ),
    ] {
        let (safe, report) = sanitize_text(input, "src");
        assert_eq!(safe, expected, "{input}");
        assert_eq!(report.redactions, 1, "{input}");
        assert_eq!(report.findings.len(), 1, "{input}");
        let (again, again_report) = sanitize_text(&safe, "src");
        assert_eq!(again, safe, "{input}");
        assert_eq!(again_report.redactions, 0, "{input}");
    }
    let clean = call(json!({
        "op": "sanitize_json_value",
        "source": "doc",
        "nodes": [
            ["d", ["password", "token"], [false, false]],
            ["s", REDACTED],
            ["s", "[REDACTED]real"],
        ],
    }));
    assert_eq!(clean["status"], "ok");
    assert_eq!(
        clean["result"]["nodes"],
        json!([["d", 2], ["s", REDACTED], ["s", REDACTED]])
    );
    assert_eq!(clean["result"]["report"]["redactions"], 1);
    assert_eq!(
        clean["result"]["report"]["findings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn quoted_value_requires_closing_quote_on_same_line() {
    let (safe, report) = sanitize_text("password='abc\ndef'", "src");
    assert_eq!(safe, "password=[REDACTED]\ndef'");
    assert_eq!(report.redactions, 1);
    let (safe, _) = sanitize_text("pwd='abc'\ntoken=\"def\"", "src");
    assert_eq!(safe, "pwd=[REDACTED]\ntoken=\"[REDACTED]\"");
}

#[test]
fn failed_quoted_start_retries_one_character_later() {
    let (safe, report) = sanitize_text("secret='x\ntoken='yyy'", "src");
    assert_eq!(safe, "secret='x\ntoken='[REDACTED]'");
    assert_eq!(report.redactions, 1);
    let (safe, _) = sanitize_text("secret='x token='yyy'", "src");
    assert_eq!(safe, "secret=[REDACTED]");
}

#[test]
fn bearer_word_boundary_follows_python_semantics() {
    let (safe, _) = sanitize_text("xBearer abcdefgh1", "src");
    assert_eq!(safe, "xBearer abcdefgh1");
    let (safe, _) = sanitize_text("\u{b2}Bearer abcdefgh1", "src");
    assert_eq!(safe, "\u{b2}Bearer abcdefgh1");
    let (safe, _) = sanitize_text("\u{301}Bearer abcdefgh1", "src");
    assert_eq!(safe, "\u{301}Bearer [REDACTED]");
    let (safe, _) = sanitize_text("xBearer  abc-Bearer   secret1234", "src");
    assert_eq!(safe, "xBearer  abc-Bearer   [REDACTED]");
}

#[test]
fn python_whitespace_and_case_equivalences_apply() {
    let (safe, _) = sanitize_text("password\u{1c}=\u{1f}abc", "src");
    assert_eq!(safe, "password\u{1c}=\u{1f}[REDACTED]");
    let (safe, _) = sanitize_text("author\u{131}zat\u{130}on=abc", "src");
    assert_eq!(safe, "author\u{131}zat\u{130}on=[REDACTED]");
    let (safe, _) = sanitize_text("PA\u{17f}\u{17f}WORD=abc", "src");
    assert_eq!(safe, "PA\u{17f}\u{17f}WORD=[REDACTED]");
    let (safe, _) = sanitize_text("pwd=\u{130}\u{131}", "src");
    assert_eq!(safe, "pwd=[REDACTED]");
}

#[test]
fn overlapping_spans_keep_longest_at_same_start_and_dedupe_by_line() {
    let (safe, report) = sanitize_text("pwd=a pwd=b\npwd=c", "src");
    assert_eq!(safe, "pwd=[REDACTED]\npwd=[REDACTED]");
    assert_eq!(report.findings.len(), 2);
    assert_eq!(report.findings[0].line, Some(1));
    assert_eq!(report.findings[1].line, Some(2));
    assert_eq!(report.redactions, 2);
}

#[test]
fn json_walk_preserves_shape_and_redacts_sensitive_keys() {
    let response = call(json!({
        "op": "sanitize_json_value",
        "source": "doc",
        "nodes": [
            ["d", ["name", "password", "token", "note"], [false, false, true, false]],
            ["s", "pwd=abc"],
            ["o"],
            ["o"],
            ["u", 2],
            ["s", "ok"],
            ["l", 1],
            ["s", "Bearer abcdefgh1"],
        ],
    }));
    assert_eq!(response["status"], "ok", "{response}");
    let result = &response["result"];
    assert_eq!(
        result["nodes"],
        json!([
            ["d", 4],
            ["s", "pwd=[REDACTED]"],
            ["s", REDACTED],
            ["o"],
            ["u", 2],
            ["s", "ok"],
            ["l", 1],
            ["s", "Bearer [REDACTED]"],
        ])
    );
    assert_eq!(result["report"]["redactions"], 3);
    let kinds: Vec<&str> = result["report"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["embedded_secret", "sensitive_field", "bearer_token"]
    );
}

#[test]
fn sensitive_key_with_unknown_blank_state_fails_closed() {
    let response = call(json!({
        "op": "report_from_json",
        "source": "doc",
        "nodes": [["d", ["password"], [null]], ["o"]],
    }));
    assert_eq!(error_code(&response), "invalid_input");
    let response = call(json!({
        "op": "report_from_json",
        "source": "doc",
        "nodes": [["d", ["name"], [null]], ["o"]],
    }));
    assert_eq!(response["status"], "ok");
}

#[test]
fn blank_sensitive_values_are_not_redacted() {
    let response = call(json!({
        "op": "report_from_json",
        "source": "doc",
        "nodes": [["d", ["password", "token"], [true, true]], ["s", ""], ["o"]],
    }));
    assert_eq!(response["result"]["report"]["redactions"], 0);
}

#[test]
fn json_node_table_is_strictly_validated() {
    for nodes in [
        json!([]),
        json!([["l", 2], ["o"]]),
        json!([["o"], ["o"]]),
        json!([["x"]]),
        json!([["s"]]),
        json!([["d", ["a"], []]]),
        json!(["s"]),
    ] {
        let response = call(json!({"op": "report_from_json", "source": "d", "nodes": nodes}));
        assert_eq!(response["status"], "error", "{nodes}");
    }
}

#[test]
fn json_depth_budget_is_enforced() {
    let mut nodes = Vec::new();
    for _ in 0..=(MAX_DEPTH + 1) {
        nodes.push(json!(["l", 1]));
    }
    nodes.push(json!(["o"]));
    let response = call(json!({"op": "report_from_json", "source": "d", "nodes": nodes}));
    assert_eq!(error_code(&response), "budget");
}

#[test]
fn scan_files_skips_nul_strips_bom_and_decodes_lossily() {
    let mut nul_late = vec![b'a'; 4096];
    nul_late.extend_from_slice(b"\0pwd=late");
    let mut nul_early = b"pwd=early".to_vec();
    nul_early.resize(4095, b' ');
    nul_early.push(0);
    let files = vec![
        (
            "bom.json".to_string(),
            [&[0xEF, 0xBB, 0xBF][..], b"pwd=abc"].concat(),
        ),
        ("bad.txt".to_string(), b"pwd=\xff\xfe\nsecret='y1'".to_vec()),
        ("late.txt".to_string(), nul_late),
        ("early.txt".to_string(), nul_early),
        ("empty.txt".to_string(), Vec::new()),
    ];
    let report = scan_files(&files);
    assert_eq!(report.scanned_files, 4);
    assert_eq!(report.skipped_files, 1);
    let sources: Vec<&str> = report.findings.iter().map(|f| f.source.as_str()).collect();
    assert_eq!(sources, ["bom.json", "bad.txt", "bad.txt", "late.txt"]);
    assert_eq!(report.findings[0].line, Some(1));
    assert_eq!(report.findings[1].line, Some(2));
    assert_eq!(report.findings[2].line, Some(1));
    assert_eq!(report.redactions, 4);
}

#[test]
fn scan_artifact_request_is_validated_and_bounded() {
    let ok = call(json!({
        "op": "scan_artifact",
        "files": [{"source": "a.txt", "raw_b64": "cHdkPWFiYw=="}],
    }));
    assert_eq!(ok["result"]["report"]["scanned_files"], 1);
    assert_eq!(ok["result"]["report"]["redactions"], 1);
    for files in [
        json!([{"source": "a.txt", "raw_b64": "***"}]),
        json!([{"source": "a.txt"}]),
        json!([{"source": "a.txt", "raw_b64": "AA==", "extra": 1}]),
        json!("files"),
    ] {
        let response = call(json!({"op": "scan_artifact", "files": files}));
        assert_eq!(response["status"], "error", "{files}");
    }
    let oversized = "A".repeat(4 * 1024 * 1024 / 3 * 4 + 64);
    let response = call(json!({
        "op": "scan_artifact",
        "files": [{"source": "a.txt", "raw_b64": oversized}],
    }));
    assert_eq!(error_code(&response), "budget");
}

#[test]
fn hash_matches_sha256_of_utf8() {
    assert_eq!(
        hash_safe_text("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let response = call(json!({"op": "hash_safe_text", "text": ""}));
    assert_eq!(
        response["result"]["digest"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn protocol_and_shape_violations_are_rejected() {
    let bad_protocol = serde_json::from_slice::<Value>(&execute_bytes(
        br#"{"protocol":"other","op":"hash_safe_text","text":"a"}"#,
    ))
    .unwrap();
    assert_eq!(error_code(&bad_protocol), "invalid_input");
    for request in [
        json!({"op": "unknown"}),
        json!({"op": "hash_safe_text"}),
        json!({"op": "hash_safe_text", "text": "a", "extra": 1}),
        json!({"op": "sanitize_text", "text": 1, "source": "s"}),
        json!({"op": "sanitize_text", "text": "a"}),
    ] {
        assert_eq!(
            error_code(&call(request.clone())),
            "invalid_input",
            "{request}"
        );
    }
    let not_json = serde_json::from_slice::<Value>(&execute_bytes(b"not json")).unwrap();
    assert_eq!(error_code(&not_json), "invalid_input");
    let not_object = serde_json::from_slice::<Value>(&execute_bytes(b"[]")).unwrap();
    assert_eq!(error_code(&not_object), "invalid_input");
}

#[test]
fn sanitize_text_operation_round_trips() {
    let response = call(json!({"op": "sanitize_text", "text": "secret=abc\nx", "source": "s"}));
    assert_eq!(response["result"]["text"], "secret=[REDACTED]\nx");
    assert_eq!(response["result"]["report"]["findings"][0]["line"], 1);
    assert_eq!(response["result"]["report"]["findings"][0]["source"], "s");
}

#[test]
fn large_multiline_input_redacts_linearly_with_exact_line_numbers() {
    let mut lines = Vec::with_capacity(2000);
    for idx in 1..=2000 {
        lines.push(format!("line_{idx} password=secret_value_{idx}"));
    }
    let text = lines.join("\n");
    let (safe, report) = sanitize_text(&text, "bulk");
    assert_eq!(report.redactions, 2000);
    assert_eq!(report.findings.len(), 2000);
    assert_eq!(report.findings[0].line, Some(1));
    assert_eq!(report.findings[1999].line, Some(2000));
    assert!(!safe.contains("secret_value_"));
}

#[test]
fn identifiers_ending_in_uid_are_not_credentials() {
    for text in [
        "<simple-id uuid='{7B44779F-355A-4C93-BB42-F4F9F678B07D}' />",
        "luid=abc guid = def",
    ] {
        let (safe, report) = sanitize_text(text, "book.twb");
        assert_eq!(safe, text);
        assert!(report.findings.is_empty());
    }
    for text in ["Server=db;Uid=carol", "uid = carol", "db_uid=carol"] {
        assert!(
            !sanitize_text(text, "book.twb").0.contains("carol"),
            "{text}"
        );
    }
}
