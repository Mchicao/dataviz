use dataviz_dataset_snapshot::{CellInput, ParsedDecimal, ParsedTimestamp};
use dataviz_query_runtime::scalar::{
    DecimalValue, Scalar, encode_tagged_scalar, parse_iso_datetime, parse_wire_date,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Scalar(Scalar),
    Timestamp(String),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Dataset {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub window: Option<Window>,
}
impl Dataset {
    pub(crate) fn without_last_columns(mut self, hidden: usize) -> Self {
        if hidden > 0 {
            let count = self.columns.len().saturating_sub(hidden);
            self.columns.truncate(count);
            for row in &mut self.rows {
                row.truncate(count);
            }
        }
        self
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub has_more: bool,
    pub total: Option<usize>,
}

pub(crate) fn bad_scalar() -> ServiceError {
    ServiceError::bad_request("Invalid dataset scalar encoding")
}
pub(crate) fn scalar(v: &Value) -> ServiceResult<Scalar> {
    Ok(match v {
        Value::Null => Scalar::Null,
        Value::Bool(b) => Scalar::Bool(*b),
        Value::String(s) => Scalar::String(s.clone()),
        Value::Number(n) => {
            let raw = n.to_string();
            if raw.contains(['.', 'e', 'E']) {
                Scalar::Float(
                    n.as_f64()
                        .filter(|f| f.is_finite())
                        .ok_or_else(bad_scalar)?,
                )
            } else if raw.len() <= 1025 {
                Scalar::Int(raw.parse().map_err(|_| bad_scalar())?)
            } else {
                return Err(bad_scalar());
            }
        }
        _ => return Err(bad_scalar()),
    })
}
impl Cell {
    pub fn value(&self) -> ServiceResult<Value> {
        Ok(self.encode()?.0)
    }
    fn encode(&self) -> ServiceResult<(Value, Option<&'static str>)> {
        let s = match self {
            Self::Scalar(s) => s,
            Self::Timestamp(t) => return Ok((json!(t), Some("timestamp"))),
        };
        Ok(match s {
            Scalar::Null => (Value::Null, None),
            Scalar::Bool(x) => (json!(x), None),
            Scalar::Int(x) => (
                serde_json::from_str(&x.to_string()).map_err(|_| bad_scalar())?,
                None,
            ),
            Scalar::Float(x) if x.is_finite() => (json!(x), None),
            Scalar::String(s) => (json!(s), None),
            Scalar::Decimal(d) => (json!(d.to_python_string()), Some("decimal")),
            Scalar::Date(d) => (json!(d.to_string()), Some("date")),
            Scalar::DateTime(_) => (
                encode_tagged_scalar(s).map_err(|_| bad_scalar())?["value"].clone(),
                Some("datetime"),
            ),
            Scalar::Time(_) => (
                encode_tagged_scalar(s).map_err(|_| bad_scalar())?["value"].clone(),
                Some("time"),
            ),
            _ => return Err(bad_scalar()),
        })
    }
    fn decode(v: &Value, kind: Option<&Value>) -> ServiceResult<Self> {
        let Some(tag) = kind else {
            return Ok(Self::Scalar(scalar(v)?));
        };
        let s = v.as_str().filter(|s| s.is_ascii()).ok_or_else(bad_scalar)?;
        let cell = match tag.as_str() {
            Some("decimal") => Self::Scalar(Scalar::Decimal(
                DecimalValue::parse(s).map_err(|_| bad_scalar())?,
            )),
            Some("date") => Self::Scalar(Scalar::Date(parse_wire_date(s).ok_or_else(bad_scalar)?)),
            Some("datetime") => Self::Scalar(Scalar::DateTime(
                parse_iso_datetime(s).ok_or_else(bad_scalar)?,
            )),
            Some("timestamp") => {
                let t = ParsedTimestamp::parse(s, true).map_err(|_| bad_scalar())?;
                let precision = if !t
                    .utc_naive
                    .and_utc()
                    .timestamp_subsec_nanos()
                    .is_multiple_of(1000)
                {
                    9
                } else if t.utc_naive.and_utc().timestamp_subsec_micros() != 0 {
                    6
                } else {
                    0
                };
                if s.as_bytes().get(10) != Some(&b'T')
                    || s.len()
                        != 19
                            + if precision > 0 { precision + 1 } else { 0 }
                            + if t.aware { 6 } else { 0 }
                {
                    return Err(bad_scalar());
                }
                Self::Timestamp(s.into())
            }
            _ => {
                return Err(ServiceError::bad_request(
                    "Unsupported dataset scalar declaration",
                ));
            }
        };
        if cell.value()? != *v {
            return Err(bad_scalar());
        }
        Ok(cell)
    }
    pub(crate) fn input(&self) -> ServiceResult<CellInput> {
        Ok(match self {
            Self::Timestamp(t) if t.is_ascii() => {
                CellInput::Timestamp(ParsedTimestamp::parse(t, true).map_err(|_| bad_scalar())?)
            }
            Self::Scalar(s) => match s {
                Scalar::Null => CellInput::Null,
                Scalar::Bool(b) => CellInput::Boolean(*b),
                Scalar::Int(n) => CellInput::Int64(i64::try_from(n).map_err(|_| bad_scalar())?),
                Scalar::Float(f) if f.is_finite() => CellInput::Float64(*f),
                Scalar::String(s) => CellInput::String(s.clone()),
                Scalar::Date(d) => CellInput::Date(*d),
                Scalar::Decimal(d) => CellInput::Decimal(
                    ParsedDecimal::parse(&d.to_python_string()).map_err(|_| bad_scalar())?,
                ),
                Scalar::DateTime(_) => CellInput::Timestamp(
                    ParsedTimestamp::parse(self.value()?.as_str().ok_or_else(bad_scalar)?, false)
                        .map_err(|_| bad_scalar())?,
                ),
                _ => return Err(bad_scalar()),
            },
            _ => return Err(bad_scalar()),
        })
    }
}
impl Dataset {
    pub fn encode(&self) -> ServiceResult<Value> {
        let mut rows = Vec::new();
        let mut types = Map::new();
        for (i, row) in self.rows.iter().enumerate() {
            if row.len() != self.columns.len() {
                return Err(bad_scalar());
            }
            let mut values = Map::new();
            let mut tags = Map::new();
            for (k, c) in self.columns.iter().zip(row) {
                let (v, t) = c.encode()?;
                values.insert(k.clone(), v);
                if let Some(tag) = t {
                    tags.insert(k.clone(), json!(tag));
                }
            }
            rows.push(values);
            if !tags.is_empty() {
                types.insert(i.to_string(), Value::Object(tags));
            }
        }
        let mut data = json!({"name":self.name,"columns":self.columns,"rows":rows});
        if !types.is_empty() {
            data["scalar_encoding_version"] = json!(1);
            data["scalar_types"] = Value::Object(types);
        }
        Ok(data)
    }
    pub(crate) fn window(
        mut self,
        limit: Option<usize>,
        offset: Option<usize>,
        cap: usize,
    ) -> ServiceResult<Self> {
        let start = offset.unwrap_or(0);
        let n = limit.unwrap_or(cap).min(cap);
        let more = self.rows.len() > n;
        if more && limit.is_none_or(|l| l > cap) {
            return Err(ServiceError::new(
                format!("Query exceeds max_result_rows ({cap})."),
                413,
                "QUERY_RESULT_TOO_LARGE",
            ));
        }
        self.rows.truncate(n);
        if limit.is_some() || offset.is_some() {
            self.window = Some(Window {
                has_more: more,
                total: if more || (start > 0 && self.rows.is_empty()) {
                    None
                } else {
                    start.checked_add(self.rows.len())
                },
            })
        }
        Ok(self)
    }
}
pub fn decode_dataset(data: &Value, name: &str) -> ServiceResult<Dataset> {
    let bad = || ServiceError::bad_request("Invalid dataset scalar declarations");
    let raw = data["rows"].as_array().ok_or_else(bad)?;
    let mut columns: Vec<String> = if data["columns"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value(data["columns"].clone()).map_err(|_| bad())?
    };
    let mut seen: HashSet<String> = columns.iter().cloned().collect();
    if seen.len() != columns.len() {
        return Err(bad());
    }
    if data["columns"].is_null() {
        for row in raw {
            for k in row.as_object().ok_or_else(bad)?.keys() {
                if seen.insert(k.clone()) {
                    columns.push(k.clone())
                }
            }
        }
    }
    if data.get("scalar_types").is_some() || data.get("scalar_encoding_version").is_some() {
        if data["scalar_encoding_version"].as_u64() != Some(1) {
            return Err(ServiceError::bad_request(
                "Unsupported dataset scalar encoding version",
            ));
        }
        for (i, tags) in data["scalar_types"].as_object().ok_or_else(bad)? {
            let row = i
                .parse::<usize>()
                .ok()
                .filter(|j| j.to_string() == *i)
                .and_then(|j| raw.get(j))
                .ok_or_else(|| ServiceError::bad_request("Invalid dataset scalar row index"))?;
            if tags
                .as_object()
                .ok_or_else(bad)?
                .keys()
                .any(|k| !seen.contains(k) || row.get(k).is_none())
            {
                return Err(bad());
            }
        }
    }
    let mut rows = Vec::new();
    for (i, row) in raw.iter().enumerate() {
        let obj = row.as_object().ok_or_else(bad)?;
        let tags = &data["scalar_types"][i.to_string()];
        rows.push(
            columns
                .iter()
                .map(|k| Cell::decode(obj.get(k).unwrap_or(&Value::Null), tags.get(k)))
                .collect::<ServiceResult<_>>()?,
        )
    }
    Ok(Dataset {
        name: data["name"].as_str().unwrap_or(name).into(),
        columns,
        rows,
        window: None,
    })
}
pub fn serialize_datasets(data: &BTreeMap<String, Dataset>) -> ServiceResult<Value> {
    Ok(Value::Object(
        data.iter()
            .map(|(k, v)| Ok((k.clone(), v.encode()?)))
            .collect::<ServiceResult<_>>()?,
    ))
}
pub fn deserialize_datasets(raw: &Value) -> ServiceResult<BTreeMap<String, Dataset>> {
    raw.as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| v.is_object())
        .map(|(k, v)| Ok((k.clone(), decode_dataset(v, k)?)))
        .collect()
}
