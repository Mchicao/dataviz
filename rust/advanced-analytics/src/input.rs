use serde_json::{Map, Value};

pub struct Fields<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Fields<'a> {
    pub fn new(map: &'a Map<String, Value>, allowed: &[&str]) -> Result<Self, &'static str> {
        if map.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err("unknown_field");
        }
        Ok(Self { map })
    }

    pub fn required(&self, key: &str) -> Result<&'a Value, &'static str> {
        self.map.get(key).ok_or("missing_field")
    }

    pub fn array(&self, key: &str) -> Result<&'a Vec<Value>, &'static str> {
        self.required(key)?.as_array().ok_or("invalid_array")
    }

    pub fn string(&self, key: &str) -> Result<&'a str, &'static str> {
        self.required(key)?.as_str().ok_or("invalid_string")
    }

    pub fn optional(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|value| !value.is_null())
    }

    pub fn number_or(&self, key: &str, default: f64) -> Result<f64, &'static str> {
        self.optional(key).map_or(Ok(default), |value| {
            finite_number(value).ok_or("invalid_number")
        })
    }
}

pub fn finite_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

pub fn scalar_key(value: &Value) -> Option<String> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::String(text) if text.len() <= 1024 => Some(value.to_string()),
        _ => None,
    }
}
