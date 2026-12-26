use dataviz_pycompat::strip;
use dataviz_service_core::{Permission, ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::adapter::{bounded, invalid, optional, string};
use crate::safety::contains_sensitive_text;
use crate::{AnalysisService, McpSession};

fn unavailable() -> ServiceError {
    ServiceError::new(
        "Analysis is not configured.",
        503,
        "MCP_ANALYSIS_UNAVAILABLE",
    )
}
fn no_persistence() -> ServiceError {
    ServiceError::new(
        "Analysis persistence is not configured.",
        503,
        "MCP_ANALYSIS_UNAVAILABLE",
    )
}

impl McpSession {
    pub(crate) fn analysis(&self) -> ServiceResult<&dyn AnalysisService> {
        self.services.analysis.as_deref().ok_or_else(unavailable)
    }

    pub async fn analysis_query(
        &self,
        project: &str,
        query: &Value,
        version: Option<&str>,
    ) -> ServiceResult<Value> {
        self.active().await?;
        self.authorize(project, Permission::Read, true).await?;
        let query = self.analysis()?.parse_query(query).await?;
        query.run(&self.principal, project, version).await
    }

    pub(crate) async fn analysis_tool(
        &self,
        project: &str,
        name: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        if name == "analysis_propose_dashboard" {
            return self.analysis_propose_dashboard(project, args).await;
        }
        if name == "analysis_query" {
            return self
                .analysis_query(project, &args["query"], optional(&args["version_id"])?)
                .await;
        }
        self.active().await?;
        self.authorize(project, Permission::Read, true).await?;
        match name {
            "analysis_get_snapshot" | "analysis_replay" => {
                let service = self
                    .services
                    .analysis
                    .as_deref()
                    .ok_or_else(no_persistence)?;
                if !service.persistence_enabled().await {
                    return Err(no_persistence());
                }
                let id = string(&args["snapshot_id"])?;
                if name == "analysis_replay" {
                    service.replay(&self.principal, project, id).await
                } else {
                    service.get_snapshot(&self.principal, project, id).await
                }
            }
            "analysis_context" => {
                self.analysis()?
                    .context(&self.principal, project, optional(&args["version_id"])?)
                    .await
            }
            "analysis_answer" => {
                let agent = self.services.analysis_agent.as_ref().ok_or_else(|| {
                    ServiceError::new(
                        "Analysis agent is not configured.",
                        503,
                        "MCP_AGENT_UNAVAILABLE",
                    )
                })?;
                agent
                    .answer(
                        &self.principal,
                        project,
                        string(&args["question"])?,
                        optional(&args["version_id"])?,
                    )
                    .await
            }
            _ => Err(invalid()),
        }
    }

    async fn analysis_propose_dashboard(
        &self,
        project: &str,
        args: &Value,
    ) -> ServiceResult<Value> {
        self.active().await?;
        let title = bounded(&args["title"], 200)?;
        if contains_sensitive_text(title) {
            return Err(invalid());
        }
        self.authorize(project, Permission::Author, true).await?;
        let analysis = self.analysis()?;
        let mut session = self.clone();
        session.quota_charged = true;
        let query = analysis.parse_query(&args["query"]).await?;
        let planned = query.plan_query().await?;
        let bridge = self
            .services
            .dashboard_bridge
            .as_ref()
            .ok_or_else(unavailable)?;
        let prepared = bridge
            .prepare(
                session.clone(),
                strip(project),
                &planned,
                title,
                optional(&args["version_id"])?,
            )
            .await?;
        session.active().await?;
        session.authorize(project, Permission::Read, true).await?;
        let snapshot = query
            .run(&self.principal, project, Some(prepared.version_id()))
            .await?;
        if snapshot["rows"].as_array().is_none_or(Vec::is_empty) {
            return Err(invalid());
        }
        analysis
            .validate_snapshot(&self.principal, &snapshot)
            .await?;
        let proposal = prepared.submit(&snapshot).await?;
        analysis
            .validate_snapshot(&self.principal, &snapshot)
            .await?;
        let Value::Object(proposal) = proposal else {
            return Err(invalid());
        };
        let mut result = json!({"snapshot":snapshot});
        result.as_object_mut().ok_or_else(invalid)?.extend(proposal);
        Ok(result)
    }
}
