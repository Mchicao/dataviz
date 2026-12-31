use crate::{DocumentWindow, Endpoint::*, Search, http::*, router::Context};
use axum::{body::Body, response::Response};
use dataviz_service_core::{Permission, Scope, ServiceError, ServiceResult};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const ANALYSIS: &str = "INVALID_ANALYSIS_REQUEST";
const SEARCH: &str = "INVALID_KNOWLEDGE_SEARCH";
const DOCUMENT: &str = "INVALID_KNOWLEDGE_DOCUMENT";
const SOURCE: &str = "INVALID_KNOWLEDGE_SOURCE";
const ENTERPRISE: &str = "ENTERPRISE_KNOWLEDGE_UNAVAILABLE";

fn document_valid(v: &Value) -> bool {
    static FORBIDDEN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|connection[_-]?string)\s*[:=]\s*\S+|://[^\s/@]+:[^\s/@]+@|-----BEGIN [^-]+ PRIVATE KEY-----",
        )
    });
    fields(
        v,
        &[
            "document_id",
            "title",
            "text",
            "source_url",
            "content_checksum",
        ],
    ) && text(&v["document_id"], 1, 100)
        && v["document_id"].as_str().is_some_and(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
        && text(&v["title"], 1, 1000)
        && text(&v["text"], 1, 32000)
        && text(&v["source_url"], 0, 2048)
        && (v["content_checksum"].is_null() || v["content_checksum"].as_str().is_some_and(checksum))
        && FORBIDDEN.as_ref().is_ok_and(|re| {
            v.as_object().is_some_and(|map| {
                map.values()
                    .filter_map(Value::as_str)
                    .all(|s| !re.is_match(s))
            })
        })
}

fn analysis_failure(e: ServiceError, stored: bool) -> ServiceError {
    match e.code.as_str() {
        "BAD_REQUEST"
        | "POLICY_VIOLATION"
        | "INVALID_QUERY"
        | "QUERY_EXECUTION_ERROR"
        | "UNSUPPORTED_QUERY" => explained(400, ANALYSIS, e.message),
        "ASSISTANT_ERROR" | "ANALYSIS_PROVIDER_ERROR" => error(e.status, "ANALYSIS_PROVIDER_ERROR"),
        "RESOURCE_NOT_FOUND" => denied(),
        "SEMANTIC_RLS_UNAVAILABLE" if stored => denied(),
        "SEMANTIC_RLS_UNAVAILABLE" | "QUERY_INPUT_TOO_LARGE" | "RUNTIME_NOT_MATERIALIZED" => {
            error(e.status, &e.code)
        }
        _ => e,
    }
}

impl Context {
    pub(crate) async fn insight(&self, body: Body) -> ServiceResult<Response> {
        if matches!(self.endpoint, Assets | Asset | Metric) {
            return self.assets().await;
        }
        let p = &self.p;
        let project = self.project();
        if matches!(self.endpoint, Snapshot | Replay) {
            self.scope(&[Scope::Read])?;
            self.authorize(Permission::Read).await?;
            let svc = self
                .app
                .analysis
                .as_deref()
                .ok_or_else(|| unavailable("ANALYSIS_UNAVAILABLE"))?;
            let id = self.id("snapshot_id");
            let result = if self.endpoint == Replay {
                if !read_bounded_body(&self.headers, body, MAX_JSON_BODY_BYTES)
                    .await?
                    .is_empty()
                {
                    return Err(invalid(ANALYSIS));
                }
                self.write_effect(svc.replay(p, project, id)).await
            } else {
                svc.get_snapshot(p, project, id).await
            };
            return ok(result.map_err(|e| analysis_failure(e, true))?).await;
        }
        if self.endpoint == PrivateDocument {
            self.scope(&[Scope::Write])?;
            self.authorize(Permission::ManageConnections).await?;
            let svc = self
                .app
                .enterprise_knowledge
                .as_deref()
                .ok_or_else(|| unavailable(ENTERPRISE))?;
            self.query_keys(&[], DOCUMENT)?;
            if header_value(&self.headers, "content-type")
                .split(';')
                .next()
                != Some("application/json")
            {
                return Err(invalid(DOCUMENT));
            }
            let input = read_json(&self.headers, body, 65536, DOCUMENT).await?;
            if !document_valid(&input) {
                return Err(invalid(DOCUMENT));
            }
            return ok(svc
                .index_private(p, &self.resource(), input)
                .await
                .map_err(|e| bad_input(e, DOCUMENT))?)
            .await;
        }
        if self.endpoint == RevokeSource {
            return self.revoke_source(body).await;
        }
        self.authorize(Permission::Read).await?;
        self.scope(&[Scope::Read])?;
        if self.endpoint == KnowledgeSearch {
            return self.search().await;
        }
        if self.endpoint == Document {
            return self.document().await;
        }
        let agent = self.endpoint == AgentAnalysis;
        if agent && self.app.analysis_agent.is_none() {
            return Err(unavailable("ANALYSIS_AGENT_UNAVAILABLE"));
        }
        if !agent && self.app.analysis.is_none() {
            return Err(unavailable("ANALYSIS_UNAVAILABLE"));
        }
        let mut data = self.json(body, ANALYSIS).await?;
        let key = if agent { "question" } else { "query" };
        if !fields(&data, &["version_id", key])
            || !data["version_id"].is_null()
                && data["version_id"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty())
        {
            return Err(invalid(ANALYSIS));
        }
        let arg = data[key].take();
        let version = data["version_id"].as_str();
        let result = if agent {
            let question = arg.as_str().ok_or_else(|| invalid(ANALYSIS))?;
            self.write_effect(
                self.app
                    .analysis_agent
                    .as_deref()
                    .ok_or_else(|| unavailable("ANALYSIS_AGENT_UNAVAILABLE"))?
                    .answer(p, project, question, version),
            )
            .await
        } else {
            let spec = self
                .plan(arg)
                .await
                .map_err(|e| analysis_failure(e, false))?;
            self.write_effect(
                self.app
                    .analysis
                    .as_deref()
                    .ok_or_else(|| unavailable("ANALYSIS_UNAVAILABLE"))?
                    .run(p, project, spec, version),
            )
            .await
        };
        ok(result.map_err(|e| analysis_failure(e, false))?).await
    }

    async fn revoke_source(&self, body: Body) -> ServiceResult<Response> {
        self.scope(&[Scope::Write])?;
        self.authorize(Permission::ManageConnections).await?;
        let svc = self
            .app
            .enterprise_knowledge
            .as_deref()
            .ok_or_else(|| unavailable(ENTERPRISE))?;
        self.query_keys(&[], SOURCE)?;
        let source_id = self.id("source_id");
        if source_id.trim().is_empty()
            || source_id.chars().count() > 200
            || source_id.contains('\0')
            || !read_bounded_body(&self.headers, body, MAX_JSON_BODY_BYTES)
                .await?
                .is_empty()
        {
            return Err(invalid(SOURCE));
        }
        self.write_effect(svc.revoke_source_if_generation(
            &self.p,
            &self.resource(),
            source_id,
            expected_generation(&self.headers)?,
        ))
        .await
        .map_err(|e| bad_input(e, SOURCE))?;
        ok(json!({"revoked":true})).await
    }

    fn csv_param(
        &self,
        name: &str,
        max: usize,
        width: usize,
    ) -> ServiceResult<Option<Vec<String>>> {
        let Some(values) = self.params.get(name) else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for value in values.iter().flat_map(|s| s.split(',')).map(str::trim) {
            if value.is_empty() || value.chars().count() > width {
                return Err(invalid(SEARCH));
            }
            if !out.iter().any(|s: &String| s == value) {
                out.push(value.to_owned());
            }
            if out.len() > max {
                return Err(invalid(SEARCH));
            }
        }
        Ok(Some(out))
    }
    async fn search(&self) -> ServiceResult<Response> {
        let svc = self
            .app
            .enterprise_knowledge
            .as_deref()
            .ok_or_else(|| unavailable(ENTERPRISE))?;
        let bad = || invalid(SEARCH);
        if self.params.iter().any(|(key, values)| match key.as_str() {
            "kinds" | "source_ids" => false,
            "q" | "limit" | "top_k" | "include_context" => values.len() != 1,
            _ => true,
        }) {
            return Err(bad());
        }
        let limit = decimal(self.param("limit").unwrap_or("20"), 10)
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(bad)?;
        let top = self
            .param("top_k")
            .map(|s| {
                decimal(s, 10)
                    .filter(|n| (1..=25).contains(n))
                    .ok_or_else(bad)
            })
            .transpose()?;
        let include_context = match self
            .param("include_context")
            .unwrap_or("false")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "true" => true,
            "false" => false,
            _ => return Err(bad()),
        };
        let source_ids = self.csv_param("source_ids", 20, 200)?;
        let kinds = self.csv_param("kinds", 10, 64)?;
        let query = self.param("q").unwrap_or_default();
        let r = self.resource();
        let result = svc
            .search_passages(
                &self.p,
                &r,
                Search {
                    query,
                    limit: top.unwrap_or(limit.min(25)),
                    source_ids,
                    kinds,
                    include_context,
                },
            )
            .await;
        ok(result.map_err(|e| bad_input(e, SEARCH))?).await
    }
    async fn document(&self) -> ServiceResult<Response> {
        let svc = self
            .app
            .enterprise_knowledge
            .as_deref()
            .ok_or_else(|| unavailable(ENTERPRISE))?;
        let bad = || invalid(DOCUMENT);
        let source_id = self.id("source_id");
        let document_id = self.id("document_id");
        for (id, max) in [(source_id, 200), (document_id, 512)] {
            if id.trim().is_empty() || id.chars().count() > max || id.contains('\0') {
                return Err(bad());
            }
        }
        self.query_keys(
            &["chunk_id", "neighbor_chunks", "char_start", "max_chars"],
            DOCUMENT,
        )?;
        let chunk = self.param("chunk_id");
        if chunk.is_some_and(|s| s.trim().is_empty() || s.chars().count() > 512) {
            return Err(bad());
        }
        let window = DocumentWindow {
            source_id,
            document_id,
            chunk_id: chunk.map(str::trim),
            neighbor_chunks: decimal(self.param("neighbor_chunks").unwrap_or("1"), 10)
                .filter(|n| *n <= 2)
                .ok_or_else(bad)?,
            char_start: decimal(self.param("char_start").unwrap_or("0"), 10).ok_or_else(bad)?,
            max_chars: decimal(self.param("max_chars").unwrap_or("8000"), 10)
                .filter(|n| (200..=16000).contains(n))
                .ok_or_else(bad)?,
        };
        let result = svc
            .get_document_window(&self.p, &self.resource(), window)
            .await
            .map_err(|e| {
                if e.code == "RESOURCE_NOT_FOUND" {
                    error(404, "RESOURCE_NOT_FOUND")
                } else {
                    bad_input(e, DOCUMENT)
                }
            })?;
        ok(result).await
    }
    async fn assets(&self) -> ServiceResult<Response> {
        self.scope(&[Scope::Read])?;
        let svc = self.app.knowledge.as_deref().ok_or_else(denied)?;
        let r = self.resource();
        let result = match self.endpoint {
            Asset => svc.get_asset(&self.p, &r, self.id("asset_id")).await,
            Metric => svc.get_metric(&self.p, &r, self.id("metric_id")).await,
            _ => {
                let kind = self.param("asset_kind").filter(|s| !s.is_empty());
                if kind.is_some_and(|k| {
                    !matches!(
                        k,
                        "source_artifact"
                            | "connection"
                            | "dataset"
                            | "semantic_model"
                            | "dashboard"
                            | "report_page"
                            | "visual"
                            | "metric"
                            | "column"
                            | "table"
                            | "insight"
                    )
                }) {
                    return Err(invalid("INVALID_ASSET_KIND"));
                }
                let num = |s: &str| {
                    s.trim()
                        .parse::<i64>()
                        .map_err(|_| invalid("INVALID_PAGINATION"))
                };
                let limit = num(self.param("limit").unwrap_or("50"))?;
                let offset = num(self.param("offset").unwrap_or("0"))?;
                svc.list_assets(&self.p, &r, kind, limit, offset).await
            }
        }
        .map_err(|e| match e.code.as_str() {
            "ACCESS_DENIED" => denied(),
            "RESOURCE_NOT_FOUND" => error(404, "RESOURCE_NOT_FOUND"),
            _ => bad_input(e, "INVALID_PAGINATION"),
        })?;
        ok(result).await
    }
}
