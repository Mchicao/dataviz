mod generator;
mod knowledge;
mod profiles;
mod store;

use chrono::{Duration, Utc};
use dataviz_service_authoring as mcp;
use dataviz_service_core::{MemoryObjects, Principal, Scope, ServiceError, ServiceResult};
use dataviz_service_insight as insight;
use dataviz_service_query as query;
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use store::Store;
use tokio::sync::Mutex;

const HEALTHCARE: &str = "synthetic-healthcare";

pub(super) struct Options {
    pub healthcare: bool,
    seed: u32,
    days: u32,
    clinic: Option<String>,
    audit: Option<PathBuf>,
    profiles: profiles::Profiles,
}

impl Options {
    pub fn parse(args: impl Iterator<Item = OsString>) -> Option<Self> {
        let mut args = args.peekable();
        let healthcare = match args.next()?.to_str()? {
            "healthcare" => true,
            "intelligence" => false,
            _ => return None,
        };
        if let Some(arg) = args.peek()
            && Path::new(arg).is_absolute()
        {
            if !Path::new(arg).is_file() {
                return None;
            }
            args.next();
        }
        let mut options = Self {
            healthcare,
            seed: 42,
            days: 90,
            clinic: None,
            audit: None,
            profiles: profiles::Profiles::default(),
        };
        while let Some(flag) = args.next() {
            let flag = flag.to_str()?;
            let (key, value) = match flag.split_once('=') {
                Some((k, v)) => (k, OsString::from(v)),
                None => (flag, args.next()?),
            };
            match key {
                "--audit-log" => options.audit = Some(value.into()),
                "--seed" if healthcare => options.seed = value.to_str()?.parse().ok()?,
                "--days" if healthcare => options.days = value.to_str()?.parse().ok()?,
                "--clinic" if healthcare => options.clinic = Some(value.into_string().ok()?),
                "--rows" if healthcare => options.profiles.rows = value.to_str()?.parse().ok()?,
                "--source-profile" if healthcare => options.profiles.source = Some(value.into()),
                "--metadata-profile" if healthcare => {
                    options.profiles.metadata = Some(value.into())
                }
                "--relationships-profile" if healthcare => {
                    options.profiles.relationships = Some(value.into())
                }
                "--supply-chain-profile" if healthcare => {
                    options.profiles.supply = Some(value.into())
                }
                "--camadas-profile" if healthcare => options.profiles.camadas = Some(value.into()),
                _ => return None,
            }
        }
        if !healthcare && options.audit.is_none()
            || (options.profiles.source.is_none()
                && (options.profiles.metadata.is_some()
                    || options.profiles.relationships.is_some()))
            || (!options.profiles.enabled()
                && (!(1..=366).contains(&options.days)
                    || options
                        .clinic
                        .as_deref()
                        .is_some_and(|c| !generator::CLINICS.contains(&c))))
        {
            return None;
        }
        Some(options)
    }
}

fn spaced_json(value: &Value) -> String {
    if let Some(values) = value.as_array() {
        return format!(
            "[{}]",
            values
                .iter()
                .map(spaced_json)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !value.is_object() {
        return value.to_string();
    }
    let pairs = value
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| format!("{}: {}", json!(k), spaced_json(v)))
        .collect::<Vec<_>>();
    format!("{{{}}}", pairs.join(", "))
}

struct Fixture {
    head: Value,
    datasets: std::collections::BTreeMap<String, query::Dataset>,
    fingerprint: Option<Value>,
    documents: Vec<Value>,
}

fn healthcare(options: &Options) -> ServiceResult<Fixture> {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../fixtures/healthcare.json"))
            .map_err(ServiceError::internal)?;
    let (semantic, mut datasets, documents) = if options.profiles.enabled() {
        options
            .profiles
            .generate(options.seed)
            .ok_or_else(|| ServiceError::bad_request("Invalid synthetic profile"))?
    } else {
        fixture["provenance"]["seed"] = json!(options.seed);
        fixture["provenance"]["days"] = json!(options.days);
        let provenance = spaced_json(&fixture["provenance"]);
        let definitions = spaced_json(&fixture["definitions"]);
        let mut semantic = fixture["semantic"].take();
        semantic["description"] = json!(format!(
            r#"{{"kind": "synthetic", "provenance": {provenance}}}"#
        ));
        let context = format!(
            "Entirely fictional outpatient network. No real institution, patient, professional, tariff or clinical recommendation. Invented CLINIC-C booking lead times and cancellation probabilities increase over time. Association is generated, not causal proof. Investigate comparisons by clinic, specialty and service_date; do not infer causes or monetary losses from cancellations. {provenance}"
        );
        (
            semantic,
            Map::from_iter([(
                "capacity_slots".into(),
                Value::Array(generator::slots(options.seed, options.days)),
            )]),
            vec![
                json!({"id":"definitions","title":"Synthetic metric definitions and denominators","text":definitions}),
                json!({"id":"context","title":"Synthetic invented operating context; no causal proof","text":context}),
            ],
        )
    };
    let checksum = insight::publication_version_checksum(
        &semantic,
        &fixture["presentation"],
        &fixture["interaction"],
    )?;
    let mut content = json!({"kind":"dataviz-synthetic-demo-content","schema_version":"1.0.0","semantic_model":semantic,"datasets":{}});
    let mut matched = options.clinic.is_none();
    for entity in semantic["entities"].as_array().unwrap() {
        let name = entity["name"].as_str().unwrap();
        let columns: Vec<_> = entity["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_owned())
            .collect();
        let rows = datasets
            .shift_remove(name)
            .ok_or_else(|| ServiceError::bad_request("Missing fixture dataset"))?;
        if let Some(clinic) = &options.clinic {
            matched |= columns.iter().enumerate().any(|(i, col)| {
                matches!(col.as_str(), "site" | "clinic" | "care_center")
                    && rows
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row[i] == clinic.as_str())
            });
        }
        content["datasets"][name] = json!({"columns":columns});
        content["datasets"][name]["rows"] = rows;
    }
    if !matched {
        return Err(ServiceError::access_denied());
    }
    let fingerprint =
        json!({"schema_version":"1.0.0","sha256":insight::canonical_sha256(&content)?});
    let mut decoded = std::collections::BTreeMap::new();
    for (name, data) in content["datasets"].as_object_mut().unwrap() {
        let columns: Vec<String> =
            serde_json::from_value(data["columns"].clone()).map_err(ServiceError::internal)?;
        for row in data["rows"].as_array_mut().unwrap() {
            let values = std::mem::take(row.as_array_mut().unwrap());
            *row = Value::Object(columns.iter().cloned().zip(values).collect());
        }
        decoded.insert(name.clone(), query::decode_dataset(data, name)?);
        data["rows"] = Value::Null;
    }
    let head = json!({"id":format!("synthetic-{}",&checksum[..32]),"version_number":1,"checksum":checksum,"semantic":semantic,"presentation":fixture["presentation"],"interaction":fixture["interaction"]});
    Ok(Fixture {
        head,
        datasets: decoded,
        fingerprint: Some(fingerprint),
        documents,
    })
}

pub(super) struct Adapter {
    store: Arc<Store>,
    service: mcp::DataVizMcpAdapter,
    audit: Option<Mutex<File>>,
}

impl Adapter {
    pub async fn start(options: Options) -> ServiceResult<Self> {
        let (project, tenant, id, issuer, scopes) = if options.healthcare {
            (
                HEALTHCARE,
                "synthetic-demo",
                options.clinic.as_deref().unwrap_or("synthetic-network"),
                "https://synthetic.invalid",
                vec![Scope::Read, Scope::Write],
            )
        } else {
            (
                "project",
                "tenant",
                "reader",
                "https://issuer.invalid",
                vec![Scope::Read],
            )
        };
        let principal = Principal {
            id: id.into(),
            tenant_id: tenant.into(),
            issuer: issuer.into(),
            audiences: ["dataviz".to_owned()].into(),
            scopes: scopes.into_iter().collect(),
            roles: Default::default(),
            email: None,
            expires_at: Utc::now() + Duration::hours(1),
        };
        let Fixture {
            head,
            datasets,
            fingerprint,
            documents,
        } = if options.healthcare {
            healthcare(&options)?
        } else {
            let semantic: Value =
                serde_json::from_str(include_str!("../../../fixtures/intelligence.json"))
                    .map_err(ServiceError::internal)?;
            let data = query::decode_dataset(
                &json!({"columns":["owner","amount"],"rows":[{"owner":"reader","amount":12},{"owner":"other","amount":900},{"owner":"reader","amount":8}]}),
                "orders",
            )?;
            Fixture {
                head: json!({"id":"version","semantic":semantic}),
                datasets: [(data.name.clone(), data)].into(),
                fingerprint: None,
                documents: Vec::new(),
            }
        };
        let model =
            serde_json::from_value(head["semantic"].clone()).map_err(ServiceError::internal)?;
        let store = Arc::new(Store {
            principal,
            project,
            head,
            model,
            datasets,
            fingerprint,
            proposals: Mutex::default(),
        });
        let policy = options.healthcare.then(|| insight::QueryPolicy {
            allowed_datasources: store.datasets.keys().cloned().collect(),
            default_limit: Some(100),
            max_limit: Some(100),
            ..Default::default()
        });
        let repository =
            insight::ArtifactAnalysisRepository::new(Arc::new(MemoryObjects::default()));
        let analysis = insight::AnalysisService::new(
            store.clone(),
            store.clone(),
            policy,
            300,
            Some(Arc::new(repository)),
            None,
        )?;
        let mut services = mcp::Services::new(store.clone(), store.clone(), store.clone());
        dataviz_server::web::attach_analysis(&mut services, Arc::new(analysis));
        services.enterprise_knowledge =
            Some(knowledge::documents(store.clone(), &documents).await?);
        let audit = options
            .audit
            .map(|path| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                File::create_new(path).map(Mutex::new)
            })
            .transpose()
            .map_err(ServiceError::internal)?;
        Ok(Self {
            store,
            service: mcp::DataVizMcpAdapter::new(services),
            audit,
        })
    }

    async fn dispatch(&self, name: &str, mut args: Map<String, Value>) -> Result<Value, String> {
        let project = args
            .shift_remove("project_id")
            .ok_or("MCP_INVALID_ARGUMENT")?;
        let project = project.as_str().ok_or("MCP_INVALID_ARGUMENT")?;
        let mut value = self
            .service
            .call(&self.store.principal, project, name, Value::Object(args))
            .await
            .map_err(|e| {
                if e.code == "MCP_REQUEST_REJECTED"
                    && matches!(name, "analysis_query" | "analysis_propose_dashboard")
                {
                    return "MCP_INTERNAL_ERROR".to_owned();
                }
                if e.code.starts_with("MCP_")
                    && e.code.len() <= 80
                    && e.code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
                {
                    e.code
                } else {
                    "MCP_DEMO_UNAVAILABLE".to_owned()
                }
            })?;
        if name == "analysis_context"
            && let Some(fingerprint) = &self.store.fingerprint
        {
            value["demo_content_fingerprint"] = fingerprint.clone();
        }
        if serde_json::to_vec(&value)
            .map_err(|_| "MCP_DEMO_UNAVAILABLE")?
            .len()
            + 12
            > 16 * 1024 * 1024
        {
            return Err("MCP_DEMO_UNAVAILABLE".into());
        }
        Ok(value)
    }

    pub async fn invoke(&self, name: &str, args: Map<String, Value>) -> Result<Value, String> {
        let name = super::COMMON
            .iter()
            .chain(super::HEALTHCARE)
            .copied()
            .find(|&tool| {
                tool == name && (self.store.project == HEALTHCARE || super::COMMON.contains(&tool))
            })
            .ok_or("MCP_TOOL_NOT_ALLOWED")?;
        let result = if serde_json::to_vec(&json!({"name":name,"arguments":args}))
            .map_err(|_| "MCP_INVALID_ARGUMENT")?
            .len()
            > 1024 * 1024
        {
            Err("MCP_INVALID_ARGUMENT".into())
        } else {
            self.dispatch(name, args).await
        };
        if let Some(audit) = &self.audit {
            let mut record = json!({"timestamp_utc":Utc::now().to_rfc3339(),"tool":name});
            if self.store.project == HEALTHCARE {
                record["kind"] = json!("synthetic");
                record["outcome"] = json!(result.as_ref().err().map_or("ok", String::as_str));
            } else if let Err(code) = &result {
                record["error_code"] = json!(code);
            }
            writeln!(audit.lock().await, "{record}").map_err(|_| "MCP_DEMO_UNAVAILABLE")?;
        }
        result
    }
}

#[cfg(test)]
mod tests;
