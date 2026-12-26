use std::collections::BTreeMap;
use std::sync::Arc;

use crate::adapters::{
    DatadogAdapter, DynatraceAdapter, GoogleWorkspaceAdapter, JiraAdapter, Microsoft365Adapter,
    NotionAdapter, TrelloAdapter, UnimplementedAdapter,
};
use crate::contracts::EnterpriseBinding;
use crate::sdk::{
    ConnectorInputError, ConnectorRuntime, EnterpriseAdapter, EnterpriseConnector, SecretResolver,
};

pub const SUPPORTED_ADAPTER_IDS: &[&str] = &[
    "jira",
    "dynatrace",
    "notion",
    "trello",
    "m365",
    "gworkspace",
    "datadog",
];

pub fn adapter_for(source_id: &str) -> Option<Arc<dyn EnterpriseAdapter>> {
    match source_id {
        "jira" => Some(Arc::new(JiraAdapter)),
        "dynatrace" => Some(Arc::new(DynatraceAdapter)),
        "notion" => Some(Arc::new(NotionAdapter)),
        "trello" => Some(Arc::new(TrelloAdapter)),
        "m365" => Some(Arc::new(Microsoft365Adapter)),
        "gworkspace" => Some(Arc::new(GoogleWorkspaceAdapter)),
        "datadog" => Some(Arc::new(DatadogAdapter)),
        _ => None,
    }
}

pub struct BuildConnectorParams {
    pub binding: EnterpriseBinding,
    pub base_url: String,
    pub allowed_hosts: Vec<String>,
    pub secret_resolver: SecretResolver,
    pub runtime: ConnectorRuntime,
    pub binding_generation: Option<i64>,
}

pub fn build_connector(
    params: BuildConnectorParams,
) -> Result<EnterpriseConnector, ConnectorInputError> {
    let adapter =
        adapter_for(&params.binding.source_id).unwrap_or_else(|| Arc::new(UnimplementedAdapter));
    let mut connector = EnterpriseConnector::with_runtime(
        params.binding,
        &params.base_url,
        &params.allowed_hosts,
        adapter,
        params.secret_resolver,
        params.runtime,
    )?;
    connector.set_binding_generation(params.binding_generation);
    Ok(connector)
}

pub fn build_connector_from_token(
    binding: EnterpriseBinding,
    base_url: String,
    allowed_hosts: Vec<String>,
    token: String,
    runtime: ConnectorRuntime,
    binding_generation: Option<i64>,
) -> Result<EnterpriseConnector, ConnectorInputError> {
    let secret_resolver: SecretResolver = Arc::new(move |_| {
        let mut secrets = BTreeMap::new();
        secrets.insert("token".to_owned(), token.clone());
        Ok(secrets)
    });
    build_connector(BuildConnectorParams {
        binding,
        base_url,
        allowed_hosts,
        secret_resolver,
        runtime,
        binding_generation,
    })
}
