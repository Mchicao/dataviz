pub mod adapters;
pub mod contracts;
pub mod factory;
pub mod json_fmt;
pub mod sdk;
pub mod transport;

pub use adapters::{
    DatadogAdapter, DynatraceAdapter, GoogleWorkspaceAdapter, JiraAdapter, Microsoft365Adapter,
    NotionAdapter, TrelloAdapter, UnimplementedAdapter, resource_id, rich_text,
};
pub use contracts::{
    ContractError, CredentialRef, EnterpriseBinding, EnterpriseEvidence, EnterpriseReadContext,
    EnterpriseReadResult, ErrorCategory, EvidenceKind, StoppedReason,
};
pub use factory::{
    BuildConnectorParams, SUPPORTED_ADAPTER_IDS, adapter_for, build_connector,
    build_connector_from_token,
};
pub use json_fmt::{JsonFormatError, python_json_dumps};
pub use sdk::{
    Clock, ConnectorInputError, ConnectorRuntime, EnterpriseAdapter, EnterpriseConnector,
    EnterpriseConnectorError, EvidenceInput, RecordPage, SecretResolver, Sleeper, SystemClock,
    TokioSleeper, as_object, bearer_auth_headers, build_evidence, cursor_repeated,
    cursor_repeated_bytes, form_urlencode, get_request, header_positions, http_outcome,
    object_list, percent_encode, required_field, retry_delay, text,
};
pub use transport::{
    DnsResolver, HttpRequest, HttpResponse, HttpTransport, MAX_RESPONSE_BYTES, ReqwestTransport,
    SystemDnsResolver, TransportError, build_pinned_client, check_ip_ssrf, is_globally_routable,
    validate_and_resolve_pinned, validate_https_origin,
};
