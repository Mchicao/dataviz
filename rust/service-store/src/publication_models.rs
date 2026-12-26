use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical::{canonical_sha256, is_sha256};
use crate::errors::publication_conflict;
use crate::snapshots::DatasetManifest;

pub const PUBLICATION_REVIEW_VERSION: i64 = 2;
pub const PUBLICATION_DATA_EVIDENCE_VERSION: i64 = 1;

const MANAGED: &str = "managed";
const SOURCE_COMPARED_FIELDS: [&str; 5] = [
    "dataset_name",
    "manifest_sha256",
    "logical_content_sha256",
    "total_rows",
    "schema_sha256",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublicationKind {
    Publish,
    Rollback,
}

impl PublicationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Publish => "publish",
            Self::Rollback => "rollback",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Publish, Self::Rollback]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicationSnapshot {
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub target_version: i64,
    pub checksum: String,
    pub diff_payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationCandidate {
    pub id: String,
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub target_version: i64,
    pub expected_published_version: Option<i64>,
    pub kind: PublicationKind,
    pub target_checksum: String,
    pub diff_sha256: String,
    pub requested_by: String,
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub id: String,
    pub candidate_id: String,
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub target_version: i64,
    pub kind: PublicationKind,
    pub target_checksum: String,
    pub diff_sha256: String,
    pub approved_by: String,
    pub approved_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationRecord {
    pub id: String,
    pub candidate_id: String,
    pub approval_id: String,
    pub tenant_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub previous_version: Option<i64>,
    pub target_version: i64,
    pub kind: PublicationKind,
    pub target_checksum: String,
    pub diff_sha256: String,
    pub approved_by: String,
    pub approved_at: DateTime<Utc>,
    pub published_by: String,
    pub published_at: DateTime<Utc>,
}

pub(crate) struct BoundSource {
    pub datasource: String,
    pub manifest_sha256: String,
    pub dataset_name: String,
    pub manifest: Option<Value>,
    pub logical_content_sha256: Option<String>,
    pub total_rows: Option<i64>,
}

pub struct PublicationSide {
    pub version: i64,
    pub ir: Value,
    pub data: Value,
}

fn identifier(value: &str) -> ServiceResult<String> {
    let trimmed = strip(value);
    if trimmed.is_empty() {
        return Err(ServiceError::bad_request("identifier must not be empty"));
    }
    Ok(trimmed.to_owned())
}

fn digest(value: &str, field_name: &str) -> ServiceResult<String> {
    let normalized = strip(value).to_lowercase();
    if !is_sha256(&normalized) {
        return Err(ServiceError::bad_request(format!(
            "{field_name} must be a lowercase SHA-256 hex digest"
        )));
    }
    Ok(normalized)
}

fn positive_version(value: i64) -> ServiceResult<i64> {
    if value < 1 {
        return Err(ServiceError::bad_request(
            "publication versions must be greater than or equal to 1",
        ));
    }
    Ok(value)
}

impl PublicationCandidate {
    pub fn validated(self) -> ServiceResult<Self> {
        Ok(Self {
            id: identifier(&self.id)?,
            tenant_id: identifier(&self.tenant_id)?,
            organization_id: identifier(&self.organization_id)?,
            project_id: identifier(&self.project_id)?,
            target_version: positive_version(self.target_version)?,
            expected_published_version: self
                .expected_published_version
                .map(positive_version)
                .transpose()?,
            kind: self.kind,
            target_checksum: digest(&self.target_checksum, "target_checksum")?,
            diff_sha256: digest(&self.diff_sha256, "diff_sha256")?,
            requested_by: identifier(&self.requested_by)?,
            requested_at: self.requested_at,
        })
    }

    pub(crate) fn same_identity(&self, other: &Self) -> bool {
        self.tenant_id == other.tenant_id
            && self.organization_id == other.organization_id
            && self.project_id == other.project_id
            && self.target_version == other.target_version
            && self.expected_published_version == other.expected_published_version
            && self.kind == other.kind
            && self.target_checksum == other.target_checksum
            && self.diff_sha256 == other.diff_sha256
            && self.requested_by == other.requested_by
    }
}

impl PublicationSnapshot {
    pub(crate) fn validated(self) -> ServiceResult<Self> {
        Ok(Self {
            tenant_id: identifier(&self.tenant_id)?,
            organization_id: identifier(&self.organization_id)?,
            project_id: identifier(&self.project_id)?,
            target_version: positive_version(self.target_version)?,
            checksum: digest(&self.checksum, "checksum")?,
            diff_payload: self.diff_payload,
        })
    }
}

pub fn publication_diff_sha256(diff_payload: &Value) -> ServiceResult<String> {
    canonical_sha256(diff_payload)
        .map_err(|_| ServiceError::bad_request("publication diff must be finite JSON data"))
}

fn managed_source(tenant_id: &str, source: &BoundSource) -> Option<Value> {
    let manifest = DatasetManifest::from_value(source.manifest.as_ref()?).ok()?;
    let consistent = manifest.tenant_id == tenant_id
        && manifest.datasource == source.datasource
        && manifest.sha256().ok()? == source.manifest_sha256
        && source.logical_content_sha256.as_ref() == Some(&manifest.logical_content_sha256)
        && source.total_rows == Some(manifest.total_rows)
        && !source.dataset_name.is_empty();
    if !consistent {
        return None;
    }
    let schema = serde_json::to_value(&manifest.schema).ok()?;
    Some(json!({
        "datasource": source.datasource,
        "dataset_name": source.dataset_name,
        "manifest_sha256": source.manifest_sha256,
        "logical_content_sha256": manifest.logical_content_sha256,
        "total_rows": manifest.total_rows,
        "schema_sha256": canonical_sha256(&schema).ok()?,
    }))
}

pub(crate) fn publication_data_evidence(
    tenant_id: &str,
    dataset_binding_sha256: Option<&str>,
    has_legacy_data: bool,
    mut sources: Vec<BoundSource>,
) -> ServiceResult<Value> {
    let Some(binding) = dataset_binding_sha256 else {
        if !sources.is_empty() {
            return Err(publication_conflict(
                "Version data bindings exist without a binding digest.",
            ));
        }
        return Ok(json!({
            "evidence_version": PUBLICATION_DATA_EVIDENCE_VERSION,
            "status": if has_legacy_data { "legacy_unbound" } else { "absent" },
            "immutable": false,
            "dataset_binding_sha256": null,
            "sources": [],
        }));
    };
    sources.sort_by(|left, right| left.datasource.cmp(&right.datasource));
    let identity: Vec<Value> = sources
        .iter()
        .map(|source| {
            json!([
                source.datasource,
                source.manifest_sha256,
                source.dataset_name
            ])
        })
        .collect();
    if canonical_sha256(&Value::Array(identity))? != binding {
        return Err(publication_conflict(
            "Version dataset binding digest mismatch.",
        ));
    }
    let unique: BTreeSet<&str> = sources
        .iter()
        .map(|source| source.datasource.as_str())
        .collect();
    let evidence: Option<Vec<Value>> = sources
        .iter()
        .map(|source| managed_source(tenant_id, source))
        .collect();
    let evidence = evidence
        .filter(|_| unique.len() == sources.len())
        .ok_or_else(|| {
            publication_conflict("Version dataset binding evidence is invalid or inconsistent.")
        })?;
    Ok(json!({
        "evidence_version": PUBLICATION_DATA_EVIDENCE_VERSION,
        "status": MANAGED,
        "immutable": true,
        "dataset_binding_sha256": binding,
        "sources": evidence,
    }))
}

fn sources_by_name(data: &Value) -> BTreeMap<&str, &Value> {
    data["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|source| (source["datasource"].as_str().unwrap_or_default(), source))
        .collect()
}

fn publication_data_changes(base: Option<&Value>, target: &Value) -> Value {
    let unmanaged = |data: &Value| data["status"].as_str() != Some(MANAGED);
    if unmanaged(target) || base.is_some_and(unmanaged) {
        return json!({"comparison": "unverifiable", "sources": []});
    }
    let before = base.map(sources_by_name).unwrap_or_default();
    let after = sources_by_name(target);
    let names: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
    let changes: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let (change, changed_fields) = match (before.get(name), after.get(name)) {
                (None, _) => ("added", Vec::new()),
                (_, None) => ("removed", Vec::new()),
                (Some(before), Some(after)) => {
                    let changed: Vec<&str> = SOURCE_COMPARED_FIELDS
                        .into_iter()
                        .filter(|field| before[*field] != after[*field])
                        .collect();
                    let change = if changed.is_empty() {
                        "unchanged"
                    } else {
                        "modified"
                    };
                    (change, changed)
                }
            };
            json!({"datasource": name, "change": change, "changed_fields": changed_fields})
        })
        .collect();
    json!({
        "comparison": if base.is_none() { "initial" } else { "verified" },
        "sources": changes,
    })
}

impl PublicationSide {
    fn into_value(self) -> Value {
        json!({"version": self.version, "ir": self.ir, "data": self.data})
    }
}

pub fn publication_version_diff_payload(
    base: Option<PublicationSide>,
    target: PublicationSide,
) -> Value {
    let data_changes = publication_data_changes(base.as_ref().map(|base| &base.data), &target.data);
    json!({
        "review_version": PUBLICATION_REVIEW_VERSION,
        "base": base.map(PublicationSide::into_value),
        "target": target.into_value(),
        "data_changes": data_changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshots::DatasetPhysicalField;

    fn managed() -> Value {
        let field = DatasetPhysicalField {
            name: "x".to_owned(),
            physical_type: "int64".to_owned(),
            nullable: true,
            precision: None,
            scale: None,
            time_unit: None,
            timezone: None,
        };
        let schema = canonical_sha256(&serde_json::to_value(vec![field]).unwrap()).unwrap();
        assert_eq!(
            schema,
            "9338dcf2fe9a8b21234f59a91e153b588477ee504d81a58527bed7e078109053"
        );
        json!({
            "evidence_version": 1,
            "status": "managed",
            "immutable": true,
            "dataset_binding_sha256": "3".repeat(64),
            "sources": [{
                "datasource": "Sales",
                "dataset_name": "sales",
                "manifest_sha256": "1".repeat(64),
                "logical_content_sha256": "2".repeat(64),
                "total_rows": 3,
                "schema_sha256": schema,
            }],
        })
    }

    fn side(version: i64, data: Value) -> PublicationSide {
        PublicationSide {
            version,
            ir: json!({"semantic": {"a": 1}, "presentation": {}, "interaction": {}}),
            data,
        }
    }

    #[test]
    fn diff_digests_match_the_python_authority() {
        let unbound = publication_data_evidence("tenant-a", None, true, Vec::new()).unwrap();
        assert_eq!(unbound["status"], "legacy_unbound");
        let cases = [
            (
                None,
                json!({"comparison": "initial", "sources": [
                    {"datasource": "Sales", "change": "added", "changed_fields": []}
                ]}),
                "fccf824c5017f97de99585d3caef217ef7a48039e00bdaf36d5ade3bb8c716ff",
            ),
            (
                Some(side(1, managed())),
                json!({"comparison": "verified", "sources": [
                    {"datasource": "Sales", "change": "unchanged", "changed_fields": []}
                ]}),
                "f77b64fcdd9b5c6db9d37497a4f72377c03d005082d34d5ab8f7f8f1190d2d13",
            ),
            (
                Some(side(1, unbound)),
                json!({"comparison": "unverifiable", "sources": []}),
                "95212fe489ea9543b1c44dfca65d3997459c200339b77ca3cb62bbc2f8e3a286",
            ),
        ];
        for (base, changes, expected) in cases {
            let diff = publication_version_diff_payload(base, side(2, managed()));
            assert_eq!(diff["data_changes"], changes);
            assert_eq!(publication_diff_sha256(&diff).unwrap(), expected);
        }
    }

    #[test]
    fn removed_and_modified_sources_are_reported() {
        let mut changed = managed();
        changed["sources"][0]["total_rows"] = json!(4);
        changed["sources"][0]["manifest_sha256"] = json!("9".repeat(64));
        let modified = publication_data_changes(Some(&managed()), &changed);
        assert_eq!(
            modified["sources"][0],
            json!({
                "datasource": "Sales",
                "change": "modified",
                "changed_fields": ["manifest_sha256", "total_rows"],
            })
        );
        let mut empty = managed();
        empty["sources"] = json!([]);
        let removed = publication_data_changes(Some(&managed()), &empty);
        assert_eq!(removed["sources"][0]["change"], "removed");
    }

    #[test]
    fn unverifiable_bindings_are_rejected() {
        let source = || BoundSource {
            datasource: "Sales".to_owned(),
            manifest_sha256: "1".repeat(64),
            dataset_name: "sales".to_owned(),
            manifest: None,
            logical_content_sha256: None,
            total_rows: None,
        };
        let reject = |binding: Option<&str>| {
            publication_data_evidence("tenant-a", binding, false, vec![source()])
                .unwrap_err()
                .message
        };
        assert_eq!(
            reject(None),
            "Version data bindings exist without a binding digest."
        );
        assert_eq!(
            reject(Some("0")),
            "Version dataset binding digest mismatch."
        );
        let identity = canonical_sha256(&json!([["Sales", "1".repeat(64), "sales"]])).unwrap();
        assert_eq!(
            reject(Some(&identity)),
            "Version dataset binding evidence is invalid or inconsistent."
        );
    }

    #[test]
    fn candidates_are_normalized_and_bounded() {
        let candidate = PublicationCandidate {
            id: " candidate ".to_owned(),
            tenant_id: "tenant-a".to_owned(),
            organization_id: "tenant-a".to_owned(),
            project_id: "project-a".to_owned(),
            target_version: 2,
            expected_published_version: None,
            kind: PublicationKind::Publish,
            target_checksum: "A".repeat(64),
            diff_sha256: "b".repeat(64),
            requested_by: "ana".to_owned(),
            requested_at: Utc::now(),
        };
        let valid = candidate.clone().validated().unwrap();
        assert_eq!(valid.id, "candidate");
        assert_eq!(valid.target_checksum, "a".repeat(64));
        let blank = PublicationCandidate {
            requested_by: "  ".to_owned(),
            ..candidate.clone()
        };
        assert_eq!(
            blank.validated().unwrap_err().message,
            "identifier must not be empty"
        );
        let zero = PublicationCandidate {
            target_version: 0,
            ..candidate
        };
        assert!(zero.validated().is_err());
    }
}
