use crate::json::JVal;
use std::collections::HashMap;
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.dax_result_comparator.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_ITEMS: usize = 262_144;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 10_000_000;
pub const DEFAULT_TOLERANCE: f64 = 0.001;

#[derive(Debug)]
pub enum Fail {
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

pub struct Work {
    remaining: u64,
    deadline: Instant,
    ticks: u32,
}

impl Work {
    pub fn new(budget: u64, deadline: Instant) -> Self {
        Self {
            remaining: budget,
            deadline,
            ticks: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(256) && Instant::now() > self.deadline {
            return reject("deadline");
        }
        Ok(())
    }
}

pub use dataviz_pycompat::float_repr as python_repr_f64;

#[derive(Clone, Debug, PartialEq)]
pub enum NumVal {
    Bool(bool),
    Int(String, i128),
    Float(f64),
}

impl NumVal {
    pub fn from_jval(val: &JVal) -> Res<Self> {
        match val {
            JVal::Bool(b) => Ok(Self::Bool(*b)),
            JVal::Int(raw) => {
                let parsed = raw
                    .parse::<i64>()
                    .map_err(|_| Fail::Reject("invalid_int_scalar"))?;
                Ok(Self::Int(raw.clone(), i128::from(parsed)))
            }
            JVal::Float(f) => {
                if !f.is_finite() {
                    return reject("nonfinite_float_scalar");
                }
                Ok(Self::Float(*f))
            }
            JVal::Object(items) => match items.as_slice() {
                [(key, JVal::Str(tag))] if key == "$nonfinite" => match tag.as_str() {
                    "nan" => Ok(Self::Float(f64::NAN)),
                    "inf" => Ok(Self::Float(f64::INFINITY)),
                    "-inf" => Ok(Self::Float(f64::NEG_INFINITY)),
                    _ => reject("invalid_numeric_scalar"),
                },
                _ => reject("invalid_numeric_scalar"),
            },
            _ => reject("invalid_numeric_scalar"),
        }
    }

    pub fn opt_from_jval(val: &JVal) -> Res<Option<Self>> {
        match val {
            JVal::Null => Ok(None),
            other => Self::from_jval(other).map(Some),
        }
    }

    pub fn py_str(&self) -> String {
        match self {
            Self::Bool(true) => "True".to_owned(),
            Self::Bool(false) => "False".to_owned(),
            Self::Int(raw, _) => raw.clone(),
            Self::Float(f) => python_repr_f64(*f),
        }
    }
}

pub struct OracleItem {
    pub visual_id: String,
    pub measure: Option<String>,
    pub expected_value: Option<NumVal>,
    pub tolerance: Option<NumVal>,
}

pub struct QueryItem {
    pub visual_id: String,
    pub measure: Option<String>,
}

pub enum Request {
    CompareVisual {
        visual_id: String,
        measure: String,
        expected_value: Option<NumVal>,
        tolerance: NumVal,
        dax_value: Option<NumVal>,
    },
    CompareCorpus {
        oracles: Vec<OracleItem>,
        queries: Vec<QueryItem>,
        results: HashMap<String, Option<NumVal>>,
    },
}

fn expect_str(val: &JVal, code: &'static str) -> Res<String> {
    val.as_str().map(str::to_owned).ok_or(Fail::Reject(code))
}

fn parse_oracle(val: &JVal, work: &mut Work) -> Res<OracleItem> {
    work.tick()?;
    let Some(pairs) = val.as_object() else {
        return reject("invalid_oracle_item");
    };
    let mut visual_id: Option<String> = None;
    let mut measure: Option<String> = None;
    let mut expected_value: Option<NumVal> = None;
    let mut tolerance: Option<NumVal> = Some(NumVal::Float(DEFAULT_TOLERANCE));

    for (key, item) in pairs {
        work.tick()?;
        match key.as_str() {
            "visual_id" => {
                visual_id = Some(expect_str(item, "invalid_oracle_visual_id")?);
            }
            "measure" => match item {
                JVal::Null => measure = None,
                JVal::Str(s) => measure = Some(s.clone()),
                _ => return reject("invalid_oracle_measure"),
            },
            "expected_value" => {
                expected_value = NumVal::opt_from_jval(item)?;
            }
            "tolerance" => {
                tolerance = NumVal::opt_from_jval(item)?;
            }
            _ => return reject("invalid_oracle_item"),
        }
    }
    let Some(visual_id) = visual_id else {
        return reject("missing_oracle_visual_id");
    };
    Ok(OracleItem {
        visual_id,
        measure,
        expected_value,
        tolerance,
    })
}

fn parse_query(val: &JVal, work: &mut Work) -> Res<QueryItem> {
    work.tick()?;
    let Some(pairs) = val.as_object() else {
        return reject("invalid_query_item");
    };
    let mut visual_id: Option<String> = None;
    let mut measure: Option<String> = Some(String::new());

    for (key, item) in pairs {
        work.tick()?;
        match key.as_str() {
            "visual_id" => {
                visual_id = Some(expect_str(item, "invalid_query_visual_id")?);
            }
            "measure" => match item {
                JVal::Null => measure = None,
                JVal::Str(s) => measure = Some(s.clone()),
                _ => return reject("invalid_query_measure"),
            },
            _ => return reject("invalid_query_item"),
        }
    }
    let Some(visual_id) = visual_id else {
        return reject("missing_query_visual_id");
    };
    Ok(QueryItem { visual_id, measure })
}

pub fn parse_request(root: JVal, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    work.tick()?;
    let Some(pairs) = root.as_object() else {
        return reject("request_must_be_object");
    };
    let Some(protocol) = root.get("protocol").and_then(JVal::as_str) else {
        return reject("protocol_mismatch");
    };
    if protocol != expected_protocol {
        return reject("protocol_mismatch");
    }
    let Some(op) = root.get("op").and_then(JVal::as_str) else {
        return reject("invalid_op");
    };
    match op {
        "compare_visual" => {
            if pairs.len() != 7 {
                return reject("invalid_request_shape");
            }
            let visual_id = root
                .get("visual_id")
                .ok_or(Fail::Reject("invalid_request_shape"))
                .and_then(|v| expect_str(v, "invalid_visual_id"))?;
            let measure = root
                .get("measure")
                .ok_or(Fail::Reject("invalid_request_shape"))
                .and_then(|v| expect_str(v, "invalid_measure"))?;
            let expected_raw = root
                .get("expected_value")
                .ok_or(Fail::Reject("invalid_request_shape"))?;
            let expected_value = NumVal::opt_from_jval(expected_raw)?;
            let tolerance_raw = root
                .get("tolerance")
                .ok_or(Fail::Reject("invalid_request_shape"))?;
            let tolerance = NumVal::from_jval(tolerance_raw)?;
            let dax_raw = root
                .get("dax_value")
                .ok_or(Fail::Reject("invalid_request_shape"))?;
            let dax_value = NumVal::opt_from_jval(dax_raw)?;
            Ok(Request::CompareVisual {
                visual_id,
                measure,
                expected_value,
                tolerance,
                dax_value,
            })
        }
        "compare_corpus" => {
            if pairs.len() != 5 {
                return reject("invalid_request_shape");
            }
            let raw_oracles = root
                .get("oracles")
                .and_then(JVal::as_array)
                .ok_or(Fail::Reject("invalid_oracles"))?;
            if raw_oracles.len() > MAX_ITEMS {
                return reject("collection_budget");
            }
            let raw_queries = root
                .get("queries")
                .and_then(JVal::as_array)
                .ok_or(Fail::Reject("invalid_queries"))?;
            if raw_queries.len() > MAX_ITEMS {
                return reject("collection_budget");
            }
            let raw_results = root
                .get("results")
                .and_then(JVal::as_object)
                .ok_or(Fail::Reject("invalid_results"))?;
            if raw_results.len() > MAX_ITEMS {
                return reject("collection_budget");
            }

            let mut oracles = Vec::with_capacity(raw_oracles.len());
            for item in raw_oracles {
                oracles.push(parse_oracle(item, work)?);
            }
            let mut queries = Vec::with_capacity(raw_queries.len());
            for item in raw_queries {
                queries.push(parse_query(item, work)?);
            }
            let mut results = HashMap::with_capacity(raw_results.len());
            for (k, v) in raw_results {
                work.tick()?;
                results.insert(k.clone(), NumVal::opt_from_jval(v)?);
            }
            Ok(Request::CompareCorpus {
                oracles,
                queries,
                results,
            })
        }
        _ => reject("invalid_op"),
    }
}
