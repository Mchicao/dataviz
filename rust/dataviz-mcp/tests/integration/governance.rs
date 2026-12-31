use base64::{Engine, engine::general_purpose::STANDARD};
use dataviz_mcp::{DataVizMcpService, ServiceConfig, ToolsMode};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

fn service(address: &str) -> DataVizMcpService {
    DataVizMcpService::from_config(ServiceConfig {
        tools_mode: ToolsMode::Compact,
        service_url: format!("http://{address}").parse().unwrap(),
        oidc_token: "test-caller".into(),
        timeout: Duration::from_secs(3),
        max_upstream_bytes: 200_000,
    })
    .unwrap()
}

async fn route(name: &str, args: Value, expected: &str, body: Value, reply: Value) -> Value {
    let receipt = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let generation = args.get("binding_generation").map(|n| format!("\"{n}\""));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = service(&listener.local_addr().unwrap().to_string());
    let backend = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), format!("{expected} HTTP/1.1"));
        let mut authenticated = false;
        let mut actual_key = None;
        let mut actual_tag = None;
        let mut size = 0;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            if key.eq_ignore_ascii_case("idempotency-key") {
                actual_key = Some(value.trim().to_owned());
            }
            if key.eq_ignore_ascii_case("if-match") {
                actual_tag = Some(value.trim().to_owned());
            }
            if key.eq_ignore_ascii_case("authorization") {
                authenticated = value.trim() == "Bearer test-caller";
            }
            if key.eq_ignore_ascii_case("content-length") {
                size = value.trim().parse::<usize>().unwrap();
            }
        }
        assert!(authenticated);
        assert_eq!(actual_key, receipt);
        assert_eq!(actual_tag, generation);
        let mut sent = vec![0; size];
        stream.read_exact(&mut sent).await.unwrap();
        if body.is_null() {
            assert!(sent.is_empty());
        } else if let Some(file) = body.as_str() {
            assert_eq!(sent, file.as_bytes());
        } else {
            assert_eq!(serde_json::from_slice::<Value>(&sent).unwrap(), body);
        }
        let response = reply.to_string();
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
    };
    let call = server.call_by_name(
        "tool_call",
        json!({"name":name,"arguments":args})
            .as_object()
            .unwrap()
            .clone(),
    );
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(call, backend)
    })
    .await
    .unwrap();
    let result = serde_json::to_value(result.unwrap()).unwrap();
    assert_ne!(result["isError"], true, "{result}");
    result["structuredContent"].clone()
}

#[test]
fn mixed_actions_advertise_conservative_annotations() {
    let tools = DataVizMcpService::tools();
    for (name, read, destructive) in [
        ("inspect_connections", true, false),
        ("inspect_permissions", true, false),
        ("manage_publication", false, false),
        ("import_dashboard", false, true),
        ("manage_members", false, true),
        ("manage_knowledge", false, true),
        ("migrated_connections", false, false),
    ] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let annotations = serde_json::to_value(&tool.annotations).unwrap();
        assert_eq!(annotations["readOnlyHint"], read);
        assert_eq!(annotations["idempotentHint"], read);
        assert_eq!(annotations["destructiveHint"], destructive);
    }
}

#[tokio::test]
async fn read_and_analysis_tools_reach_their_routes() {
    let analysis = "POST /api/versions/v/analysis";
    for (name, args, expected, body) in [
        (
            "analysis_key_influencers",
            json!({"version_id":"v","outcome":"total"}),
            analysis,
            json!({"operation":"key_influencers","outcome":"total"}),
        ),
        (
            "analysis_decomposition",
            json!({"version_id":"v","value":"total"}),
            analysis,
            json!({"operation":"decomposition","value":"total"}),
        ),
        (
            "analysis_ask",
            json!({"version_id":"v","question":"Total by region?"}),
            analysis,
            json!({"operation":"ask","question":"Total by region?"}),
        ),
        (
            "analysis_snapshots",
            json!({"action":"get","project_id":"p","snapshot_id":"s"}),
            "GET /api/projects/p/analysis/s",
            Value::Null,
        ),
        (
            "analysis_snapshots",
            json!({"action":"replay","project_id":"p","snapshot_id":"s","idempotency_key":"replay-1"}),
            "POST /api/projects/p/analysis/s/replay",
            Value::Null,
        ),
        (
            "knowledge_assets",
            json!({"action":"list","project_id":"p"}),
            "GET /api/projects/p/knowledge/assets?limit=10&offset=0",
            Value::Null,
        ),
        (
            "knowledge_assets",
            json!({"action":"metric","project_id":"p","metric_id":"m"}),
            "GET /api/projects/p/knowledge/metrics/m",
            Value::Null,
        ),
        (
            "refresh_monitor",
            json!({"action":"list","project_id":"p"}),
            "GET /api/projects/p/dataset-refresh-schedules",
            Value::Null,
        ),
        (
            "refresh_monitor",
            json!({"action":"runs","project_id":"p","schedule_id":"s"}),
            "GET /api/projects/p/dataset-refresh-schedules/s/runs?limit=20",
            Value::Null,
        ),
        (
            "runtime_state_get",
            json!({"version_id":"v","first_page":true}),
            "GET /api/versions/v/runtime?first_page=true",
            Value::Null,
        ),
        (
            "tabular_sources_list",
            json!({"project_id":"p"}),
            "GET /api/projects/p/tabular-sources",
            Value::Null,
        ),
    ] {
        let result = route(name, args, expected, body, json!({"ok":true})).await;
        assert_eq!(result["ok"], true, "{name}");
    }
}

#[tokio::test]
async fn version_batch_keeps_order_and_uses_one_authenticated_post() {
    let queries = json!([{"from_datasource":"x","limit":1},{"from_datasource":"y","select":[{"expression":{"kind":"field_ref","name":"region"}}]}]);
    let result = json!({"results":[{"status":200,"dataset":{"rows":[]}},{"status":400,"error":"INVALID_QUERY"}]});
    assert_eq!(
        route(
            "analysis_query",
            json!({"queries":queries,"version_id":"v"}),
            "POST /api/versions/v/queries",
            json!({"queries":queries}),
            result.clone()
        )
        .await,
        result
    );
}

#[tokio::test]
async fn migrated_databases_and_roles_reach_their_routes_without_logins() {
    let mut listed = route(
        "migrated_connections",
        json!({"action":"list","project_id":"p"}),
        "GET /api/projects/p/data-sources",
        Value::Null,
        json!({"items":[{"entity":"Orders","status":"connected","host":"db.example.com","username":"reader","password":"hidden"}],"warnings":[{"code":"DATA_SOURCE_FILTER_NOT_APPLIED","message":"A filter is missing."}],"advice":[{"code":"ADVICE_DATE_TABLE","message":"Add a calendar."}]}),
    )
    .await;
    let next = listed.as_object_mut().unwrap().remove("next").unwrap();
    assert!(next.as_str().unwrap().contains("manage_data_sources"));
    assert_eq!(
        listed,
        json!({"sources":[{"entity":"Orders","status":"connected","host":"db.example.com"}],"warnings":["A filter is missing."],"advice":["Add a calendar."]})
    );
    let checksum = "a".repeat(64);
    let load = json!({"entities":["Orders"],"base_version":2,"base_checksum":checksum});
    let mut call = load.clone();
    call["action"] = json!("load");
    call["project_id"] = json!("p");
    call["idempotency_key"] = json!("k");
    let saved = json!({"replayed":false,"rows":{"Orders":3}});
    assert_eq!(
        route(
            "migrated_connections",
            call,
            "POST /api/projects/p/data-sources/load",
            load,
            saved.clone()
        )
        .await,
        saved
    );
    let roles = json!({"items":[{"role":"West","members":["ana"]}]});
    assert_eq!(
        route(
            "manage_data_roles",
            json!({"action":"change","project_id":"p","data_role":"West","add":["ana"]}),
            "POST /api/projects/p/data-roles",
            json!({"role":"West","add":["ana"]}),
            roles.clone()
        )
        .await,
        roles
    );
}

#[tokio::test]
async fn an_agent_uploads_a_dashboard_file_as_raw_bytes() {
    let workbook = format!("<?xml version='1.0'?><workbook/>{}", " ".repeat(300_000));
    let reference = json!({
        "source_key": "tenant/uploads/p1/actor/file.twb",
        "source_name": "Q1 & Q2.twb",
        "source_kind": "tableau",
        "size_bytes": workbook.len(),
    });
    let result = route(
        "import_dashboard",
        json!({
            "action": "upload",
            "idempotency_key": "upload-1",
            "project_id": "p1",
            "source_name": "Q1 & Q2.twb",
            "content_base64": STANDARD.encode(&workbook),
        }),
        "POST /api/projects/p1/uploads?name=Q1+%26+Q2.twb",
        json!(workbook),
        reference.clone(),
    )
    .await;
    for key in ["source_key", "source_name", "source_kind"] {
        assert!(
            result
                .to_string()
                .contains(reference[key].as_str().unwrap()),
            "{result}"
        );
    }
}

#[tokio::test]
async fn an_agent_gets_a_link_for_a_large_file_and_reads_its_status() {
    let secret = format!("dGVuYW50.{}", "A".repeat(43));
    let link = json!({
        "link_id": "l1",
        "source_name": "Q1 & Q2.twbx",
        "source_kind": "tableau",
        "upload_url": "https://app.test/api/upload-links/file",
        "browser_url": format!("https://app.test/upload#{secret}"),
        "token": secret,
        "expires_at": "2026-12-25T10:15:00Z",
        "max_bytes": 1_073_741_824,
    });
    let result = route(
        "import_dashboard",
        json!({"action": "upload_link", "project_id": "p1", "source_name": "Q1 & Q2.twbx","idempotency_key":"link-1"}),
        "POST /api/projects/p1/upload-links",
        json!({"source_name": "Q1 & Q2.twbx"}),
        link.clone(),
    )
    .await;
    for (key, value) in link.as_object().unwrap() {
        assert_eq!(&result[key], value);
    }
    assert_eq!(
        result["curl"],
        format!(
            "curl -sS -X POST -T \"FILE_PATH\" -H \"X-Upload-Link: {secret}\" \"https://app.test/api/upload-links/file\""
        )
    );
    assert!(result["next"].as_str().unwrap().contains("link_status"));
    let status = json!({
        "link_id": "l1",
        "status": "completed",
        "source_key": "tenant/uploads/p1/actor/file.twbx",
        "source_name": "Q1 & Q2.twbx",
        "source_kind": "tableau",
        "size_bytes": 5,
    });
    let read = route(
        "import_dashboard",
        json!({"action": "link_status", "project_id": "p1", "link_id": "l1"}),
        "GET /api/projects/p1/upload-links/l1",
        Value::Null,
        status.clone(),
    )
    .await;
    assert_eq!(read, status);
}

#[tokio::test]
async fn only_uploads_may_exceed_the_argument_budget() {
    let server = service("127.0.0.1:9");
    let content = "A".repeat(100_000);
    for (name, arguments) in [
        (
            "import_dashboard",
            json!({"action": "status", "job_id": "j1", "content_base64": content}),
        ),
        (
            "import_dashboard",
            json!({"action": "upload", "project_id": content, "source_name": "a.twb",
                "content_base64": "AAAA"}),
        ),
        (
            "manage_projects",
            json!({"action": "upload", "content_base64": content}),
        ),
    ] {
        let call = json!({"name": name, "arguments": arguments});
        let result = server
            .call_by_name("tool_call", call.as_object().unwrap().clone())
            .await
            .unwrap();
        let result = serde_json::to_value(result).unwrap();
        assert!(result.to_string().contains("maximum byte budget"), "{name}");
    }
}

#[tokio::test]
async fn metadata_and_review_discard_raw_upstream_fields_before_output_checks() {
    let record = json!({"source_id":"s","project_id":"p","binding_generation":2,"tenant_id":"hidden","key_id":"hidden","token":"hidden","password":"hidden","ciphertext":"hidden"});
    let expected = json!({"source_id":"s","project_id":"p","binding_generation":2});
    assert_eq!(
        route(
            "inspect_connections",
            json!({"project_id":"p","action":"list"}),
            "GET /api/projects/p/connector-credentials",
            Value::Null,
            json!({"credentials":[record]})
        )
        .await,
        json!({"connections":[expected]})
    );
    assert_eq!(
        route(
            "inspect_connections",
            json!({"project_id":"p","action":"get","source_id":"s"}),
            "GET /api/projects/p/connector-credentials/s",
            Value::Null,
            record
        )
        .await,
        expected
    );
    let candidate =
        json!({"id":"c","target_version":2,"requested_by":"hidden","diff_sha256":"digest"});
    for (action, path) in [
        ("request", "publication-requests"),
        ("request_rollback", "publication-rollback-requests"),
    ] {
        let result = route(
            "manage_publication",
            json!({"action":action,"project_id":"p","target_version":2}),
            &format!("POST /api/projects/p/{path}"),
            json!({"target_version":2}),
            candidate.clone(),
        )
        .await;
        assert_eq!(result["id"], "c");
        assert!(!result.to_string().contains("hidden"));
    }
    let review = route("manage_publication",json!({"action":"review","candidate_id":"c"}),"GET /api/publication-candidates/c",Value::Null,json!({"candidate":candidate,"diff_sha256":"digest","published_version":1,"diff":{"target":{"password":"hidden","ir":"x".repeat(80000)},"data_changes":{"comparison":"verified","sources":[{"datasource":"hidden","change":"modified"}]}}})).await;
    assert_eq!(review["source_counts"]["modified"], 1);
    assert_eq!(review["diff_redacted"], true);
    assert!(!review.to_string().contains("hidden"));
    assert!(review.get("diff").is_none());
}

#[tokio::test]
async fn open_requests_and_proposals_are_listed_without_people() {
    let requests = route(
        "manage_publication",
        json!({"action":"list","project_id":"p"}),
        "GET /api/projects/p/publication-requests",
        Value::Null,
        json!({"items":[{"candidate_id":"c","target_version":2,"kind":"publish","status":"pending","approved":false,"requested_by":"hidden"}]}),
    )
    .await;
    assert_eq!(
        requests["items"],
        json!([{"candidate_id":"c","target_version":2,"kind":"publish","status":"pending","approved":false}])
    );
    let proposals = route(
        "versions",
        json!({"action":"list_proposals","project_id":"p"}),
        "GET /api/projects/p/agent/proposals",
        Value::Null,
        json!({"items":[{"proposal_id":"a","status":"approved","current":false,"change_count":1,"draft_version_id":"v3","author":"hidden","changes":[{"name":"hidden"}]}]}),
    )
    .await;
    assert_eq!(
        proposals["items"],
        json!([{"proposal_id":"a","status":"approved","current":false,"change_count":1,"draft_version_id":"v3"}])
    );
}

#[tokio::test]
async fn a_proposal_shows_its_changes_without_people_or_payloads() {
    let args = json!({"action":"get_proposal","project_id":"p","proposal_id":"b"});
    let path = "GET /api/projects/p/agent/proposals";
    let change = json!({"kind":"remove","target":"visual","name":"sales","title":null});
    let mut raw = change.clone();
    raw["payload"] = json!("hidden");
    let read = route(
        "versions",
        args,
        path,
        Value::Null,
        json!({"items":[
            {"proposal_id":"a","changes":[{"name":"hidden"}]},
            {"proposal_id":"b","status":"pending","destructive":true,"high_cost":false,"change_count":1,"author":"hidden","proposal_sha256":"hidden","changes":[raw]}
        ]}),
    )
    .await;
    assert_eq!(
        read,
        json!({"proposal_id":"b","status":"pending","destructive":true,"high_cost":false,"change_count":1,"changes":[change]})
    );
}

#[tokio::test]
async fn job_invitations_and_enterprise_schedules_use_distinct_routes() {
    route(
        "import_dashboard",
        json!({"action":"cancel","job_id":"j"}),
        "POST /api/jobs/j/cancel",
        Value::Null,
        json!({"status":"cancelled"}),
    )
    .await;
    route(
        "inspect_permissions",
        json!({"action":"invitations","workspace_id":"w","project_id":"p","limit":4}),
        "GET /api/workspaces/w/projects/p/invitations?limit=4",
        Value::Null,
        json!({"items":[]}),
    )
    .await;
    route(
        "inspect_permissions",
        json!({"action":"invitations","workspace_id":"w"}),
        "GET /api/workspaces/w/invitations?limit=10",
        Value::Null,
        json!({"items":[]}),
    )
    .await;
    route(
        "manage_knowledge",
        json!({"action":"list_schedules","project_id":"p"}),
        "GET /api/projects/p/refresh-schedules",
        Value::Null,
        json!({"schedules":[]}),
    )
    .await;
    route(
        "manage_knowledge",
        json!({"action":"get_schedule","project_id":"p","schedule_id":"r"}),
        "GET /api/projects/p/refresh-schedules/r",
        Value::Null,
        json!({"id":"r"}),
    )
    .await;
    route("manage_knowledge",json!({"action":"save_schedule","project_id":"p","version_id":"v","source_id":"s","interval_seconds":60,"enabled":false}),"POST /api/projects/p/refresh-schedules",json!({"version_id":"v","source_id":"s","interval_seconds":60,"enabled":false}),json!({"id":"r"})).await;
    route(
        "manage_knowledge",
        json!({"action":"revoke_source","project_id":"p","source_id":"jira","idempotency_key":"revoke-1","binding_generation":7}),
        "POST /api/projects/p/knowledge/sources/jira/revoke",
        Value::Null,
        json!({"revoked":true}),
    )
    .await;
}

#[tokio::test]
async fn member_changes_carry_the_expected_role_and_stay_below_owner() {
    let done = json!({"changed":true});
    for (mut args, target, body) in [
        (
            json!({"action":"set_access","workspace_id":"w","project_id":"p","member_id":"ana","access_level":"viewer","current_access":"none"}),
            "POST /api/workspaces/w/projects/p/members/role",
            json!({"principal_id":"ana","role":"viewer","expected_role":null}),
        ),
        (
            json!({"action":"set_access","workspace_id":"w","member_id":"ana","access_level":"editor","current_access":"viewer"}),
            "POST /api/workspaces/w/members/role",
            json!({"principal_id":"ana","role":"editor","expected_role":"viewer"}),
        ),
        (
            json!({"action":"remove","workspace_id":"w","member_id":"ana","current_access":"editor"}),
            "POST /api/workspaces/w/members/remove",
            json!({"principal_id":"ana","expected_role":"editor"}),
        ),
        (
            json!({"action":"revoke_invitation","workspace_id":"w","project_id":"p","invitation_id":"i"}),
            "POST /api/workspaces/w/projects/p/invitations/i/revoke",
            Value::Null,
        ),
    ] {
        args["idempotency_key"] = json!("member-1");
        assert_eq!(
            route("manage_members", args, target, body, done.clone()).await,
            done
        );
    }
    let server = service("127.0.0.1:1");
    for (level, current) in [("owner", "viewer"), ("viewer", "owner")] {
        let args = json!({"action":"set_access","workspace_id":"w","member_id":"ana","access_level":level,"current_access":current});
        let result = server
            .call_by_name("manage_members", args.as_object().unwrap().clone())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap()["structuredContent"]["code"],
            "MCP_INVALID_ARGUMENT"
        );
    }
}

#[tokio::test]
async fn rejects_mixed_actions_and_invalid_batches_before_http() {
    let server = service("127.0.0.1:1");
    let query = json!({"from_datasource":"x"});
    for (name, args) in [
        ("analysis_query", json!({"queries":[query]})),
        (
            "analysis_query",
            json!({"version_id":"v","query":query,"queries":[query]}),
        ),
        ("analysis_query", json!({"version_id":"v","queries":[]})),
        (
            "analysis_query",
            json!({"version_id":"v","queries":vec![query.clone();33]}),
        ),
        (
            "analysis_query",
            json!({"version_id":"v","queries":["select 1"]}),
        ),
        (
            "analysis_query",
            json!({"version_id":"v","queries":[{"from_datasource":"x","parameters":{"sql":"select 1"}}]}),
        ),
        (
            "analysis_query",
            json!({"version_id":"v","queries":[{"from_datasource":"x","parameters":{"tenant_id":"t"}}]}),
        ),
        (
            "analysis_query",
            json!({"version_id":"v","queries":[{"from_datasource":"x","parameters":{"name":"test-caller"}}]}),
        ),
        (
            "manage_publication",
            json!({"action":"approve","candidate_id":"c"}),
        ),
        (
            "manage_publication",
            json!({"action":"activate","candidate_id":"c"}),
        ),
        (
            "manage_publication",
            json!({"action":"request","project_id":"p","target_version":0}),
        ),
        (
            "inspect_connections",
            json!({"action":"get","project_id":"p","source_id":"../s"}),
        ),
        (
            "inspect_connections",
            json!({"action":"save","project_id":"p","source_id":"s"}),
        ),
        (
            "inspect_permissions",
            json!({"action":"invitations","workspace_id":"w","cursor":"a"}),
        ),
        (
            "import_dashboard",
            json!({"action":"cancel","job_id":"j","project_id":"p"}),
        ),
        (
            "manage_knowledge",
            json!({"action":"save_schedule","project_id":"p","version_id":"v","source_id":"s","interval_seconds":59}),
        ),
        (
            "manage_knowledge",
            json!({"action":"revoke_source","project_id":"p","source_id":"../s"}),
        ),
        (
            "versions",
            json!({"action":"get_proposal","project_id":"p"}),
        ),
    ] {
        let result = server
            .call_by_name(name, args.as_object().unwrap().clone())
            .await
            .unwrap();
        assert!(
            serde_json::to_string(&result)
                .unwrap()
                .contains("MCP_INVALID_ARGUMENT"),
            "{name}"
        );
    }
}
