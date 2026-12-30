use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveTime, Timelike, Utc};
use serde_json::Value;

use crate::errors::invalid;
use crate::pyjson::{Layout, Node};
use crate::validate;
use dataviz_service_core::ServiceResult;

pub const SNAPSHOT_SCHEMA_VERSION: &str = "1.0.0";
pub const MAX_ROWS: usize = 10_000;
const SNAPSHOT_FIELDS: [&str; 18] = [
    "schema_version",
    "snapshot_id",
    "tenant_id",
    "project_id",
    "query_hash",
    "version_ref",
    "created_at",
    "expires_at",
    "source_refs",
    "policy_ref",
    "columns",
    "rows",
    "evidence",
    "freshness",
    "source_checked_at",
    "source_valid_until",
    "lineage_refs",
    "policy_decisions",
];
const EVIDENCE_FIELDS: [&str; 5] = [
    "evidence_id",
    "source_ref",
    "observed_at",
    "content_hash",
    "query_ref",
];

fn object(entries: Vec<(&str, Node)>) -> Node {
    Node::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn text_array(values: &[String]) -> Node {
    Node::Array(
        values
            .iter()
            .map(|value| Node::text(value.clone()))
            .collect(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(DateTime<FixedOffset>);

impl Timestamp {
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() < 17 {
            return None;
        }
        let digits = |range: std::ops::Range<usize>| -> Option<u32> {
            let part = text.get(range)?;
            part.parse()
                .ok()
                .filter(|_| part.bytes().all(|byte| byte.is_ascii_digit()))
        };
        if bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' {
            return None;
        }
        if !matches!(bytes[10], b'T' | b't' | b' ') {
            return None;
        }
        let (second, mut index) = if bytes.get(16) == Some(&b':') {
            (digits(17..19)?, 19)
        } else {
            (0, 16)
        };
        let mut nanos = 0_u32;
        if matches!(bytes.get(index), Some(b'.' | b',')) {
            index += 1;
            let start = index;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
            if index == start {
                return None;
            }
            let micros = text.get(start..index)?.chars().take(6).collect::<String>();
            nanos = micros
                .parse::<u32>()
                .ok()?
                .checked_mul(10_u32.pow(6 - micros.len() as u32))?
                * 1000;
        }
        let zone = FixedOffset::east_opt(offset_seconds(text.get(index..)?)?)?;
        let date = NaiveDate::from_ymd_opt(digits(0..4)? as i32, digits(5..7)?, digits(8..10)?)?;
        let time = NaiveTime::from_hms_opt(digits(11..13)?, digits(14..16)?, second)?
            + chrono::Duration::nanoseconds(i64::from(nanos));
        date.and_time(time)
            .and_local_timezone(zone)
            .single()
            .map(Self)
    }

    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        match value {
            Value::String(text) => {
                Self::parse(text).ok_or_else(|| invalid("timestamps requieren zona horaria"))
            }
            Value::Number(number) => {
                let token = number.to_string();
                let stamp = if token.contains(['.', 'e', 'E']) {
                    let seconds = token
                        .parse::<f64>()
                        .ok()
                        .filter(|seconds| seconds.is_finite())
                        .ok_or_else(|| invalid("Input should be a valid datetime"))?;
                    DateTime::<Utc>::from_timestamp(
                        seconds.floor() as i64,
                        ((seconds - seconds.floor()) * 1e9) as u32,
                    )
                } else {
                    token
                        .parse::<i64>()
                        .ok()
                        .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
                };
                stamp
                    .map(|stamp| Self(stamp.fixed_offset()))
                    .ok_or_else(|| invalid("Input should be a valid datetime"))
            }
            _ => Err(invalid("Input should be a valid datetime")),
        }
    }

    pub fn as_chrono(self) -> DateTime<FixedOffset> {
        self.0
    }

    pub fn to_text(self) -> String {
        let mut text = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.0.year(),
            self.0.month(),
            self.0.day(),
            self.0.hour(),
            self.0.minute(),
            self.0.second()
        );
        let micros = self.0.timestamp_subsec_micros();
        if micros != 0 {
            text.push_str(&format!(".{micros:06}"));
        }
        let offset = self.0.offset().local_minus_utc();
        if offset == 0 {
            text.push('Z');
        } else {
            let magnitude = offset.unsigned_abs();
            text.push_str(&format!(
                "{}{:02}:{:02}",
                if offset < 0 { '-' } else { '+' },
                magnitude / 3600,
                (magnitude % 3600) / 60
            ));
        }
        text
    }
}

fn offset_seconds(text: &str) -> Option<i32> {
    match text {
        "Z" | "z" => Some(0),
        _ => {
            let sign = match text.as_bytes().first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return None,
            };
            let rest = text.get(1..)?;
            let (hours, minutes) = match rest.len() {
                5 => rest.split_once(':')?,
                4 => rest.split_at_checked(2)?,
                _ => return None,
            };
            let pair = |part: &str| -> Option<i32> {
                let digits = part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit());
                part.parse().ok().filter(|_| digits)
            };
            let minutes = pair(minutes).filter(|minutes| *minutes < 60)?;
            Some(sign * (pair(hours)? * 3600 + minutes * 60))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Text(String),
}

impl Scalar {
    fn from_value(value: &Value) -> ServiceResult<Self> {
        Ok(match value {
            Value::Null => Self::Null,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::String(text) => Self::Text(text.clone()),
            Value::Number(number) => {
                let token = number.to_string();
                if token.contains(['.', 'e', 'E']) {
                    Self::Float(
                        token
                            .parse::<f64>()
                            .ok()
                            .filter(|float| float.is_finite())
                            .ok_or_else(|| invalid("Input should be a finite number"))?,
                    )
                } else {
                    Self::Int(if token == "-0" { "0".to_owned() } else { token })
                }
            }
            Value::Array(_) | Value::Object(_) => {
                return Err(invalid("Input should be a valid scalar"));
            }
        })
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(digits) => digits.parse::<f64>().ok(),
            Self::Float(value) => Some(*value),
            Self::Null | Self::Bool(_) | Self::Text(_) => None,
        }
    }

    fn node(&self) -> Node {
        match self {
            Self::Null => Node::Null,
            Self::Bool(flag) => Node::Bool(*flag),
            Self::Int(digits) => Node::Int(digits.clone()),
            Self::Float(value) => Node::Float(*value),
            Self::Text(text) => Node::text(text.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisEvidence {
    pub evidence_id: String,
    pub source_ref: String,
    pub observed_at: Timestamp,
    pub content_hash: String,
    pub query_ref: Option<String>,
}

impl AnalysisEvidence {
    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        let fields = validate::fields(value, &EVIDENCE_FIELDS)?;
        let required = |key: &str| fields.get(key).ok_or_else(validate::missing);
        Ok(Self {
            evidence_id: validate::reference(required("evidence_id")?)?,
            source_ref: validate::reference(required("source_ref")?)?,
            observed_at: Timestamp::from_value(required("observed_at")?)?,
            content_hash: validate::sha256(required("content_hash")?)?,
            query_ref: match fields.get("query_ref") {
                None | Some(Value::Null) => None,
                Some(value) => Some(validate::reference(value)?),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    Stale,
    Unknown,
}

impl Freshness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisSnapshot {
    pub snapshot_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub query_hash: String,
    pub version_ref: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub source_refs: Vec<String>,
    pub policy_ref: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<(String, Scalar)>>,
    pub evidence: Vec<AnalysisEvidence>,
    pub freshness: Freshness,
    pub source_checked_at: Option<Timestamp>,
    pub source_valid_until: Option<Timestamp>,
    pub lineage_refs: Vec<String>,
    pub policy_decisions: Vec<String>,
}

impl AnalysisSnapshot {
    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        let fields = validate::fields(value, &SNAPSHOT_FIELDS)?;
        let required = |key: &str| fields.get(key).ok_or_else(validate::missing);
        let optional_text_array = |key: &str| -> ServiceResult<Vec<String>> {
            match fields.get(key) {
                None => Ok(Vec::new()),
                Some(value) => validate::string_array(value, 0),
            }
        };
        let optional_timestamp = |key: &str| -> ServiceResult<Option<Timestamp>> {
            match fields.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => Timestamp::from_value(value).map(Some),
            }
        };
        if let Some(version) = fields.get("schema_version")
            && validate::text(version)? != SNAPSHOT_SCHEMA_VERSION
        {
            return Err(invalid("Input should be '1.0.0'"));
        }
        let columns = optional_text_array("columns")?;
        if columns
            .iter()
            .enumerate()
            .any(|(index, column)| columns[..index].contains(column))
        {
            return Err(invalid("columns contiene duplicados"));
        }
        let rows = match fields.get("rows") {
            None => Vec::new(),
            Some(value) => {
                let items = validate::array(value)?;
                if items.len() > MAX_ROWS {
                    return Err(invalid(format!(
                        "rows should have at most {MAX_ROWS} items"
                    )));
                }
                items
                    .iter()
                    .map(row_from_value)
                    .collect::<ServiceResult<_>>()?
            }
        };
        let evidence = validate::array(required("evidence")?)?;
        if evidence.is_empty() {
            return Err(invalid("Array should have at least 1 items"));
        }
        let freshness = match fields.get("freshness") {
            None => Freshness::Unknown,
            Some(Value::String(text)) if text == "fresh" => Freshness::Fresh,
            Some(Value::String(text)) if text == "stale" => Freshness::Stale,
            Some(Value::String(text)) if text == "unknown" => Freshness::Unknown,
            Some(_) => return Err(invalid("Input should be 'fresh', 'stale' or 'unknown'")),
        };
        let snapshot = Self {
            snapshot_id: validate::reference(required("snapshot_id")?)?,
            tenant_id: validate::reference(required("tenant_id")?)?,
            project_id: validate::reference(required("project_id")?)?,
            query_hash: validate::sha256(required("query_hash")?)?,
            version_ref: validate::reference(required("version_ref")?)?,
            created_at: Timestamp::from_value(required("created_at")?)?,
            expires_at: Timestamp::from_value(required("expires_at")?)?,
            source_refs: validate::string_array(required("source_refs")?, 1)?,
            policy_ref: validate::reference(required("policy_ref")?)?,
            columns,
            rows,
            evidence: evidence
                .iter()
                .map(AnalysisEvidence::from_value)
                .collect::<ServiceResult<_>>()?,
            freshness,
            source_checked_at: optional_timestamp("source_checked_at")?,
            source_valid_until: optional_timestamp("source_valid_until")?,
            lineage_refs: optional_text_array("lineage_refs")?,
            policy_decisions: optional_text_array("policy_decisions")?,
        };
        if (snapshot.source_checked_at.is_some()) != (snapshot.source_valid_until.is_some()) {
            return Err(invalid(
                "La frescura requiere comprobación y vigencia juntas",
            ));
        }
        if let (Some(checked), Some(valid_until)) =
            (snapshot.source_checked_at, snapshot.source_valid_until)
            && (checked > snapshot.created_at || valid_until <= checked)
        {
            return Err(invalid("Atestación de frescura inválida"));
        }
        if snapshot.expires_at <= snapshot.created_at {
            return Err(invalid("expires_at debe ser posterior a created_at"));
        }
        if snapshot.rows.iter().any(|row| {
            row.len() != snapshot.columns.len()
                || row.iter().any(|(key, _)| !snapshot.columns.contains(key))
        }) {
            return Err(invalid(
                "cada fila debe conservar las columnas del snapshot",
            ));
        }
        for item in &snapshot.evidence {
            if !snapshot.source_refs.contains(&item.source_ref) {
                return Err(invalid("evidence debe referenciar una fuente declarada"));
            }
            if item.observed_at > snapshot.created_at {
                return Err(invalid("evidence no puede observar datos futuros"));
            }
        }
        Ok(snapshot)
    }

    pub fn to_value(&self) -> Value {
        let text = self.node().render(Layout::CANONICAL);
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    pub fn to_json(&self) -> String {
        self.node().render(Layout::PYDANTIC)
    }

    pub(crate) fn node(&self) -> Node {
        let optional_timestamp = |value: Option<Timestamp>| match value {
            None => Node::Null,
            Some(stamp) => Node::text(stamp.to_text()),
        };
        object(vec![
            ("schema_version", Node::text(SNAPSHOT_SCHEMA_VERSION)),
            ("snapshot_id", Node::text(self.snapshot_id.clone())),
            ("tenant_id", Node::text(self.tenant_id.clone())),
            ("project_id", Node::text(self.project_id.clone())),
            ("query_hash", Node::text(self.query_hash.clone())),
            ("version_ref", Node::text(self.version_ref.clone())),
            ("created_at", Node::text(self.created_at.to_text())),
            ("expires_at", Node::text(self.expires_at.to_text())),
            ("source_refs", text_array(&self.source_refs)),
            ("policy_ref", Node::text(self.policy_ref.clone())),
            ("columns", text_array(&self.columns)),
            (
                "rows",
                Node::Array(
                    self.rows
                        .iter()
                        .map(|row| {
                            Node::Object(
                                row.iter()
                                    .map(|(key, value)| (key.clone(), value.node()))
                                    .collect(),
                            )
                        })
                        .collect(),
                ),
            ),
            (
                "evidence",
                Node::Array(
                    self.evidence
                        .iter()
                        .map(|item| {
                            object(vec![
                                ("evidence_id", Node::text(item.evidence_id.clone())),
                                ("source_ref", Node::text(item.source_ref.clone())),
                                ("observed_at", Node::text(item.observed_at.to_text())),
                                ("content_hash", Node::text(item.content_hash.clone())),
                                (
                                    "query_ref",
                                    match &item.query_ref {
                                        None => Node::Null,
                                        Some(query_ref) => Node::text(query_ref.clone()),
                                    },
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("freshness", Node::text(self.freshness.as_str())),
            (
                "source_checked_at",
                optional_timestamp(self.source_checked_at),
            ),
            (
                "source_valid_until",
                optional_timestamp(self.source_valid_until),
            ),
            ("lineage_refs", text_array(&self.lineage_refs)),
            ("policy_decisions", text_array(&self.policy_decisions)),
        ])
    }
}

fn row_from_value(value: &Value) -> ServiceResult<Vec<(String, Scalar)>> {
    let Value::Object(entries) = value else {
        return Err(invalid("Input should be a valid mapping"));
    };
    entries
        .iter()
        .map(|(key, value)| Ok((key.clone(), Scalar::from_value(value)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn value() -> Value {
        json!({
            "snapshot_id": "snapshot-a", "tenant_id": "tenant-a", "project_id": "project-a",
            "query_hash": "a".repeat(64), "version_ref": "v1",
            "created_at": "2026-10-08T00:00:00Z", "expires_at": "2026-10-08T00:30:00Z",
            "source_refs": ["dataset-a"], "policy_ref": "policy-1", "columns": ["revenue", "margin"],
            "rows": [{"revenue": 42, "margin": 0.5}],
            "evidence": [{"evidence_id": "evidence-a", "source_ref": "dataset-a", "observed_at": "2026-10-08T00:00:00Z", "content_hash": "b".repeat(64)}],
            "freshness": "fresh"
        })
    }

    #[test]
    fn datetime_offsets_and_fractional_seconds_follow_pydantic() {
        for (input, expected) in [
            ("2026-10-08T12:00:00+02:00", "2026-10-08T12:00:00+02:00"),
            ("2026-10-08 12:00:00z", "2026-10-08T12:00:00Z"),
            ("2026-10-08t12:00:00+0530", "2026-10-08T12:00:00+05:30"),
            ("2026-10-08T12:00:00.5Z", "2026-10-08T12:00:00.500000Z"),
            (
                "2026-10-08T12:00:00.123456789+02:00",
                "2026-10-08T12:00:00.123456+02:00",
            ),
            (
                "2026-10-08T12:00:00.000007-05:00",
                "2026-10-08T12:00:00.000007-05:00",
            ),
        ] {
            assert_eq!(
                Timestamp::parse(input).map(Timestamp::to_text),
                Some(expected.to_owned()),
                "{input}"
            );
        }
        for rejected in [
            "2026-10-08T00:00:00",
            "2026-10-08",
            "2026-10-08T00:00:00+00",
            "2026-10-08T00:00:00+01:02:03",
            "2026-10-08T00:00:00+05x30",
            "2026-10-08T00:00:00+-5:30",
            "2026-10-08T00:00:00+05:-3",
            "2026-10-08T00:00:00+05:99",
            "2026-10-08T00:00:00+0560",
        ] {
            assert_eq!(Timestamp::parse(rejected), None, "{rejected}");
        }
        assert_eq!(
            Timestamp::from_value(&json!(0)).unwrap().to_text(),
            "1970-01-01T00:00:00Z"
        );
    }

    #[test]
    fn snapshot_validators_reject_incoherent_state() {
        let base = value();
        let cases: Vec<(&str, Value)> = vec![
            ("rows", json!([{"revenue": 42}])),
            ("rows", json!([{"revenue": 42, "margin": 0.5, "extra": 1}])),
            ("rows", json!([{"revenue": [1], "margin": 0.5}])),
            ("source_refs", json!([])),
            ("evidence", json!([])),
            (
                "evidence",
                json!([{"evidence_id": "evidence-a", "source_ref": "other", "observed_at": "2026-10-08T00:00:00Z", "content_hash": "b".repeat(64)}]),
            ),
            (
                "evidence",
                json!([{"evidence_id": "evidence-a", "source_ref": "dataset-a", "observed_at": "2026-10-08T00:00:01Z", "content_hash": "b".repeat(64)}]),
            ),
            ("columns", json!(["revenue", "revenue"])),
            ("expires_at", json!("2026-10-08T00:00:00Z")),
            ("created_at", json!("2026-10-08T00:00:00")),
            ("query_hash", json!("A".repeat(64))),
            ("snapshot_id", json!("")),
            ("freshness", json!("other")),
            ("source_checked_at", json!("2026-10-08T00:00:00Z")),
            ("extra", json!(1)),
        ];
        for (key, replacement) in cases {
            let mut changed = base.clone();
            changed[key] = replacement;
            assert_eq!(
                AnalysisSnapshot::from_value(&changed).unwrap_err().code,
                "INVALID_MOTION_REQUEST",
                "{changed}"
            );
        }
        let mut text = base.clone();
        text["rows"][0]["revenue"] = json!("42");
        assert_eq!(
            AnalysisSnapshot::from_value(&text).unwrap().to_value()["rows"][0]["revenue"],
            "42"
        );
        let mut attested = base.clone();
        attested["source_checked_at"] = json!("2026-10-07T23:00:00Z");
        attested["source_valid_until"] = json!("2026-10-08T00:30:00Z");
        assert!(AnalysisSnapshot::from_value(&attested).is_ok());
        attested["source_valid_until"] = json!("2026-10-07T22:00:00Z");
        assert!(AnalysisSnapshot::from_value(&attested).is_err());
    }
}
