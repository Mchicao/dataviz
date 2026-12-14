use serde_json::{Map, Value};

use dataviz_json::{BigInt, Limits, NegativeZero, Policy};

pub const PROTOCOL: &str = "dataviz.semantic_oracle.v1";
pub const MAX_INPUT_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 96 * 1024 * 1024;

pub const REQUEST_LIMITS: Limits = Limits {
    max_depth: 160,
    max_nodes: 4_000_000,
    max_string: 64 * 1024 * 1024,
    max_number_len: 4400,
};

pub const DOCUMENT_LIMITS: Limits = Limits {
    max_depth: 128,
    max_nodes: 2_000_000,
    max_string: 32 * 1024 * 1024,
    max_number_len: 4400,
};

pub const JSON_POLICY: Policy = Policy {
    big_int: BigInt::Reject("json_integer_range"),
    negative_zero: NegativeZero::Integer,
    ..Policy::DEFAULT
};

pub enum Fail {
    Reject(&'static str),
    Oracle(&'static str, String),
}

pub type Res<T> = Result<T, Fail>;

pub fn reject<T>(reason: &'static str) -> Res<T> {
    Err(Fail::Reject(reason))
}

pub fn object<'a>(value: &'a Value, reason: &'static str) -> Res<&'a Map<String, Value>> {
    value.as_object().ok_or(Fail::Reject(reason))
}

pub fn string<'a>(value: &'a Value, reason: &'static str) -> Res<&'a str> {
    value.as_str().ok_or(Fail::Reject(reason))
}

pub fn array<'a>(value: &'a Value, reason: &'static str) -> Res<&'a Vec<Value>> {
    value.as_array().ok_or(Fail::Reject(reason))
}

pub fn exact_keys(object: &Map<String, Value>, keys: &[&str]) -> Res<()> {
    if object.len() != keys.len() || !keys.iter().all(|key| object.contains_key(*key)) {
        return reject("bad_request_keys");
    }
    Ok(())
}
