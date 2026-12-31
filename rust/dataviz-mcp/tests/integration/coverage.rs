use dataviz_mcp::DataVizMcpService;
use dataviz_service_authoring::Operations;
use dataviz_service_http::ROUTES;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const EXPOSED: &[(&str, &str)] = &[
    ("GET /api/connectors", "connector_capabilities"),
    (
        "GET /api/projects/{project_id}/access",
        "inspect_permissions.access",
    ),
    (
        "GET /api/versions/{version_id}/runtime",
        "runtime_state_get",
    ),
    ("POST /api/versions/{version_id}/queries", "analysis_query"),
    (
        "POST /api/versions/{version_id}/analysis",
        "analysis_key_influencers analysis_decomposition analysis_ask",
    ),
    (
        "GET /api/projects/{project_id}/authoring",
        "inspect_project manage_projects.inspect analysis_context semantic_explorer.search semantic_explorer.inspect",
    ),
    (
        "GET /api/projects/{project_id}/authoring/versions",
        "versions.list",
    ),
    (
        "GET /api/projects/{project_id}/authoring/versions/{version_id}",
        "versions.get versions.compare export_dashboard.json import_dashboard.validate_result",
    ),
    (
        "GET /api/projects/{project_id}/versions/{version_id}/power-bi",
        "export_dashboard.power_bi",
    ),
    (
        "POST /api/projects/{project_id}/authoring/operations/validate",
        "validate_operations",
    ),
    (
        "POST /api/projects/{project_id}/authoring/operations/preview",
        "preview_operations",
    ),
    (
        "GET /api/projects/{project_id}/agent/proposals",
        "versions.list_proposals versions.get_proposal",
    ),
    (
        "POST /api/projects/{project_id}/agent/proposals",
        "request_authoring_proposal",
    ),
    (
        "POST /api/projects/{project_id}/agent/dashboard-proposals",
        "analysis_propose_dashboard",
    ),
    (
        "GET /api/projects/{project_id}/publication-requests",
        "manage_publication.list",
    ),
    (
        "POST /api/projects/{project_id}/publication-requests",
        "manage_publication.request",
    ),
    (
        "POST /api/projects/{project_id}/publication-rollback-requests",
        "manage_publication.request_rollback",
    ),
    (
        "GET /api/publication-candidates/{candidate_id}",
        "manage_publication.review",
    ),
    (
        "POST /api/projects/{project_id}/uploads",
        "import_dashboard.upload",
    ),
    (
        "POST /api/projects/{project_id}/upload-links",
        "import_dashboard.upload_link",
    ),
    (
        "GET /api/projects/{project_id}/upload-links/{link_id}",
        "import_dashboard.link_status",
    ),
    (
        "POST /api/projects/{project_id}/versions/{version_id}/jobs",
        "import_dashboard.submit",
    ),
    (
        "GET /api/jobs/{job_id}",
        "job_status_get import_dashboard.status",
    ),
    ("POST /api/jobs/{job_id}/cancel", "import_dashboard.cancel"),
    ("POST /api/projects/{project_id}/analysis", "analysis_query"),
    (
        "GET /api/projects/{project_id}/analysis/{snapshot_id}",
        "analysis_snapshots.get",
    ),
    (
        "POST /api/projects/{project_id}/analysis/{snapshot_id}/replay",
        "analysis_snapshots.replay",
    ),
    (
        "POST /api/projects/{project_id}/agent/analysis",
        "analysis_answer",
    ),
    (
        "GET /api/projects/{project_id}/knowledge/search",
        "knowledge_search",
    ),
    (
        "POST /api/projects/{project_id}/knowledge/private-documents",
        "manage_knowledge.create manage_knowledge.update",
    ),
    (
        "POST /api/projects/{project_id}/knowledge/sources/{source_id}/revoke",
        "manage_knowledge.revoke_source",
    ),
    (
        "GET /api/projects/{project_id}/knowledge/documents/{source_id}/{document_id}",
        "knowledge_get_document",
    ),
    (
        "GET /api/projects/{project_id}/knowledge/assets",
        "knowledge_assets.list",
    ),
    (
        "GET /api/projects/{project_id}/knowledge/assets/{asset_id}",
        "knowledge_assets.get",
    ),
    (
        "GET /api/projects/{project_id}/knowledge/metrics/{metric_id}",
        "knowledge_assets.metric",
    ),
    (
        "GET /api/projects/{project_id}/refresh-schedules",
        "manage_knowledge.list_schedules",
    ),
    (
        "POST /api/projects/{project_id}/refresh-schedules",
        "manage_knowledge.save_schedule",
    ),
    (
        "GET /api/projects/{project_id}/refresh-schedules/{schedule_id}",
        "manage_knowledge.get_schedule",
    ),
    (
        "GET /api/projects/{project_id}/connector-credentials",
        "inspect_connections.list",
    ),
    (
        "GET /api/projects/{project_id}/connector-credentials/{source_id}",
        "inspect_connections.get",
    ),
    (
        "GET /api/projects/{project_id}/tabular-sources",
        "tabular_sources_list manage_data_sources.inspect manage_data_sources.model_tables",
    ),
    (
        "POST /api/projects/{project_id}/tabular-sources/{operation}",
        "manage_data_sources.bind",
    ),
    (
        "POST /api/projects/{project_id}/tabular-sources/postgres",
        "manage_data_sources.import manage_refresh.run",
    ),
    (
        "POST /api/projects/{project_id}/tabular-sources/prepare",
        "manage_data_sources.recipe manage_data_sources.preview manage_data_sources.create manage_data_sources.reimport",
    ),
    (
        "GET /api/projects/{project_id}/dataset-refresh-schedules",
        "refresh_monitor.list",
    ),
    (
        "POST /api/projects/{project_id}/dataset-refresh-schedules",
        "manage_refresh.schedule",
    ),
    (
        "POST /api/projects/{project_id}/dataset-refresh-schedules/{schedule_id}/cancel",
        "manage_refresh.cancel",
    ),
    (
        "GET /api/projects/{project_id}/dataset-refresh-schedules/{schedule_id}/runs",
        "refresh_monitor.runs",
    ),
    (
        "GET /api/versions/{version_id}/bookmarks",
        "manage_bookmarks.list",
    ),
    (
        "POST /api/versions/{version_id}/bookmarks",
        "manage_bookmarks.create",
    ),
    (
        "GET /api/versions/{version_id}/bookmarks/{bookmark_id}",
        "manage_bookmarks.get",
    ),
    (
        "PATCH /api/versions/{version_id}/bookmarks/{bookmark_id}",
        "manage_bookmarks.update",
    ),
    (
        "DELETE /api/versions/{version_id}/bookmarks/{bookmark_id}",
        "manage_bookmarks.delete",
    ),
    (
        "POST /api/versions/{version_id}/bookmarks/{bookmark_id}/share",
        "manage_bookmarks.share",
    ),
    (
        "GET /api/projects/{project_id}/data-roles",
        "manage_data_roles.list",
    ),
    (
        "POST /api/projects/{project_id}/data-roles",
        "manage_data_roles.change",
    ),
    (
        "GET /api/projects/{project_id}/data-sources",
        "migrated_connections.list",
    ),
    (
        "GET /api/projects/{project_id}/data-sources/queries",
        "migrated_connections.queries",
    ),
    (
        "POST /api/projects/{project_id}/data-sources/test",
        "migrated_connections.test",
    ),
    (
        "POST /api/projects/{project_id}/data-sources/load",
        "migrated_connections.load",
    ),
    ("GET /api/workspaces", "workspace_explorer.list"),
    (
        "GET /api/workspaces/{workspace_id}/projects",
        "workspace_explorer.projects",
    ),
    (
        "POST /api/workspaces/{workspace_id}/projects",
        "manage_projects.create",
    ),
    (
        "GET /api/workspaces/{workspace_id}/members",
        "inspect_permissions.members",
    ),
    (
        "GET /api/workspaces/{workspace_id}/invitations",
        "inspect_permissions.invitations",
    ),
    (
        "GET /api/workspaces/{workspace_id}/projects/{project_id}/members",
        "inspect_permissions.members",
    ),
    (
        "GET /api/workspaces/{workspace_id}/projects/{project_id}/invitations",
        "inspect_permissions.invitations",
    ),
    (
        "POST /api/workspaces/{workspace_id}/members/role",
        "manage_members.set_access",
    ),
    (
        "POST /api/workspaces/{workspace_id}/members/remove",
        "manage_members.remove",
    ),
    (
        "POST /api/workspaces/{workspace_id}/invitations/{invitation_id}/revoke",
        "manage_members.revoke_invitation",
    ),
    (
        "POST /api/workspaces/{workspace_id}/projects/{project_id}/members/role",
        "manage_members.set_access",
    ),
    (
        "POST /api/workspaces/{workspace_id}/projects/{project_id}/members/remove",
        "manage_members.remove",
    ),
    (
        "POST /api/workspaces/{workspace_id}/projects/{project_id}/invitations/{invitation_id}/revoke",
        "manage_members.revoke_invitation",
    ),
    (
        "POST /api/projects/{project_id}/motion/draft",
        "manage_motion.draft",
    ),
    (
        "POST /api/projects/{project_id}/motion",
        "manage_motion.prepare",
    ),
    (
        "GET /api/projects/{project_id}/motion/{job_id}",
        "manage_motion.status",
    ),
    (
        "POST /api/projects/{project_id}/motion/{job_id}/{action}",
        "manage_motion.render manage_motion.cancel manage_motion.retry",
    ),
    (
        "GET /api/projects/{project_id}/motion/{job_id}/{action}",
        "manage_motion.render",
    ),
];

const EXCLUDED: &[(&str, &str)] = &[
    (
        "GET /api/upload-links/file",
        "The browser upload page reads the link it was given.",
    ),
    (
        "POST /api/upload-links/file",
        "The file goes straight to DataVIZ with the token of upload_link.",
    ),
    (
        "GET /api/projects/{project_id}/versions/{version_id}/power-bi/file",
        "export_dashboard.power_bi returns this path. Only the person downloads binary content.",
    ),
    (
        "GET /api/versions/{version_id}/images/{digest}",
        "The runtime plan gives agents image references. Only the viewer fetches binary content.",
    ),
    (
        "POST /api/versions/{version_id}/query",
        "Agents use governed project analyses or the version batch endpoint.",
    ),
    (
        "POST /api/projects/{project_id}/authoring/drafts",
        "Direct human draft write including privileged RLS changes.",
    ),
    (
        "POST /api/projects/{project_id}/authoring/rollback",
        "Direct human rollback.",
    ),
    (
        "GET /api/projects/{project_id}/agent/proposals/{proposal_id}",
        "Full review payload is for human reviewers. Agents read the summary in the proposal list.",
    ),
    (
        "POST /api/projects/{project_id}/agent/proposals/{proposal_id}/{decision}",
        "Human proposal decision.",
    ),
    (
        "POST /api/publication-candidates/{candidate_id}/approve",
        "Human publication approval.",
    ),
    (
        "POST /api/publication-candidates/{candidate_id}/activate",
        "Human publication activation.",
    ),
    (
        "POST /api/projects/{project_id}/connector-credentials/{source_id}",
        "Connector secret write.",
    ),
    (
        "DELETE /api/projects/{project_id}/connector-credentials/{source_id}",
        "Credential deletion.",
    ),
    (
        "DELETE /api/projects/{project_id}/uploads",
        "Removes an unsaved browser staged upload owned by the caller.",
    ),
    (
        "POST /api/workspaces/{workspace_id}/uploads",
        "Stages a browser file upload before project creation.",
    ),
    (
        "DELETE /api/workspaces/{workspace_id}/uploads",
        "Removes an unsaved workspace staged upload owned by the caller.",
    ),
    (
        "POST /api/projects/{project_id}/tabular-sources/uploads",
        "Stages a browser CSV upload while filling in a tabular source form.",
    ),
    (
        "DELETE /api/projects/{project_id}/tabular-sources/uploads",
        "Removes an unsaved staged CSV upload owned by the caller.",
    ),
    (
        "POST /api/projects/{project_id}/tabular-sources/{source_id}/reimport",
        "Agents reimport through the typed preparation endpoint.",
    ),
    (
        "POST /api/projects/{project_id}/data-sources/credentials",
        "Migrated connection login contains secrets.",
    ),
    (
        "DELETE /api/projects/{project_id}/data-sources/credentials",
        "Human credential revocation.",
    ),
    (
        "POST /api/workspace-invitations/accept",
        "Personal invitation acceptance.",
    ),
    (
        "POST /api/workspaces/{workspace_id}/invitations",
        "The invitation link is a bearer secret shown once to a person.",
    ),
    (
        "POST /api/workspaces/{workspace_id}/projects/{project_id}/invitations",
        "The invitation link is a bearer secret shown once to a person.",
    ),
];

#[test]
fn every_product_operation_has_a_registered_tool_or_an_explicit_exclusion() {
    let tools = DataVizMcpService::tools();
    let catalog: BTreeMap<&str, _> = tools
        .iter()
        .map(|t| (t.name.as_ref(), &t.input_schema["properties"]))
        .collect();
    assert_eq!(tools.len(), catalog.len());
    let mut routes = BTreeSet::new();
    for &(path, methods, _) in ROUTES {
        if path.starts_with("/api/") {
            for method in methods.split(',').map(str::trim) {
                assert!(
                    routes.insert(format!("{method} {path}")),
                    "Duplicate {method} {path}"
                );
            }
        }
    }
    for &(route, reason) in EXCLUDED {
        assert!(
            !reason.trim().is_empty(),
            "Missing exclusion reason for {route}"
        );
        assert!(
            routes.remove(route),
            "Stale or duplicate exclusion for {route}"
        );
    }
    for &(route, bindings) in EXPOSED {
        assert!(
            routes.remove(route),
            "Stale or duplicate mapping for {route}"
        );
        assert!(!bindings.trim().is_empty(), "No tool mapped for {route}");
        for binding in bindings.split_whitespace() {
            let (name, action) = binding
                .split_once('.')
                .map_or((binding, None), |(name, action)| (name, Some(action)));
            let fields = catalog
                .get(name)
                .unwrap_or_else(|| panic!("{route} requires {name}"));
            if let Some(action) = action {
                assert!(
                    fields["action"]["enum"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == action)),
                    "{route} requires {binding}"
                );
            } else {
                assert!(
                    fields.get("action").is_none(),
                    "Specify a grouped action for {route}"
                );
            }
        }
    }
    assert!(routes.is_empty(), "Unmapped HTTP operations: {routes:?}");
    assert!(catalog["analysis_query"].get("queries").is_some());
    assert!(catalog["analysis_query"].get("query").is_some());
    let detail =
        dataviz_custom_visual::search_visual_capabilities(None, None, Some("bar"), 1).unwrap();
    let editing = &detail["editing"];
    assert!(editing["copy"].as_str().unwrap().contains("copied_from"));
    let mut page = editing["page"].clone();
    page["payload"]["visuals"] = json!([
        {"visual_id":"a","intent":"bar","properties":editing["properties"]},
        {"visual_id":"b","intent":"column"}
    ]);
    Operations::decode(&json!({
        "presentation_ops":[page],
        "interaction_ops":[{"kind":"add","target":"page","name":"p","payload":{"page_id":"p","cross_filters":editing["cross_filters"]}}]
    })).unwrap();
}

#[test]
fn governance_changes_stay_out_of_the_agent_catalog() {
    let forbidden = [
        "credential",
        "credentials",
        "secret",
        "secrets",
        "publish",
        "approve",
        "activate",
        "rls",
    ];
    for tool in DataVizMcpService::tools() {
        assert!(!tool.name.split('_').any(|part| forbidden.contains(&part)));
        if let Some(actions) = tool.input_schema["properties"]["action"]["enum"].as_array() {
            for action in actions {
                assert!(
                    !action
                        .as_str()
                        .unwrap()
                        .split('_')
                        .any(|part| forbidden.contains(&part))
                );
            }
        }
    }
    let denied=Operations::decode(&json!({"semantic_ops":[{"kind":"remove","target":"rls_intent","name":"policy","payload":null}]})).unwrap_err();
    assert_eq!(denied.code, "ACCESS_DENIED");
}
