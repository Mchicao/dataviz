use serde_json::{Map, Value};

pub enum Failure {
    Reject(&'static str),
    Raise(Value),
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Self::Reject(reason)
    }
}

pub type Outcome = Result<Value, Failure>;

pub fn raise(code: &str, fields: Value) -> Failure {
    let mut error = Map::new();
    error.insert("code".to_owned(), Value::from(code));
    if let Value::Object(extra) = fields {
        error.extend(extra);
    }
    Failure::Raise(Value::Object(error))
}

pub fn exact_keys(args: &Map<String, Value>, keys: &[&str]) -> Result<(), Failure> {
    if args.len() != keys.len() || !keys.iter().all(|key| args.contains_key(*key)) {
        return Err(Failure::Reject("bad_argument_keys"));
    }
    Ok(())
}

pub fn field<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Failure> {
    args.get(key).ok_or(Failure::Reject("missing_argument"))
}

pub fn text<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, Failure> {
    field(args, key)?
        .as_str()
        .ok_or(Failure::Reject("bad_string_argument"))
}

pub fn list<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], Failure> {
    field(args, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Failure::Reject("bad_list_argument"))
}

pub fn object<'a>(
    args: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, Failure> {
    field(args, key)?
        .as_object()
        .ok_or(Failure::Reject("bad_object_argument"))
}

pub fn flag(args: &Map<String, Value>, key: &str) -> Result<bool, Failure> {
    field(args, key)?
        .as_bool()
        .ok_or(Failure::Reject("bad_bool_argument"))
}

pub fn strings(values: &[Value]) -> Result<Vec<&str>, Failure> {
    values
        .iter()
        .map(|value| value.as_str().ok_or(Failure::Reject("bad_string_item")))
        .collect()
}

pub fn hex_bytes(raw: &str, expected: usize) -> Result<Vec<u8>, Failure> {
    if raw.len() != expected * 2 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Failure::Reject("bad_hex_argument"));
    }
    raw.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|digits| u8::from_str_radix(digits, 16).ok())
                .ok_or(Failure::Reject("bad_hex_argument"))
        })
        .collect()
}
