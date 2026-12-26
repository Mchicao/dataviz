use crate::{digest, errors::*};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType, TimestampUnit};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub fn canonical_json<T: Serialize>(input: &T) -> ServiceResult<Vec<u8>> {
    fn encode(v: &Value, out: &mut Vec<u8>) -> ServiceResult<()> {
        match v {
            Value::Object(map) => {
                out.push(b'{');
                let mut keys = map.keys().collect::<Vec<_>>();
                keys.sort_unstable();
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(b',')
                    }
                    serde_json::to_writer(&mut *out, k).map_err(|_| invalid())?;
                    out.push(b':');
                    encode(&map[k], out)?
                }
                out.push(b'}')
            }
            Value::Array(a) => {
                out.push(b'[');
                for (i, item) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b',')
                    }
                    encode(item, out)?
                }
                out.push(b']')
            }
            Value::Number(n) if n.to_string().contains(['.', 'e', 'E']) => out.extend(
                dataviz_pycompat::float_repr(
                    n.as_f64().filter(|x| x.is_finite()).ok_or_else(invalid)?,
                )
                .bytes(),
            ),
            _ => serde_json::to_writer(out, v).map_err(|_| invalid())?,
        }
        Ok(())
    }
    let mut bytes = Vec::new();
    encode(
        &serde_json::to_value(input).map_err(|_| invalid())?,
        &mut bytes,
    )?;
    Ok(bytes)
}
pub(crate) fn prefix(tenant: &str) -> ServiceResult<String> {
    if !(1..=128).contains(&tenant.len())
        || !tenant
            .bytes()
            .all(|x| x.is_ascii_alphanumeric() || b"_-".contains(&x))
    {
        return Err(ServiceError::bad_request("Invalid dataset tenant"));
    }
    Ok(format!("tenants/{tenant}/datasets"))
}
pub(crate) fn hash_valid(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    name: String,
    physical_type: PhysicalType,
    nullable: bool,
    precision: Option<u8>,
    scale: Option<u8>,
    time_unit: Option<TimestampUnit>,
    timezone: Option<String>,
}
fn schema<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PhysicalField>, D::Error> {
    Ok(Vec::<Field>::deserialize(d)?
        .into_iter()
        .map(|f| PhysicalField {
            name: f.name,
            physical_type: f.physical_type,
            nullable: f.nullable,
            precision: f.precision,
            scale: f.scale,
            time_unit: f.time_unit,
            timezone: f.timezone,
        })
        .collect())
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DatasetFileReference {
    pub reference: String,
    pub sha256: String,
    pub bytes: u64,
    pub rows: usize,
}
fn one() -> u8 {
    1
}
fn parquet_format() -> String {
    "parquet".into()
}
fn codec() -> String {
    "zstd".into()
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DatasetManifest {
    pub tenant_id: String,
    pub datasource: String,
    #[serde(deserialize_with = "schema")]
    pub schema: Vec<PhysicalField>,
    pub logical_content_sha256: String,
    pub files: Vec<DatasetFileReference>,
    pub total_rows: usize,
    pub provenance_references: Vec<String>,
    #[serde(default = "one")]
    pub format_version: u8,
    #[serde(default = "one")]
    pub encoding_version: u8,
    #[serde(default = "one")]
    pub canonicalization_version: u8,
    #[serde(default = "parquet_format")]
    pub format: String,
    #[serde(default = "codec")]
    pub codec: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct PreparedSnapshot {
    pub manifest: DatasetManifest,
    pub manifest_sha256: String,
    pub manifest_key: String,
    pub dataset_name: String,
}
pub fn manifest_from_dict(value: Value) -> ServiceResult<DatasetManifest> {
    let m: DatasetManifest = serde_json::from_value(value).map_err(|_| invalid())?;
    m.validate()?;
    Ok(m)
}
pub(crate) fn validate_schema(fields: &[PhysicalField]) -> ServiceResult<()> {
    let mut seen = HashSet::new();
    if fields.is_empty() {
        return Err(invalid());
    }
    for f in fields {
        if f.name.is_empty() || !seen.insert(&f.name) || f.name.contains('\0') {
            return Err(invalid());
        }
        if f.physical_type == PhysicalType::Decimal {
            if !matches!((f.precision,f.scale),(Some(p),Some(s)) if (1..=38).contains(&p)&&s<=p) {
                return Err(invalid());
            }
        } else if f.precision.is_some() || f.scale.is_some() {
            return Err(invalid());
        }
        if f.physical_type == PhysicalType::Timestamp {
            if f.time_unit.is_none() || !matches!(f.timezone.as_deref(), None | Some("UTC")) {
                return Err(invalid());
            }
        } else if f.time_unit.is_some() || f.timezone.is_some() {
            return Err(invalid());
        }
    }
    Ok(())
}
impl DatasetManifest {
    pub fn validate(&self) -> ServiceResult<u64> {
        let p = prefix(&self.tenant_id)?;
        if self.datasource.is_empty()
            || self.files.is_empty()
            || !hash_valid(&self.logical_content_sha256)
            || self.provenance_references.iter().any(String::is_empty)
            || [
                self.format_version,
                self.encoding_version,
                self.canonicalization_version,
            ] != [1; 3]
            || self.format != "parquet"
            || !matches!(self.codec.as_str(), "zstd" | "snappy" | "uncompressed")
        {
            return Err(invalid());
        }
        validate_schema(&self.schema)?;
        let mut size = 0u64;
        let mut rows = 0usize;
        for f in &self.files {
            if !hash_valid(&f.sha256)
                || f.bytes == 0
                || f.reference
                    != format!("{p}/blobs/sha256/{}/{}.parquet", &f.sha256[..2], f.sha256)
            {
                return Err(material("Invalid snapshot object reference"));
            }
            size = size.checked_add(f.bytes).ok_or_else(invalid)?;
            rows = rows.checked_add(f.rows).ok_or_else(invalid)?;
        }
        if rows != self.total_rows {
            return Err(material("Dataset manifest row count mismatch"));
        }
        Ok(size)
    }
    pub fn sha256(&self) -> ServiceResult<String> {
        self.validate()?;
        Ok(digest(&canonical_json(self)?))
    }
    pub fn verify(&self, tenant: &str, expected: &str, max: u64) -> ServiceResult<u64> {
        if self.tenant_id != tenant {
            return Err(material("Snapshot tenant mismatch"));
        }
        let bytes = self.validate()?;
        if digest(&canonical_json(self)?) != expected {
            return Err(material("Snapshot manifest digest mismatch"));
        }
        if bytes > max {
            return Err(input("Snapshot exceeds byte budget"));
        }
        Ok(bytes)
    }
}
