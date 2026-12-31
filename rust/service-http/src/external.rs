use axum::{body::Body, http::Method, response::Response};
use dataviz_service_core::{Permission, Scope, ServiceResult};
use serde_json::{Value, json};

use crate::{Endpoint::*, TabularImport, http::*, router::Context};

const INVALID: &str = "INVALID_DATA_SOURCE_REQUEST";
const UNAVAILABLE: &str = "DATA_SOURCES_UNAVAILABLE";
const BODY_LIMIT: usize = 65_536;
const MAX_ENTITIES: usize = 50;

fn clean(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|_| text(value, 1, max))
        .filter(|value| !value.chars().any(char::is_control))
}

impl Context {
    pub(crate) async fn external_sources(&self, body: Body) -> ServiceResult<Response> {
        let read = matches!(self.method, Method::GET | Method::HEAD);
        self.scope(&[if read { Scope::Read } else { Scope::Write }])?;
        let service = self
            .app
            .external_sources
            .as_deref()
            .ok_or_else(|| unavailable(UNAVAILABLE))?;
        self.authorize(Permission::ManageConnections).await?;
        let project = self.project();
        let bad = || invalid(INVALID);
        if read && self.endpoint == DataSourceQueries {
            self.query_keys(&["entity"], INVALID)?;
            let entity = self.param("entity");
            if entity.is_some_and(|entity| !(1..=500).contains(&entity.chars().count())) {
                return Err(bad());
            }
            return ok(json!({"items": service.queries(&self.p, project, entity).await?})).await;
        }
        if read {
            self.query_keys(&[], INVALID)?;
            let mut output = json!({
                "items": service.list(&self.p, project).await?,
                "warnings": service.warnings(&self.p, project).await?,
            });
            if self.authorize(Permission::Author).await.is_ok() {
                output["advice"] = json!(service.advice(&self.p, project).await?);
            }
            return ok(output).await;
        }
        if self.method == Method::DELETE {
            self.query_keys(&["server"], INVALID)?;
            let server = self
                .param("server")
                .filter(|server| (1..=500).contains(&server.chars().count()))
                .ok_or_else(bad)?;
            if !self
                .write_effect(service.disconnect(&self.p, project, server))
                .await?
            {
                return Err(error(404, "RESOURCE_NOT_FOUND"));
            }
            return ok(json!({"deleted": true})).await;
        }
        self.query_keys(&[], INVALID)?;
        let input = read_json(&self.headers, body, BODY_LIMIT, INVALID).await?;
        match self.endpoint {
            DataSourceLogin => {
                if !fields(&input, &["server", "username", "password"]) {
                    return Err(bad());
                }
                let server = clean(&input["server"], 500).ok_or_else(bad)?;
                let username = clean(&input["username"], 128).ok_or_else(bad)?;
                let password = clean(&input["password"], 1_024).ok_or_else(bad)?;
                self.write_effect(service.connect(&self.p, project, server, username, password))
                    .await?;
                ok(json!({"saved": true})).await
            }
            DataSourceTest => {
                if !fields(&input, &["entity"]) {
                    return Err(bad());
                }
                let entity = clean(&input["entity"], 500).ok_or_else(bad)?;
                ok(service.check(&self.p, project, entity).await?).await
            }
            _ => self.load_external(&input).await,
        }
    }

    async fn load_external(&self, input: &Value) -> ServiceResult<Response> {
        let bad = || invalid(INVALID);
        let service = self
            .app
            .external_sources
            .as_deref()
            .ok_or_else(|| unavailable(UNAVAILABLE))?;
        let guard = self.guard();
        crate::ImportAuthorization::authorize(guard.as_ref()).await?;
        let _cancel = crate::sources::CancelOnDrop::new(guard.clone());
        let key = checked_key(&self.headers, INVALID)?;
        if !fields(input, &["entities", "base_version", "base_checksum"]) {
            return Err(bad());
        }
        let entities = input["entities"]
            .as_array()
            .filter(|entities| (1..=MAX_ENTITIES).contains(&entities.len()))
            .ok_or_else(bad)?
            .iter()
            .map(|entity| clean(entity, 500).map(str::to_owned).ok_or_else(bad))
            .collect::<ServiceResult<std::collections::BTreeSet<_>>>()?;
        let base_version = input["base_version"]
            .as_i64()
            .filter(|version| (1..=999_999_999).contains(version))
            .ok_or_else(bad)?;
        let base_checksum = input["base_checksum"]
            .as_str()
            .filter(|value| checksum(value))
            .ok_or_else(bad)?;
        let _permit = self
            .app
            .external_slots
            .try_acquire()
            .map_err(|_| error(429, "DATA_SOURCES_BUSY"))?;
        let result = service
            .load(
                TabularImport {
                    principal: &self.p,
                    project_id: self.project(),
                    idempotency_key: key,
                    base_version,
                    base_checksum: base_checksum.to_owned(),
                    authorization: guard.clone(),
                },
                entities,
            )
            .await
            .map_err(|e| match e.code.as_str() {
                "BAD_REQUEST" => bad(),
                "IDEMPOTENCY_CONFLICT" => error(409, "TABULAR_CONFLICT"),
                "RUNTIME_MATERIALIZATION_ERROR" => error(409, "TABULAR_INTEGRITY_ERROR"),
                _ => e,
            })?;
        let replayed = result["replayed"] == true;
        reply(if replayed { 200 } else { 201 }, result).await
    }
}
