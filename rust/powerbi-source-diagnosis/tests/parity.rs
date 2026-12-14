use dataviz_powerbi_source_diagnosis::execute_bytes;
use serde_json::{Value, json};

const PROTOCOL: &str = "dataviz.powerbi_source_diagnosis.v1";
const CONNECTOR_VERSION: &str = "1.0.0";

fn classify(source_kind: &str, m_text: &str) -> Value {
    let request = json!({
        "protocol": PROTOCOL,
        "op": "classify_partition",
        "connector_schema_version": CONNECTOR_VERSION,
        "name": "Sales",
        "table": "Sales",
        "source_kind": source_kind,
        "m_text": m_text,
    });
    let response: Value =
        serde_json::from_slice(&execute_bytes(request.to_string().as_bytes())).unwrap();
    assert_eq!(response["status"], "ok");
    response["entries"][0].clone()
}

#[test]
fn ignores_comments_and_text_literals() {
    for text in [
        "// Sql.Database(\"unused\", \"unused\")\n#table({\"x\"}, {{1}})",
        "/* Web.Contents(\"https://unused.example\") */ #table({\"x\"}, {{1}})",
        "let note = \"Sql.Database(\"\"unused\"\", \"\"unused\"\")\" in #table({\"x\"}, {{1}})",
        "let #\"Sql.Database(fake)\" = 1 in #table({\"x\"}, {{1}})",
    ] {
        let result = classify("m", text);
        assert_eq!(result["status"], "declared");
        assert_eq!(result["connection_functions"], json!([]));
        assert_eq!(result["connection_ref"], Value::Null);
    }
}

#[test]
fn identity_uses_real_call_and_direct_arguments() {
    for gap in ["", "/* connection comment */", "// connection comment\n"] {
        let text = format!(
            "/* Sql.Database(\"wrong\", \"wrong\") */ Sql.Database{gap}(/* \"not-a-server\" */ \"actual.example\", // \"not-a-database\"\n \"ActualDB\")"
        );
        let result = classify("m", &text);
        assert_eq!(
            result["connection_ref"],
            json!({"server": "actual.example", "database": "ActualDB"})
        );
    }
}

#[test]
fn dynamic_identity_does_not_borrow_later_literals() {
    for expression in [
        "serverParameter",
        "\"prefix\" & serverParameter",
        "Text.Combine({\"wrong\", \"wrong\"})",
    ] {
        let result = classify("m", &format!("Sql.Database({expression}, \"ActualDB\")"));
        assert_eq!(result["requires_connection"], true);
        assert_eq!(result["connection_ref"], Value::Null);
    }
}

#[test]
fn function_suffix_is_not_a_connection() {
    for prefix in [
        "Other",
        "_",
        "1",
        "Namespace.",
        "é",
        "名",
        "a\u{301}",
        "a\u{203f}",
        "a\u{200d}",
    ] {
        let result = classify(
            "m",
            &format!("{prefix}Sql.Database(\"unused\", \"unused\")"),
        );
        assert_eq!(result["connection_functions"], json!([]));
        assert_eq!(result["connection_ref"], Value::Null);
        assert_eq!(result["status"], "declared");
    }
}

#[test]
fn longer_function_name_is_not_a_connection() {
    for function in [
        "Sql.DatabaseExtra",
        "Sql.Database.Other",
        "IBM.Db2.DatabaseExtra",
    ] {
        let result = classify("m", &format!("{function}(\"unused\", \"unused\")"));
        assert_eq!(result["connection_functions"], json!([]));
        assert_eq!(result["connection_ref"], Value::Null);
    }
}

#[test]
fn call_after_comment_with_each_m_newline() {
    for newline in ["\r", "\n", "\r\n", "\u{85}", "\u{2028}", "\u{2029}"] {
        let text = format!(
            "let 名 = 1, Source = // Sql.Database(\"wrong\", \"wrong\"){newline}Sql.Database// call gap{newline}(// argument gap{newline}\"actual.example\", // database gap{newline}\"ActualDB\") in Source"
        );
        let result = classify("m", &text);
        assert_eq!(result["connection_functions"], json!(["Sql.Database"]));
        assert_eq!(
            result["connection_ref"],
            json!({"server": "actual.example", "database": "ActualDB"})
        );
    }
}

#[test]
fn call_keeps_unicode_and_token_context() {
    for text in [
        "let café = Sql.Database(\"srv\", \"db\") in café",
        "let 名 = () => Sql.Database(\"srv\", \"db\") in 名()",
        "{0..Sql.Database(\"srv\", \"db\")}",
        "@Sql.Database(\"srv\", \"db\")",
        "/* outer /* inner */ Sql.Database(\"srv\", \"db\")",
        "let #\"Sql.Database(\"\"wrong\"\", \"\"wrong\"\")\" = \"Sql.Database(\"\"wrong\"\", \"\"wrong\"\")\", Source = Sql.Database(\"srv\", \"db\") in Source",
    ] {
        let result = classify("m", text);
        assert_eq!(result["connection_functions"], json!(["Sql.Database"]));
        assert_eq!(
            result["connection_ref"],
            json!({"server": "srv", "database": "db"})
        );
    }
}

#[test]
fn keeps_full_qualification_and_direct_arguments() {
    let text = "let Source = IBM.Db2.Database /* call */ (\"host\"), Other = Sql.Database(\"srv\", \"db\" & suffix), Again = Sql.Database(\"later\", \"later\") in Source";
    let result = classify("m", text);
    assert_eq!(
        result["connection_functions"],
        json!(["IBM.Db2.Database", "Sql.Database"])
    );
    assert_eq!(result["connection_ref"], json!({"ref": "host"}));
    let sql = classify("m", "Sql.Database(\"srv\", \"db\" & suffix)");
    assert_eq!(sql["connection_ref"], json!({"server": "srv"}));
}

#[test]
fn long_dotted_identifier_does_not_hide_later_connection() {
    for tail in ["", ", Source = Sql.Database(\"srv\", \"db\") in Source"] {
        let text = format!("let Value = {}member{}", "segment.".repeat(7680), tail);
        let result = classify("m", &text);
        assert_eq!(
            result["connection_functions"],
            if tail.is_empty() {
                json!([])
            } else {
                json!(["Sql.Database"])
            }
        );
        assert_eq!(
            result["connection_ref"],
            if tail.is_empty() {
                Value::Null
            } else {
                json!({"server": "srv", "database": "db"})
            }
        );
    }
}

#[test]
fn recognized_source_maps_to_canonical_connector() {
    let verdict = classify("m", "Sql.Database(\"srv\", \"db\")");
    assert_eq!(verdict["connector_id"], "sqlserver");
    assert_eq!(verdict["connector_contract_version"], CONNECTOR_VERSION);
    assert_eq!(verdict["source_support"], "recognized");
    assert_eq!(verdict["connection_state"], "pending_connection");
    assert_eq!(verdict["status"], "pending_credentials");
    assert_eq!(verdict["cause"], "credentials_not_available");
    assert_eq!(verdict["native_query"], false);
    assert_eq!(verdict["requires_connection"], true);
    let pg = classify("m", "PostgreSQL.Database(\"h\", \"d\")");
    assert_eq!(pg["connector_id"], "postgresql");
    let databases = classify(
        "m",
        "let\n  Source = Sql.Databases(\"synthetic-server.example\")\nin\n  Source",
    );
    assert_eq!(databases["connector_id"], "sqlserver");
    assert_eq!(
        databases["connection_ref"],
        json!({"ref": "synthetic-server.example"})
    );
}

#[test]
fn unsupported_source_type_stays_unsupported() {
    let verdict = classify("m", "Snowflake.Databases(\"acct\", \"wh\")");
    assert_eq!(verdict["requires_connection"], true);
    assert_eq!(verdict["connector_id"], Value::Null);
    assert_eq!(verdict["connector_contract_version"], Value::Null);
    assert_eq!(verdict["source_support"], "unsupported");
    assert_eq!(verdict["connection_state"], "unsupported");
    assert_eq!(verdict["manual_review_cause"], "unsupported_source_type");
}

#[test]
fn unknown_function_and_declared_partitions() {
    let verdict = classify(
        "m",
        "let\n  Source = Weird.UnknownFn(\"host\")\nin\n  Source",
    );
    assert_eq!(verdict["status"], "declared");
    assert_eq!(verdict["requires_connection"], false);
    assert_eq!(verdict["source_support"], "not_applicable");
    assert_eq!(verdict["connection_state"], "declared");
    assert_eq!(verdict["manual_review_required"], false);
    let legacy = classify("sql", "");
    assert_eq!(legacy["status"], "pending_credentials");
    assert_eq!(legacy["cause"], "credentials_not_available");
}

#[test]
fn file_contents_maps_to_csv_and_parquet() {
    for (path, connector) in [
        ("data/sales.csv", json!("csv")),
        ("DATA\\\\Sales.Parquet", json!("parquet")),
        ("data/sales.json", Value::Null),
        (".csv", Value::Null),
        ("archive.tar.gz", Value::Null),
    ] {
        let verdict = classify("m", &format!("File.Contents(\"{path}\")"));
        assert_eq!(verdict["connector_id"], connector, "{path}");
    }
}

#[test]
fn secret_literal_never_reaches_entry() {
    let secret = "Sup3rS3cretPassword!";
    let verdict = classify(
        "m",
        &format!("Sql.Database(\"srv\", \"db\", [Password=\"{secret}\"])"),
    );
    assert!(!verdict.to_string().contains(secret));
    assert_eq!(
        verdict["connection_ref"],
        json!({"server": "srv", "database": "db"})
    );
    let tokenized = classify(
        "m",
        &format!("Web.Contents(\"https://api.example/data?apikey={secret}\")"),
    );
    assert!(!tokenized.to_string().contains(secret));
    assert_eq!(
        tokenized["connection_ref"],
        json!({"url": "https://api.example/data"})
    );
}

#[test]
fn url_userinfo_never_survives_connection_ref() {
    let verdict = classify(
        "m",
        "Web.Contents(\"https://user:Sup3rS3cretPassword@api.example:8443/v1/data\")",
    );
    assert!(!verdict.to_string().contains("Sup3rS3cretPassword"));
    assert_eq!(
        verdict["connection_ref"],
        json!({"url": "https://api.example:8443/v1/data"})
    );
}

#[test]
fn sensitive_query_params_dropped_benign_preserved() {
    let verdict = classify(
        "m",
        "Web.Contents(\"https://api.example/report/export?format=pdf&sig=abc123SECRET&pageSize=50\")",
    );
    assert!(!verdict.to_string().contains("abc123SECRET"));
    assert_eq!(
        verdict["connection_ref"],
        json!({"url": "https://api.example/report/export?format=pdf&pageSize=50"})
    );
    let sp = classify(
        "m",
        "SharePoint.Files(\"https://tenant.sharepoint.com/sites/Finance\")",
    );
    assert_eq!(
        sp["connection_ref"],
        json!({"url": "https://tenant.sharepoint.com/sites/Finance"})
    );
}

#[test]
fn invalid_url_port_does_not_abort() {
    for port in [":invalid", ":70000"] {
        let verdict = classify(
            "m",
            &format!(
                "Web.Contents(\"https://user:synthetic-secret@api.example{port}/data?token=synthetic-token&page=2\")"
            ),
        );
        assert_eq!(
            verdict["connection_ref"],
            json!({"url": "https://api.example/data?page=2"})
        );
        assert_eq!(verdict["connection_state"], "pending_connection");
    }
}

#[test]
fn ipv6_identity_preserves_valid_authority() {
    let verdict = classify(
        "m",
        "Web.Contents(\"https://user:synthetic-secret@[2001:db8::1]:8443/data?token=synthetic-token&page=2\")",
    );
    assert_eq!(
        verdict["connection_ref"],
        json!({"url": "https://[2001:db8::1]:8443/data?page=2"})
    );
}

#[test]
fn malformed_url_authority_is_redacted() {
    let verdict = classify(
        "m",
        "Web.Contents(\"https://user:synthetic-secret@[broken/data?token=synthetic-token\")",
    );
    assert_eq!(verdict["connection_ref"], json!({"url": "[REDACTED]"}));
}

#[test]
fn sanitized_ref_values_redact_embedded_assignments() {
    let verdict = classify("m", "Sql.Database(\"srv?password=abc123SECRET\", \"db\")");
    let reference = verdict["connection_ref"].to_string();
    assert!(reference.contains("password=[REDACTED]"), "{reference}");
    assert!(!verdict.to_string().contains("abc123SECRET"));
}

fn node(origin_tag: &str, kind: &str, name: &str, attributes: Value) -> Value {
    json!({
        "node_id": format!("n-{name}"),
        "kind": kind,
        "origin_kind": "power_bi",
        "origin_tag": origin_tag,
        "name": name,
        "attributes": attributes,
        "raw_payload": Value::Null,
        "children": [],
    })
}

#[test]
fn diagnose_traverses_partitions_and_data_source_blocks() {
    let mut root = node("pbip", "document", "root", json!({}));
    let mut model = node("table", "datasource", "Sales", json!({}));
    let mut partition = node(
        "partition",
        "unknown",
        "Sales",
        json!({
            "table": "Sales",
            "source_kind": "m",
            "source_expression": "let Source = Sql.Database(\"srv\", \"db\") in Source",
        }),
    );
    let targets = node(
        "partition",
        "unknown",
        "Targets",
        json!({
            "table": "Targets",
            "source_kind": "m",
            "source_expression": "#table({\"x\"}, {{1}})",
        }),
    );
    partition["children"] = json!([targets]);
    model["children"] = json!([partition]);
    let provider = node(
        "provider_data_source",
        "unknown",
        "Snowflake",
        json!({"kind": "structured"}),
    );
    root["children"] = json!([model, provider]);
    let request = json!({
        "protocol": PROTOCOL,
        "op": "diagnose_sources",
        "connector_schema_version": CONNECTOR_VERSION,
        "root": root,
    });
    let response: Value =
        serde_json::from_slice(&execute_bytes(request.to_string().as_bytes())).unwrap();
    let entries = response["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["datasource"], "Sales/Sales");
    assert_eq!(entries[0]["element"], "partition");
    assert_eq!(
        entries[0]["connection_ref"],
        json!({"server": "srv", "database": "db"})
    );
    assert_eq!(entries[1]["datasource"], "Targets/Targets");
    assert_eq!(entries[1]["status"], "declared");
    assert_eq!(entries[2]["datasource"], "Snowflake");
    assert_eq!(entries[2]["element"], "provider_data_source");
    assert_eq!(entries[2]["table"], Value::Null);
    assert_eq!(entries[2]["requires_connection"], true);
    assert_eq!(entries[2]["source_support"], "unsupported");
}

#[test]
fn protocol_rejects_malformed_requests() {
    for request in [
        json!({"protocol": "other", "op": "classify_partition"}),
        json!({"protocol": PROTOCOL, "op": "classify_partition", "connector_schema_version": "1", "name": "P"}),
        json!({"protocol": PROTOCOL, "op": "nope", "connector_schema_version": "1"}),
        json!({"protocol": PROTOCOL, "op": "diagnose_sources", "connector_schema_version": "1"}),
    ] {
        let response: Value =
            serde_json::from_slice(&execute_bytes(request.to_string().as_bytes())).unwrap();
        assert_eq!(response["status"], "error", "{request}");
        assert_eq!(response["code"], "malformed_input");
    }
    let overflow = json!({
        "protocol": PROTOCOL,
        "op": "classify_partition",
        "connector_schema_version": "1",
        "name": "P",
        "table": "T",
        "source_kind": "m",
        "m_text": "x".repeat(3 * 1024 * 1024),
    });
    let response: Value =
        serde_json::from_slice(&execute_bytes(overflow.to_string().as_bytes())).unwrap();
    assert_eq!(response["code"], "input_limit");
}
