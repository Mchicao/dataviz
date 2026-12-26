use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use dataviz_pycompat::truthy;
use serde_json::{Map, Value, json};
use url::Url;

use crate::contracts::{EnterpriseBinding, EnterpriseEvidence, EvidenceKind};
use crate::json_fmt::python_json_dumps;
use crate::sdk::{
    ConnectorInputError, EnterpriseAdapter, EvidenceInput, RecordPage, as_object,
    bearer_auth_headers, build_evidence, get_request, object_list, percent_encode, required_field,
    text,
};
use crate::transport::HttpRequest;

fn is_valid_resource_id(value: &str) -> bool {
    if value.is_empty() || value.len() > 256 || matches!(value, "." | "..") {
        return false;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b',' | b'.' | b'-'))
}

pub fn resource_id(value: &str) -> Result<String, ConnectorInputError> {
    if !is_valid_resource_id(value) {
        return Err(ConnectorInputError::Value(
            "invalid scoped resource identifier".to_owned(),
        ));
    }
    Ok(percent_encode(value))
}

pub fn rich_text(value: &Value, depth: usize) -> String {
    if depth > 12 {
        return String::new();
    }
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| rich_text(item, depth + 1))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        Value::Object(map) => ["plain_text", "text", "content", "rich_text"]
            .iter()
            .find_map(|key| map.get(*key))
            .map_or_else(String::new, |child| rich_text(child, depth + 1)),
        _ => String::new(),
    }
}

fn is_jira_scope(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 50 {
        return false;
    }
    bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_dynatrace_scope(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_trello_credential(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_datadog_metric(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 200 {
        return false;
    }
    bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
}

fn is_datadog_tag(value: &str) -> bool {
    let Some((key, val)) = value.split_once(':') else {
        return false;
    };
    if val.contains(':') || key.is_empty() || val.is_empty() {
        return false;
    }
    let valid_part = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    valid_part(key) && valid_part(val)
}

fn non_empty_text(value: Option<&Value>) -> Option<&str> {
    let raw = text(value);
    (!raw.is_empty()).then_some(raw)
}

fn require_payload(payload: Option<&Value>) -> Result<&Value, ConnectorInputError> {
    payload.ok_or_else(|| ConnectorInputError::Value("source payload must be an object".to_owned()))
}

fn url_origin_and_path(url: &Url) -> (String, Option<String>, Option<u16>, String) {
    (
        url.scheme().to_owned(),
        url.host_str().map(str::to_owned),
        url.port_or_known_default(),
        url.path().to_owned(),
    )
}

pub struct UnimplementedAdapter;

impl EnterpriseAdapter for UnimplementedAdapter {
    fn connector_id(&self) -> &'static str {
        "enterprise"
    }

    fn page_request(
        &self,
        _base_url: &str,
        _binding: &EnterpriseBinding,
        _cursor: Option<&str>,
        _size: usize,
        _headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        Err(ConnectorInputError::Unsupported(
            "enterprise adapter not implemented".to_owned(),
        ))
    }

    fn parse_page(&self, _payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        Err(ConnectorInputError::Unsupported(
            "enterprise adapter not implemented".to_owned(),
        ))
    }

    fn normalize(
        &self,
        _base_url: &str,
        _binding: &EnterpriseBinding,
        _item: &Map<String, Value>,
        _observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        Err(ConnectorInputError::Unsupported(
            "enterprise adapter not implemented".to_owned(),
        ))
    }
}

pub struct JiraAdapter;

impl EnterpriseAdapter for JiraAdapter {
    fn connector_id(&self) -> &'static str {
        "jira"
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        if !is_jira_scope(&binding.scope) {
            return Err(ConnectorInputError::Value(
                "Jira scope must be an explicit project key".to_owned(),
            ));
        }
        let mut body = Map::new();
        body.insert(
            "jql".to_owned(),
            Value::String(format!(r#"project = "{}" ORDER BY key ASC"#, binding.scope)),
        );
        body.insert("maxResults".to_owned(), json!(size));
        body.insert(
            "fields".to_owned(),
            json!([
                "summary",
                "description",
                "status",
                "updated",
                "project",
                "issuelinks"
            ]),
        );
        if let Some(token) = cursor.filter(|c| !c.is_empty()) {
            body.insert("nextPageToken".to_owned(), Value::String(token.to_owned()));
        }
        Ok(HttpRequest::new(
            "POST",
            format!("{base_url}/rest/api/3/search/jql"),
            headers.clone(),
            Some(body),
        ))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        let cursor = non_empty_text(data.get("nextPageToken")).map(str::to_owned);
        if data.get("isLast").and_then(Value::as_bool) == Some(false) && cursor.is_none() {
            return Err(ConnectorInputError::Value(
                "incomplete Jira page without continuation".to_owned(),
            ));
        }
        let issues = object_list(required_field(data, "issues")?)?
            .into_iter()
            .cloned()
            .collect();
        Ok((issues, cursor))
    }

    fn normalize(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let fields = as_object(required_field(item, "fields")?)?;
        let project = as_object(required_field(fields, "project")?)?;
        if project.get("key").and_then(Value::as_str) != Some(binding.scope.as_str()) {
            return Err(ConnectorInputError::Value(
                "Jira returned an issue outside the authorized project".to_owned(),
            ));
        }
        let key = text(Some(required_field(item, "key")?));
        let summary = text(fields.get("summary"));
        let status = match fields.get("status") {
            Some(value) => text(as_object(value)?.get("name")),
            None => "",
        };
        let mut links = Vec::new();
        if let Some(value) = fields.get("issuelinks") {
            for link in object_list(value)? {
                for direction in ["inwardIssue", "outwardIssue"] {
                    if let Some(linked) = link.get(direction) {
                        links.push(text(as_object(linked)?.get("key")));
                    }
                }
            }
        }
        let description = rich_text(fields.get("description").unwrap_or(&Value::Null), 0);
        let content = format!(
            "{summary}\nstatus: {status}\n{description}\nrelated issues: {}",
            links.join(", ")
        );
        let url = format!("{base_url}/browse/{}", resource_id(key)?);
        let updated = non_empty_text(fields.get("updated"));
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id: key,
                kind: EvidenceKind::Document,
                title: summary,
                content: &content,
                url: &url,
                updated,
            },
            observed,
        )
    }
}

pub struct DynatraceAdapter;

impl EnterpriseAdapter for DynatraceAdapter {
    fn connector_id(&self) -> &'static str {
        "dynatrace"
    }

    fn auth_headers(
        &self,
        secrets: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ConnectorInputError> {
        let mut headers = bearer_auth_headers(secrets)?;
        if let Some(auth) = headers.get_mut("Authorization") {
            *auth = auth.replacen("Bearer ", "Api-Token ", 1);
        }
        Ok(headers)
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        if !is_dynatrace_scope(&binding.scope) {
            return Err(ConnectorInputError::Value(
                "Dynatrace scope must be an explicit management-zone ID".to_owned(),
            ));
        }
        let params = if let Some(next_key) = cursor.filter(|c| !c.is_empty()) {
            vec![("nextPageKey".to_owned(), next_key.to_owned())]
        } else {
            vec![
                ("pageSize".to_owned(), size.to_string()),
                ("from".to_owned(), "now-2h".to_owned()),
                ("to".to_owned(), "now".to_owned()),
                (
                    "problemSelector".to_owned(),
                    format!(r#"managementZoneIds("{}")"#, binding.scope),
                ),
            ]
        };
        Ok(get_request(base_url, "/api/v2/problems", &params, headers))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        let problems = object_list(required_field(data, "problems")?)?
            .into_iter()
            .cloned()
            .collect();
        let cursor = non_empty_text(data.get("nextPageKey")).map(str::to_owned);
        Ok((problems, cursor))
    }

    fn normalize(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let zones = match item.get("managementZones") {
            Some(value) => object_list(value)?,
            None => Vec::new(),
        };
        if !zones
            .iter()
            .any(|zone| text(zone.get("id")) == binding.scope)
        {
            return Err(ConnectorInputError::Value(
                "problem outside authorized management zone".to_owned(),
            ));
        }
        let record_id = text(Some(required_field(item, "problemId")?));
        let title = text(item.get("title"));
        let mut details = Map::new();
        for key in [
            "status",
            "severityLevel",
            "impactLevel",
            "startTime",
            "endTime",
        ] {
            details.insert(
                key.to_owned(),
                item.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        let encoded = python_json_dumps(&Value::Object(details), true, false)
            .map_err(|err| ConnectorInputError::Value(err.message))?;
        let content = format!("{title}\n{encoded}");
        let url = format!("{base_url}/api/v2/problems/{}", resource_id(record_id)?);
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id,
                kind: EvidenceKind::Event,
                title,
                content: &content,
                url: &url,
                updated: None,
            },
            observed,
        )
    }
}

pub struct NotionAdapter;

impl EnterpriseAdapter for NotionAdapter {
    fn connector_id(&self) -> &'static str {
        "notion"
    }

    fn auth_headers(
        &self,
        secrets: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ConnectorInputError> {
        let mut headers = bearer_auth_headers(secrets)?;
        headers.insert("Notion-Version".to_owned(), "2026-03-11".to_owned());
        Ok(headers)
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        let mut params = vec![("page_size".to_owned(), size.to_string())];
        if let Some(start_cursor) = cursor.filter(|c| !c.is_empty()) {
            params.push(("start_cursor".to_owned(), start_cursor.to_owned()));
        }
        let path = format!("/v1/blocks/{}/children", resource_id(&binding.scope)?);
        Ok(get_request(base_url, &path, &params, headers))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        let cursor = non_empty_text(data.get("next_cursor")).map(str::to_owned);
        if data.get("has_more").and_then(Value::as_bool) == Some(true) && cursor.is_none() {
            return Err(ConnectorInputError::Value(
                "Notion pagination incomplete".to_owned(),
            ));
        }
        let results = object_list(required_field(data, "results")?)?
            .into_iter()
            .cloned()
            .collect();
        Ok((results, cursor))
    }

    fn normalize(
        &self,
        _base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let record_id = text(Some(required_field(item, "id")?));
        let kind = text(Some(required_field(item, "type")?));
        let mut content = rich_text(item.get(kind).unwrap_or(&Value::Null), 0);
        if item.get("has_children").is_some_and(truthy) {
            content.push_str("\n[child content not retrieved]");
        }
        let url = format!("https://www.notion.so/{}", resource_id(&binding.scope)?);
        let updated = non_empty_text(item.get("last_edited_time"));
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id,
                kind: EvidenceKind::Document,
                title: kind,
                content: &content,
                url: &url,
                updated,
            },
            observed,
        )
    }
}

pub struct TrelloAdapter;

impl EnterpriseAdapter for TrelloAdapter {
    fn connector_id(&self) -> &'static str {
        "trello"
    }

    fn auth_headers(
        &self,
        secrets: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ConnectorInputError> {
        let key = secrets
            .get("api_key")
            .ok_or_else(|| ConnectorInputError::Key("api_key".to_owned()))?;
        let token = secrets
            .get("token")
            .ok_or_else(|| ConnectorInputError::Key("token".to_owned()))?;
        if !is_trello_credential(key) || !is_trello_credential(token) {
            return Err(ConnectorInputError::Value(
                "invalid Trello credentials".to_owned(),
            ));
        }
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_owned(),
            format!(r#"OAuth oauth_consumer_key="{key}", oauth_token="{token}""#),
        );
        Ok(headers)
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        let mut params = vec![
            ("limit".to_owned(), size.to_string()),
            ("filter".to_owned(), "all".to_owned()),
        ];
        if let Some(before) = cursor.filter(|c| !c.is_empty()) {
            params.push(("before".to_owned(), before.to_owned()));
        }
        let path = format!("/1/boards/{}/actions", resource_id(&binding.scope)?);
        Ok(get_request(base_url, &path, &params, headers))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let items: Vec<Map<String, Value>> = object_list(require_payload(payload)?)?
            .into_iter()
            .cloned()
            .collect();
        let cursor = match items.last() {
            Some(last) => Some(text(Some(required_field(last, "id")?)).to_owned()),
            None => None,
        };
        Ok((items, cursor))
    }

    fn normalize(
        &self,
        _base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let empty = Map::new();
        let data = match item.get("data") {
            Some(value) => as_object(value)?,
            None => &empty,
        };
        let board = match data.get("board") {
            Some(value) => as_object(value)?,
            None => &empty,
        };
        if board.get("id").and_then(Value::as_str) != Some(binding.scope.as_str()) {
            return Err(ConnectorInputError::Value(
                "Trello action outside authorized board".to_owned(),
            ));
        }
        let card = match data.get("card") {
            Some(value) => as_object(value)?,
            None => &empty,
        };
        let item_type = text(item.get("type"));
        let card_name = text(card.get("name"));
        let data_text = text(data.get("text"));
        let content = [item_type, card_name, data_text]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let title = if card_name.is_empty() {
            item_type
        } else {
            card_name
        };
        let record_id = text(Some(required_field(item, "id")?));
        let url = format!("https://trello.com/b/{}", resource_id(&binding.scope)?);
        let updated = non_empty_text(item.get("date"));
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id,
                kind: EvidenceKind::Event,
                title,
                content: &content,
                url: &url,
                updated,
            },
            observed,
        )
    }
}

pub struct Microsoft365Adapter;

impl Microsoft365Adapter {
    fn scoped_path(scope: &str) -> Result<String, ConnectorInputError> {
        let parts: Vec<&str> = scope.split('/').collect();
        if parts.len() != 2 {
            return Err(ConnectorInputError::Value(
                "M365 scope must be site-id/list-id".to_owned(),
            ));
        }
        Ok(format!(
            "/v1.0/sites/{}/lists/{}/items",
            resource_id(parts[0])?,
            resource_id(parts[1])?
        ))
    }
}

impl EnterpriseAdapter for Microsoft365Adapter {
    fn connector_id(&self) -> &'static str {
        "m365"
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        let path = Self::scoped_path(&binding.scope)?;
        if let Some(next_link) = cursor.filter(|c| !c.is_empty()) {
            let expected = Url::parse(&format!("{base_url}{path}"))
                .map_err(|_| ConnectorInputError::Value("invalid Graph expected URL".to_owned()))?;
            let candidate = Url::parse(next_link).map_err(|_| {
                ConnectorInputError::Value("Graph continuation escaped scoped list".to_owned())
            })?;
            if url_origin_and_path(&candidate) != url_origin_and_path(&expected) {
                return Err(ConnectorInputError::Value(
                    "Graph continuation escaped scoped list".to_owned(),
                ));
            }
            return Ok(HttpRequest::new(
                "GET",
                next_link.to_owned(),
                headers.clone(),
                None,
            ));
        }
        let params = vec![
            ("$expand".to_owned(), "fields".to_owned()),
            ("$top".to_owned(), size.to_string()),
        ];
        Ok(get_request(base_url, &path, &params, headers))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        let items = object_list(required_field(data, "value")?)?
            .into_iter()
            .cloned()
            .collect();
        let cursor = non_empty_text(data.get("@odata.nextLink")).map(str::to_owned);
        Ok((items, cursor))
    }

    fn normalize(
        &self,
        _base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let record_id = text(Some(required_field(item, "id")?));
        let empty = Map::new();
        let fields = match item.get("fields") {
            Some(value) => as_object(value)?,
            None => &empty,
        };
        let content = python_json_dumps(&Value::Object(fields.clone()), false, true)
            .map_err(|err| ConnectorInputError::Value(err.message))?;
        let title_raw = text(fields.get("Title"));
        let title = if title_raw.is_empty() {
            record_id
        } else {
            title_raw
        };
        let url = text(item.get("webUrl"));
        let updated = non_empty_text(item.get("lastModifiedDateTime"));
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id,
                kind: EvidenceKind::Document,
                title,
                content: &content,
                url,
                updated,
            },
            observed,
        )
    }
}

pub struct GoogleWorkspaceAdapter;

impl EnterpriseAdapter for GoogleWorkspaceAdapter {
    fn connector_id(&self) -> &'static str {
        "gworkspace"
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        _now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        let folder = &binding.scope;
        let _ = resource_id(folder)?;
        let mut params = vec![
            (
                "q".to_owned(),
                format!("'{folder}' in parents and trashed = false"),
            ),
            ("pageSize".to_owned(), size.to_string()),
            (
                "fields".to_owned(),
                "nextPageToken,incompleteSearch,files(id,name,mimeType,modifiedTime,webViewLink,description,parents)".to_owned(),
            ),
        ];
        if let Some(page_token) = cursor.filter(|c| !c.is_empty()) {
            params.push(("pageToken".to_owned(), page_token.to_owned()));
        }
        Ok(get_request(base_url, "/drive/v3/files", &params, headers))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        if data.get("incompleteSearch").is_some_and(truthy) {
            return Err(ConnectorInputError::Value(
                "Drive did not complete scoped search".to_owned(),
            ));
        }
        let files = object_list(required_field(data, "files")?)?
            .into_iter()
            .cloned()
            .collect();
        let cursor = non_empty_text(data.get("nextPageToken")).map(str::to_owned);
        Ok((files, cursor))
    }

    fn normalize(
        &self,
        _base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let Some(Value::Array(parents)) = item.get("parents") else {
            return Err(ConnectorInputError::Value(
                "Drive returned file outside authorized folder".to_owned(),
            ));
        };
        if !parents.iter().all(Value::is_string)
            || !parents
                .iter()
                .any(|parent| parent.as_str() == Some(binding.scope.as_str()))
        {
            return Err(ConnectorInputError::Value(
                "Drive returned file outside authorized folder".to_owned(),
            ));
        }
        let record_id = text(Some(required_field(item, "id")?));
        let name = text(item.get("name"));
        let description = text(item.get("description"));
        let mime_type = text(item.get("mimeType"));
        let content = [name, description, mime_type]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let url = text(item.get("webViewLink"));
        let updated = non_empty_text(item.get("modifiedTime"));
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id,
                kind: EvidenceKind::Metadata,
                title: name,
                content: &content,
                url,
                updated,
            },
            observed,
        )
    }
}

pub struct DatadogAdapter;

impl EnterpriseAdapter for DatadogAdapter {
    fn connector_id(&self) -> &'static str {
        "datadog"
    }

    fn auth_headers(
        &self,
        secrets: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ConnectorInputError> {
        let api_key = secrets
            .get("api_key")
            .ok_or_else(|| ConnectorInputError::Key("api_key".to_owned()))?;
        let app_key = secrets
            .get("app_key")
            .ok_or_else(|| ConnectorInputError::Key("app_key".to_owned()))?;
        if api_key.is_empty()
            || app_key.is_empty()
            || api_key.contains(['\r', '\n'])
            || app_key.contains(['\r', '\n'])
        {
            return Err(ConnectorInputError::Value(
                "invalid Datadog credentials".to_owned(),
            ));
        }
        let mut headers = BTreeMap::new();
        headers.insert("DD-API-KEY".to_owned(), api_key.clone());
        headers.insert("DD-APPLICATION-KEY".to_owned(), app_key.clone());
        Ok(headers)
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        _cursor: Option<&str>,
        _size: usize,
        headers: &BTreeMap<String, String>,
        now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError> {
        let parts: Vec<&str> = binding.scope.split('|').collect();
        if parts.len() != 2 || !is_datadog_metric(parts[0]) || !is_datadog_tag(parts[1]) {
            return Err(ConnectorInputError::Value(
                "Datadog scope must be metric|tag:value".to_owned(),
            ));
        }
        let end = now.timestamp_millis();
        let start = end - 3_600_000;
        let query = format!("avg:{}{{{}}}", parts[0], parts[1]);
        let mut body = Map::new();
        body.insert(
            "data".to_owned(),
            json!({
                "type": "timeseries_request",
                "attributes": {
                    "from": start,
                    "to": end,
                    "interval": 60_000,
                    "queries": [{
                        "data_source": "metrics",
                        "name": "a",
                        "query": query,
                    }],
                    "formulas": [{ "formula": "a" }],
                }
            }),
        );
        Ok(HttpRequest::new(
            "POST",
            format!("{base_url}/api/v2/query/timeseries"),
            headers.clone(),
            Some(body),
        ))
    }

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError> {
        let data = as_object(require_payload(payload)?)?;
        if data.get("errors").is_some_and(truthy) {
            return Err(ConnectorInputError::Value(
                "Datadog returned query errors".to_owned(),
            ));
        }
        let attributes = as_object(required_field(
            as_object(required_field(data, "data")?)?,
            "attributes",
        )?)?;
        let series = object_list(required_field(attributes, "series")?)?;
        let Some(Value::Array(times)) = attributes.get("times") else {
            return Err(ConnectorInputError::Value(
                "invalid or unbounded timeseries".to_owned(),
            ));
        };
        let Some(Value::Array(values)) = attributes.get("values") else {
            return Err(ConnectorInputError::Value(
                "invalid or unbounded timeseries".to_owned(),
            ));
        };
        if series.len() != values.len() || times.len() > 61 {
            return Err(ConnectorInputError::Value(
                "invalid or unbounded timeseries".to_owned(),
            ));
        }
        let mut records = Vec::with_capacity(series.len());
        for (index, item) in series.into_iter().enumerate() {
            let Some(Value::Array(points)) = values.get(index) else {
                return Err(ConnectorInputError::Value(
                    "timeseries values do not align with timestamps".to_owned(),
                ));
            };
            if points.len() != times.len() {
                return Err(ConnectorInputError::Value(
                    "timeseries values do not align with timestamps".to_owned(),
                ));
            }
            for point in points {
                match point {
                    Value::Null => {}
                    Value::Number(num) if num.as_f64().is_some_and(f64::is_finite) => {}
                    _ => {
                        return Err(ConnectorInputError::Value(
                            "invalid numerical timeseries".to_owned(),
                        ));
                    }
                }
            }
            let mut record = Map::new();
            record.insert("id".to_owned(), Value::String(index.to_string()));
            record.insert("times".to_owned(), Value::Array(times.clone()));
            record.insert("values".to_owned(), Value::Array(points.clone()));
            record.insert("series".to_owned(), Value::Object(item.clone()));
            records.push(record);
        }
        Ok((records, None))
    }

    fn normalize(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        let title = binding.scope.split('|').next().unwrap_or(&binding.scope);
        let record_id = format!("{title}:{}", text(item.get("id")));
        let content = python_json_dumps(&Value::Object(item.clone()), true, true)
            .map_err(|err| ConnectorInputError::Value(err.message))?;
        let url = format!("{base_url}/api/v2/query/timeseries");
        build_evidence(
            self.connector_id(),
            binding,
            EvidenceInput {
                record_id: &record_id,
                kind: EvidenceKind::Metric,
                title,
                content: &content,
                url: &url,
                updated: None,
            },
            observed,
        )
    }
}
